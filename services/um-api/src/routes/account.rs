//! The account surface: profile fields, sessions, passwords and the registration entry points.
//!
//! Seventeen operations, and the split between them is the auth model in miniature. Ten need a
//! session, seven are reachable by anyone, and the seven are the ones a person uses when they
//! cannot sign in — which is exactly why they carry the heaviest rate limits in the service.
//!
//! ## Three things about these handlers are copied rather than chosen
//!
//! **The origin check runs before the session check.** Every state-changing route in the
//! reference calls `verifyOrigin()` above `requireAuth()`, so a cross-origin request is refused
//! before it learns whether it was even signed in. That is why the mutating routes here take
//! [`MaybeSession`] and test by hand instead of taking [`RequireUser`]: an extractor rejection
//! runs before the handler body, which would answer 401 where the reference answers 403.
//!
//! **An account owing a password change is refused everywhere but one route.** The reference's
//! `requireAuth()` funnels a `force_pw_change` session to `/change-password`, so it can reach
//! nothing else; `POST /api/auth/change-password` calls `getSession()` precisely so that it stays
//! reachable. Both behaviours are reproduced — see `mutating_session` and
//! `handover_session` — with the refusal rendered as a 403 rather than a redirect, under the
//! departure recorded in `docs/auth-model.md`.
//!
//! These three are `pub(crate)` rather than private: `routes/watch.rs` sits behind the same
//! `verifyOrigin()`-then-`requireAuth()` preamble and reads its body the same way, and writing
//! either of them twice is how the two drift apart.
//!
//! **Bodies are parsed as untyped JSON.** The reference reads `await req.json()` into an
//! unvalidated object and then applies its own `typeof` guards, so a well-formed body carrying a
//! number where a string belongs is a *field* error with its own message, not a parse failure. A
//! typed extractor collapses the two, and axum's `Json` rejection renders a body no other route
//! in this service produces.
//!
//! ## Mail
//!
//! `forgot-password` and `resend-verification` send through [`crate::mail::Mailer`]. With no SMTP
//! server configured the message is written to the log instead, link or code included, and the
//! route answers the same `200`, as the reference does. Neither route reports a failed send.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use um_auth::cookie::{self, CookieOptions, SESSION_COOKIE};
use um_auth::extract::{MaybeSession, RequireUser};
use um_auth::middleware::now_ms;
use um_auth::rate_limit::Decision;
use um_auth::session::{SessionData, SESSION_TTL};
use um_auth::{client_ip, device_name, password};

use crate::mail;
use crate::routes::params::{clamp_or, js_parse_int};
use crate::routes::{error, server_error};
use crate::state::AppState;

/// Both change-password routes share one bucket, keyed by user rather than by address: users
/// behind one NAT must not lock each other out, and switching address must not reset the count.
const CHANGE_PASSWORD_LIMIT: u32 = 5;
const CHANGE_PASSWORD_WINDOW_MS: i64 = 15 * 60 * 1000;
/// Changing your own address is rare, so ten an hour is generous for real use and useless as an
/// enumeration loop against the 409 that route can return.
const EMAIL_LIMIT: u32 = 10;
const EMAIL_WINDOW_MS: i64 = 60 * 60 * 1000;
/// Sized for a form that debounces at 500ms.
const CHECK_USERNAME_LIMIT: u32 = 20;
const CHECK_USERNAME_WINDOW_MS: i64 = 60 * 1000;
const FORGOT_LIMIT: u32 = 5;
const FORGOT_WINDOW_MS: i64 = 15 * 60 * 1000;
const RESET_LIMIT: u32 = 10;
const RESET_WINDOW_MS: i64 = 15 * 60 * 1000;
const VERIFY_LIMIT: u32 = 10;
const VERIFY_WINDOW_MS: i64 = 15 * 60 * 1000;
const RESEND_LIMIT: u32 = 3;
const RESEND_WINDOW_MS: i64 = 10 * 60 * 1000;
/// How long a mailed reset link works.
const RESET_TOKEN_TTL_MS: i64 = 60 * 60 * 1000;
/// How long a mailed registration code works.
const VERIFY_CODE_TTL_MS: i64 = 10 * 60 * 1000;

/// Rows per page of watch history. Fixed by the reference, not a parameter.
const HISTORY_PAGE_SIZE: i64 = 30;
/// Wrong verification codes allowed before the pending row is destroyed.
const MAX_VERIFY_ATTEMPTS: i64 = 5;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/auth/change-password", post(change_password))
        .route("/api/auth/history", get(history))
        .route(
            "/api/auth/profile/change-password",
            post(profile_change_password),
        )
        .route("/api/auth/profile", get(profile))
        .route("/api/auth/profile/display-name", patch(display_name))
        .route("/api/auth/profile/email", patch(email))
        .route("/api/auth/profile/demographics", patch(demographics))
        .route(
            "/api/auth/profile/default-quality-profile",
            patch(default_quality_profile),
        )
        .route("/api/auth/profile/sessions", get(sessions))
        .route("/api/auth/profile/sessions/{id}", delete(revoke_session))
        .route(
            "/api/auth/profile/sessions/revoke-others",
            post(revoke_others),
        )
        .route("/api/auth/check-username", get(check_username))
        .route("/api/auth/register-config", get(register_config))
        .route("/api/auth/register", post(register))
        .route("/api/auth/forgot-password", post(forgot_password))
        .route("/api/auth/reset-password", post(reset_password))
        .route("/api/auth/verify-email", post(verify_email))
        .route("/api/auth/resend-verification", post(resend_verification))
}

// ---------------------------------------------------------------------------------------------
// The preamble every account route shares
// ---------------------------------------------------------------------------------------------

