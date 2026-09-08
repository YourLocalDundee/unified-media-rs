//! Watch parties — the REST half.
//!
//! The realtime side is a separate WebSocket server on :3002 and is explicitly not a documented
//! HTTP route, so nothing here touches a socket. What that costs is worth naming rather than
//! leaving implicit: the reference's create and join handlers also seed the socket server's
//! in-memory state, and its delete and last-member-out paths tear it down and fan a `party_ended`
//! frame. Those calls have no counterpart here, so a party created through this service exists
//! durably and has no live state until something builds the socket half. Every durable effect —
//! the party row, the member rows, the checkpoint columns the socket server rehydrates from — is
//! written exactly as the reference writes it, which is what that half will need.
//!
//! Two things in here look like inconsistencies and are copied deliberately:
//!
//! * **A bad body means different things on different routes.** `/api/party` folds unparseable
//!   JSON into `mediaId is required`, where `/api/media/progress` answers `Invalid request`.
//! * **Join codes are case-folded on one route and not the other.** `/api/party/guest-session`
//!   upper-cases the code before looking it up; `/api/party/join` does not, so a lowercase code
//!   that works from an invite link fails from the join box. Reproduced, and reported.
//!
//! Every POST here reads its body with [`parse_body`] rather than axum's `Json` extractor, and
//! the reason is measured rather than stylistic. The reference writes
//! `await req.json().catch(() => null)`, which consults no `Content-Type` and folds every parse
//! failure into the route's own "field is required" answer. Against the running app, a JSON body
//! sent as `text/plain` is parsed and a malformed body with `application/json` answers
//! `400 {"error":"joinCode is required"}`. `Option<Json<T>>` matches neither: it answers 415 for
//! the first and a plain-text 400 for the second, and a non-JSON refusal body is not in the
//! contract.
//!
//! **Where [`parse_body`] stops matching `req.json()` is a well-formed body carrying the wrong
//! type in a field**, and that is a departure rather than an oversight. Deserializing into a typed
//! struct fails on `{"joinCode": 5}` where the reference happily carries the number forward, so:
//!
//! * `POST /api/party` with `{"mediaId": 5}` answers `400 mediaId is required` here and
//!   `400 Media item not found` there — same refusal, different sentence.
//! * `POST /api/party/join` with `{"joinCode": 5}` answers `400 joinCode or partyId is required`
//!   here and `404 Party not found or already ended` there.
//! * `POST /api/party/guest-session` with `{"joinCode": 5}` answers `400 joinCode is required`
//!   here and **500** there — measured, not inferred: the route reaches `body.joinCode
//!   .toUpperCase()` on a number and throws. Refusing an input the reference cannot survive is
//!   the same resolution `routes/watch.rs` records for a non-numeric `positionTicks`.
//!
//! Every one of these is a refusal in both services and none of them writes a row, so the typed
//! structs are kept.
//!
//! ## The order the four mutating routes refuse in
//!
//! `verifyOrigin()` sits above `requireAuth()` in the reference, so a cross-origin request is
//! refused before it has established whether the browser it came from was signed in. Measured:
//!
//! ```text
//! POST /unified/api/party/join, Origin: https://evil.example, no cookie -> 403 Forbidden
//! POST /unified/api/party/join, no Origin, no cookie                    -> 307 (redirect to /)
//! ```
//!
//! Taking [`RequireUser`] as an extractor puts the session check first, because an extractor
//! rejection runs before the handler body ever does — which answers 401 to the first of those and
//! tells a cross-origin probe whether the browser holds a session. So `create`, `join`, `end` and
//! `leave` take [`MaybeSession`] and run [`mutating_session`] by hand instead. `detail` is a GET
//! the reference does not guard with `verifyOrigin()` at all, so it keeps the extractor and adds
//! only the password-change half; `guest_session` is public and has no session to check.
//!
//! [`mutating_session`] also brings the other half of `requireAuth()`, which these routes were
//! missing entirely: a session owing a password change is funnelled to `/change-password` there
//! and so can open, join, end or leave nothing. The preamble is `routes/account`'s rather than a
//! third copy of it — the same one `routes/watch.rs` uses, for the same reason.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::header::HOST;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use um_auth::cookie::{self, CookieOptions, SESSION_COOKIE};
use um_auth::extract::{MaybeSession, RequireUser};
use um_auth::middleware::now_ms;
use um_auth::rate_limit::Decision;
use um_auth::{client_ip, device_name};

