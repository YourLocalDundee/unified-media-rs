//! The admin surface: `/api/admin/users` and everything under it, plus the dashboard reads —
//! the headline stats, the monitoring roster, the activity and audit feeds, and the two CSV
//! exports.
//!
//! All twenty-six operations of the group, and the auth on them divides on one line: **the reads
//! take `RequireAdmin`, the writes go through `admin_refusal` or `admin_gate`.** That is not a
//! style choice. The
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
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use um_auth::extract::{MaybeSession, RequireAdmin};
use um_auth::middleware::now_ms;
use um_auth::{client_ip, password};
use um_clients::notify::{MediaAvailable, Notifier, NotifyChannels};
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
        .route("/api/admin/users/{id}/trusted", post(set_trusted))
        .route("/api/admin/users/{id}/reset-password", post(reset_password))
        .route("/api/admin/users/{id}/monitoring", get(user_monitoring))
        .route("/api/admin/stats", get(stats))
        .route("/api/admin/overview", get(overview))
        .route("/api/admin/monitoring", get(monitoring))
        .route("/api/admin/activity", get(activity))
        .route("/api/admin/activity/export", get(activity_export))
        .route("/api/admin/audit", get(audit_feed))
        .route("/api/admin/audit/export", get(audit_export))
        .route("/api/admin/settings", get(settings).put(put_settings))
        .route("/api/admin/sessions/revoke-all", post(revoke_all_sessions))
        .route(
            "/api/admin/collections",
            get(collections).post(create_collection),
        )
        .route(
            "/api/admin/collections/{id}",
            patch(edit_collection).delete(remove_collection),
        )
        .route("/api/admin/collections/{id}/sync", post(sync_collection))
        .route("/api/admin/notify/test", post(notify_test))
        .route("/api/admin/server-status", get(server_status))
        .route("/api/admin/media/{id}", delete(purge_media))
        .route("/api/admin/indexers/compare", post(compare_indexers))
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

    // Each row also says whether the account is trusted (its requests approve themselves).
    let trusted: std::collections::HashSet<String> =
        match um_db::queries::users::trusted_ids(&state.pool).await {
            Ok(ids) => ids.into_iter().collect(),
            Err(err) => return server_error("reading trusted accounts", err),
        };
    let mut users = serde_json::to_value(&users).unwrap_or_else(|_| json!([]));
    if let Some(rows) = users.as_array_mut() {
        for row in rows {
            let id = row
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            row["auto_approve"] = json!(trusted.contains(&id));
        }
    }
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

/// `POST /api/admin/users/{id}/trusted` `{ "trusted": bool }` — a trusted user's requests are
/// approved the moment they are made, with no admin in the loop (see `requests.rs`, `create`).
async fn set_trusted(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let acting = session.0.clone();
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let acting = acting.expect("admin_refusal accepted a request with no session");
    let Some(trusted) = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|body| body.get("trusted").and_then(Value::as_bool))
    else {
        return error(StatusCode::BAD_REQUEST, "trusted must be true or false");
    };

    match um_db::writes::admin::set_auto_approve(&state.pool, &id, trusted, now_ms()).await {
        Ok(0) => return error(StatusCode::NOT_FOUND, "User not found"),
        Ok(_) => {}
        Err(err) => return server_error("marking an account trusted", err),
    }
    audit(
        &state,
        if trusted {
            "user_trusted"
        } else {
            "user_untrusted"
        },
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
    let place = state.geo.place(ip);
    if let Err(err) = um_db::writes::auth::record_audit_event(
        &state.pool,
        event_type,
        &details,
        user_id,
        username,
        ip,
        &place.country,
        &place.city,
        now,
    )
    .await
    {
        tracing::warn!(%err, event_type, "could not record an audit event");
    }
}

// ── the dashboard ──────────────────────────────────────────────────────────────────────────────

/// The page size both feeds are fixed at.
const FEED_PAGE_SIZE: i64 = 50;

const MAX_FEED_PAGE: i64 = 9_007_199_254_740_991 / FEED_PAGE_SIZE;

/// `GET /api/admin/overview` — the overview page's figures, which the reference's page read from
/// the database while rendering. Not in the reference's route list.
async fn overview(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match um_db::queries::admin::overview(&state.pool, now_ms()).await {
        Ok(v) => Json(v).into_response(),
        Err(err) => server_error("reading the overview", err),
    }
}

/// `GET /api/admin/stats` — the three numbers the dashboard widgets read.
async fn stats(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match um_db::queries::admin::stats(&state.pool, now_ms()).await {
        Ok(stats) => Json(stats).into_response(),
        Err(err) => server_error("reading admin stats", err),
    }
}

/// `GET /api/admin/monitoring` — the whole roster with its per-user aggregates.
async fn monitoring(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match um_db::queries::admin::monitoring_roster(&state.pool, now_ms()).await {
        Ok(users) => Json(json!({ "users": users })).into_response(),
        Err(err) => server_error("reading the monitoring roster", err),
    }
}

#[derive(Debug, Deserialize)]
pub struct PageQuery {
    page: Option<String>,
}