/// Why a state-changing account route refused before doing any work.
///
/// A one-byte enum rather than a `Response`, because `clippy::result_large_err` rejects an
/// `axum::Response` in an error position and the call sites read better for the distinction
/// anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// `verifyOrigin()` said no. Checked first, so a cross-origin caller learns nothing else.
    CrossOrigin,
    /// No session at all.
    Unauthenticated,
    /// A session, but one that owes a password change and may reach nothing until it is made.
    PasswordChange,
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Refusal::CrossOrigin => error(StatusCode::FORBIDDEN, "Forbidden"),
            Refusal::Unauthenticated => error(StatusCode::UNAUTHORIZED, "Unauthorized"),
            // The reference redirects a `force_pw_change` session to `/change-password`. Under
            // the 401/403-as-JSON departure this is the 403 shape: a real session, refused here.
            Refusal::PasswordChange => error(StatusCode::FORBIDDEN, "Password change required"),
        }
    }
}

/// `verifyOrigin()` then `requireAuth()`, in that order.
///
/// The order is the substance: swapping it would let a cross-origin probe distinguish a
/// signed-in browser from a signed-out one before being refused.
pub(crate) fn mutating_session(
    state: &AppState,
    headers: &HeaderMap,
    session: MaybeSession,
) -> Result<SessionData, Refusal> {
    let session = handover_session(state, headers, session)?;
    if session.force_pw_change {
        return Err(Refusal::PasswordChange);
    }
    Ok(session)
}

/// `verifyOrigin()` then `getSession()` — the same thing without the password-change funnel.
///
/// Used only by `POST /api/auth/change-password`, which is the one route an account owing a
/// password change has to be able to reach. Gating it with [`mutating_session`] would leave such
/// an account with no way out at all.
fn handover_session(
    state: &AppState,
    headers: &HeaderMap,
    session: MaybeSession,
) -> Result<SessionData, Refusal> {
    if !state.auth.origins.permits(headers) {
        return Err(Refusal::CrossOrigin);
    }
    session.0.ok_or(Refusal::Unauthenticated)
}

/// The `{ "ok": true }` body most of these routes answer with.
pub(crate) fn ok() -> Response {
    Json(json!({ "ok": true })).into_response()
}

/// The standard 429, carrying the `Retry-After` a caller needs to back off correctly.
pub(crate) fn rate_limited(decision: Decision, message: &str) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [("retry-after", decision.retry_after_secs().to_string())],
        Json(json!({ "error": message })),
    )
        .into_response()
}

/// The request body as JSON, or `None` when it is absent or malformed.
///
/// Both cases are one answer here because they are one answer in the reference: `await
/// req.json()` throws on either, and every route catches that throw with a single 400.
pub(crate) fn json_body(bytes: &Bytes) -> Option<Value> {
    serde_json::from_slice(bytes).ok()
}

/// A JSON string field. `None` covers absent, null and every non-string type — which is exactly
/// what the reference's `typeof x !== 'string'` guards test.
fn string_field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str)
}

/// A JSON string field that tells "absent" apart from "present as the wrong type".
///
/// `Some(None)` is absent or null, `Some(Some(_))` is a string, and `None` is anything else. The
/// reference has no such distinction: it would run `.trim()` on the wrong type and answer 500.
/// Refusing with a 400 instead is a deliberate departure, of the same class as the malformed
/// query parameters already recorded in `PLAN.md`.
fn text_field<'a>(body: &'a Value, key: &str) -> Option<Option<&'a str>> {
    match body.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(text)) => Some(Some(text.as_str())),
        Some(_) => None,
    }
}

/// A non-empty string field. The reference tests `!field`, so an empty string is as absent as a
/// missing key.
pub(crate) fn required_field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    string_field(body, key).filter(|text| !text.is_empty())
}

/// Verify a password off the async runtime.
///
/// bcrypt at cost 12 is roughly 250ms of CPU; on a worker thread it would starve everything
/// sharing the runtime at the request rate these routes invite.
async fn verify_off_thread(candidate: String, stored: String) -> bool {
    tokio::task::spawn_blocking(move || password::verify_password(&candidate, &stored))
        .await
        .unwrap_or(false)
}

/// Hash a password off the async runtime. `None` is a hashing failure the caller reports as 500.
pub(crate) async fn hash_off_thread(candidate: String) -> Option<String> {
    match tokio::task::spawn_blocking(move || password::hash_password(&candidate)).await {
        Ok(Ok(hash)) => Some(hash),
        Ok(Err(err)) => {
            tracing::error!(%err, "could not hash a password");
            None
        }
        Err(err) => {
            tracing::error!(%err, "the password hashing task failed");
            None
        }
    }
}

/// Append to the audit trail. Never fails a request — an audit write that failed must not turn a
/// completed action into an error the caller will retry.
async fn audit(
    state: &AppState,
    event: &str,
    details: Value,
    user_id: Option<&str>,
    username: Option<&str>,
    ip: Option<&str>,
) {
    let place = state.geo.place(ip);
    if let Err(err) = um_db::writes::auth::record_audit_event(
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
        tracing::warn!(%err, event, "could not write audit event");
    }
}

// ---------------------------------------------------------------------------------------------
// Passwords
// ---------------------------------------------------------------------------------------------

/// `POST /api/auth/change-password` — resolve a forced password change.
///
/// The one authenticated route a `force_pw_change` account may reach, so it uses
/// [`handover_session`] rather than [`mutating_session`]. Everything else about it matches the
/// self-service route below: the current password is re-verified, the new one has to pass the
/// policy, and every *other* session is revoked in case the temporary credential was shared.
///
/// A failure to revoke those other sessions is logged and the request still succeeds. The
/// password is already changed by then, and answering 500 would tell the caller to retry with a
/// credential that no longer works.
async fn change_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match handover_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    let decision = state.rate_limiter.check(
        &format!("change-password:{}", session.user_id),
        CHANGE_PASSWORD_LIMIT,
        CHANGE_PASSWORD_WINDOW_MS,
        now_ms(),
    );
    if !decision.allowed {
        return rate_limited(
            decision,
            "Too many attempts. Please wait before trying again.",
        );
    }

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let (Some(current), Some(candidate)) = (
        required_field(&body, "currentPassword"),
        required_field(&body, "newPassword"),
    ) else {
        return error(StatusCode::BAD_REQUEST, "All fields are required");
    };

    apply_password_change(&state, &session, current, candidate).await
}

