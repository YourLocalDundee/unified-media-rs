//! The admin user surface: `/api/admin/users` and everything under it.
//!
//! Eight operations, and the auth on them divides on one line: **the reads take `RequireAdmin`,
//! the writes go through [`admin_refusal`] or [`admin_gate`].** That is not a style choice. The
//! reference guards only its mutating handlers with `verifyOrigin()`, and an extractor rejection
//! runs before a handler body, so taking `RequireAdmin` on a write would answer 401 where the
//! reference answers 403 — the inversion `tests/refusal_ordering.rs` exists to catch. A read has
//! no origin check to get out of order, so the extractor is right there and says so in the
//! signature.
//!
//! ### What this surface will and will not do to an account
//!
//! Three protections, all of them about an admin not locking themselves or the deployment out:
//!
//! * **An admin cannot delete or suspend themselves**, and cannot demote themselves through
//!   `PATCH`. The `PATCH` guard only fires when `role` is present and is not `admin`, so an admin
//!   patching their own `force_pw_change` is fine.
//! * **No admin account can be deleted at all**, by anyone. The reference refuses on the target's
//!   role, not on whose account it is.
//! * **A change that must not leave an existing login usable revokes the target's sessions** —
//!   demotion, suspension, or a forced password change. Waiting for the session's own
//!   `is_active` join to catch them would leave a demoted admin holding admin for as long as
//!   their next request took to arrive.
//!
//! ### Three routes here do not check that the account exists
//!
//! `activate`, `suspend` and `reset-password` answer `{ ok: true }` for an id nothing owns,
//! because the reference runs the `UPDATE` and reports success without reading the row. It is
//! reproduced rather than tightened, and `writes::admin` says the same thing from the other side.
//! `reset-password` on an unknown id still returns a generated password, which is a password for
//! no account rather than a leak of one.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use um_auth::extract::{MaybeSession, RequireAdmin};
use um_auth::middleware::now_ms;
use um_auth::{client_ip, password};
use um_db::writes::admin::UserEdit;

use crate::routes::account::{hash_off_thread, is_valid_username, json_body, looks_like_email, ok};
use crate::routes::params::{clamp_or, js_parse_int};
use crate::routes::{admin_gate, admin_refusal, error, server_error, AdminLimit};
use crate::state::AppState;

/// The reference's fixed page size for the user list.
const USERS_PAGE_SIZE: i64 = 25;

/// `parseInt` has no ceiling here and the reference imposes none either; this one only keeps
/// `(page - 1) * 25` from overflowing on the way to SQLite.
const MAX_PAGE: i64 = 9_007_199_254_740_991 / USERS_PAGE_SIZE;

/// The editing ceiling: 30 account changes per admin per ten minutes.
///
/// Keyed on the acting admin rather than their address, which the reference's own comment
/// explains was wrong in both directions when it was IP-keyed — two admins behind one NAT shared
/// a bucket, and one admin moving between networks got a fresh one each time. `PATCH` and
/// `DELETE` share the bucket, as they do there.
const ADMIN_USERS: AdminLimit = AdminLimit {
    bucket: "admin-users",
    limit: 30,
    window_ms: 10 * 60 * 1000,
    message: "Too many requests. Try again later.",
};

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/admin/users", get(list_users).post(create_user))
        .route(
            "/api/admin/users/{id}",
            patch(edit_user).delete(remove_user),
        )
        .route("/api/admin/users/{id}/activate", post(activate))
        .route("/api/admin/users/{id}/suspend", post(suspend))
        .route("/api/admin/users/{id}/reset-password", post(reset_password))
        .route("/api/admin/users/{id}/monitoring", get(user_monitoring))
}

#[derive(Debug, Deserialize)]
pub struct UsersQuery {
    page: Option<String>,
    search: Option<String>,
    role: Option<String>,
    status: Option<String>,
}

