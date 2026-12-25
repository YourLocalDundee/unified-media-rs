//! Resolving the session once per request.
//!
//! This runs ahead of every handler. It reads the session cookie, resolves it, puts the answer in
//! request extensions for the extractors to read, and applies whatever the lifecycle decided
//! about the cookie — a rotated id, or clearing one that no longer resolves — to the response on
//! the way back out.
//!
//! Doing it here rather than in each extractor matters for two reasons. Resolving costs a
//! database round trip, and a handler taking two extractors would otherwise pay it twice. And
//! rotation is a write: run it twice concurrently and the second one operates on an id the first
//! has already replaced.
//!
//! A failure to resolve is **not** a failed request. The database being briefly unavailable makes
//! a caller anonymous, which on a public-by-default surface means they still get the page — just
//! without personalization. Turning that into a 500 would take the whole site down over
//! something only signed-in users would otherwise notice.

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;

use crate::cookie::{self, CookieOptions, SESSION_COOKIE};
use crate::extract::HasAuth;
use crate::session::{self, CookieAction, SESSION_TTL};

/// Resolve the session and apply any cookie change to the response.
pub async fn resolve_session<S: HasAuth + Clone + 'static>(
    State(state): State<S>,
    mut request: Request,
    next: Next,
) -> Response {
    let auth = state.auth();
    let presented = cookie::read(request.headers(), SESSION_COOKIE);
    let now = now_ms();

    let outcome = match session::resolve(&auth.pool, presented.as_deref(), now).await {
        Ok(outcome) => outcome,
        Err(error) => {
            tracing::error!(%error, "could not resolve session; treating the caller as anonymous");
            session::Outcome::default()
        }
    };

    if let Some(data) = outcome.session {
        request.extensions_mut().insert(data);
    }

    let mut response = next.run(request).await;

    // A handler that set the cookie itself has the last word: signing in with a dead cookie, or
    // signing out when a rotation was due, would otherwise be undone by the line after it.
    let handled = cookie::is_set(response.headers(), SESSION_COOKIE);
    if let Some(action) = outcome.cookie.filter(|_| !handled) {
        let options = CookieOptions {
            secure: auth.secure_cookies,
            max_age_secs: SESSION_TTL.as_secs() as i64,
        };
        let header = match action {
            CookieAction::Set(id) => cookie::set(SESSION_COOKIE, &id, options),
            CookieAction::Clear => cookie::clear(SESSION_COOKIE, options),
        };
        cookie::append(response.headers_mut(), header);
    }

    response
}

/// Milliseconds since the epoch, which is what every timestamp in this schema is.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}
