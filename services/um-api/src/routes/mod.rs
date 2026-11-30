//! Route groups, one module per group in `contracts/openapi.yaml`.

pub mod account;
pub mod admin;
pub mod auth;
pub mod automation;
pub mod books;
pub mod browse;
pub mod grab;
pub mod indexers;
pub mod jobs;
pub mod library;
pub mod media;
pub mod media_subtitles;
pub mod party;
pub mod playback;
pub mod profiles;
pub mod push;
pub mod qbit;
pub mod requests;
pub mod search;
pub mod season;
pub mod subtitles;
pub mod tmdb;
pub mod torrent_search;
pub mod watch;

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use um_auth::client_ip;
use um_auth::extract::{AuthError, MaybeSession};
use um_auth::session::SessionData;

use crate::state::AppState;

/// The `{ "error": … }` body every refusal in the contract uses.
pub(crate) fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// A failed read, logged here and reported as a bare 500.
///
/// The message is deliberately not the error: a SQL string or a TMDB URL with a token in it must
/// not leave the process, and the caller can do nothing with either.
pub(crate) fn server_error(context: &str, err: impl std::fmt::Display) -> Response {
    tracing::error!(error = %err, "{context}");
    error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
}

/// `verifyOrigin()` then `requireAdmin()`, in that order. `None` means the request may proceed.
///
/// Spelled out rather than taken as a `RequireAdmin` extractor, because an extractor rejection
/// runs before the handler body: a cross-origin request carrying no session answered 401 where
/// the reference answers 403, which tells a cross-origin probe whether the browser it came from
/// was signed in. That is the same trap [`account::mutating_session`] closes for the user-gated
/// writes.
///
/// The three checks below are `RequireAdmin`'s own, in its order. It lived in `routes/qbit.rs`
/// until the profile routes needed it too; its note there said the right home is beside the
/// extractor in `um-auth`, and that is still true — this is one module closer, not the
/// destination.
pub(crate) fn admin_refusal(
    state: &AppState,
    headers: &HeaderMap,
    session: MaybeSession,
) -> Option<AuthError> {
    if !state.auth.origins.permits(headers) {
        return Some(AuthError::Forbidden);
    }
    let Some(session) = session.0 else {
        return Some(AuthError::Unauthenticated);
    };
    if !session.is_admin() {
        return Some(AuthError::Forbidden);
    }
    // Per request, not once at sign-in: a session minted on the tailnet must stop working the
    // moment the cookie travels off it.
    let ip = client_ip(headers, &state.auth.proxy);
    if !state.auth.admin_network.allows(&ip) {
        tracing::warn!(%ip, user = %session.username, "admin request from a disallowed network");
        return Some(AuthError::Forbidden);
    }
    None
}

/// What an admin route's rate limit is made of: a bucket, a ceiling, a window, and what the
/// refusal says.
///
/// Named as a struct rather than passed as four arguments because the values differ per route and
/// a bare `("admin-users", 30, 600_000, "…")` at a call site says nothing about which is which.
pub(crate) struct AdminLimit {
    /// The bucket name. The acting admin's id is appended to it, never the address.
    pub bucket: &'static str,
    pub limit: u32,
    pub window_ms: i64,
    /// The `{ "error": … }` body of the 429, which the reference varies per route.
    pub message: &'static str,
}

/// `verifyOrigin()`, `requireAdmin()`, then the acting admin's rate limit.
///
/// The limit is keyed on **who is acting, not where from**: an admin behind a shared address must
/// not be throttled by a colleague's work, and an admin is trusted enough that the ceiling is a
/// runaway-script guard rather than an abuse one.
///
/// The refusal is boxed because `clippy::result_large_err` rejects an `axum::Response` in an
/// error position — the same lint [`account::Refusal`] is a one-byte enum for. There is no small
/// enum to return here, since the rate-limited answer carries a `Retry-After` computed per call.
pub(crate) fn admin_gate(
    state: &AppState,
    headers: &HeaderMap,
    session: MaybeSession,
    limit: &AdminLimit,
) -> Result<SessionData, Box<Response>> {
    // The session is read before the gate so the key can name the admin; `admin_refusal` consumes
    // it, so it is cloned out first.
    let identity = session.0.clone();
    if let Some(refusal) = admin_refusal(state, headers, session) {
        return Err(Box::new(refusal.into_response()));
    }
    let session = identity.expect("admin_refusal accepted a request with no session");

    let decision = state.rate_limiter.check(
        &format!("{}:{}", limit.bucket, session.user_id),
        limit.limit,
        limit.window_ms,
        um_auth::middleware::now_ms(),
    );
    if !decision.allowed {
        return Err(Box::new(
            (
                StatusCode::TOO_MANY_REQUESTS,
                [(
                    "retry-after",
                    (decision.retry_after_ms / 1000).max(1).to_string(),
                )],
                Json(json!({ "error": limit.message })),
            )
                .into_response(),
        ));
    }
    Ok(session)
}