/// `GET /api/admin/activity` — every watch by every account, fifty to a page.
async fn activity(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
    Query(query): Query<PageQuery>,
) -> Response {
    let page = feed_page(query.page.as_deref());
    let total = match um_db::queries::admin::activity_total(&state.pool).await {
        Ok(total) => total,
        Err(err) => return server_error("counting admin activity", err),
    };
    let events = match um_db::queries::admin::activity_page(
        &state.pool,
        FEED_PAGE_SIZE,
        (page - 1) * FEED_PAGE_SIZE,
    )
    .await
    {
        Ok(events) => events,
        Err(err) => return server_error("reading admin activity", err),
    };
    Json(json!({
        "events": events,
        "total": total,
        "page": page,
        "pages": (total + FEED_PAGE_SIZE - 1) / FEED_PAGE_SIZE,
    }))
    .into_response()
}

/// `GET /api/admin/audit` — the audit trail, fifty to a page, newest first.
async fn audit_feed(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
    Query(query): Query<PageQuery>,
) -> Response {
    let page = feed_page(query.page.as_deref());
    let total = match um_db::queries::admin::audit_total(&state.pool).await {
        Ok(total) => total,
        Err(err) => return server_error("counting audit entries", err),
    };
    let entries = match um_db::queries::admin::audit_page(
        &state.pool,
        FEED_PAGE_SIZE,
        (page - 1) * FEED_PAGE_SIZE,
    )
    .await
    {
        Ok(entries) => entries,
        Err(err) => return server_error("reading the audit trail", err),
    };
    Json(json!({
        "entries": entries,
        "total": total,
        "page": page,
        "pages": (total + FEED_PAGE_SIZE - 1) / FEED_PAGE_SIZE,
    }))
    .into_response()
}

/// `?page=` for the two feeds, falling back to 1 rather than reaching SQLite as `NaN`.
fn feed_page(raw: Option<&str>) -> i64 {
    clamp_or(js_parse_int(raw.unwrap_or("1")), 1, MAX_FEED_PAGE, 1)
}

/// `GET /api/admin/activity/export` — every watch there has ever been, as a CSV download.
///
/// Unpaginated on purpose: the feed above is for reading and this is for taking away.
async fn activity_export(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    let rows = match um_db::queries::admin::activity_export(&state.pool).await {
        Ok(rows) => rows,
        Err(err) => return server_error("exporting admin activity", err),
    };

    let mut csv = String::from(
        "username,title,type,series,season,episode,progress_pct,watched_sec,duration_sec,\
         completed,started_at\n",
    );
    let body: Vec<String> = rows
        .iter()
        .map(|row| {
            [
                row.username.clone(),
                row.item_title.clone(),
                row.item_type.clone(),
                row.series_title.clone().unwrap_or_default(),
                optional_number(row.season_num),
                optional_number(row.episode_num),
                row.progress_pct.map(js_number_text).unwrap_or_default(),
                optional_number(row.watched_sec),
                optional_number(row.duration_sec),
                // `completed` is not defaulted in the reference: the column is written on every
                // row, and a null would print as the string "null" there rather than as blank.
                row.completed
                    .map_or_else(|| "null".to_owned(), |flag| flag.to_string()),
                iso_8601(row.started_at),
            ]
            .iter()
            .map(|cell| json_quoted(&formula_safe(cell)))
            .collect::<Vec<_>>()
            .join(",")
        })
        .collect();
    csv.push_str(&body.join("\n"));

    csv_download(csv, "attachment; filename=\"watch-activity.csv\"")
}

#[derive(Debug, Deserialize)]
pub struct AuditExportQuery {
    from: Option<String>,
    to: Option<String>,
}

/// `GET /api/admin/audit/export` — the audit trail as a CSV, optionally between two dates.
///
/// `?from=` and `?to=` are ISO dates. `to` covers the whole of its day, because a date with no
/// time means the day rather than its first instant — the reference appends `T23:59:59.999Z` for
/// exactly that reason.
///
/// **A departure:** an unparseable date falls back to the open end of the range, where the
/// reference reaches better-sqlite3 with `NaN` and answers 500. Same class as `?page=abc`.
async fn audit_export(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
    Query(query): Query<AuditExportQuery>,
) -> Response {
    let from_ms = query
        .from
        .as_deref()
        .and_then(parse_iso_date_start)
        .unwrap_or(0);
    let to_ms = query
        .to
        .as_deref()
        .and_then(parse_iso_date_end)
        .unwrap_or(MAX_SAFE_INTEGER);

    let rows = match um_db::queries::admin::audit_export(&state.pool, from_ms, to_ms).await {
        Ok(rows) => rows,
        Err(err) => return server_error("exporting the audit trail", err),
    };

    let mut lines = vec!["id,event_type,user_id,username,ip,details,created_at".to_owned()];
    for row in &rows {
        lines.push(
            [
                csv_field(Some(row.id.to_string())),
                csv_field(Some(row.event_type.clone())),
                csv_field(row.user_id.clone()),
                csv_field(row.username.clone()),
                csv_field(row.ip_address.clone()),
                csv_field(row.details.clone()),
                // `created_at` is NOT NULL, so the reference's null branch here is unreachable.
                csv_field(Some(iso_8601(row.created_at))),
            ]
            .join(","),
        );
    }

    csv_download(lines.join("\n"), "attachment; filename=\"audit-log.csv\"")
}