/// `GET /api/admin/users` — the filtered, paginated roster.
///
/// `?page=abc` falls back to page 1 rather than reaching SQLite as `NaN` and answering 500, which
/// is the same departure already recorded for `/api/search` and `/api/media/items`.
async fn list_users(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
    Query(query): Query<UsersQuery>,
) -> Response {
    let page = clamp_or(
        js_parse_int(query.page.as_deref().unwrap_or("1")),
        1,
        MAX_PAGE,
        1,
    );
    // Untrimmed, as the reference reads them: `?search=%20` searches for a space.
    let search = query.search.unwrap_or_default();
    let role = query.role.unwrap_or_else(|| "all".to_owned());
    let status = query.status.unwrap_or_else(|| "all".to_owned());

    let total = match um_db::queries::admin::users_total(&state.pool, &search, &role, &status).await
    {
        Ok(total) => total,
        Err(err) => return server_error("counting admin users", err),
    };
    let users = match um_db::queries::admin::users_page(
        &state.pool,
        &search,
        &role,
        &status,
        USERS_PAGE_SIZE,
        (page - 1) * USERS_PAGE_SIZE,
    )
    .await
    {
        Ok(users) => users,
        Err(err) => return server_error("listing admin users", err),
    };

    // `Math.ceil(total / 25)`, which is 0 rather than 1 when nothing matches. Spelled out
    // rather than `div_ceil`, which is not stable on this toolchain.
    let pages = (total + USERS_PAGE_SIZE - 1) / USERS_PAGE_SIZE;
    Json(json!({ "users": users, "total": total, "page": page, "pages": pages })).into_response()
}

/// `POST /api/admin/users` — the only way an account comes into existence.
///
/// Public registration and invite codes were both removed from the reference, so this and the
/// first-run seed are the whole of it. The password an admin sets here is a handover credential:
/// the row is written with `force_pw_change`, and the new user has to replace it before the app
/// will do anything else for them. No session is created and no cookie is touched — the admin
/// stays signed in as themselves.
///
/// The validation order is the reference's, and it is observable: a request that is wrong in more
/// than one way is told about the username first, then the email, then the password.
async fn create_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let acting = session.0.clone();
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let acting = acting.expect("admin_refusal accepted a request with no session");

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };

    let username = body
        .get("username")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let email = body
        .get("email")
        .and_then(Value::as_str)
        .map(|email| email.trim().to_lowercase())
        .unwrap_or_default();
    let candidate = body.get("password").and_then(Value::as_str);
    // Coerced, not validated: anything that is not exactly "admin" is a user.
    let role = if body.get("role").and_then(Value::as_str) == Some("admin") {
        "admin"
    } else {
        "user"
    };

    if !is_valid_username(username) {
        return error(
            StatusCode::BAD_REQUEST,
            "Username must be 3-20 characters (letters, numbers, underscores).",
        );
    }
    if !looks_like_email(&email) {
        return error(
            StatusCode::BAD_REQUEST,
            "A valid email address is required.",
        );
    }
    let Some(candidate) = candidate.filter(|password| !password.is_empty()) else {
        return error(StatusCode::BAD_REQUEST, "A password is required.");
    };
    // The one 400 on this route that is not `{ error: ... }`: the policy reports every rule the
    // candidate breaks, and the form lists them together.
    let failures = password::validate(candidate, username);
    if !failures.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "errors": failures }))).into_response();
    }

    // Username uniqueness is case-insensitive and email uniqueness is not, which is the
    // reference's asymmetry rather than an oversight here: `users.username` is compared with
    // `LOWER()` on both sides and `users.email` with `=`.
    match um_db::queries::users::by_username_ci(&state.pool, username).await {
        Ok(Some(_)) => return error(StatusCode::CONFLICT, "That username is taken."),
        Ok(None) => {}
        Err(err) => return server_error("checking an admin-created username", err),
    }
    match um_db::queries::admin::email_taken(&state.pool, &email).await {
        Ok(true) => return error(StatusCode::CONFLICT, "That email is already registered."),
        Ok(false) => {}
        Err(err) => return server_error("checking an admin-created email", err),
    }

    let Some(hash) = hash_off_thread(candidate.to_owned()).await else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error");
    };
    // Eight base62 characters, the same draw `POST /api/auth/register` makes.
    let user_id: String = um_auth::session::make_id().chars().take(8).collect();
    let now = now_ms();
    if let Err(err) =
        um_db::writes::admin::create_user(&state.pool, &user_id, username, &email, &hash, role, now)
            .await
    {
        return server_error("creating an account", err);
    }

    let ip = client_ip(&headers, &state.auth.proxy);
    audit(
        &state,
        "user_created",
        json!({
            "username": username,
            "email": email,
            "role": role,
            "createdBy": acting.username,
        }),
        Some(&user_id),
        Some(username),
        Some(&ip),
        now,
    )
    .await;

    (
        StatusCode::CREATED,
        Json(json!({ "id": user_id, "username": username, "email": email, "role": role })),
    )
        .into_response()
}

