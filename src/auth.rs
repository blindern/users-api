use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header::AUTHORIZATION},
    middleware::Next,
    response::{IntoResponse, Response},
};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use tracing::warn;

use crate::App;

const MAX_BODY: usize = 1024 * 1024;
/// How long a signed request can be replayed.
const MAX_CLOCK_SKEW: u64 = 300;

/// If a method is used, it must be valid.
pub async fn require_auth(State(app): State<App>, request: Request, next: Next) -> Response {
    let headers = request.headers().clone();
    let header = |name| headers.get(name).and_then(|value: &HeaderValue| value.to_str().ok());

    if let Some(signature) = header("X-API-Hash") {
        if header("X-API-Hash-Version") != Some("2") {
            return unauthorized("HMAC-authorization failed: Only version 2 is supported");
        }
        let Some(time) = header("X-API-Time").filter(|time| is_recent(time)) else {
            return unauthorized("HMAC-authorization failed: Time check failed");
        };

        let (parts, body) = request.into_parts();
        let Ok(body) = to_bytes(body, MAX_BODY).await else {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        };
        // The public proxy strips /users-api, but the caller signed the URL with it.
        let uri = parts.uri.path_and_query().map_or("/", |uri| uri.as_str());
        let is_valid = ["", "/users-api"].iter().any(|prefix| {
            let signed = format!("{}\n{prefix}{uri}\n{time}\n", parts.method);
            is_valid_signature(&app.key, &[signed.as_bytes(), &body], signature)
        });
        if !is_valid {
            return unauthorized("HMAC-authorization failed: Invalid hash");
        }
        return next.run(Request::from_parts(parts, Body::from(body))).await;
    }

    if let Some((scheme, token)) = header(AUTHORIZATION.as_str()).and_then(|v| v.split_once(' '))
        && scheme.eq_ignore_ascii_case("bearer")
    {
        if !bool::from(token.as_bytes().ct_eq(app.key.as_bytes())) {
            return unauthorized("Invalid credentials");
        }
        return next.run(request).await;
    }

    if app.enforce_auth {
        return unauthorized("No authentication given");
    }
    warn!("Request served without authentication due to configuration override");
    next.run(request).await
}

fn unauthorized(message: &'static str) -> Response {
    (StatusCode::UNAUTHORIZED, message).into_response()
}

fn is_recent(time: &str) -> bool {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock is after 1970").as_secs();
    time.parse::<u64>().is_ok_and(|time| now.abs_diff(time) <= MAX_CLOCK_SKEW)
}

fn is_valid_signature(key: &str, signed: &[&[u8]], signature: &str) -> bool {
    let Ok(signature) = hex::decode(signature) else { return false };
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("any key length works");
    for part in signed {
        mac.update(part);
    }
    mac.verify_slice(&signature).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_a_known_signature() {
        // printf 'POST\n/simpleauth\n1546066592\nbody' | openssl dgst -sha256 -hmac some-key
        let signature = "edb890b88e49649b9a3a387ea975ff449593d523098e35065a9142a2de66ce8c";
        let signed: [&[u8]; 2] = [b"POST\n/simpleauth\n1546066592\n", b"body"];
        assert!(is_valid_signature("some-key", &signed, signature));
        assert!(!is_valid_signature("other-key", &signed, signature));
        assert!(!is_valid_signature("some-key", &signed[..1], signature));
    }
}