/// `POST /api/auth/profile/change-password` — change your own password from the settings page.
///
/// Distinct from the route above only in who may reach it and in taking a confirmation field.
/// They deliberately share one rate-limit bucket, as they do in the reference, so an account
/// cannot double its guessing allowance by alternating between them.
async fn profile_change_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    let decision = state.rate_limiter.check(
        &format!("change-password:{}", session.user_id),
        CHANGE_PASSWORD_LIMIT,
        CHANGE_PASSWORD_WINDOW_MS,
        now_ms(),
    );
    if !decision.allowed {
        return rate_limited(decision, "Too many attempts. Please try again later.");
    }

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let (Some(current), Some(candidate), Some(confirmation)) = (
        required_field(&body, "currentPassword"),
        required_field(&body, "newPassword"),
        required_field(&body, "confirmPassword"),
    ) else {
        return error(StatusCode::BAD_REQUEST, "All fields are required");
    };
    if candidate != confirmation {
        return error(StatusCode::BAD_REQUEST, "New passwords do not match");
    }

    apply_password_change(&state, &session, current, candidate).await
}

/// The half both change-password routes share, from the current-password check onwards.
///
/// Verify before validating, which is the reference's order and the one that matters: an account
/// that cannot prove the current password learns nothing about the policy, and a policy failure
/// is never a way to test a guess.
async fn apply_password_change(
    state: &AppState,
    session: &SessionData,
    current: &str,
    candidate: &str,
) -> Response {
    let stored = match um_db::queries::account::password_hash(&state.pool, &session.user_id).await {
        Ok(Some(stored)) => stored,
        Ok(None) => return error(StatusCode::NOT_FOUND, "User not found"),
        Err(err) => return server_error("reading an account password hash", err),
    };

    if !verify_off_thread(current.to_string(), stored).await {
        return error(StatusCode::BAD_REQUEST, "Current password is incorrect");
    }

    let errors = password::validate(candidate, &session.username);
    if !errors.is_empty() {
        // `errors`, not `error`: the form lists every rule the candidate broke at once.
        return (StatusCode::BAD_REQUEST, Json(json!({ "errors": errors }))).into_response();
    }

    let Some(hash) = hash_off_thread(candidate.to_string()).await else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error");
    };

    if let Err(err) =
        um_db::writes::account::set_password(&state.pool, &session.user_id, &hash, now_ms()).await
    {
        return server_error("storing a new password", err);
    }
    if let Err(err) =
        um_db::writes::sessions::delete_others(&state.pool, &session.user_id, &session.session_id)
            .await
    {
        tracing::warn!(%err, "could not revoke other sessions after a password change");
    }

    audit(
        state,
        "password_changed",
        json!({}),
        Some(&session.user_id),
        Some(&session.username),
        None,
    )
    .await;
    ok()
}

// ---------------------------------------------------------------------------------------------
// Profile fields
// ---------------------------------------------------------------------------------------------

/// `PATCH /api/auth/profile/display-name`.
///
/// Display names are not unique — only usernames are — so there is nothing to check but the
/// length. A name that trims to nothing is stored as NULL rather than as an empty string, which
/// is what lets the UI fall back to the username with a plain null test.
async fn display_name(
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
    let Some(submitted) = string_field(&body, "displayName") else {
        return error(StatusCode::BAD_REQUEST, "displayName must be a string");
    };
    let trimmed = submitted.trim();
    // Characters rather than bytes. JavaScript counts UTF-16 units, and characters is the closer
    // of the two — the same choice `um_auth::password` makes for the same reason.
    if trimmed.chars().count() > 64 {
        return error(
            StatusCode::BAD_REQUEST,
            "Display name must be 64 characters or fewer",
        );
    }

    let stored = Some(trimmed).filter(|text| !text.is_empty());
    match um_db::writes::account::set_display_name(&state.pool, &session.user_id, stored, now_ms())
        .await
    {
        Ok(()) => ok(),
        Err(err) => server_error("storing a display name", err),
    }
}

/// `PATCH /api/auth/profile/email`.
///
/// The 409 on a taken address is an enumeration oracle — it confirms that an arbitrary address
/// belongs to some account — which is the whole reason this route carries a limiter at all. It
/// is keyed by user, not by address: the caller is authenticated, so rotating IPs would evade an
/// address-keyed bucket entirely.
///
/// No verification mail is sent, and none was sent by the reference either: the new address is
/// trusted the moment it is accepted.
async fn email(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    let decision = state.rate_limiter.check(
        &format!("profile-email:{}", session.user_id),
        EMAIL_LIMIT,
        EMAIL_WINDOW_MS,
        now_ms(),
    );
    if !decision.allowed {
        return rate_limited(decision, "Too many attempts. Try again later.");
    }

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let submitted = string_field(&body, "email")
        .map(str::trim)
        .filter(|address| looks_like_email(address));
    let Some(submitted) = submitted else {
        return error(StatusCode::BAD_REQUEST, "A valid email address is required");
    };
    let lowered = submitted.to_lowercase();

    // Scoped to *other* accounts so re-submitting your own address — to normalize its casing,
    // say — is not a spurious conflict.
    match um_db::queries::account::email_held_by_other(&state.pool, &lowered, &session.user_id)
        .await
    {
        Ok(true) => return error(StatusCode::CONFLICT, "That email address is already in use"),
        Ok(false) => {}
        Err(err) => return server_error("checking an email address", err),
    }

    match um_db::writes::account::set_email(&state.pool, &session.user_id, &lowered, now_ms()).await
    {
        Ok(()) => ok(),
        Err(err) => server_error("storing an email address", err),
    }
}

