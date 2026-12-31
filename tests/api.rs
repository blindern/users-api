//! Runs against real LDAP servers. Start fresh ones with `scripts/test-ldap.sh`.
//! The tests share them, so each test that changes something uses its own user or group.

use std::net::TcpListener;

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header::CONTENT_TYPE},
};
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::Sha256;
use tower::ServiceExt;
use users_api::{
    App,
    config::{Config, LdapConfig},
    router,
};

const KEY: &str = "test-key";
const MASTER: &str = "ldap://localhost:3389";
const REPLICA: &str = "ldap://localhost:3390";
const JSON: &str = "application/json";
const FORM: &str = "application/x-www-form-urlencoded";
const ALICE_PASSWORD: &str = "alice/æ ø+å&=%\"\\€😀";

fn app_with(url: &str, master_url: &str) -> Router {
    let ca_pem = std::fs::read("target/test-ldap-ca.crt").expect("run scripts/test-ldap.sh first");
    let config = Config {
        key: KEY.into(),
        enforce_auth: true,
        ldap: LdapConfig {
            url: url.into(),
            master_url: master_url.into(),
            admin_password: "admin".into(),
            ca_pem,
        },
    };
    router(App::new(config).unwrap())
}

fn app() -> Router {
    app_with(REPLICA, MASTER)
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, String) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

fn request(method: Method, uri: &str, content_type: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {KEY}"))
        .header(CONTENT_TYPE, content_type)
        .body(body.to_owned().into())
        .unwrap()
}

async fn get(app: &Router, uri: &str) -> Value {
    let (status, body) = send(app, request(Method::GET, uri, JSON, "")).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    serde_json::from_str(&body).unwrap()
}

async fn status(app: &Router, method: Method, uri: &str) -> StatusCode {
    send(app, request(method, uri, JSON, "")).await.0
}

async fn post(app: &Router, uri: &str, body: Value) -> (StatusCode, String) {
    send(app, request(Method::POST, uri, JSON, &body.to_string())).await
}

async fn can_log_in(app: &Router, username: &str, password: &str) -> bool {
    let body = json!({ "username": username, "password": password });
    match post(app, "/v2/simpleauth", body).await.0 {
        StatusCode::OK => true,
        StatusCode::UNAUTHORIZED => false,
        other => panic!("unexpected {other}"),
    }
}

fn new_user(username: &str) -> Value {
    json!({
        "username": username,
        "firstName": "Ny",
        "lastName": "Bølge",
        "email": format!("{username}@example.com"),
        "phone": "41234567",
        // "secret"
        "passwordHash": "{SSHA}gVK8WC9YyFT1gMsQHTGCgT3sSv5zYWx0",
    })
}

fn usernames(users: &Value) -> Vec<&str> {
    users.as_array().unwrap().iter().map(|user| user["username"].as_str().unwrap()).collect()
}

fn signed(
    method: &str,
    uri: &str,
    signed_uri: &str,
    key: &str,
    age: u64,
    body: &str,
) -> Request<Body> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let time = now.as_secs() - age;
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
    mac.update(format!("{method}\n{signed_uri}\n{time}\n{body}").as_bytes());
    Request::builder()
        .method(method)
        .uri(uri)
        .header("X-API-Time", time)
        .header("X-API-Hash", hex::encode(mac.finalize().into_bytes()))
        .header("X-API-Hash-Version", "2")
        .header(CONTENT_TYPE, FORM)
        .body(body.to_owned().into())
        .unwrap()
}

#[tokio::test]
async fn requires_authentication() {
    let app = app();
    for uri in ["/users", "/v2/users", "/group/beboer"] {
        let request = Request::get(uri).body(Body::empty()).unwrap();
        assert_eq!(send(&app, request).await.0, StatusCode::UNAUTHORIZED);
    }
    for uri in ["/invalidate-cache", "/simpleauth", "/v2/users", "/v2/users/bob/modify"] {
        let request = Request::post(uri).body(Body::empty()).unwrap();
        assert_eq!(send(&app, request).await.0, StatusCode::UNAUTHORIZED);
    }
    for authorization in ["Bearer wrong", "Bearer ", "Basic test-key", "test-key"] {
        let request = Request::get("/users").header("Authorization", authorization);
        let request = request.body(Body::empty()).unwrap();
        assert_eq!(send(&app, request).await.0, StatusCode::UNAUTHORIZED);
    }
    for uri in ["/", "/health"] {
        let request = Request::get(uri).body(Body::empty()).unwrap();
        assert_eq!(send(&app, request).await.0, StatusCode::OK);
    }
}

