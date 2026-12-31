use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tracing::error;

use crate::{
    App,
    directory::{Directory, Group, Ref, Relations, User},
    ldap::{Change, NewUser, Role, UserChanges, UserWrite},
};

pub enum Error {
    Rejected(StatusCode, String),
    Internal(anyhow::Error),
}

type Result<T> = std::result::Result<T, Error>;

impl From<anyhow::Error> for Error {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        match self {
            Self::Rejected(status, message) => (status, message).into_response(),
            Self::Internal(error) => {
                error!("Request failed: {error:#}");
                (StatusCode::INTERNAL_SERVER_ERROR, "Request failed. See logs").into_response()
            }
        }
    }
}

fn bad_request(message: impl Into<String>) -> Error {
    Error::Rejected(StatusCode::BAD_REQUEST, message.into())
}

fn not_found(message: &str) -> Error {
    Error::Rejected(StatusCode::NOT_FOUND, message.into())
}

#[derive(Serialize)]
struct UserBody<'a> {
    id: u32,
    unique_id: &'a str,
    username: &'a str,
    email: Option<&'a str>,
    realname: Option<&'a str>,
    phone: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    groups_relation: Option<&'a Relations>,
    #[serde(skip_serializing_if = "Option::is_none")]
    groupsowner_relation: Option<&'a Relations>,
    #[serde(skip_serializing_if = "Option::is_none")]
    groups: Option<Vec<GroupBody<'a>>>,
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Detail {
    Basic,
    Relations,
    Groups,
}

impl<'a> UserBody<'a> {
    fn new(user: &'a User, directory: &'a Directory, detail: Detail) -> Self {
        let relations = directory.groups_of(&user.username);
        Self {
            id: user.id,
            unique_id: &user.username,
            username: &user.username,
            email: user.email.as_deref(),
            realname: user.realname.as_deref(),
            phone: user.phone.as_deref(),
            groups_relation: (detail >= Detail::Relations).then_some(relations),
            groupsowner_relation: (detail >= Detail::Relations)
                .then(|| directory.groups_owned_by(&user.username)),
            groups: (detail >= Detail::Groups).then(|| {
                relations.keys().map(|name| GroupBody::new(&directory.groups[name])).collect()
            }),
        }
    }
}

#[derive(Serialize)]
struct GroupBody<'a> {
    id: u32,
    unique_id: &'a str,
    name: &'a str,
    description: Option<&'a str>,
}

impl<'a> GroupBody<'a> {
    fn new(group: &'a Group) -> Self {
        Self {
            id: group.id,
            unique_id: &group.name,
            name: &group.name,
            description: group.description.as_deref(),
        }
    }
}

#[derive(Serialize)]
struct GroupDetailBody<'a> {
    #[serde(flatten)]
    group: GroupBody<'a>,
    members: RefsBody<'a>,
    members_relation: &'a Relations,
    owners: RefsBody<'a>,
    /// Groups that have this group as an owner.
    owns: Vec<&'a str>,
    members_data: indexmap::IndexMap<&'a str, UserBody<'a>>,
}

#[derive(Default, Serialize)]
struct RefsBody<'a> {
    users: Vec<&'a str>,
    groups: Vec<&'a str>,
}

impl<'a> RefsBody<'a> {
    fn new(refs: &'a [Ref]) -> Self {
        let mut body = Self::default();
        for item in refs {
            match item {
                Ref::User(username) => body.users.push(username),
                Ref::Group(name) => body.groups.push(name),
            }
        }
        body
    }
}

fn user_response(username: &str, directory: &Directory) -> Result<Response> {
    let user = directory.users.get(username).ok_or_else(|| not_found(""))?;
    Ok(Json(UserBody::new(user, directory, Detail::Groups)).into_response())
}