/// The reference's `/^[^\s@]+@[^\s@]+\.[^\s@]+$/`, without a regex engine.
///
/// Exactly one `@`; a non-empty local part; and a domain that splits at its *last* dot into two
/// non-empty pieces, because the leading `[^\s@]+` is greedy and may itself contain dots. It is
/// a shape test, not a deliverability test, and it is copied rather than improved so that an
/// address the reference accepts is not refused here.
pub(crate) fn looks_like_email(text: &str) -> bool {
    fn part_ok(part: &str) -> bool {
        !part.is_empty() && !part.contains('@') && !part.chars().any(char::is_whitespace)
    }
    let Some((local, domain)) = text.split_once('@') else {
        return false;
    };
    let Some((host, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    part_ok(local) && part_ok(host) && part_ok(tld)
}

/// `PATCH /api/auth/profile/demographics`.
///
/// All four columns are written on every call, so omitting a field **clears** it rather than
/// preserving what was there. That is the reference's behaviour and it is load-bearing for the
/// form driving it, which always submits the whole set.
///
/// The length limits are checked against the untrimmed value, as they are there — a 258-character
/// bio with three leading spaces is refused even though it would fit once trimmed.
async fn demographics(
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
    let (Some(first_name), Some(last_name), Some(bio), Some(location)) = (
        text_field(&body, "firstName"),
        text_field(&body, "lastName"),
        text_field(&body, "bio"),
        text_field(&body, "location"),
    ) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };

    // Reported in the reference's order, one message per field. Measured in characters, as the
    // display name is and for the same reason: JavaScript counts UTF-16 units, and characters is
    // the closer of the two available answers.
    let too_long = |value: Option<&str>, max: usize| value.is_some_and(|v| v.chars().count() > max);
    if too_long(bio, 256) {
        return error(
            StatusCode::BAD_REQUEST,
            "Bio must be 256 characters or less.",
        );
    }
    if too_long(first_name, 64) {
        return error(
            StatusCode::BAD_REQUEST,
            "First name must be 64 characters or less.",
        );
    }
    if too_long(last_name, 64) {
        return error(
            StatusCode::BAD_REQUEST,
            "Last name must be 64 characters or less.",
        );
    }
    if too_long(location, 128) {
        return error(
            StatusCode::BAD_REQUEST,
            "Location must be 128 characters or less.",
        );
    }

    if let Err(err) = um_db::writes::account::set_demographics(
        &state.pool,
        &session.user_id,
        cleaned(first_name),
        cleaned(last_name),
        cleaned(bio),
        cleaned(location),
        now_ms(),
    )
    .await
    {
        return server_error("storing profile demographics", err);
    }

    audit(
        &state,
        "profile_updated",
        json!({ "fields": ["first_name", "last_name", "bio", "location"] }),
        Some(&session.user_id),
        Some(&session.username),
        None,
    )
    .await;
    ok()
}

/// `PATCH /api/auth/profile/default-quality-profile`.
///
/// `profileId` is a number or an explicit `null`; anything else, **including omitting it**, is a
/// 400. A non-null id has to name a profile that is shared (`user_id IS NULL`) or owned by the
/// caller — an ownership check, not just an existence check, so 404 and 403 mean different
/// things here and both are reachable.
async fn default_quality_profile(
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
    let profile_id = match body.get("profileId") {
        Some(Value::Null) => None,
        Some(Value::Number(number)) => match integral(number) {
            Some(id) => Some(id),
            // A fractional number passes the reference's `typeof === 'number'` guard and then
            // matches no row, so it lands on the same 404 rather than on the type error.
            None => return error(StatusCode::NOT_FOUND, "Profile not found"),
        },
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "profileId must be a number or null",
            )
        }
    };

    if let Some(id) = profile_id {
        match um_db::queries::account::quality_profile_owner(&state.pool, id).await {
            Ok(None) => return error(StatusCode::NOT_FOUND, "Profile not found"),
            Ok(Some(owner)) => {
                if owner.is_some_and(|owner| owner != session.user_id) {
                    return error(StatusCode::FORBIDDEN, "Forbidden");
                }
            }
            Err(err) => return server_error("reading a quality profile", err),
        }
    }

    match um_db::writes::account::set_default_quality_profile(
        &state.pool,
        &session.user_id,
        profile_id,
    )
    .await
    {
        Ok(()) => Json(json!({ "defaultProfileId": profile_id })).into_response(),
        Err(err) => server_error("storing a default quality profile", err),
    }
}