use crate::routes::account::{mutating_session, Refusal};
use crate::routes::{error, server_error};
use crate::state::AppState;

/// Parties one user may open per window.
const CREATE_LIMIT: u32 = 10;
/// Joins one user may attempt per window.
const JOIN_LIMIT: u32 = 30;
/// Failed lookups one user may make per window, counted separately so that brute-forcing the
/// 36^6 join-code space is throttled without spending a legitimate joiner's allowance.
const JOIN_FAILURE_LIMIT: u32 = 10;
/// One hour, for all three of the above.
const PARTY_WINDOW_MS: i64 = 60 * 60 * 1000;

/// Guest sessions one address may mint per window, and the window.
const GUEST_LIMIT: u32 = 10;
const GUEST_WINDOW_MS: i64 = 15 * 60 * 1000;
/// Eight hours, against a normal session's thirty days. A guest is here for one film.
const GUEST_SESSION_TTL_MS: i64 = 8 * 60 * 60 * 1000;
/// Longest nickname a guest may choose, in characters.
const MAX_DISPLAY_NAME: usize = 32;
/// The random suffix on a guest's opaque username.
const GUEST_SUFFIX_LEN: usize = 12;

const JOIN_CODE_LEN: usize = 6;
/// Attempts at a unique join code before giving up. Twenty at 36^6 is not a real ceiling; it is
/// there so a broken uniqueness check fails loudly instead of looping.
const MAX_JOIN_CODE_ATTEMPTS: usize = 20;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/party", post(create))
        .route("/api/party/guest-session", post(guest_session))
        .route("/api/party/join", post(join))
        .route("/api/party/{party_id}", get(detail).delete(end))
        .route("/api/party/{party_id}/leave", post(leave))
}

/// The 429 every rate-limited route here sends, with the `Retry-After` a caller needs.
///
/// Floored at one second: `Retry-After: 0` reads as "retry immediately", which is the opposite of
/// what a 429 means.
fn rate_limited(decision: Decision, message: &str) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(
            "retry-after",
            (decision.retry_after_ms / 1000).max(1).to_string(),
        )],
        Json(json!({ "error": message })),
    )
        .into_response()
}

/// A request body as `T`, or `None` for anything that does not parse as one.
///
/// `Content-Type` is deliberately not consulted, and neither is the difference between an absent
/// body, a malformed one and a well-formed one carrying the wrong fields. All four reach the same
/// place in the reference — the route's own missing-field message — and the caller has the same
/// thing wrong with it in every case. See the module header.
fn parse_body<T: DeserializeOwned>(body: &Bytes) -> Option<T> {
    serde_json::from_slice(body).ok()
}

/// Characters a join code is drawn from: unambiguous to read aloud is not the criterion, matching
/// the reference's invite-code alphabet is.
const CODE_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// A fresh six-character join code.
///
/// Drawn from `um_auth::session::make_id`, which is the CSPRNG this service already depends on —
/// `rand` is not in `um-api`'s dependency list, and that file belongs to another lane. Its
/// characters are uniform over a 62-character alphabet, so keeping only the 36 that appear in
/// `CODE_ALPHABET` leaves each of those equally likely: rejection sampling, not a biased fold of
/// lowercase onto uppercase.
fn make_join_code() -> String {
    let mut code = String::with_capacity(JOIN_CODE_LEN);
    while code.len() < JOIN_CODE_LEN {
        for byte in um_auth::session::make_id().bytes() {
            if CODE_ALPHABET.contains(&byte) {
                code.push(byte as char);
                if code.len() == JOIN_CODE_LEN {
                    break;
                }
            }
        }
    }
    code
}

/// Where a one-tap join link points.
///
/// `NEXT_PUBLIC_APP_URL` first, because it is the canonical name the deployment is reachable at
/// and the only one a link mailed or pasted elsewhere can use; the request's own origin is the
/// fallback for a dev server that has not configured one. A trailing slash is trimmed, which the
/// reference does not do — `${base}/play/…` against a configured `https://host/` yields a double
/// slash there.
fn base_url(headers: &HeaderMap) -> String {
    invite_base(
        std::env::var("NEXT_PUBLIC_APP_URL").ok().as_deref(),
        headers,
    )
}