/// `Number.MAX_SAFE_INTEGER`, which is what the reference uses for an absent `to`.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// A CSV response with the headers that make a browser save it rather than render it.
fn csv_download(body: String, disposition: &'static str) -> Response {
    (
        [
            ("content-type", "text/csv"),
            ("content-disposition", disposition),
        ],
        body,
    )
        .into_response()
}

/// Stop a spreadsheet treating a cell as a formula.
///
/// A cell beginning `=`, `+`, `-`, `@`, a tab or a carriage return is executed by Excel, Sheets
/// and LibreOffice when the file is opened — so a display name of `=HYPERLINK(...)` becomes a
/// live formula in an admin's spreadsheet. A leading apostrophe forces it back to text.
///
/// This runs **before** the quoting, and the order matters: quoting a formula does not disarm it,
/// because the spreadsheet strips the quotes first.
fn formula_safe(cell: &str) -> String {
    if cell.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{cell}")
    } else {
        cell.to_owned()
    }
}

/// `JSON.stringify` of a string, which is what the activity export quotes every cell with.
///
/// Always quoted, and the escapes are JSON's rather than CSV's — a quote inside a cell comes out
/// as `\"` rather than `""`. That is not how CSV escapes a quote, and a strict reader will
/// disagree with a spreadsheet about such a row. It is the reference's encoder and the file it
/// produces is the one that exists in the wild, so it is reproduced rather than corrected; the
/// audit export below uses the other encoder, which is a proper one.
fn json_quoted(cell: &str) -> String {
    Value::String(cell.to_owned()).to_string()
}

/// The audit export's encoder: quote only when the cell needs it, and double an internal quote.
///
/// This is the correct CSV escape, and the reference uses it on one of its two exports.
fn csv_field(value: Option<String>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    let value = formula_safe(&value);
    if value.contains(',') || value.contains('"') || value.contains('\n') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

/// An optional number as the reference prints it: the number, or an empty cell.
fn optional_number(value: Option<i64>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

/// A float as JavaScript stringifies it — `50` rather than `50.0`, which is what ends up in the
/// file when `progress_pct` holds a whole number.
fn js_number_text(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// `new Date(ms).toISOString()` — `1999-12-31T23:59:59.999Z`, always UTC, always milliseconds.
///
/// Written out rather than taken from a date crate because this is the only place the port needs
/// one, and the format is fixed.
fn iso_8601(ms: i64) -> String {
    let (days, ms_of_day) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let (hours, rest) = (ms_of_day / 3_600_000, ms_of_day % 3_600_000);
    let (minutes, rest) = (rest / 60_000, rest % 60_000);
    let (seconds, millis) = (rest / 1000, rest % 1000);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{millis:03}Z")
}

/// Days since the epoch to a civil date, by Howard Hinnant's algorithm.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `new Date('2026-01-31').getTime()` for the date-only form the export's `?from=` takes.
///
/// Only the date-only shape is accepted, which is what the parameter is documented as and what
/// the admin UI sends. Anything else is `None` and the caller opens that end of the range, where
/// the reference produces `NaN` and a 500.
fn parse_iso_date_start(text: &str) -> Option<i64> {
    let (year, month, day) = split_iso_date(text)?;
    Some(days_from_civil(year, month, day) * 86_400_000)
}

/// The same date, at `T23:59:59.999Z` — the end of the day rather than its beginning.
fn parse_iso_date_end(text: &str) -> Option<i64> {
    let (year, month, day) = split_iso_date(text)?;
    Some(days_from_civil(year, month, day) * 86_400_000 + 86_399_999)
}

/// `YYYY-MM-DD`, validated as a real date rather than only as a shape.
fn split_iso_date(text: &str) -> Option<(i64, i64, i64)> {
    let text = text.trim();
    let mut parts = text.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // A day beyond the month's length is refused rather than rolling into the next month, which
    // is what `new Date('2026-02-30')` does.
    if day > days_in_month(year, month) {
        return None;
    }
    Some((year, month, day))
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        _ => 28,
    }
}

/// A civil date to days since the epoch, the inverse of [`civil_from_days`].
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ── settings, and the panic button ─────────────────────────────────────────────────────────────

/// The keys `PUT /api/admin/settings` will store.
///
/// An allowlist rather than a free-form table, so a typo is a 400 naming the key rather than a row
/// nothing ever reads. The list is the reference's `KNOWN_SETTING_KEYS`, and every entry has a
/// consumer: the gates and the reaper in `um-automation`, the notification channels, the
/// Trakt client id the import lists need, and the subtitle language `um-media` starts a viewer
/// with who has none set.
const KNOWN_SETTING_KEYS: [&str; 12] = [
    "auto_approve",
    "gate_min_seeders",
    "gate_max_size_movie_gb",
    "gate_max_size_tv_gb",
    "reaper_metadata_minutes",
    "reaper_stall_minutes",
    "reaper_max_grab_attempts",
    "notify_on_available",
    "notify_discord_webhook",
    "notify_ntfy_url",
    "trakt_client_id",
    "default_subtitle_lang",
];

/// `GET /api/admin/settings` — every stored setting, as text.
async fn settings(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match um_db::queries::settings::all(&state.pool).await {
        Ok(settings) => Json(settings_object(settings)).into_response(),
        Err(err) => server_error("reading app settings", err),
    }
}

/// `PUT /api/admin/settings` — store what was sent, and answer with the whole table.
///
/// Two behaviours worth naming, both the reference's:
///
/// * **An unknown key fails the whole request**, naming every key it did not recognise, rather
///   than being dropped quietly. A settings page that silently discarded a typo would leave an
///   admin believing they had turned something on.
/// * **A known key whose value is not a string is skipped, and the request still succeeds.** The
///   column is text, and the reference's `typeof value === 'string'` guard drops anything else
///   after the allowlist has already passed it. So `{"auto_approve": true}` is a 200 that changed
///   nothing — surprising, reproduced, and the reason the response is the stored state rather
///   than an echo of the request.
async fn put_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    // A body that is not an object has no entries to take. The reference reaches
    // `Object.entries()` with it, which yields index keys for an array or a string — every one of
    // them unknown — and throws on null. Both end in a refusal; this one is a 400 rather than a
    // 500 for the null case, which is the same departure as the other NaN-shaped ones.
    let Some(entries) = body.as_object() else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };

    let unknown: Vec<&str> = entries
        .keys()
        .map(String::as_str)
        .filter(|key| !KNOWN_SETTING_KEYS.contains(key))
        .collect();
    if !unknown.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            &format!("Unknown setting key(s): {}", unknown.join(", ")),
        );
    }

    for (key, value) in entries {
        if let Some(value) = value.as_str() {
            if let Err(err) = um_db::writes::settings::set(&state.pool, key, value).await {
                return server_error("storing an app setting", err);
            }
        }
    }

    match um_db::queries::settings::all(&state.pool).await {
        Ok(settings) => Json(settings_object(settings)).into_response(),
        Err(err) => server_error("reading app settings back", err),
    }
}