/// `PATCH /api/admin/users/{id}` — role, active flag and forced password change, from an
/// allowlist.
///
/// A field that is not one of the three is ignored rather than refused, so a patch carrying only
/// unknown keys is `Nothing to update`. `is_active` and `force_pw_change` are read for truthiness
/// the way JavaScript reads them, so `0`, `false`, `""` and `null` all mean off.
async fn edit_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let acting = match admin_gate(&state, &headers, session, &ADMIN_USERS) {
        Ok(session) => session,
        Err(refusal) => return *refusal,
    };

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };

    let target = match um_db::queries::admin::user_detail(&state.pool, &id).await {
        Ok(Some(target)) => target,
        Ok(None) => return error(StatusCode::NOT_FOUND, "User not found"),
        Err(err) => return server_error("reading an account to patch", err),
    };

    let role = body.get("role").and_then(Value::as_str);
    if id == acting.user_id && role.is_some_and(|role| role != "admin") {
        return error(StatusCode::BAD_REQUEST, "Cannot demote yourself");
    }

    let edit = UserEdit {
        // Only the two real roles are accepted; any other string is dropped from the patch, which
        // is how the reference's `['admin','user'].includes(role)` allowlist behaves.
        role: role
            .filter(|role| matches!(*role, "admin" | "user"))
            .map(str::to_owned),
        is_active: body.get("is_active").map(|value| i64::from(truthy(value))),
        force_pw_change: body
            .get("force_pw_change")
            .map(|value| i64::from(truthy(value))),
    };
    if edit.is_empty() {
        return error(StatusCode::BAD_REQUEST, "Nothing to update");
    }

    let now = now_ms();
    if let Err(err) = um_db::writes::admin::patch_user(&state.pool, &id, &edit, now).await {
        return server_error("patching an account", err);
    }

    // The three changes that must not leave an existing login usable.
    let demoted =
        edit.role.as_deref().is_some_and(|role| role != "admin") && target.role == "admin";
    let suspended = edit.is_active == Some(0);
    let forced = edit.force_pw_change == Some(1);
    if demoted || suspended || forced {
        if let Err(err) = um_db::writes::admin::revoke_user_sessions(&state.pool, &id).await {
            return server_error("revoking a patched account's sessions", err);
        }
    }

    audit(
        &state,
        "admin_action",
        json!({ "action": "patch_user", "targetId": id, "changes": body }),
        Some(&acting.user_id),
        Some(&acting.username),
        None,
        now,
    )
    .await;
    ok()
}

/// `DELETE /api/admin/users/{id}` — the account, its sessions and its watch history.
///
/// Two refusals before anything is read: an admin may not delete their own account, and no admin
/// account may be deleted by anyone. The second is checked against the target's role, so demoting
/// an admin first is the way to remove one.
async fn remove_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    let acting = match admin_gate(&state, &headers, session, &ADMIN_USERS) {
        Ok(session) => session,
        Err(refusal) => return *refusal,
    };

    if id == acting.user_id {
        return error(StatusCode::BAD_REQUEST, "Cannot delete yourself");
    }
    let target = match um_db::queries::admin::user_detail(&state.pool, &id).await {
        Ok(Some(target)) => target,
        Ok(None) => return error(StatusCode::NOT_FOUND, "User not found"),
        Err(err) => return server_error("reading an account to delete", err),
    };
    if target.role == "admin" {
        return error(StatusCode::BAD_REQUEST, "Cannot delete admin accounts");
    }

    if let Err(err) = um_db::writes::admin::delete_user(&state.pool, &id).await {
        return server_error("deleting an account", err);
    }

    audit(
        &state,
        "admin_action",
        json!({
            "action": "delete_user",
            "targetId": id,
            "targetUsername": target.username,
        }),
        Some(&acting.user_id),
        Some(&acting.username),
        None,
        now_ms(),
    )
    .await;
    ok()
}

/// `POST /api/admin/users/{id}/activate` — lift a suspension.
///
/// No self-guard, because there is nothing to guard against: an admin who could call this is not
/// suspended. No existence check either, matching the reference.
async fn activate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    let acting = session.0.clone();
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let acting = acting.expect("admin_refusal accepted a request with no session");

    if let Err(err) = um_db::writes::admin::activate_user(&state.pool, &id).await {
        return server_error("activating an account", err);
    }
    audit(
        &state,
        "user_activated",
        json!({ "targetId": id }),
        Some(&acting.user_id),
        Some(&acting.username),
        None,
        now_ms(),
    )
    .await;
    ok()
}