/// A profile field as it is stored: trimmed, and NULL rather than empty.
///
/// `''` and `NULL` are the same thing to the UI, which renders neither, but only NULL lets it
/// test with a plain null check instead of also measuring the string.
fn cleaned(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

/// A JSON number as an integer, accepting `3.0` because JavaScript cannot tell it from `3`.
fn integral(number: &serde_json::Number) -> Option<i64> {
    number.as_i64().or_else(|| {
        number
            .as_f64()
            .filter(|value| value.is_finite() && value.fract() == 0.0)
            .map(|value| value as i64)
    })
}

/// `GET /api/auth/profile` — the caller's profile fields and current session id, which the
/// reference's settings page read from the database while rendering. Not in the reference's route
/// list; the Leptos page needs it because it renders through the API.
async fn profile(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
) -> Response {
    match um_db::queries::account::profile(&state.pool, &session.user_id).await {
        Ok(Some(p)) => {
            let mut body = serde_json::to_value(p).unwrap_or_else(|_| json!({}));
            body["currentSessionId"] = json!(session_ref(&session.session_id));
            Json(body).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found" }))).into_response(),
        Err(err) => server_error("reading the profile", err),
    }
}

// ---------------------------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------------------------

/// What a session is called outside this service. The id itself is the sign-in cookie's value, so
/// a list that showed it would hand every device's sign-in to whoever can read the list.
pub(crate) fn session_ref(id: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, id.as_bytes());
    digest.as_ref()[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `GET /api/auth/profile/sessions`.
///
/// `currentSessionId` travels with the list so the settings page can mark the active device and
/// keep it out of the revoke control — the route below refuses it anyway, but a button that
/// cannot fail is better than an error message.
///
/// No origin check, because there is nothing to change: the reference guards only its mutating
/// handlers, and adding one here would refuse a cross-origin read the reference serves.
async fn sessions(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
) -> Response {
    if session.force_pw_change {
        return Refusal::PasswordChange.into_response();
    }

    let mut rows =
        match um_db::queries::account::sessions_for_user(&state.pool, &session.user_id).await {
            Ok(rows) => rows,
            Err(err) => return server_error("listing sessions", err),
        };
    // Derived on read rather than backfilled: rows written before the column existed have it
    // NULL, the same pure function produces the same label either way, and those rows age out
    // inside the 30-day TTL.
    for row in &mut rows {
        if row.device_name.is_none() {
            row.device_name = Some(device_name::from_user_agent(row.user_agent.as_deref()));
        }
        row.id = session_ref(&row.id);
    }

    Json(json!({ "sessions": rows, "currentSessionId": session_ref(&session.session_id) }))
        .into_response()
}

/// `DELETE /api/auth/profile/sessions/{id}`, where the id is the list's ([`session_ref`]).
///
/// Two guards, and both matter. The current session cannot be revoked here — signing yourself
/// out is what `logout` is for, and allowing it would make the settings page able to lock a user
/// out of the page they are on. And the lookup and the delete are both scoped by `user_id`, so
/// naming another account's session id is a 404 rather than a working revocation.
async fn revoke_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    // By the replaced id too: the device may have been given a new one since the list was read.
    let found = match um_db::queries::account::session_ids(&state.pool, &session.user_id).await {
        Ok(ids) => ids.into_iter().find(|(current, previous)| {
            session_ref(current) == id
                || previous
                    .as_deref()
                    .is_some_and(|previous| session_ref(previous) == id)
        }),
        Err(err) => return server_error("reading a session", err),
    };
    let Some((id, _)) = found else {
        return error(StatusCode::NOT_FOUND, "Session not found");
    };
    if id == session.session_id {
        return error(StatusCode::BAD_REQUEST, "Cannot revoke current session");
    }

    match um_db::writes::account::delete_session_for_user(&state.pool, &id, &session.user_id).await
    {
        Ok(()) => ok(),
        Err(err) => server_error("revoking a session", err),
    }
}

/// `POST /api/auth/profile/sessions/revoke-others`.
///
/// Takes no body at all: the session to keep comes from the validated cookie, so there is
/// nothing a caller could forge to widen what this deletes.
async fn revoke_others(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    match um_db::writes::sessions::delete_others(&state.pool, &session.user_id, &session.session_id)
        .await
    {
        Ok(_) => ok(),
        Err(err) => server_error("revoking other sessions", err),
    }
}

// ---------------------------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct HistoryQuery {
    page: Option<String>,
    filter: Option<String>,
}

/// `GET /api/auth/history` — the caller's own watch history, thirty rows at a time.
///
/// Always scoped to the session's own user; other people's history is an admin route elsewhere.
/// An unrecognised `filter` is `all` rather than an error, which is what the reference's
/// if/else-if chain does with its final unguarded branch.
///
/// **`?page=abc` is a departure.** `Math.max(1, parseInt('abc'))` is `NaN` there, which reaches
/// SQLite as the `OFFSET` and throws — a 500 on a parameter the clamp exists to make safe. Here a
/// non-numeric page falls back to 1, the same resolution `PLAN.md` already records for
/// `/api/search?page=abc`.
async fn history(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
    Query(query): Query<HistoryQuery>,
) -> Response {
    if session.force_pw_change {
        return Refusal::PasswordChange.into_response();
    }

    // `parseInt`, then a floor of 1 — `Math.max(1, …)`, which also turns page 0 into page 1.
    let page = clamp_or(
        js_parse_int(query.page.as_deref().unwrap_or("1")),
        1,
        i64::MAX,
        1,
    );
    // An empty type means "any"; the flag is separate because `completed` filters on a different
    // column and the reference can combine neither with the other.
    let (item_type, completed_only) = match query.filter.as_deref().unwrap_or("all") {
        "movies" => ("movie", 0),
        "episodes" => ("episode", 0),
        "completed" => ("", 1),
        _ => ("", 0),
    };

    let total = match um_db::queries::account::watch_history_count(
        &state.pool,
        &session.user_id,
        item_type,
        completed_only,
    )
    .await
    {
        Ok(total) => total,
        Err(err) => return server_error("counting watch history", err),
    };

    // Saturating, so a page number far past the end is an empty list rather than an overflow.
    let offset = page.saturating_sub(1).saturating_mul(HISTORY_PAGE_SIZE);
    let events = match um_db::queries::account::watch_history_page(
        &state.pool,
        &session.user_id,
        item_type,
        completed_only,
        HISTORY_PAGE_SIZE,
        offset,
    )
    .await
    {
        Ok(events) => events,
        Err(err) => return server_error("reading watch history", err),
    };

    let pages = total / HISTORY_PAGE_SIZE + i64::from(total % HISTORY_PAGE_SIZE != 0);
    Json(json!({ "events": events, "total": total, "page": page, "pages": pages })).into_response()
}

// ---------------------------------------------------------------------------------------------
// The unauthenticated entry points
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct CheckUsernameQuery {
    username: Option<String>,
}

/// `GET /api/auth/check-username` — availability, for the registration form's debounced field.
///
/// A malformed username is `{available:false}` rather than a 400: the field is asking one
/// question and the answer to "may I have this name" is no either way.
///
/// The limiter runs before the parameter is even read, so a caller cannot spend a cheaper
/// request to probe the threshold.
async fn check_username(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<CheckUsernameQuery>,
) -> Response {
    let ip = client_ip(&headers, &state.auth.proxy);
    let decision = state.rate_limiter.check(
        &format!("check-username:{ip}"),
        CHECK_USERNAME_LIMIT,
        CHECK_USERNAME_WINDOW_MS,
        now_ms(),
    );
    if !decision.allowed {
        return rate_limited(decision, "Too many requests. Try again later.");
    }

    let Some(username) = query.username.filter(|name| is_valid_username(name)) else {
        return Json(json!({ "available": false })).into_response();
    };

    match um_db::queries::account::username_taken(&state.pool, &username, now_ms()).await {
        Ok(taken) => Json(json!({ "available": !taken })).into_response(),
        Err(err) => server_error("checking username availability", err),
    }
}

/// The reference's `/^[a-zA-Z0-9_]{3,20}$/`.
///
/// Counting bytes is safe here where it would not be elsewhere: the character class is ASCII, so
/// anything that would make bytes and characters disagree fails the class test first.
pub(crate) fn is_valid_username(name: &str) -> bool {
    (3..=20).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// `GET /api/auth/register-config`.
///
/// Read from the environment per request rather than cached at startup, matching the reference's
/// `force-dynamic` — the value is a deployment switch and a restart should not be needed to
/// change what the form renders.
async fn register_config() -> Response {
    let required = std::env::var("EMAIL_VERIFICATION_REQUIRED").is_ok_and(|value| value == "true");
    Json(json!({ "emailVerificationRequired": required })).into_response()
}

/// `POST /api/auth/register` — closed, unconditionally.
///
/// Not a stub. Public sign-up was withdrawn from the reference when the app became reachable on
/// the public internet with no WAF in front of it: an open registration endpoint there let anyone
/// reach the authenticated surface. Accounts are created by an admin through
/// `POST /api/admin/users` instead, which sets `force_pw_change` so the temporary password cannot
/// stay in use.
///
/// There is no origin check, because the reference has none — the handler takes no request at
/// all. **The contract is wrong about this route**: it still describes the two-step flow, and
/// `curl` against the running app answers `403 {"error":"Registration is closed…"}`.
async fn register() -> Response {
    error(
        StatusCode::FORBIDDEN,
        "Registration is closed. Ask the site owner for an account.",
    )
}

/// `POST /api/auth/forgot-password` — mail a reset link to the address, if an account has it.
///
/// `200 {ok:true}` for every outcome but a cross-origin request, including a breached limit, a
/// malformed body and an unknown address. That uniformity is the point of the route — a status
/// that varied with the address would say which addresses are registered, and a 429 would say
/// which are being targeted.
///
/// The link carries 32 random bytes and is good for one use within an hour. Only its SHA-256 is
/// stored, so reading the database does not give anyone a working link. Asking again replaces the
/// account's earlier link.
async fn forgot_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state.auth.origins.permits(&headers) {
        return error(StatusCode::FORBIDDEN, "Forbidden");
    }

    let ip = client_ip(&headers, &state.auth.proxy);
    let decision = state.rate_limiter.check(
        &format!("forgot:{ip}"),
        FORGOT_LIMIT,
        FORGOT_WINDOW_MS,
        now_ms(),
    );
    if !decision.allowed {
        return ok();
    }

    let Some(body) = json_body(&body) else {
        return ok();
    };
    let Some(address) = required_field(&body, "email").map(|value| value.trim().to_lowercase())
    else {
        return ok();
    };
    // An address that is only whitespace trims to nothing, which the reference treats as absent.
    if address.is_empty() {
        return ok();
    }

    let account =
        match um_db::queries::account::active_account_by_email(&state.pool, &address).await {
            Ok(Some(account)) => account,
            Ok(None) => return ok(),
            Err(err) => {
                tracing::error!(%err, "could not look up a password reset target");
                return ok();
            }
        };

    let token = make_reset_token();
    let now = now_ms();
    if let Err(err) = um_db::writes::account::insert_password_reset(
        &state.pool,
        &um_auth::session::make_id(),
        &account.id,
        &token_hash(&token),
        now + RESET_TOKEN_TTL_MS,
        now,
    )
    .await
    {
        tracing::error!(%err, "could not store a password reset");
        return ok();
    }
    let link = format!("{}/reset-password?token={token}", state.app_url);
    let message = mail::password_reset(&account.email, &account.username, &link);
    // Not waited for: the mail server takes long enough that an answer held back for it would say
    // the address is registered.
    tokio::spawn(async move { state.mailer.send(&message).await });
    ok()
}

/// 32 random bytes as hex: the secret half of a reset link.
fn make_reset_token() -> String {
    let bytes: [u8; 32] = rand::random();
    hex(&bytes)
}

/// What is stored in place of a reset token.
fn token_hash(token: &str) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, token.as_bytes()).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `POST /api/auth/reset-password` — set a new password with a mailed link.
///
/// A link that was never issued, was already used or has run out is one refusal, so the answer
/// says nothing about which. A password that fails the policy leaves the link usable. Success
/// signs the account out everywhere: whoever held the old password holds nothing afterwards.
async fn reset_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state.auth.origins.permits(&headers) {
        return error(StatusCode::FORBIDDEN, "Forbidden");
    }

    let ip = client_ip(&headers, &state.auth.proxy);
    let decision = state.rate_limiter.check(
        &format!("reset-password:{ip}"),
        RESET_LIMIT,
        RESET_WINDOW_MS,
        now_ms(),
    );
    if !decision.allowed {
        return rate_limited(decision, "Too many attempts. Try again later.");
    }

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request.");
    };
    let (Some(token), Some(candidate), Some(confirmation)) = (
        required_field(&body, "token"),
        required_field(&body, "password"),
        required_field(&body, "confirmPassword"),
    ) else {
        return error(StatusCode::BAD_REQUEST, "All fields are required.");
    };
    if candidate != confirmation {
        return error(StatusCode::BAD_REQUEST, "Passwords do not match.");
    }

    let invalid = || error(StatusCode::BAD_REQUEST, "Reset link is invalid or expired.");
    let hashed_token = token_hash(token);
    let reset = match um_db::queries::account::password_reset(&state.pool, &hashed_token).await {
        Ok(Some(reset)) if reset.used == 0 && now_ms() <= reset.expires_at => reset,
        Ok(_) => return invalid(),
        Err(err) => return server_error("reading a password reset", err),
    };
    let username = match um_db::queries::account::username_by_id(&state.pool, &reset.user_id).await
    {
        Ok(Some(username)) => username,
        Ok(None) => return error(StatusCode::BAD_REQUEST, "User not found."),
        Err(err) => return server_error("reading a password reset target", err),
    };

    let errors = password::validate(candidate, &username);
    if !errors.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "errors": errors }))).into_response();
    }
    let Some(hash) = hash_off_thread(candidate.to_string()).await else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error");
    };
    match um_db::writes::account::complete_password_reset(
        &state.pool,
        &hashed_token,
        &reset.user_id,
        &hash,
        now_ms(),
    )
    .await
    {
        Ok(true) => ok(),
        // Another request used the link while this one was hashing.
        Ok(false) => invalid(),
        Err(err) => server_error("completing a password reset", err),
    }
}