/// Key-value pairs as the `{ "key": "value" }` object both settings routes answer with.
fn settings_object(settings: Vec<(String, String)>) -> Value {
    Value::Object(
        settings
            .into_iter()
            .map(|(key, value)| (key, Value::String(value)))
            .collect(),
    )
}

/// `POST /api/admin/sessions/revoke-all` — sign everybody out except the admin doing it.
///
/// Keeping the caller's own session is the whole point. A mass revoke is reached for after a
/// suspected compromise or a bulk password reset, and one that also signed the admin out would
/// leave nobody able to act on what happens next.
async fn revoke_all_sessions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
) -> Response {
    let acting = session.0.clone();
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let acting = acting.expect("admin_refusal accepted a request with no session");

    let revoked =
        match um_db::writes::admin::revoke_all_sessions_except(&state.pool, &acting.session_id)
            .await
        {
            Ok(revoked) => revoked,
            Err(err) => return server_error("revoking every session", err),
        };

    audit(
        &state,
        "admin_revoke_all_sessions",
        json!({ "revoked": revoked }),
        Some(&acting.user_id),
        Some(&acting.username),
        None,
        now_ms(),
    )
    .await;

    Json(json!({ "ok": true, "revoked": revoked })).into_response()
}

// ── monitored collections ──────────────────────────────────────────────────────────────────────

/// The profile a collection is followed at when the caller names none.
const DEFAULT_QUALITY_PROFILE_ID: i64 = 1;

/// `GET /api/admin/collections` — every followed franchise, enabled or not.
async fn collections(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match um_db::queries::collections::all(&state.pool).await {
        Ok(collections) => Json(json!({ "collections": collections })).into_response(),
        Err(err) => server_error("listing monitored collections", err),
    }
}

/// `POST /api/admin/collections` — start following one.
///
/// A collection is followed by its TMDB id, and that column is UNIQUE, so following the same
/// franchise twice is a 409 rather than a second row. Everything it adds goes in as a long-term
/// monitored movie, so the 48-hour auto-delete window a quick request carries never applies to
/// one — that rule lives in `um-collections` with the sync, not here.
async fn create_collection(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };

    // `Number.isFinite` and a truthiness test, which together refuse 0 as well as a non-number:
    // TMDB has no collection 0, and the reference's `!tmdbCollectionId` drops it.
    let tmdb_collection_id = body
        .get("tmdb_collection_id")
        .and_then(Value::as_f64)
        .filter(|id| id.is_finite() && *id != 0.0)
        .map(|id| id as i64);
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty());

    let (Some(tmdb_collection_id), Some(name)) = (tmdb_collection_id, name) else {
        return error(
            StatusCode::BAD_REQUEST,
            "tmdb_collection_id (number) and name (string) are required",
        );
    };
    let quality_profile_id = body
        .get("quality_profile_id")
        .and_then(Value::as_i64)
        .unwrap_or(DEFAULT_QUALITY_PROFILE_ID);

    let id = match um_db::writes::collections::create(
        &state.pool,
        tmdb_collection_id,
        name,
        quality_profile_id,
        now_ms(),
    )
    .await
    {
        Ok(id) => id,
        Err(err) if err.is_unique_violation() => {
            return error(
                StatusCode::CONFLICT,
                "Collection is already being monitored",
            )
        }
        Err(err) => return server_error("creating a monitored collection", err),
    };

    match um_db::queries::collections::by_id(&state.pool, id).await {
        Ok(Some(collection)) => (
            StatusCode::CREATED,
            Json(json!({ "ok": true, "collection": collection })),
        )
            .into_response(),
        Ok(None) => server_error(
            "reading back a monitored collection",
            "the row was gone immediately after it was written",
        ),
        Err(err) => server_error("reading back a monitored collection", err),
    }
}

