//! `POST /api/auth/login`, `POST /api/auth/logout`, `GET /api/auth/me`.
//!
//! Sign-in is where most of this area's care goes, because almost every rule in it exists to stop
//! the endpoint answering a question it was not asked. In order:
//!
//! * **Origin before anything else.** A cross-origin attempt is refused before it touches a
//!   credential or a rate-limit bucket, which is what makes it safe to exercise against a live
//!   deployment.
//! * **One 401 for both "no such user" and "wrong password"**, and bcrypt runs either way —
//!   against a real hash with no known preimage when the account does not exist — so the two
//!   cannot be told apart by timing either.
//! * **Suspension and the admin-network refusal are only revealed after a correct password.**
//!   Otherwise a guesser with no password learns which accounts exist, which are suspended, and
//!   which are admins.
//! * **A delay after repeated failures**, additive on top of bcrypt, rather than an immediate 429
//!   that would tell an attacker exactly where the threshold is.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde::Serialize;
use serde_json::json;
use um_auth::cookie::{self, CookieOptions, SESSION_COOKIE};
use um_auth::extract::{AuthError, MaybeSession};
use um_auth::middleware::now_ms;
use um_auth::session::SESSION_TTL;
use um_auth::{client_ip, password};

use crate::routes::account::{json_body, rate_limited, required_field};
use crate::routes::error;
use crate::state::AppState;

/// Sign-in attempts allowed per address per window.
const LOGIN_LIMIT: u32 = 10;
const LOGIN_WINDOW_MS: i64 = 15 * 60 * 1000;
/// How far back the repeated-failure delay looks.
const FAILURE_LOOKBACK_MS: i64 = 5 * 60 * 1000;
/// Failures within that window before attempts start being slowed down.
const FAILURES_BEFORE_DELAY: i64 = 2;
const FAILURE_DELAY: Duration = Duration::from_secs(2);

/// A real cost-12 hash with no known preimage.
///
/// Verified against when the account does not exist, so the no-such-user path costs the same
/// bcrypt time as the wrong-password one. Comparing against nothing, or returning early, is the
/// timing oracle this exists to close.
const DUMMY_HASH: &str = "$2b$12$TVjeVOyMm3bxSN6KiWum9.9sAdZbtyR9CMZZRh3fvW2l40eRel5iq";

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/auth/login", axum::routing::post(login))
        .route("/api/auth/logout", axum::routing::post(logout))
        .route("/api/auth/me", axum::routing::get(me))
}

#[derive(Serialize)]
struct Identity {
    #[serde(rename = "userId")]
    user_id: String,
    username: String,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    role: String,
    /// Present, and `true`, only for an account that owes a password change, so the pages can
    /// send it to `/change-password` instead of showing it a page every route behind it refuses.
    #[serde(
        rename = "requiresPasswordChange",
        skip_serializing_if = "std::ops::Not::not"
    )]
    requires_password_change: bool,
}

/// The same refusal for an unknown account and a wrong password.
fn invalid_credentials() -> Response {
    error(StatusCode::UNAUTHORIZED, "Invalid username or password")
}