/// `POST /api/auth/verify-email` — finish a registration with its emailed code.
///
/// Ported in full, including the guards, even though nothing in the running reference can create
/// the row it reads: `POST /api/auth/register` is closed, so `pending_registrations` only ever
/// holds rows from before it was. A database seeded from such a snapshot can still carry one, and
/// this is what completes it.
///
/// The order of the guards is the substance. Expiry, then the attempt count, then the code — so
/// the number of remaining guesses cannot be inferred from how long a wrong code takes to be
/// refused. Expiry and exhaustion both delete the row, which is what forces a fresh start rather
/// than leaving a half-open registration to be ground down.
async fn verify_email(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state.auth.origins.permits(&headers) {
        return error(StatusCode::FORBIDDEN, "Forbidden");
    }

    let ip = client_ip(&headers, &state.auth.proxy);
    let decision = state.rate_limiter.check(
        &format!("verify-email:{ip}"),
        VERIFY_LIMIT,
        VERIFY_WINDOW_MS,
        now_ms(),
    );
    if !decision.allowed {
        return rate_limited(decision, "Too many verification attempts. Try again later.");
    }

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request.");
    };
    let (Some(pending_id), Some(code)) = (
        required_field(&body, "pendingId"),
        required_field(&body, "code"),
    ) else {
        return error(StatusCode::BAD_REQUEST, "Missing pendingId or code.");
    };

    let pending = match um_db::queries::account::pending_registration(&state.pool, pending_id).await
    {
        Ok(Some(pending)) => pending,
        Ok(None) => {
            return error(
                StatusCode::BAD_REQUEST,
                "Verification session not found or expired. Please register again.",
            )
        }
        Err(err) => return server_error("reading a pending registration", err),
    };

    let now = now_ms();
    if now > pending.expires_at {
        discard_pending(&state, pending_id).await;
        return error(
            StatusCode::BAD_REQUEST,
            "Verification code expired. Please register again.",
        );
    }
    if pending.attempts >= MAX_VERIFY_ATTEMPTS {
        discard_pending(&state, pending_id).await;
        return error(
            StatusCode::BAD_REQUEST,
            "Too many incorrect attempts. Please register again.",
        );
    }
    if code.trim() != pending.code {
        if let Err(err) =
            um_db::writes::account::bump_pending_attempts(&state.pool, pending_id).await
        {
            tracing::warn!(%err, "could not count a failed verification attempt");
        }
        // Computed from the count before the increment, which is what the reference shows.
        let remaining = MAX_VERIFY_ATTEMPTS - 1 - pending.attempts;
        let plural = if remaining == 1 { "" } else { "s" };
        return error(
            StatusCode::BAD_REQUEST,
            &format!("Incorrect code. {remaining} attempt{plural} remaining."),
        );
    }

    // Re-checked here rather than trusted from registration time: another account could have
    // taken either while this row sat pending.
    match um_db::queries::account::email_registered(&state.pool, &pending.email).await {
        Ok(true) => {
            discard_pending(&state, pending_id).await;
            return error(
                StatusCode::BAD_REQUEST,
                "An account with that email already exists.",
            );
        }
        Ok(false) => {}
        Err(err) => return server_error("checking a registered email", err),
    }
    match um_db::queries::account::username_registered(&state.pool, &pending.username).await {
        Ok(true) => {
            discard_pending(&state, pending_id).await;
            return error(
                StatusCode::BAD_REQUEST,
                "That username was taken while you were registering. Please try again.",
            );
        }
        Ok(false) => {}
        Err(err) => return server_error("checking a registered username", err),
    }

    // Eight characters from the same alphabet the reference draws user ids from. A user id is not
    // a secret — it appears in the audit log — so collision resistance is what matters, and 8
    // base62 characters give about 47 bits of it. `make_id` produces 32; the first 8 of an
    // unbiased draw are themselves an unbiased draw.
    let user_id: String = um_auth::session::make_id().chars().take(8).collect();
    if let Err(err) = um_db::writes::account::insert_registered_user(
        &state.pool,
        &user_id,
        &pending.username,
        &pending.email,
        &pending.password_hash,
        pending.first_name.as_deref(),
        pending.last_name.as_deref(),
        pending.bio.as_deref(),
        pending.location.as_deref(),
        now,
    )
    .await
    {
        return server_error("creating an account", err);
    }
    discard_pending(&state, pending_id).await;

    audit(
        &state,
        "user_created",
        json!({ "username": pending.username, "email": pending.email }),
        Some(&user_id),
        Some(&pending.username),
        Some(&ip),
    )
    .await;

    let user_agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|value| value.to_str().ok());
    let session_id =
        match um_auth::session::create(&state.pool, &user_id, Some(&ip), user_agent, now).await {
            Ok(id) => id,
            Err(err) => return server_error("creating a session for a new account", err),
        };

    let mut response =
        Json(json!({ "username": pending.username, "role": "user" })).into_response();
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