/// `PATCH /api/admin/collections/{id}` — pause one, or change the profile it follows at.
///
/// **The row is read before the body**, which is the reference's order and is visible: a patch
/// carrying malformed JSON at an id nothing owns is a 404, not a 400.
///
/// An edit naming neither field answers with the unchanged row rather than `Nothing to update`.
/// That is the opposite of what `PATCH /api/admin/users/{id}` does, and both are the reference's.
async fn edit_collection(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }

    let Some(id) = collection_id(&id) else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    match um_db::queries::collections::by_id(&state.pool, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => return server_error("reading a monitored collection", err),
    }

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    // Types are checked rather than coerced here, unlike the user patch: the reference takes
    // `enabled` only when it is a real boolean and `quality_profile_id` only when it is a number,
    // and anything else is left out of the patch rather than refused.
    let edit = um_db::writes::collections::CollectionEdit {
        enabled: body.get("enabled").and_then(Value::as_bool).map(i64::from),
        quality_profile_id: body.get("quality_profile_id").and_then(Value::as_i64),
    };

    if let Err(err) = um_db::writes::collections::update(&state.pool, id, &edit).await {
        return server_error("updating a monitored collection", err);
    }
    match um_db::queries::collections::by_id(&state.pool, id).await {
        Ok(Some(collection)) => {
            Json(json!({ "ok": true, "collection": collection })).into_response()
        }
        Ok(None) => error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => server_error("reading back a monitored collection", err),
    }
}

/// `DELETE /api/admin/collections/{id}` — stop following one.
///
/// The ledger cascades away with it. **The films it already added stay in the library**:
/// unfollowing a franchise says nothing about wanting rid of what it brought in.
///
/// An id that is not a number is a 400 where an id that is simply unknown is a 404 carrying
/// `{ ok: false }` — the reference sends the same body either way and varies only the status.
async fn remove_collection(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(id) = collection_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };

    match um_db::writes::collections::delete(&state.pool, id).await {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, Json(json!({ "ok": false }))).into_response(),
        Err(err) => server_error("deleting a monitored collection", err),
    }
}

/// `POST /api/admin/collections/{id}/sync` — do now what the daily job would do tonight.
///
/// The sync itself is `um-collections`, the same code the job runs, so a franchise cannot behave
/// one way at 03:40 and another way when an admin presses the button.
///
/// A TMDB failure is a **502** carrying the message, not a 500: the request was fine and the
/// upstream was not. The message is also written to the collection's row, so it is still there
/// when whoever pressed the button has gone.
async fn sync_collection(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(id) = collection_id(&id) else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };

    let collection = match um_db::queries::collections::by_id(&state.pool, id).await {
        Ok(Some(collection)) => collection,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => return server_error("reading a monitored collection", err),
    };

    // An unconfigured dependency is not a bug in the request, which is the line the grab routes
    // already take when the indexer is missing.
    let Some(tmdb) = state.tmdb.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "No TMDB client is configured",
        );
    };

    match um_collections::sync_one(&state.pool, tmdb, &collection, now_ms()).await {
        Ok(outcome) => match outcome.error {
            Some(message) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "added": outcome.added, "error": message })),
            )
                .into_response(),
            None => Json(json!({ "ok": true, "added": outcome.added })).into_response(),
        },
        Err(err) => server_error("syncing a monitored collection", err),
    }
}

/// A collection id from the path: `parseInt`, then a finiteness check.
///
/// `Number.isFinite(parseInt('12abc'))` is true in the reference, because `parseInt` stops at the
/// first non-digit — so `/api/admin/collections/12abc` addresses collection 12 there, and does
/// here too.
fn collection_id(raw: &str) -> Option<i64> {
    let parsed = js_parse_int(raw);
    parsed.is_finite().then_some(parsed as i64)
}

// ── checking the notification channels ─────────────────────────────────────────────────────────

/// `10` test notifications an hour, per admin.
///
/// Every call fires a real webhook at a real Discord or ntfy server, so the ceiling is low and the
/// message says so. A stuck button must not spam the admin's own channel.
const NOTIFY_TEST: AdminLimit = AdminLimit {
    bucket: "notify-test",
    limit: 10,
    window_ms: 60 * 60 * 1000,
    message: "Too many test notifications. Try again later.",
};