#[tokio::test]
async fn accepts_signed_requests() {
    let app = app();
    let status = async |request| send(&app, request).await.0;
    let uri = "/users?emails=a%2Bb%40example.com";
    let public_uri = "/users-api/users?emails=a%2Bb%40example.com";

    assert_eq!(status(signed("GET", uri, uri, KEY, 0, "")).await, StatusCode::OK);
    assert_eq!(status(signed("GET", uri, public_uri, KEY, 0, "")).await, StatusCode::OK);

    assert_eq!(status(signed("GET", uri, "/users", KEY, 0, "")).await, StatusCode::UNAUTHORIZED);
    assert_eq!(status(signed("GET", uri, uri, "wrong", 0, "")).await, StatusCode::UNAUTHORIZED);
    assert_eq!(status(signed("GET", uri, uri, KEY, 400, "")).await, StatusCode::UNAUTHORIZED);

    let mut tampered = signed("POST", "/simpleauth", "/simpleauth", KEY, 0, "username=bob");
    *tampered.body_mut() = "username=alice".into();
    assert_eq!(status(tampered).await, StatusCode::UNAUTHORIZED);

    let mut old_version = signed("GET", uri, uri, KEY, 0, "");
    old_version.headers_mut().remove("X-API-Hash-Version");
    assert_eq!(status(old_version).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn signed_form_login_returns_the_user_in_an_envelope() {
    let form = [("username", "alice"), ("password", ALICE_PASSWORD)];
    let form = serde_urlencoded::to_string(form).unwrap();
    let request = signed("POST", "/simpleauth", "/simpleauth", KEY, 0, &form);
    let (status, body) = send(&app(), request).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["status"], json!({ "code": 200, "text": "OK" }));
    assert_eq!(body["result"]["username"], "alice");
}

#[tokio::test]
async fn login_checks_the_password() {
    let app = app();
    assert!(can_log_in(&app, "alice", ALICE_PASSWORD).await);
    assert!(can_log_in(&app, "ALICE", ALICE_PASSWORD).await);
    assert!(!can_log_in(&app, "alice", "wrong").await);
    assert!(!can_log_in(&app, "unknown", "wrong").await);
    assert!(!can_log_in(&app, "nopass", "wrong").await);
    assert!(!can_log_in(&app, "alice,ou=Users", ALICE_PASSWORD).await);
    assert!(!can_log_in(&app, "*", ALICE_PASSWORD).await);

    // LDAP accepts an empty password as an anonymous login.
    let empty = json!({ "username": "alice", "password": "" });
    assert_eq!(post(&app, "/v2/simpleauth", empty).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn returns_a_user() {
    let app = app();
    let expected = json!({
        "id": 10000,
        "unique_id": "alice",
        "username": "alice",
        "email": "Alice@Example.com",
        "realname": "Alice Ås",
        "phone": "+4790000001",
        "groups_relation": {
            "Gruppe æøå, med komma": ["Gruppe æøå, med komma"],
            "beboer": ["beboer"],
            "deep": ["nested"],
            "loop-a": ["loop-a"],
            "loop-b": ["loop-a"],
            "nested": ["beboer"],
            "special": ["Gruppe æøå, med komma"],
        },
        "groupsowner_relation": {
            "Gruppe æøå, med komma": ["Gruppe æøå, med komma"],
            "loop-b": ["loop-a"],
            "nested": ["beboer"],
        },
    });
    let mut user = get(&app, "/v2/users/alice").await;
    let groups = user.as_object_mut().unwrap().remove("groups").unwrap();
    assert_eq!(user, expected);
    assert_eq!(
        groups[1],
        json!({ "id": 1000, "unique_id": "beboer", "name": "beboer", "description": "Beboere på BS" })
    );
    assert_eq!(get(&app, "/user/alice").await["result"]["username"], "alice");
    assert_eq!(status(&app, Method::GET, "/user/unknown").await, StatusCode::NOT_FOUND);
    assert_eq!(status(&app, Method::GET, "/user/a%2Fb%20%C3%A6").await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn returns_a_group() {
    let app = app();
    let group = get(&app, "/group/beboer").await["result"].clone();
    assert_eq!(group["members"], json!({ "users": ["alice", "bob", "ghost"], "groups": [] }));
    assert_eq!(
        group["members_relation"],
        json!({ "alice": ["beboer"], "bob": ["beboer"], "ghost": ["beboer"] })
    );
    assert_eq!(group["owners"], json!({ "users": [], "groups": ["admin"] }));
    let members_data = group["members_data"].as_object().unwrap();
    assert_eq!(members_data.keys().collect::<Vec<_>>(), ["alice", "bob"]);
    assert_eq!(members_data["bob"]["groups_relation"]["beboer"], json!(["beboer"]));
    assert!(members_data["bob"].get("groups").is_none());

    assert_eq!(get(&app, "/group/empty").await["result"]["owns"], json!(["deep"]));

    assert_eq!(status(&app, Method::GET, "/group/unknown").await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn lists_and_filters() {
    let app = app();
    let users = get(&app, "/users").await["result"].clone();
    assert!(usernames(&users).contains(&"nologin"));
    assert!(users[0].get("groups_relation").is_none());
    let detailed = get(&app, "/v2/users?usernames=alice&grouplevel=1").await;
    assert!(detailed[0].get("groups_relation").is_some());
    assert!(detailed[0].get("groups").is_none());

    for (filter, expected) in [
        ("emails=ALICE@example.com", vec!["alice"]),
        ("emails=alice@example.com,bob@example.com", vec!["alice", "bob"]),
        ("emails=unknown@example.com", vec![]),
        ("phoneNumbers=%2B4790000001", vec!["alice"]),
        ("usernames=carol&emails=bob@example.com", vec!["bob", "carol"]),
    ] {
        let users = get(&app, &format!("/v2/users?{filter}")).await;
        assert_eq!(usernames(&users), expected, "{filter}");
    }

    let groups = get(&app, "/v2/groups").await;
    let names: Vec<_> = groups.as_array().unwrap().iter().map(|group| &group["name"]).collect();
    assert!(names.contains(&&json!("Gruppe æøå, med komma")));
    assert!(!names.contains(&&json!("Domain Users")));
    let filtered = get(&app, "/v2/groups?groupnames=admin,empty").await;
    assert_eq!(filtered.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn creates_a_user_that_can_log_in() {
    let app = app();
    let (status, body) = post(&app, "/v2/users", new_user("created")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let user: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(user["realname"], "Ny Bølge");
    assert_eq!(user["phone"], "41234567");
    assert!((10_008..60_000).contains(&user["id"].as_u64().unwrap()));
    // The replica doesn't have the user, so it is the master that must accept the password.
    assert!(can_log_in(&app_with(MASTER, MASTER), "created", "secret").await);

    let mut same_email = new_user("other");
    same_email["email"] = json!("CREATED@example.com");
    for (body, message) in [
        (new_user("created"), "Username already in use"),
        (same_email, "Email address already in use"),
        (new_user("Upper"), "Invalid username"),
        (new_user("a*"), "Invalid username"),
    ] {
        let response = post(&app, "/v2/users", body).await;
        assert_eq!(response, (StatusCode::BAD_REQUEST, message.into()));
    }
    let mut plaintext = new_user("plaintext");
    plaintext["passwordInPlaintext"] = json!("secret");
    assert_eq!(post(&app, "/v2/users", plaintext).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn simultaneous_new_users_get_different_ids() {
    let app = app();
    let create = async |username| {
        let (status, body) = post(&app, "/v2/users", new_user(username)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["id"].as_u64().unwrap()
    };
    let (a, b, c) = tokio::join!(create("racea"), create("raceb"), create("racec"));
    assert!(a != b && b != c && a != c, "{a} {b} {c}");
}

#[tokio::test]
async fn modifies_a_user() {
    let app = app();
    let modify = async |body| post(&app, "/v2/users/editme/modify", body).await;
    let user = async |body| {
        let (status, body) = modify(body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()
    };

    let changed = user(json!({ "lastName": { "value": "Ny" }, "phone": { "value": "1" } })).await;
    assert_eq!(changed["realname"], "Edit Ny");
    assert_eq!(changed["phone"], "1");
    assert_eq!(changed["email"], "editme@example.com");

    let changed =
        user(json!({ "firstName": { "value": "Åse" }, "phone": { "value": null } })).await;
    assert_eq!(changed["realname"], "Åse Ny");
    assert_eq!(changed["phone"], Value::Null);

    let own_email = user(json!({ "email": { "value": "EditMe@example.com" } })).await;
    assert_eq!(own_email["email"], "EditMe@example.com");
    let taken = modify(json!({ "email": { "value": "bob@example.com" } })).await;
    assert_eq!(taken, (StatusCode::BAD_REQUEST, "Email used by another user".into()));

    for invalid in [
        json!({ "passwordHash": {} }),
        json!({ "passwordInPlaintext": { "value": "x" } }),
        json!({ "email": { "value": null } }),
    ] {
        assert_eq!(modify(invalid).await.0, StatusCode::BAD_REQUEST);
    }
    let unknown = post(&app, "/v2/users/unknown/modify", json!({})).await;
    assert_eq!(unknown.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn changes_and_clears_a_password() {
    let app = app_with(MASTER, MASTER);
    let set = async |hash: Value| {
        let body = json!({ "passwordHash": { "value": hash } });
        assert_eq!(post(&app, "/v2/users/samba/modify", body).await.0, StatusCode::OK);
    };
    assert!(can_log_in(&app, "samba", "sambapass").await);
    set(new_user("x")["passwordHash"].clone()).await;
    assert!(!can_log_in(&app, "samba", "sambapass").await);
    assert!(can_log_in(&app, "samba", "secret").await);
    set(Value::Null).await;
    assert!(!can_log_in(&app, "samba", "secret").await);
}

#[tokio::test]
async fn changes_group_members_and_owners() {
    let app = app();
    let refs = async |field: &str| get(&app, "/v2/groups/editable").await[field].clone();
    for (kind, field) in [("members", "members"), ("owners", "owners")] {
        let user = format!("/v2/groups/editable/{kind}/users/carol");
        let group = format!(
            "/v2/groups/editable/{kind}/groups/Gruppe%20%C3%A6%C3%B8%C3%A5%2C%20med%20komma"
        );
        // Repeating a change is fine.
        for _ in 0..2 {
            assert_eq!(status(&app, Method::PUT, &user).await, StatusCode::NO_CONTENT);
            assert_eq!(status(&app, Method::PUT, &group).await, StatusCode::NO_CONTENT);
        }
        let expected = json!({ "users": ["bob", "carol"], "groups": ["Gruppe æøå, med komma"] });
        assert_eq!(refs(field).await, expected);
        for _ in 0..2 {
            assert_eq!(status(&app, Method::DELETE, &user).await, StatusCode::NO_CONTENT);
            assert_eq!(status(&app, Method::DELETE, &group).await, StatusCode::NO_CONTENT);
        }
        assert_eq!(refs(field).await, json!({ "users": ["bob"], "groups": [] }));
    }

    for (path, expected) in [
        ("unknown/members/users/bob", StatusCode::NOT_FOUND),
        ("editable/members/users/unknown", StatusCode::NOT_FOUND),
        ("editable/members/groups/unknown", StatusCode::NOT_FOUND),
        ("editable/members/other/bob", StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(status(&app, Method::PUT, &format!("/v2/groups/{path}")).await, expected);
    }
}

#[tokio::test]
async fn reads_from_the_other_server_when_the_master_is_down() {
    let app = app_with(REPLICA, "ldap://localhost:1");
    assert_eq!(get(&app, "/v2/users/bob").await["username"], "bob");

    // Accepts connections, but never answers.
    let stalled = TcpListener::bind("127.0.0.1:0").unwrap();
    let app = app_with(REPLICA, &format!("ldap://{}", stalled.local_addr().unwrap()));
    assert_eq!(get(&app, "/v2/users/bob").await["username"], "bob");

    let down = app_with("ldap://localhost:1", "ldap://localhost:1");
    assert_eq!(status(&down, Method::GET, "/users").await, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn rejects_a_certificate_for_another_name() {
    // The certificate is for localhost.
    let app = app_with("ldap://127.0.0.1:3389", "ldap://127.0.0.1:3389");
    assert_eq!(status(&app, Method::GET, "/users").await, StatusCode::INTERNAL_SERVER_ERROR);
}