pub async fn get_user(State(app): State<App>, Path(username): Path<String>) -> Result<Response> {
    user_response(&username, &*app.directory().await?)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserFilter {
    usernames: Option<String>,
    emails: Option<String>,
    phone_numbers: Option<String>,
    #[serde(default)]
    grouplevel: i32,
}

pub async fn list_users(
    State(app): State<App>,
    Query(filter): Query<UserFilter>,
) -> Result<Response> {
    let directory = app.directory().await?;
    let matches = |filter: &Option<String>, value: Option<&str>| {
        let Some((filter, value)) = filter.as_deref().zip(value) else { return false };
        filter.split(',').any(|wanted| wanted.to_lowercase() == value.to_lowercase())
    };
    let has_filter =
        filter.usernames.is_some() || filter.emails.is_some() || filter.phone_numbers.is_some();
    let detail = match filter.grouplevel {
        1 => Detail::Relations,
        2 | 3 => Detail::Groups,
        _ => Detail::Basic,
    };
    let users: Vec<_> = directory
        .users
        .values()
        .filter(|user| {
            !has_filter
                || matches(&filter.usernames, Some(&user.username))
                || matches(&filter.emails, user.email.as_deref())
                || matches(&filter.phone_numbers, user.phone.as_deref())
        })
        .map(|user| UserBody::new(user, &directory, detail))
        .collect();
    Ok(Json(users).into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateUser {
    username: String,
    first_name: String,
    last_name: String,
    email: String,
    phone: Option<String>,
    password_hash: Option<String>,
}

pub async fn create_user(
    State(app): State<App>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let body: CreateUser = json(&headers, &body)?;
    if !is_valid_username(&body.username) {
        return Err(bad_request("Invalid username"));
    }
    let user = NewUser {
        username: &body.username,
        first_name: &body.first_name,
        last_name: &body.last_name,
        email: &body.email,
        phone: body.phone.as_deref(),
        password_hash: body.password_hash.as_deref(),
    };
    match app.ldap.create_user(user).await? {
        UserWrite::UsernameTaken => return Err(bad_request("Username already in use")),
        UserWrite::EmailTaken => return Err(bad_request("Email address already in use")),
        UserWrite::Done => {}
    }
    app.cache.invalidate().await;
    user_response(&body.username, &*app.directory().await?)
}

fn is_valid_username(username: &str) -> bool {
    username.len() >= 2
        && username.starts_with(|c: char| c.is_ascii_lowercase())
        && username.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ModifyUser {
    first_name: Option<Value<String>>,
    last_name: Option<Value<String>>,
    email: Option<Value<String>>,
    phone: Option<Value<Option<String>>>,
    password_hash: Option<Value<Option<String>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Value<T> {
    // Required also when it can be null, so that {} doesn't clear the field.
    #[serde(deserialize_with = "Deserialize::deserialize", bound = "T: DeserializeOwned")]
    value: T,
}

pub async fn modify_user(
    State(app): State<App>,
    Path(username): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let body: ModifyUser = json(&headers, &body)?;
    if !app.directory().await?.users.contains_key(&username) {
        return Err(not_found(""));
    }
    let changes = UserChanges {
        first_name: body.first_name.as_ref().map(|name| name.value.as_str()),
        last_name: body.last_name.as_ref().map(|name| name.value.as_str()),
        email: body.email.as_ref().map(|email| email.value.as_str()),
        phone: body.phone.as_ref().map(|phone| phone.value.as_deref()),
        password_hash: body.password_hash.as_ref().map(|hash| hash.value.as_deref()),
    };
    if app.ldap.modify_user(&username, changes).await? == UserWrite::EmailTaken {
        return Err(bad_request("Email used by another user"));
    }
    app.cache.invalidate().await;
    user_response(&username, &*app.directory().await?)
}

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

pub async fn simple_auth(
    State(app): State<App>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let is_form = has_content_type(&headers, "application/x-www-form-urlencoded");
    let Credentials { username, password } = if is_form {
        serde_urlencoded::from_bytes(&body).map_err(|e| bad_request(e.to_string()))?
    } else {
        serde_json::from_slice(&body).map_err(|e| bad_request(e.to_string()))?
    };
    if username.is_empty() || password.is_empty() {
        return Err(bad_request("Missing data"));
    }
    if !app.ldap.verify_password(&username, &password).await? {
        let message = "Invalid username/password".into();
        return Err(Error::Rejected(StatusCode::UNAUTHORIZED, message));
    }

    // LDAP ignores case in usernames, so this may not be how it is stored.
    let find = |directory: &Directory| {
        let mut usernames = directory.users.keys();
        usernames.find(|stored| stored.to_lowercase() == username.to_lowercase()).cloned()
    };
    let mut directory = app.directory().await?;
    if find(&directory).is_none() {
        // The user may be newer than the cache.
        app.cache.invalidate().await;
        directory = app.directory().await?;
    }
    user_response(&find(&directory).unwrap_or(username), &directory)
}

#[derive(Deserialize)]
pub struct GroupFilter {
    groupnames: Option<String>,
}

pub async fn list_groups(
    State(app): State<App>,
    Query(filter): Query<GroupFilter>,
) -> Result<Response> {
    let directory = app.directory().await?;
    let is_wanted = |group: &&Group| match &filter.groupnames {
        Some(names) => names.split(',').any(|name| name == group.name),
        None => true,
    };
    let groups: Vec<_> = directory.groups.values().filter(is_wanted).map(GroupBody::new).collect();
    Ok(Json(groups).into_response())
}

pub async fn get_group(State(app): State<App>, Path(name): Path<String>) -> Result<Response> {
    let directory = app.directory().await?;
    let group = directory.groups.get(&name).ok_or_else(|| not_found(""))?;
    let members = directory.members(&group.name);
    let body = GroupDetailBody {
        group: GroupBody::new(group),
        members: RefsBody::new(&group.members),
        members_relation: members,
        owners: RefsBody::new(&group.owners),
        owns: directory.groups_owned_by_group(&group.name).collect(),
        members_data: members
            .keys()
            .filter_map(|username| directory.users.get(username))
            .map(|user| {
                (user.username.as_str(), UserBody::new(user, &directory, Detail::Relations))
            })
            .collect(),
    };
    Ok(Json(body).into_response())
}

type GroupChangePath = Path<(String, String, String)>;

pub async fn add_member(State(app): State<App>, path: GroupChangePath) -> Result<StatusCode> {
    change_group(&app, path, Role::Member, Change::Add).await
}

pub async fn remove_member(State(app): State<App>, path: GroupChangePath) -> Result<StatusCode> {
    change_group(&app, path, Role::Member, Change::Remove).await
}

pub async fn add_owner(State(app): State<App>, path: GroupChangePath) -> Result<StatusCode> {
    change_group(&app, path, Role::Owner, Change::Add).await
}

pub async fn remove_owner(State(app): State<App>, path: GroupChangePath) -> Result<StatusCode> {
    change_group(&app, path, Role::Owner, Change::Remove).await
}

async fn change_group(
    app: &App,
    Path((group, target_type, target)): GroupChangePath,
    role: Role,
    change: Change,
) -> Result<StatusCode> {
    let directory = app.directory().await?;
    if !directory.groups.contains_key(&group) {
        return Err(not_found("Group not found"));
    }
    let target = match target_type.as_str() {
        "users" if directory.users.contains_key(&target) => Ref::User(target),
        "users" => return Err(not_found("User not found")),
        "groups" if directory.groups.contains_key(&target) => Ref::Group(target),
        "groups" => return Err(not_found("Group not found")),
        _ => return Err(bad_request("Type must be 'users' or 'groups'")),
    };
    app.ldap.change_group(&group, role, change, &target).await?;
    app.cache.invalidate().await;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn invalidate_cache(State(app): State<App>) {
    app.cache.invalidate().await;
}

fn has_content_type(headers: &HeaderMap, expected: &str) -> bool {
    let content_type = headers.get(CONTENT_TYPE).and_then(|value| value.to_str().ok());
    let media_type = content_type.and_then(|value| value.split(';').next());
    media_type.is_some_and(|value| value.trim().eq_ignore_ascii_case(expected))
}

fn json<T: DeserializeOwned>(headers: &HeaderMap, body: &[u8]) -> Result<T> {
    if !has_content_type(headers, "application/json") {
        return Err(bad_request("Invalid content type"));
    }
    serde_json::from_slice(body).map_err(|e| bad_request(e.to_string()))
}