/// Drop a pending registration, logging rather than failing if it will not go.
///
/// Every caller has already decided what to answer, and none of those answers becomes more true
/// if the cleanup succeeded.
async fn discard_pending(state: &AppState, id: &str) {
    if let Err(err) = um_db::writes::account::delete_pending_registration(&state.pool, id).await {
        tracing::warn!(%err, "could not delete a pending registration");
    }
}

/// `POST /api/auth/resend-verification` — mail a new code to a registration still in progress.
///
/// The new code replaces the old one, resets the attempt counter and is good for ten minutes. An
/// expired registration and an unknown one are the same refusal.
async fn resend_verification(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state.auth.origins.permits(&headers) {
        return error(StatusCode::FORBIDDEN, "Forbidden");
    }

    let ip = client_ip(&headers, &state.auth.proxy);
    let decision = state.rate_limiter.check(
        &format!("resend-verification:{ip}"),
        RESEND_LIMIT,
        RESEND_WINDOW_MS,
        now_ms(),
    );
    if !decision.allowed {
        return rate_limited(
            decision,
            "Too many resend attempts. Try again in a few minutes.",
        );
    }

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request.");
    };
    let Some(pending_id) = required_field(&body, "pendingId") else {
        return error(StatusCode::BAD_REQUEST, "Missing pendingId.");
    };

    let now = now_ms();
    let pending = match um_db::queries::account::pending_registration(&state.pool, pending_id).await
    {
        Ok(Some(pending)) if now <= pending.expires_at => pending,
        Ok(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "Verification session expired. Please register again.",
            )
        }
        Err(err) => return server_error("reading a pending registration", err),
    };

    let code = make_verification_code();
    if let Err(err) = um_db::writes::account::replace_pending_code(
        &state.pool,
        pending_id,
        &code,
        now + VERIFY_CODE_TTL_MS,
    )
    .await
    {
        return server_error("replacing a verification code", err);
    }
    state
        .mailer
        .send(&mail::verification(
            &pending.email,
            &pending.username,
            &code,
        ))
        .await;
    ok()
}