/// The decision behind [`base_url`], with the configured value handed in.
///
/// Split so it can be tested without writing to the process environment — cargo runs tests in
/// threads, and another module's test reading a different variable at the same moment would be a
/// race on the environment block rather than on anything either test owns.
fn invite_base(configured: Option<&str>, headers: &HeaderMap) -> String {
    if let Some(configured) = configured {
        let trimmed = configured.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("http");
    let host = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("localhost");
    format!("{scheme}://{host}")
}

/// Append to the audit trail. Never fails a request.
async fn audit(
    state: &AppState,
    event: &str,
    details: serde_json::Value,
    session: &um_auth::session::SessionData,
    now: i64,
) {
    if let Err(err) = um_db::writes::auth::record_audit_event(
        &state.pool,
        event,
        &details.to_string(),
        Some(&session.user_id),
        Some(&session.username),
        None,
        now,
    )
    .await
    {
        tracing::warn!(error = %err, event, "could not write audit event");
    }
}

// ── create ────────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
pub struct CreateBody {
    #[serde(rename = "mediaId")]
    media_id: Option<String>,
}

/// Open a party on one playable item. The caller becomes its host.
///
/// A series or season container is refused: those rows carry no `file_path`, so there is nothing
/// for a party to watch in sync. That is the same data-model rule the player enforces, arriving
/// here as a 400 rather than a broken session.
async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    let now = now_ms();
    let limit = state.rate_limiter.check(
        &format!("party-create:{}", session.user_id),
        CREATE_LIMIT,
        PARTY_WINDOW_MS,
        now,
    );
    if !limit.allowed {
        return rate_limited(limit, "Too many parties created. Try again later.");
    }

    // An unparseable body is not distinguished from a missing field on this route. The reference
    // swallows the parse error into `null` and then reports the field, and a caller sending
    // neither has the same thing wrong with it either way.
    let media_id = parse_body::<CreateBody>(&body)
        .and_then(|body| body.media_id)
        .filter(|id| !id.is_empty());
    let Some(media_id) = media_id else {
        return error(StatusCode::BAD_REQUEST, "mediaId is required");
    };

    match um_db::queries::watch::playable(&state.pool, &media_id).await {
        Ok(Some(true)) => {}
        Ok(Some(false)) => {
            return error(
                StatusCode::BAD_REQUEST,
                "This item is not directly playable",
            )
        }
        Ok(None) => return error(StatusCode::BAD_REQUEST, "Media item not found"),
        Err(err) => return server_error("checking a party's media item", err),
    }

    let party_id = um_auth::session::make_id();
    let join_code = match unique_join_code(&state).await {
        Ok(Some(code)) => code,
        Ok(None) => {
            tracing::error!(
                attempts = MAX_JOIN_CODE_ATTEMPTS,
                "could not generate a unique join code"
            );
            return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error");
        }
        Err(err) => return server_error("checking join code uniqueness", err),
    };

    if let Err(err) = um_db::writes::watch::create_party(
        &state.pool,
        &party_id,
        &join_code,
        &session.user_id,
        &media_id,
        now,
    )
    .await
    {
        return server_error("creating a watch party", err);
    }

    audit(
        &state,
        "party_created",
        json!({ "partyId": party_id, "mediaId": media_id, "joinCode": join_code }),
        &session,
        now,
    )
    .await;

    let join_url = format!("{}/play/{media_id}?party={join_code}", base_url(&headers));
    (
        StatusCode::CREATED,
        Json(json!({ "partyId": party_id, "joinCode": join_code, "joinUrl": join_url })),
    )
        .into_response()
}

