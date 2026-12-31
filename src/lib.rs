pub mod api;
mod auth;
mod cache;
pub mod config;
pub mod directory;
pub mod ldap;
pub mod telemetry;

use std::{
    env,
    ops::Deref,
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::Result;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{HeaderValue, StatusCode, header::CONTENT_LENGTH},
    middleware::{from_fn, from_fn_with_state, map_response},
    response::Response,
    routing::{delete, get, post, put},
};
use serde_json::json;
use tower_http::{compression::CompressionLayer, timeout::TimeoutLayer};

use crate::{cache::Cache, config::Config, directory::Directory, ldap::Ldap};

#[derive(Clone)]
pub struct App(Arc<AppState>);

pub struct AppState {
    key: String,
    enforce_auth: bool,
    ldap: Ldap,
    cache: Cache,
}

impl Deref for App {
    type Target = AppState;

    fn deref(&self) -> &AppState {
        &self.0
    }
}

impl App {
    pub fn new(config: Config) -> Result<Self> {
        Ok(Self(Arc::new(AppState {
            key: config.key,
            enforce_auth: config.enforce_auth,
            ldap: Ldap::new(config.ldap)?,
            cache: Cache::default(),
        })))
    }

    async fn directory(&self) -> Result<Arc<Directory>> {
        self.cache.get(&self.ldap).await
    }
}

/// Without this, an LDAP server that stops answering would hang every request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub fn router(app: App) -> Router {
    let legacy = Router::new()
        .route("/users", get(api::list_users))
        .route("/user/{username}", get(api::get_user))
        .route("/groups", get(api::list_groups))
        .route("/group/{groupname}", get(api::get_group))
        .route("/simpleauth", post(api::simple_auth))
        .route_layer(map_response(wrap_in_envelope));

    let v2 = Router::new()
        .route("/v2/users", get(api::list_users).post(api::create_user))
        .route("/v2/users/{username}", get(api::get_user))
        .route("/v2/users/{username}/modify", post(api::modify_user))
        .route("/v2/groups", get(api::list_groups))
        .route("/v2/groups/{groupname}", get(api::get_group))
        .route(
            "/v2/groups/{groupname}/members/{type}/{id}",
            put(api::add_member).merge(delete(api::remove_member)),
        )
        .route(
            "/v2/groups/{groupname}/owners/{type}/{id}",
            put(api::add_owner).merge(delete(api::remove_owner)),
        )
        .route("/v2/simpleauth", post(api::simple_auth));

    let health = Json(json!({
        "build": {
            "timestamp": build_info("BUILD_TIMESTAMP"),
            "commit": build_info("BUILD_COMMIT"),
            "url": build_info("BUILD_URL"),
        },
        "host": env::var("HOSTNAME").unwrap_or_else(|_| "unknown".into()),
        "startTime": humantime::format_rfc3339_millis(SystemTime::now()).to_string(),
    }));

    Router::new()
        .route("/invalidate-cache", post(api::invalidate_cache))
        .merge(legacy)
        .merge(v2)
        .route_layer(from_fn_with_state(app.clone(), auth::require_auth))
        .route("/", get("https://github.com/blindern/users-api"))
        .route("/health", get(health))
        .layer(TimeoutLayer::with_status_code(StatusCode::GATEWAY_TIMEOUT, REQUEST_TIMEOUT))
        .layer(from_fn(telemetry::observe))
        .layer(CompressionLayer::new())
        .with_state(app)
}

fn build_info(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

/// The format from before /v2. Errors are plain text, so only JSON is wrapped.
async fn wrap_in_envelope(response: Response) -> Response {
    if !response.status().is_success() {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let body = to_bytes(body, usize::MAX).await.expect("the body is in memory");
    let body = [br#"{"status":{"code":200,"text":"OK"},"result":"#, &body[..], b"}"].concat();
    parts.headers.insert(CONTENT_LENGTH, HeaderValue::from(body.len()));
    Response::from_parts(parts, Body::from(body))
}