/// Query-parameter coercion, matching what the old app's `Number()` and `parseInt()` do to a
/// query string.
///
/// The two disagree in ways these routes depend on, so which one a route uses is copied from the
/// reference rather than chosen. `Number('')` is `0` and `parseInt('')` is `NaN`; `Number('12abc')`
/// is `NaN` and `parseInt('12abc')` is `12`. `/api/media/items` clamps with `Number`, and
/// `/api/media/items/{id}/similar` clamps the same-looking parameter with `parseInt`.
///
/// Both return `f64` rather than an integer so `NaN` survives to the caller, which is what the
/// reference's `Number.isFinite` guards actually test.
pub(crate) mod params {
    /// `Number(text)`.
    ///
    /// An empty or all-whitespace string is `0`, not an error — that is the JavaScript rule, and
    /// `?limit=` reaching a route as `Some("")` makes it reachable.
    pub fn js_number(text: &str) -> f64 {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return 0.0;
        }
        // Rust's parser accepts `inf`/`nan`, which `Number()` rejects — but both paths end at a
        // non-finite value, and every caller here treats non-finite as "use the default", so the
        // two agree on the answer.
        trimmed.parse::<f64>().unwrap_or(f64::NAN)
    }

    /// `parseInt(text, 10)` — a leading sign, then digits, then stop.
    pub fn js_parse_int(text: &str) -> f64 {
        let mut chars = text.trim_start().chars().peekable();
        let mut digits = String::new();
        if matches!(chars.peek(), Some('+' | '-')) {
            digits.push(chars.next().expect("peeked"));
        }
        while chars.peek().is_some_and(char::is_ascii_digit) {
            digits.push(chars.next().expect("peeked"));
        }
        if digits.is_empty() || !digits.ends_with(|c: char| c.is_ascii_digit()) {
            return f64::NAN;
        }
        digits.parse::<f64>().unwrap_or(f64::NAN)
    }

    /// Clamp a coerced parameter into range, or fall back when it is not a number.
    ///
    /// **Truncating is a departure**, and a deliberate one. The reference clamps but never rounds,
    /// so `?limit=1.5` arrives at SQLite as a float and better-sqlite3 throws — a 500 on a request
    /// the clamp was added to make safe (its own comment says the clamp exists so bad parameters
    /// "can't reach LIMIT and 500"). Truncating finishes the job that comment describes.
    pub fn clamp_or(value: f64, min: i64, max: i64, fallback: i64) -> i64 {
        if value.is_finite() {
            value.clamp(min as f64, max as f64) as i64
        } else {
            fallback
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn number_reads_an_empty_string_as_zero() {
            assert_eq!(js_number(""), 0.0);
            assert_eq!(js_number("   "), 0.0);
            assert_eq!(js_number("42"), 42.0);
            assert_eq!(js_number(" 42 "), 42.0);
            assert_eq!(js_number("1.5"), 1.5);
        }

        #[test]
        fn number_rejects_trailing_junk_where_parse_int_accepts_it() {
            assert!(js_number("12abc").is_nan());
            assert_eq!(js_parse_int("12abc"), 12.0);
        }

        #[test]
        fn parse_int_reads_an_empty_string_as_not_a_number() {
            assert!(js_parse_int("").is_nan());
            assert!(js_parse_int("abc").is_nan());
            assert!(js_parse_int("-").is_nan());
            assert_eq!(js_parse_int("-5"), -5.0);
        }

        #[test]
        fn clamping_falls_back_only_for_a_non_number() {
            assert_eq!(clamp_or(500.0, 1, 200, 50), 200);
            assert_eq!(clamp_or(0.0, 1, 200, 50), 1);
            assert_eq!(clamp_or(f64::NAN, 1, 200, 50), 50);
            // The departure: a fraction is truncated rather than reaching SQLite and throwing.
            assert_eq!(clamp_or(1.5, 1, 200, 50), 1);
        }
    }
}

/// An hourly ceiling on one key: `None` to proceed, or the 429 to answer.
pub(crate) fn hourly_limit(
    state: &AppState,
    key: &str,
    limit: u32,
    message: &str,
) -> Option<Response> {
    let decision =
        state
            .rate_limiter
            .check(key, limit, 60 * 60 * 1000, um_auth::middleware::now_ms());
    (!decision.allowed).then(|| account::rate_limited(decision, message))
}
