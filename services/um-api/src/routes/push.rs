//! `/api/push/*` — a signed-in user's browser subscribing to notifications, unsubscribing, and
//! asking for the server's VAPID public key to subscribe with.
//!
//! Sending is `um_automation::notify::push_to_user`, which the "now available" notification
//! calls. Push is off
//! when the VAPID keys are unset: the key route answers `{ key: null }` and sending is a no-op.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use um_auth::extract::{MaybeSession, RequireUser};
use um_auth::middleware::now_ms;

use crate::routes::account::{json_body, mutating_session};
use crate::routes::{error, server_error};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/push/vapid-public-key", get(vapid_public_key))
        .route("/api/push/subscribe", post(subscribe))
        .route("/api/push/unsubscribe", post(unsubscribe))
}

/// `GET /api/push/vapid-public-key` — `{ key }`, `null` when push is not configured.
async fn vapid_public_key(
    State(state): State<Arc<AppState>>,
    RequireUser(_session): RequireUser,
) -> Response {
    Json(json!({ "key": state.vapid.as_ref().map(|v| v.public_key()) })).into_response()
}

/// A non-empty string field, or `None`.
fn field(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// `POST /api/push/subscribe` — `{ endpoint, keys: { p256dh, auth } }`, as the browser gives it.
async fn subscribe(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let keys = body.get("keys");
    let (Some(endpoint), Some(p256dh), Some(auth)) = (
        field(body.get("endpoint")),
        field(keys.and_then(|k| k.get("p256dh"))),
        field(keys.and_then(|k| k.get("auth"))),
    ) else {
        return error(StatusCode::BAD_REQUEST, "Malformed subscription");
    };
    match um_db::queries::push::subscribe(
        &state.pool,
        &session.user_id,
        endpoint,
        p256dh,
        auth,
        now_ms(),
    )
    .await
    {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(err) => server_error("saving a push subscription", err),
    }
}

/// `POST /api/push/unsubscribe` — `{ endpoint }`; only the caller's own subscription is removed.
async fn unsubscribe(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let Some(endpoint) = field(body.get("endpoint")) else {
        return error(StatusCode::BAD_REQUEST, "endpoint is required");
    };
    match um_db::queries::push::unsubscribe(&state.pool, &session.user_id, endpoint).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(err) => server_error("removing a push subscription", err),
    }
}