/// `POST /api/admin/notify/test` — send a sample availability notification to every configured
/// channel, so an admin can tell a working webhook from a typo.
///
/// **The master toggle is deliberately ignored.** `notify_on_available` being off is exactly when
/// someone is most likely to be setting the channels up, and a test that silently did nothing
/// would be worse than no test at all.
///
/// The three answers are different things:
///
/// * **400** — nothing is configured. There was nothing to test, so this is not a failure of the
///   channels, it is a failure to have any.
/// * **502** — at least one channel was tried and did not accept it. The per-channel results say
///   which and why.
/// * **200** — every configured channel took it. Whether a human sees it is not something this
///   can know.
async fn notify_test(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
) -> Response {
    if let Err(refusal) = admin_gate(&state, &headers, session, &NOTIFY_TEST) {
        return *refusal;
    }

    // The same two keys `KNOWN_SETTING_KEYS` allows and the background job reads. Composed here
    // rather than shared with `um-automation`: it is two settings reads, and a crate for that
    // would cost more than it saves.
    let channels = match (
        um_db::queries::settings::get(&state.pool, "notify_discord_webhook").await,
        um_db::queries::settings::get(&state.pool, "notify_ntfy_url").await,
    ) {
        (Ok(discord), Ok(ntfy)) => NotifyChannels {
            discord_webhook: discord.unwrap_or_default(),
            ntfy_url: ntfy.unwrap_or_default(),
        },
        (Err(err), _) | (_, Err(err)) => {
            return server_error("reading the notification channels", err)
        }
    };

    let notifier = Notifier::new(channels, reqwest::Client::new());
    // The reference's sample: a movie that does not exist, from a requester that is the app.
    let results = notifier
        .send(&MediaAvailable {
            title: "Test Notification".to_owned(),
            year: None,
            media_type: "movie".to_owned(),
            tmdb_id: 0,
            poster_path: None,
            requested_by: Some("unified-frontend".to_owned()),
            user_id: None,
        })
        .await;

    if results.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "No notification channels configured. Set a Discord webhook or ntfy URL first.",
            })),
        )
            .into_response();
    }

    let all_ok = results.iter().all(|result| result.ok);
    let status = if all_ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(json!({ "ok": all_ok, "results": results }))).into_response()
}

// ── how the deployment is doing ────────────────────────────────────────────────────────────────

/// How long to wait on the download client before calling it unreachable.
///
/// Three seconds, as the reference waits. This is a status page: an answer of "not responding"
/// arrives now, and a page that hung for thirty seconds would be worse than one that was wrong.
const SERVICE_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// `GET /api/admin/server-status` — the database, the media root, the download client and this
/// process.
///
/// **Every check fails soft.** An unreachable download client or an unreadable media root is
/// `{ ok: false }` in its own section rather than a 500 for the whole page, because the page
/// exists to show exactly that.
///
/// ### `app.nodeVersion` on a runtime that is not Node
///
/// The field is the reference's and the admin page reads it by that name, so it stays. What it
/// carries here is this service's own version — there is no Node to report, and inventing a
/// plausible Node version would be a lie a reader might act on. Recorded in `PLAN.md`.
async fn server_status(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    let counts = match um_db::queries::admin::server_counts(&state.pool).await {
        Ok(counts) => counts,
        Err(err) => return server_error("counting what the database holds", err),
    };

    // Read per request rather than cached at startup, matching the reference's force-dynamic
    // handler: a status page that reported the configuration the process started with would hide
    // exactly the kind of mistake it is consulted about.
    let db_size = std::env::var("DB_PATH")
        .ok()
        .and_then(|path| std::fs::metadata(path).ok())
        .map_or(0, |meta| meta.len());

    // `MEDIA_ROOTS` is colon-separated and only the first is checked, as the reference checks it.
    let media_root = std::env::var("MEDIA_ROOTS").ok().and_then(|roots| {
        roots
            .split(':')
            .find(|root| !root.is_empty())
            .map(str::to_owned)
    });
    let media_ok = media_root
        .as_ref()
        .is_some_and(|root| std::fs::metadata(root).is_ok());

    let qbit = probe_download_client().await;

    Json(json!({
        "db": {
            "size": db_size,
            "ok": true,
            "users": counts.users,
            "sessions": counts.sessions,
            "watches": counts.watches,
            "auditEntries": counts.audit_entries,
        },
        "media": { "ok": media_ok, "root": media_root },
        "qbit": { "ok": qbit.0, "version": qbit.1 },
        "app": {
            "nodeVersion": concat!("um-api ", env!("CARGO_PKG_VERSION")),
            "uptimeMs": state.started_at.elapsed().as_millis() as i64,
            "memoryMb": resident_mb(),
        },
    }))
    .into_response()
}

/// Ask the download client what version it is, and treat every failure as "not responding".
///
/// `UMT_URL` rather than the reference's `QBT_URL`: this service already names that variable
/// everywhere else, and two names for one endpoint is how a deployment ends up half-configured.
/// The default host is the reference's.
async fn probe_download_client() -> (bool, Option<String>) {
    let base = std::env::var("UMT_URL").unwrap_or_else(|_| "http://qbittorrent:8080".to_owned());
    let url = format!("{}/api/v2/app/version", base.trim_end_matches('/'));

    let client = match reqwest::Client::builder()
        .timeout(SERVICE_PROBE_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            tracing::warn!(%err, "could not build the status probe client");
            return (false, None);
        }
    };
    let Ok(response) = client.get(&url).send().await else {
        return (false, None);
    };
    if !response.status().is_success() {
        return (false, None);
    }
    let Ok(text) = response.text().await else {
        return (false, None);
    };
    (true, read_version(&text))
}