/// Six random digits, leading zeros included.
fn make_verification_code() -> String {
    use rand::Rng;
    format!("{:06}", rand::rng().random_range(0..1_000_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_email_shape_test_matches_the_reference_regex() {
        assert!(looks_like_email("joe@example.test"));
        assert!(looks_like_email("a.b+c@mail.example.co.uk"));
        // No dot in the domain, no local part, no domain, two `@`, embedded whitespace.
        assert!(!looks_like_email("joe@example"));
        assert!(!looks_like_email("@example.test"));
        assert!(!looks_like_email("joe@"));
        assert!(!looks_like_email("joe@a@b.test"));
        assert!(!looks_like_email("jo e@example.test"));
        assert!(!looks_like_email("joe@exa mple.test"));
        assert!(!looks_like_email("joe@.test"));
        assert!(!looks_like_email("joe@example."));
        assert!(!looks_like_email(""));
    }

    #[test]
    fn usernames_are_ascii_and_between_three_and_twenty_characters() {
        assert!(is_valid_username("joe"));
        assert!(is_valid_username("a_1"));
        assert!(is_valid_username(&"x".repeat(20)));
        assert!(!is_valid_username("jo"));
        assert!(!is_valid_username(&"x".repeat(21)));
        assert!(!is_valid_username("joe smith"));
        assert!(!is_valid_username("joe-smith"));
        // Multi-byte input fails the character class before the length test can disagree with
        // JavaScript's UTF-16 count.
        assert!(!is_valid_username("joé"));
    }

    #[test]
    fn a_json_number_is_an_id_only_when_it_is_whole() {
        let whole: serde_json::Number = serde_json::from_str("3").unwrap();
        let float: serde_json::Number = serde_json::from_str("3.0").unwrap();
        let fraction: serde_json::Number = serde_json::from_str("3.5").unwrap();
        assert_eq!(integral(&whole), Some(3));
        // `3.0 === 3` in JavaScript, so the reference would find profile 3 with either.
        assert_eq!(integral(&float), Some(3));
        assert_eq!(integral(&fraction), None);
    }

    #[test]
    fn a_field_of_the_wrong_type_is_told_apart_from_an_absent_one() {
        let body = json!({ "present": "text", "wrong": 7, "null": null });
        assert_eq!(text_field(&body, "present"), Some(Some("text")));
        assert_eq!(text_field(&body, "missing"), Some(None));
        assert_eq!(text_field(&body, "null"), Some(None));
        assert_eq!(text_field(&body, "wrong"), None);
        // `required_field` collapses all three non-answers, which is what `!field` does.
        assert_eq!(required_field(&body, "present"), Some("text"));
        assert_eq!(required_field(&body, "wrong"), None);
        assert_eq!(required_field(&json!({ "a": "" }), "a"), None);
    }
}