/// `POST /api/admin/users/{id}/suspend` — block sign-in and end every live session.
async fn suspend(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    let acting = session.0.clone();
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let acting = acting.expect("admin_refusal accepted a request with no session");

    if id == acting.user_id {
        return error(StatusCode::BAD_REQUEST, "Cannot suspend yourself");
    }
    if let Err(err) = um_db::writes::admin::suspend_user(&state.pool, &id).await {
        return server_error("suspending an account", err);
    }
    // Without this the suspension would only bite when the holder next asked for something.
    if let Err(err) = um_db::writes::admin::revoke_user_sessions(&state.pool, &id).await {
        return server_error("revoking a suspended account's sessions", err);
    }
    audit(
        &state,
        "user_suspended",
        json!({ "targetId": id }),
        Some(&acting.user_id),
        Some(&acting.username),
        None,
        now_ms(),
    )
    .await;
    ok()
}

/// `POST /api/admin/users/{id}/reset-password` — issue a handover credential.
///
/// The generated password is returned **once** and never stored in the clear; the row keeps only
/// its hash, and `force_pw_change` makes the account replace it at next sign-in. Existing sessions
/// go too, or an already-signed-in user would simply ride past the forced change.
async fn reset_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    let acting = session.0.clone();
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let acting = acting.expect("admin_refusal accepted a request with no session");

    let temp = password::make_temp_password();
    let Some(hash) = hash_off_thread(temp.clone()).await else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error");
    };
    let now = now_ms();
    if let Err(err) = um_db::writes::admin::reset_password(&state.pool, &id, &hash, now).await {
        return server_error("resetting an account password", err);
    }
    if let Err(err) = um_db::writes::admin::revoke_user_sessions(&state.pool, &id).await {
        return server_error("revoking a reset account's sessions", err);
    }
    audit(
        &state,
        "password_changed",
        json!({ "byAdmin": true, "targetId": id }),
        Some(&acting.user_id),
        Some(&acting.username),
        None,
        now,
    )
    .await;

    Json(json!({ "tempPassword": temp })).into_response()
}

/// `GET /api/admin/users/{id}/monitoring` — everything the five-tab detail page renders.
///
/// Six queries rather than one join, each independently capped: sessions 50, watches 100, audit
/// 100, sign-in attempts 50. Only the account lookup can 404; the rest are lists that are allowed
/// to be empty.
async fn user_monitoring(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
    Path(id): Path<String>,
) -> Response {
    let user = match um_db::queries::admin::user_detail(&state.pool, &id).await {
        Ok(Some(user)) => user,
        Ok(None) => return error(StatusCode::NOT_FOUND, "User not found"),
        Err(err) => return server_error("reading a monitored account", err),
    };
    let sessions = match um_db::queries::admin::user_sessions(&state.pool, &id).await {
        Ok(sessions) => sessions,
        Err(err) => return server_error("reading a monitored account's sessions", err),
    };
    let watches = match um_db::queries::admin::user_watches(&state.pool, &id).await {
        Ok(watches) => watches,
        Err(err) => return server_error("reading a monitored account's watches", err),
    };
    let audit_log = match um_db::queries::admin::user_audit(&state.pool, &id).await {
        Ok(entries) => entries,
        Err(err) => return server_error("reading a monitored account's audit trail", err),
    };
    let login_attempts = match um_db::queries::admin::user_login_attempts(&state.pool, &id).await {
        Ok(attempts) => attempts,
        Err(err) => return server_error("reading a monitored account's sign-in attempts", err),
    };
    let stats = match um_db::queries::admin::user_stats(&state.pool, &id).await {
        Ok(stats) => stats,
        Err(err) => return server_error("reading a monitored account's totals", err),
    };

    Json(json!({
        "user": user,
        "sessions": sessions,
        "watches": watches,
        "auditLog": audit_log,
        "loginAttempts": login_attempts,
        "stats": stats,
    }))
    .into_response()
}

/// JavaScript truthiness, for the two flags the patch reads with `?:`.
///
/// `0`, `false`, `null`, `""` and an absent key are off; every other JSON value — including `"0"`
/// and `[]` — is on, because that is what `body.is_active ? 1 : 0` does to them.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Append to the audit trail, treating a failure as non-fatal.
///
/// An audit write that fails must not turn a completed action into an error: the account really
/// was created or deleted, and answering 500 would invite the caller to do it again.
async fn audit(
    state: &AppState,
    event_type: &str,
    details: Value,
    user_id: Option<&str>,
    username: Option<&str>,
    ip: Option<&str>,
    now: i64,
) {
    let details = details.to_string();
    if let Err(err) = um_db::writes::auth::record_audit_event(
        &state.pool,
        event_type,
        &details,
        user_id,
        username,
        ip,
        now,
    )
    .await
    {
        tracing::warn!(%err, event_type, "could not record an audit event");
    }
}