/// A join code no party is using, or `None` after too many collisions.
async fn unique_join_code(state: &AppState) -> Result<Option<String>, um_db::DbError> {
    for _ in 0..MAX_JOIN_CODE_ATTEMPTS {
        let candidate = make_join_code();
        if !um_db::queries::watch::join_code_taken(&state.pool, &candidate).await? {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

// ── guest session ─────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
pub struct GuestBody {
    #[serde(rename = "joinCode")]
    join_code: Option<String>,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
}

/// Mint a throwaway account and an eight-hour session, and seat it in a party.
///
/// This is the one public account-creation path in the service, and it is public on purpose: it
/// exists so someone following an invite link can watch along without holding an account. What
/// keeps that from being an open registration endpoint is the shape of what it creates — an empty
/// `password_hash`, which nothing verifies against, an opaque `guest_…` username, `is_guest = 1`,
/// and a session that expires in eight hours rather than thirty days — plus a valid, *active*
/// join code being required before any row is written.
///
/// The CSRF origin check runs even though the caller has no session yet, and it runs first, for
/// the same reason it does on sign-in: a cross-origin attempt should not spend another caller's
/// rate-limit allowance.
async fn guest_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state.auth.origins.permits(&headers) {
        return error(StatusCode::FORBIDDEN, "Forbidden");
    }

    let ip = client_ip(&headers, &state.auth.proxy);
    let now = now_ms();
    let limit = state.rate_limiter.check(
        &format!("guest-join:{ip}"),
        GUEST_LIMIT,
        GUEST_WINDOW_MS,
        now,
    );
    if !limit.allowed {
        return rate_limited(limit, "Too many attempts. Try again later.");
    }

    let body = parse_body::<GuestBody>(&body).unwrap_or_default();
    let Some(join_code) = body.join_code.filter(|code| !code.is_empty()) else {
        return error(StatusCode::BAD_REQUEST, "joinCode is required");
    };

    // Case-folded here, and not on `/api/party/join`. Copied, not reconciled.
    let party =
        match um_db::queries::watch::active_party_by_code(&state.pool, &join_code.to_uppercase())
            .await
        {
            Ok(Some(party)) => party,
            Ok(None) => {
                return error(StatusCode::NOT_FOUND, "Party not found or already ended");
            }
            Err(err) => return server_error("looking up a party by code", err),
        };

    // Trim, truncate, and only then fall back — so a nickname of nothing but spaces is "Guest"
    // rather than empty. Truncation is by character where the reference counts UTF-16 units, so a
    // name of 32 emoji survives here and is halved there.
    let display_name = body.display_name.unwrap_or_default();
    let display_name: String = display_name.trim().chars().take(MAX_DISPLAY_NAME).collect();
    let display_name = if display_name.is_empty() {
        "Guest".to_string()
    } else {
        display_name
    };

    let user_id = um_auth::session::make_id();
    let username = format!(
        "guest_{}",
        um_auth::session::make_id()
            .chars()
            .take(GUEST_SUFFIX_LEN)
            .collect::<String>()
    );
    if let Err(err) = um_db::writes::watch::create_guest_user(
        &state.pool,
        &user_id,
        &username,
        &display_name,
        now,
    )
    .await
    {
        return server_error("creating a guest account", err);
    }

    // Inserted directly rather than through `um_auth::session::create`, which mints the standard
    // thirty-day session. Everything else the sessions table wants is filled in, so a guest row is
    // not a hole in the sessions list.
    let user_agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|value| value.to_str().ok());
    let session_id = um_auth::session::make_id();
    if let Err(err) = um_db::writes::sessions::insert(
        &state.pool,
        &session_id,
        &user_id,
        Some(&ip),
        user_agent,
        &device_name::from_user_agent(user_agent),
        now,
        now + GUEST_SESSION_TTL_MS,
    )
    .await
    {
        return server_error("creating a guest session", err);
    }

    if let Err(err) =
        um_db::writes::watch::upsert_member(&state.pool, &party.id, &user_id, now).await
    {
        return server_error("seating a guest in a party", err);
    }

    let mut response = (
        StatusCode::OK,
        Json(json!({
            "mediaId": party.media_id,
            "partyId": party.id,
            "joinCode": party.join_code,
        })),
    )
        .into_response();
    cookie::append(
        response.headers_mut(),
        cookie::set(
            SESSION_COOKIE,
            &session_id,
            CookieOptions {
                secure: state.auth.secure_cookies,
                max_age_secs: GUEST_SESSION_TTL_MS / 1000,
            },
        ),
    );
    response
}

// ── join ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
pub struct JoinBody {
    #[serde(rename = "joinCode")]
    join_code: Option<String>,
    #[serde(rename = "partyId")]
    party_id: Option<String>,
}

/// Join an active party, by code or by id. Idempotent.
///
/// A failed lookup is counted against its own bucket. Without that, the only way to throttle a
/// scan of the code space would be to throttle joining, and a party of eight people all joining
/// at once looks exactly like the start of a scan.
///
/// **No case folding**, unlike `/api/party/guest-session`. A code is stored uppercase, so a
/// lowercase one entered by hand answers 404 here and works from an invite link. Reproduced.
async fn join(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    let now = now_ms();
    let limit = state.rate_limiter.check(
        &format!("party-join:{}", session.user_id),
        JOIN_LIMIT,
        PARTY_WINDOW_MS,
        now,
    );
    if !limit.allowed {
        return rate_limited(limit, "Too many join attempts. Try again later.");
    }

    let body = parse_body::<JoinBody>(&body).unwrap_or_default();
    let join_code = body.join_code.filter(|code| !code.is_empty());
    let party_id = body.party_id.filter(|id| !id.is_empty());
    if join_code.is_none() && party_id.is_none() {
        return error(StatusCode::BAD_REQUEST, "joinCode or partyId is required");
    }

    // `joinCode` wins when both are present, which is the reference's ternary.
    let found = match &join_code {
        Some(code) => um_db::queries::watch::active_party_by_code(&state.pool, code).await,
        None => {
            um_db::queries::watch::active_party_by_id(
                &state.pool,
                party_id.as_deref().unwrap_or_default(),
            )
            .await
        }
    };
    let party = match found {
        Ok(Some(party)) => party,
        Ok(None) => {
            let failures = state.rate_limiter.check(
                &format!("party-join-fail:{}", session.user_id),
                JOIN_FAILURE_LIMIT,
                PARTY_WINDOW_MS,
                now,
            );
            if !failures.allowed {
                return rate_limited(failures, "Too many failed join attempts. Try again later.");
            }
            return error(StatusCode::NOT_FOUND, "Party not found or already ended");
        }
        Err(err) => return server_error("looking up a party", err),
    };

    if let Err(err) =
        um_db::writes::watch::upsert_member(&state.pool, &party.id, &session.user_id, now).await
    {
        return server_error("joining a watch party", err);
    }

    Json(json!({
        "partyId": party.id,
        "mediaId": party.media_id,
        "joinCode": party.join_code,
    }))
    .into_response()
}

// ── detail, end, leave ────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
struct MemberView {
    #[serde(rename = "userId")]
    user_id: String,
    #[serde(rename = "displayName")]
    display_name: String,
    #[serde(rename = "isHost")]
    is_host: bool,
}

#[derive(Debug, Serialize)]
struct PartyDetail {
    id: String,
    #[serde(rename = "joinCode")]
    join_code: String,
    #[serde(rename = "mediaId")]
    media_id: String,
    #[serde(rename = "hostUserId")]
    host_user_id: String,
    status: String,
    members: Vec<MemberView>,
}

/// A party and who is in it. Members only.
///
/// **A non-member gets the same 404 as a party that does not exist**, and that is the point
/// rather than an oversight: a 403 would confirm that a guessed party id is real, which is the
/// one thing an outsider could learn from this route. Membership is re-read here and never
/// inferred from having been given the id.
async fn detail(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
    Path(party_id): Path<String>,
) -> Response {
    // The extractor is kept here, and only here, because this is the one route of the five the
    // reference does not put `verifyOrigin()` above: adding an origin check would refuse a
    // cross-origin read it serves. `requireAuth()`'s password-change half still applies, so it is
    // spelled out rather than inherited, exactly as `account::history` does for the same shape.
    if session.force_pw_change {
        return Refusal::PasswordChange.into_response();
    }

    let not_found = || error(StatusCode::NOT_FOUND, "Party not found or already ended");

    let party = match um_db::queries::watch::active_party_by_id(&state.pool, &party_id).await {
        Ok(Some(party)) => party,
        Ok(None) => return not_found(),
        Err(err) => return server_error("reading a watch party", err),
    };
    match um_db::queries::watch::is_active_member(&state.pool, &party_id, &session.user_id).await {
        Ok(true) => {}
        Ok(false) => return not_found(),
        Err(err) => return server_error("checking party membership", err),
    }

    let members = match um_db::queries::watch::members(&state.pool, &party_id).await {
        Ok(members) => members,
        Err(err) => return server_error("listing party members", err),
    };

    Json(PartyDetail {
        id: party.id,
        join_code: party.join_code,
        media_id: party.media_id,
        host_user_id: party.host_user_id,
        status: party.status,
        members: members
            .into_iter()
            .map(|member| MemberView {
                user_id: member.user_id,
                display_name: member.display_name,
                is_host: member.is_host == 1,
            })
            .collect(),
    })
    .into_response()
}

/// End a party for everyone. Host only.
///
/// The host is resolved from the row directly rather than through the membership check, so a
/// party that has already ended still answers 403 to someone who is not its host instead of
/// leaking that it exists by answering 404 only to them. Not admin-gated: hosting is an ordinary
/// user's power over their own party, and admin has nothing to do with it.
async fn end(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(party_id): Path<String>,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    let host = match um_db::queries::watch::party_host(&state.pool, &party_id).await {
        Ok(Some(host)) => host,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Party not found"),
        Err(err) => return server_error("reading a watch party's host", err),
    };
    if host != session.user_id {
        return error(StatusCode::FORBIDDEN, "Only the host can end the party");
    }

    if let Err(err) = um_db::writes::watch::end_party(&state.pool, &party_id, now_ms()).await {
        return server_error("ending a watch party", err);
    }
    Json(json!({ "ok": true })).into_response()
}

/// Leave a party.
///
/// The host leaving does not end it — only an empty party ends, and that decision is taken inside
/// one transaction with the leave itself so a concurrent join cannot lose the race.
///
/// There is no existence or membership check, and there is none in the reference either: leaving
/// a party that does not exist, or one the caller was never in, is `200 {"ok":true}`. Nothing is
/// disclosed by that and nothing is written.
async fn leave(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(party_id): Path<String>,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    match um_db::writes::watch::leave_and_maybe_end(
        &state.pool,
        &party_id,
        &session.user_id,
        now_ms(),
    )
    .await
    {
        // The socket teardown the reference does on `ended` has no counterpart here; see the
        // module header.
        Ok(_ended) => Json(json!({ "ok": true })).into_response(),
        Err(err) => server_error("leaving a watch party", err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_join_code_is_six_characters_from_the_shared_alphabet() {
        // Rejection sampling over `make_id`'s 62-character alphabet, so a short run is enough to
        // catch a fold of lowercase onto uppercase or a truncation to the wrong length.
        for _ in 0..200 {
            let code = make_join_code();
            assert_eq!(code.chars().count(), JOIN_CODE_LEN, "{code}");
            assert!(
                code.bytes().all(|b| CODE_ALPHABET.contains(&b)),
                "{code} is outside the invite-code alphabet"
            );
        }
    }

    #[test]
    fn join_codes_are_not_all_the_same_code() {
        // A generator stuck on one value would satisfy every assertion above.
        let first = make_join_code();
        assert!((0..50).any(|_| make_join_code() != first));
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).expect("header name"),
                value.parse().expect("header value"),
            );
        }
        map
    }

    #[test]
    fn a_configured_origin_wins_over_the_request() {
        // It is the name a link mailed or pasted elsewhere has to use, and the only one that
        // survives leaving the network the request came in on.
        let host = headers(&[("host", "10.0.0.5:3001")]);
        assert_eq!(
            invite_base(Some("https://app.example.dev"), &host),
            "https://app.example.dev"
        );

        // A trailing slash is trimmed, which the reference does not do — `${base}/play/…` on a
        // configured `https://host/` yields `https://host//play/…` there.
        assert_eq!(
            invite_base(Some("https://app.example.dev/"), &HeaderMap::new()),
            "https://app.example.dev"
        );
    }

    #[test]
    fn without_one_the_link_is_built_from_the_request() {
        // Unset and set-to-blank both fall through, so a half-configured deployment produces a
        // usable link rather than one beginning `/play/`.
        let host = headers(&[("host", "10.0.0.5:3001")]);
        for configured in [None, Some("   ")] {
            assert_eq!(invite_base(configured, &host), "http://10.0.0.5:3001");
        }

        // Behind a proxy the scheme comes from the first hop in `X-Forwarded-Proto`.
        assert_eq!(
            invite_base(
                None,
                &headers(&[
                    ("host", "app.example.dev"),
                    ("x-forwarded-proto", "https, http"),
                ])
            ),
            "https://app.example.dev"
        );

        // Nothing to go on at all still yields a URL rather than an empty string.
        assert_eq!(invite_base(None, &HeaderMap::new()), "http://localhost");
    }
}