/// The version out of whatever the download client answered with.
///
/// qBittorrent answers `/api/v2/app/version` with a bare string like `v4.6.0`, but the same probe
/// points at anything that will answer, so a JSON body is tried first — `Version`, then `version`,
/// then `data`, which is the order the reference tries and covers the shapes its own services use.
/// Anything else is treated as the version itself, trimmed and capped, because a status page
/// should not render an error document.
fn read_version(body: &str) -> Option<String> {
    if let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(body) {
        return ["Version", "version", "data"]
            .iter()
            .find_map(|key| fields.get(*key).and_then(Value::as_str))
            .map(str::to_owned);
    }
    let trimmed = body.trim();
    Some(trimmed.chars().take(20).collect())
}

/// This process's resident set size in megabytes, or 0 where that cannot be read.
///
/// `VmRSS` from `/proc/self/status`, which is already in kB — the resident-pages count in
/// `statm` would need the page size, and that is not 4 KiB everywhere (arm64 is often 64 KiB).
/// RSS is the figure that matters against a container memory limit, which is what the page is for.
fn resident_mb() -> i64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|value| value.split_whitespace().next())
        .and_then(|kb| kb.parse::<f64>().ok())
        .map_or(0, |kb| (kb / 1024.0).round() as i64)
}

// ── deleting a title from the server ───────────────────────────────────────────────────────────

/// `DELETE /api/admin/media/{id}` — remove a library title from disk, from the download client and
/// from the database.
///
/// The most destructive thing this service does, and the only one with no undo. What it removes is
/// scoped to the explicit id — and, for a series, its seasons and episodes — rather than to
/// everything sharing a TMDB id, which is an audit finding the reference records and this keeps.
///
/// **The reference checks the origin second here, and this does not follow it.** Its handler runs
/// `requireAdmin()` and only then `verifyOrigin()`, which is the inversion
/// `tests/refusal_ordering.rs` exists to catch — under this port's 401/403-as-JSON departure it
/// would answer 401 to an anonymous cross-origin probe and 403 to a signed-in one, telling the
/// probe whether the browser it came from holds a session. The reference gets away with it because
/// it redirects both. So this route takes the origin first like every other write in the file, and
/// is in that test's table with them.
///
/// The cost of the change is one message: the reference answers `Invalid origin` here where every
/// other route answers `Forbidden`. `Forbidden` is what a caller gets, because a refusal that
/// names which check failed is the thing being avoided.
///
/// A partial result is still a 200 with the summary: the `errors` list says which part is
/// outstanding. The only 500 is a database failure, because that is the part that cannot be
/// half-done.
async fn purge_media(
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

    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "id is required");
    }

    let roots = um_storage::MediaRoots::from_env();
    let downloads = state
        .downloads
        .as_ref()
        .map(|client| client.as_ref() as &dyn um_clients::download::DownloadClient);

    let summary = match um_storage::purge_media_item(&state.pool, &roots, downloads, &id).await {
        Ok(Some(summary)) => summary,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => return server_error("purging a library title", err),
    };

    audit(
        &state,
        "admin_action",
        json!({
            "action": "delete_media",
            "id": id,
            "title": summary.title,
            "filesDeleted": summary.files_deleted,
            "torrentsDeleted": summary.torrents_deleted,
            "rowsDeleted": summary.rows_deleted,
        }),
        Some(&acting.user_id),
        Some(&acting.username),
        None,
        now_ms(),
    )
    .await;

    let mut body = json!({ "ok": true });
    if let (Value::Object(body), Ok(Value::Object(summary))) =
        (&mut body, serde_json::to_value(&summary))
    {
        body.extend(summary);
    }
    Json(body).into_response()
}

// ── comparing two indexers ─────────────────────────────────────────────────────────────────────