pub async fn login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Before the rate-limit bucket, so a cross-origin attempt cannot burn another caller's
    // allowance, and before any credential is read.
    if !state.auth.origins.permits(&headers) {
        return error(StatusCode::FORBIDDEN, "Forbidden");
    }

    let ip = client_ip(&headers, &state.auth.proxy);
    let now = now_ms();
    let limit = state
        .rate_limiter
        .check(&format!("login:{ip}"), LOGIN_LIMIT, LOGIN_WINDOW_MS, now);
    if !limit.allowed {
        return rate_limited(limit, "Too many attempts. Please wait before trying again.");
    }

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let (username, submitted) = match (
        required_field(&body, "username"),
        required_field(&body, "password"),
    ) {
        (Some(username), Some(password)) => (username.to_owned(), password.to_owned()),
        // Missing fields answer with the credential refusal rather than a 400: whether a field
        // was absent is not something an attacker needs confirmed.
        _ => return invalid_credentials(),
    };

    let user = match um_db::queries::users::by_username_ci(&state.auth.pool, &username).await {
        Ok(user) => user,
        Err(error_) => {
            tracing::error!(%error_, "login lookup failed");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error");
        }
    };

    // Counted before the verify so the delay is additive on top of bcrypt rather than hidden
    // inside it.
    let recent_failures = um_db::queries::users::recent_failed_logins(
        &state.auth.pool,
        &username,
        now - FAILURE_LOOKBACK_MS,
    )
    .await
    .unwrap_or(0);

    let stored = user
        .as_ref()
        .map(|u| u.password_hash.as_str())
        .unwrap_or(DUMMY_HASH);
    // bcrypt is CPU-bound for ~250ms at cost 12; on the async runtime that would block a worker
    // thread and, at the request rate a sign-in endpoint invites, starve everything sharing it.
    let submitted_for_task = submitted.clone();
    let stored_for_task = stored.to_string();
    let valid = tokio::task::spawn_blocking(move || {
        password::verify_password(&submitted_for_task, &stored_for_task)
    })
    .await
    .unwrap_or(false);

    let authenticated = user.is_some() && valid;
    if let Err(error_) = um_db::writes::auth::record_login_attempt(
        &state.auth.pool,
        &ip,
        &username,
        authenticated,
        now,
    )
    .await
    {
        tracing::warn!(%error_, "could not record login attempt");
    }

    let user = match (user, valid) {
        (Some(user), true) => user,
        (known, _) => {
            if recent_failures >= FAILURES_BEFORE_DELAY {
                tokio::time::sleep(FAILURE_DELAY).await;
            }
            audit(
                &state,
                "login_failure",
                // An existing account is named by its id and stored username, so the failure
                // shows in that account's own audit list. Otherwise the submitted name is kept in
                // the details only: it belongs to nobody.
                json!({ "username": known.as_ref().map_or(&username, |user| &user.username) }),
                known.as_ref().map(|user| user.id.as_str()),
                known.as_ref().map(|user| user.username.as_str()),
                Some(&ip),
            )
            .await;
            return invalid_credentials();
        }
    };

    // Both of the following are checked only now, with a correct password already in hand.
    if user.role == "admin" && !state.auth.admin_network.allows(&ip) {
        audit(
            &state,
            "login_blocked",
            json!({ "reason": "admin_network" }),
            Some(&user.id),
            Some(&user.username),
            Some(&ip),
        )
        .await;
        return error(
            StatusCode::FORBIDDEN,
            "Admin sign-in is only allowed from the tailnet or local network.",
        );
    }
    if user.is_active != 1 {
        audit(
            &state,
            "login_blocked",
            json!({ "reason": "suspended" }),
            Some(&user.id),
            Some(&user.username),
            Some(&ip),
        )
        .await;
        return error(
            StatusCode::FORBIDDEN,
            "Account suspended. Contact the site owner.",
        );
    }

    state.rate_limiter.clear(&format!("login:{ip}"));

    let user_agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let session_id = match um_auth::session::create(
        &state.auth.pool,
        &user.id,
        Some(&ip),
        user_agent,
        now,
    )
    .await
    {
        Ok(id) => id,
        Err(error_) => {
            tracing::error!(%error_, "could not create session");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error");
        }
    };

    if let Err(error_) =
        um_db::writes::auth::touch_last_login(&state.auth.pool, &user.id, now).await
    {
        tracing::warn!(%error_, "could not record last_login");
    }
    audit(
        &state,
        "login_success",
        json!({}),
        Some(&user.id),
        Some(&user.username),
        Some(&ip),
    )
    .await;

    // An account owing a password change still gets a session — it needs one to authenticate the
    // change itself. The response says so instead of returning an identity, and the routes that
    // matter refuse to do anything else until it is resolved.
    let body = if user.force_pw_change.unwrap_or(0) == 1 {
        json!({ "requiresPasswordChange": true })
    } else {
        json!({ "username": user.username, "role": user.role })
    };

    let mut response = (StatusCode::OK, Json(body)).into_response();
    cookie::append(
        response.headers_mut(),
        cookie::set(
            SESSION_COOKIE,
            &session_id,
            CookieOptions {
                secure: state.auth.secure_cookies,
                max_age_secs: SESSION_TTL.as_secs() as i64,
            },
        ),
    );
    response
}

/// Sign out. Idempotent — calling it without a session is still a 200.
pub async fn logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
) -> Response {
    if !state.auth.origins.permits(&headers) {
        return error(StatusCode::FORBIDDEN, "Forbidden");
    }

    if let Some(data) = session.0 {
        if let Err(error_) = um_auth::session::destroy(&state.auth.pool, &data.session_id).await {
            tracing::warn!(%error_, "could not delete session");
        }
        audit(
            &state,
            "logout",
            json!({}),
            Some(&data.user_id),
            Some(&data.username),
            None,
        )
        .await;
    }

    let mut response = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    // Cleared unconditionally: a cookie naming a session that no longer resolves should not
    // survive a deliberate sign-out just because it was already invalid.
    cookie::append(
        response.headers_mut(),
        cookie::clear(
            SESSION_COOKIE,
            CookieOptions {
                secure: state.auth.secure_cookies,
                max_age_secs: 0,
            },
        ),
    );
    response
}

/// Who the caller is, for the client-side auth context.
///
/// One of the few routes that answers a real JSON 401 rather than redirecting, which is why the
/// contract harness uses it as its identity probe. It answers an account that owes a password
/// change too, as the reference's does; `RequireUser` would refuse one.
pub async fn me(session: MaybeSession) -> Response {
    let Some(session) = session.0 else {
        return AuthError::Unauthenticated.into_response();
    };
    (
        StatusCode::OK,
        Json(Identity {
            user_id: session.user_id,
            username: session.username,
            display_name: session.display_name,
            role: session.role,
            requires_password_change: session.force_pw_change,
        }),
    )
        .into_response()
}

/// Append to the audit trail. Never fails a request.
async fn audit(
    state: &AppState,
    event: &str,
    details: serde_json::Value,
    user_id: Option<&str>,
    username: Option<&str>,
    ip: Option<&str>,
) {
    let place = state.geo.place(ip);
    if let Err(error_) = um_db::writes::auth::record_audit_event(
        &state.auth.pool,
        event,
        &details.to_string(),
        user_id,
        username,
        ip,
        &place.country,
        &place.city,
        now_ms(),
    )
    .await
    {
        tracing::warn!(%error_, event, "could not write audit event");
    }
}