/// `POST /api/admin/indexers/compare` — run one search against two indexers and diff the results.
///
/// The evidence for deciding which of two rows for the same tracker to keep enabled, typically a
/// native adapter against a plain Torznab entry. Run independently, with no merge and no dedupe:
/// merging would hide the difference being looked for.
///
/// **The comparison itself is `um-indexer`'s**, not this service's. It has to reach the adapters
/// directly and bypass the circuit breaker and the rate limiter — a probe that spent rate-limit
/// tokens or tripped a breaker would corrupt the signals the comparison exists to read — and that
/// service owns all three. This route validates the request and passes it on, which is the same
/// shape as `/api/search`.
///
/// Admin-gated despite being read-only, because it makes real outbound requests using the target
/// indexer's API key.
async fn compare_indexers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };

    // Numbers, not strings: an id that arrives as `"3"` is a caller bug, and the reference's
    // `typeof === 'number'` guard refuses it rather than coercing.
    let indexer_a = body.get("indexerAId").and_then(Value::as_i64);
    let indexer_b = body.get("indexerBId").and_then(Value::as_i64);
    let (Some(indexer_a), Some(indexer_b)) = (indexer_a, indexer_b) else {
        return error(
            StatusCode::BAD_REQUEST,
            "indexerAId and indexerBId are required",
        );
    };

    // A string that is empty is absent, as it is under the reference's `!q && !imdbid`. So is one
    // of the wrong type, which its `typeof === 'string'` guard drops.
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let (q, imdbid, cats) = (text("q"), text("imdbid"), text("cats"));
    if q.is_none() && imdbid.is_none() {
        return error(
            StatusCode::BAD_REQUEST,
            "At least one of q or imdbid is required",
        );
    }

    let Some(indexer) = state.indexer.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "No indexer service is configured",
        );
    };

    let request = json!({
        "indexerAId": indexer_a,
        "indexerBId": indexer_b,
        "q": q,
        "imdbid": imdbid,
        "cats": cats,
    });

    match indexer.compare(&request).await {
        Ok(result) => Json(result).into_response(),
        // The service's own status and message, so "Indexer not found" arrives as a 404 rather
        // than as a 502 the caller has to guess at.
        Err(um_clients::indexer::ServiceError::Http { status, message }) => {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            error(status, &message)
        }
        Err(err) => {
            tracing::error!(%err, "comparing two indexers failed");
            error(
                StatusCode::BAD_GATEWAY,
                "The indexer service did not answer",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_version_string_is_the_version() {
        assert_eq!(read_version("v4.6.0"), Some("v4.6.0".to_owned()));
        assert_eq!(read_version("  v4.6.0\n"), Some("v4.6.0".to_owned()));
    }

    #[test]
    fn a_json_body_gives_up_its_version_field_in_the_references_order() {
        assert_eq!(
            read_version(r#"{"Version":"4.6.0"}"#),
            Some("4.6.0".to_owned())
        );
        assert_eq!(
            read_version(r#"{"version":"4.6.0"}"#),
            Some("4.6.0".to_owned())
        );
        assert_eq!(
            read_version(r#"{"data":"4.6.0"}"#),
            Some("4.6.0".to_owned())
        );
        // Capitalised wins, because it is tried first.
        assert_eq!(
            read_version(r#"{"version":"lower","Version":"upper"}"#),
            Some("upper".to_owned())
        );
        // A JSON object with none of them is a version nobody can read, not an error.
        assert_eq!(read_version(r#"{"unrelated":1}"#), None);
    }

    #[test]
    fn a_long_answer_is_capped_rather_than_rendered() {
        // An error page where a version was expected must not become the status line.
        let html = "<!doctype html><html><head><title>Bad Gateway</title></head></html>";
        assert_eq!(read_version(html).expect("version").chars().count(), 20);
    }

    #[test]
    fn a_formula_cell_is_neutralised_before_it_reaches_a_spreadsheet() {
        for cell in [
            "=HYPERLINK(\"http://x\")",
            "+1",
            "-1",
            "@SUM(A1)",
            "\tx",
            "\rx",
        ] {
            assert!(
                formula_safe(cell).starts_with('\''),
                "{cell:?} would run as a formula"
            );
        }
        assert_eq!(formula_safe("alice"), "alice");
        // The apostrophe goes in front of the whole cell, not inside it.
        assert_eq!(formula_safe("=1+1"), "'=1+1");
    }

    #[test]
    fn the_audit_encoder_quotes_only_what_needs_it() {
        assert_eq!(csv_field(Some("plain".to_owned())), "plain");
        assert_eq!(csv_field(Some("a,b".to_owned())), "\"a,b\"");
        assert_eq!(
            csv_field(Some("say \"hi\"".to_owned())),
            "\"say \"\"hi\"\"\""
        );
        assert_eq!(csv_field(None), "");
    }

    #[test]
    fn the_two_encoders_disagree_on_a_quote_and_that_is_the_references_shape() {
        // JSON escapes a quote with a backslash; CSV doubles it. The activity export uses the
        // first because the reference does.
        assert_eq!(json_quoted("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(
            csv_field(Some("say \"hi\"".to_owned())),
            "\"say \"\"hi\"\"\""
        );
    }

    #[test]
    fn timestamps_match_javascripts_iso_string() {
        assert_eq!(iso_8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_8601(946_684_799_999), "1999-12-31T23:59:59.999Z");
        assert_eq!(iso_8601(1_760_000_000_000), "2025-10-09T08:53:20.000Z");
        // A leap day, which the civil-date arithmetic is the only thing standing behind.
        assert_eq!(iso_8601(1_709_164_800_000), "2024-02-29T00:00:00.000Z");
    }

    #[test]
    fn a_date_range_covers_whole_days_at_both_ends() {
        assert_eq!(parse_iso_date_start("2026-01-31"), Some(1_769_817_600_000));
        assert_eq!(parse_iso_date_end("2026-01-31"), Some(1_769_903_999_999));
        // The end of one day is a millisecond before the start of the next.
        assert_eq!(
            parse_iso_date_end("2026-01-31").unwrap() + 1,
            parse_iso_date_start("2026-02-01").unwrap()
        );
    }

    #[test]
    fn a_date_that_is_not_one_opens_its_end_of_the_range() {
        for text in [
            "",
            "yesterday",
            "2026-13-01",
            "2026-02-30",
            "2026-01",
            "2026-01-01-01",
        ] {
            assert_eq!(parse_iso_date_start(text), None, "{text:?}");
            assert_eq!(parse_iso_date_end(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_whole_float_prints_without_a_decimal_point() {
        assert_eq!(js_number_text(50.0), "50");
        assert_eq!(js_number_text(12.5), "12.5");
    }
}
