//! The qBittorrent-compatible download proxy: `GET` and `POST /api/qbit/{path}`.
//!
//! A transparent pass-through to the UMT Web API under `/api/v2/…`, so the browser can drive the
//! download client without ever holding its credentials — the session cookie this attaches is
//! minted here and never leaves the process.
//!
//! **Both verbs are admin-only, and the read is admin-only for the same reason the write is.**
//! The proxy carries UMT's own session, so any authenticated caller reaching the GET would read
//! the full queue, every save path and every preference with this service's credentials. `um-api`
//! answers a JSON 403 where the reference redirects, and the admin-network gate applies on top of
//! the role — see `docs/auth-model.md`.
//!
//! ### The `/api/qbt` typo
//!
//! The route is spelled `qbit`, with an `i`. `CLAUDE.md` in the reference records `/api/qbt` (no
//! `i`) as answering **200** with an HTML body, which would look like a garbage success to a
//! client checking only `res.ok`. Measured against the running app it is a **404** with
//! `content-type: text/html`, and route registration does not depend on a session so an
//! authenticated caller gets the same. The useful half of the warning survives — the body is HTML
//! rather than JSON — and the status is not the alarming part. `contracts/openapi.yaml` says both
//! things: the `qbit` tag description has the measured 404, and this path's `x-note` still carries
//! the unconfirmed 200. The tag is the current one.
//!
//! Nothing is registered at `qbt` here either, so it is this service's own 404 — which, unlike
//! the reference's, is not an HTML page.
//!
//! ### What is not shared with `um_clients::download::umt`
//!
//! That client holds the same session logic and is the right home for it, but its request path is
//! private and its public surface is the typed `DownloadClient` trait — which cannot express an
//! arbitrary path, an opaque query string, a multipart body forwarded verbatim, or a binary
//! response. The session handling below is therefore a second copy. Exposing a raw request method
//! on `UmtClient` would remove it; that file belongs to another lane, so it is in the report
//! rather than in this commit.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, RawQuery, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE, COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::Value;
use um_auth::extract::RequireAdmin;

use crate::routes::error;
use crate::state::AppState;

/// How long a session is reused before re-authenticating. Short of UMT's own idle timeout, so a
/// request is never sent with a SID that expires mid-flight.
const SESSION_TTL: Duration = Duration::from_secs(25 * 60);

/// The one GET that must not be decoded as text.
const TORRENT_FILE: &str = "/api/v2/torrentcreator/torrentFile";

/// What a non-multipart POST body is forwarded as. UMT's write endpoints take form encoding.
const FORM_CONTENT_TYPE: &str = "application/x-www-form-urlencoded";

/// Ceiling on a proxied upload. Axum defaults to 2 MiB, which a `.torrent` for a large multi-file
/// release can exceed; the reference inherits Next's much larger limit and so uploads that work
/// there would fail here for no reason a user could act on.
const MAX_UPLOAD_BYTES: usize = 32 * 1024 * 1024;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/qbit/{*path}", get(proxy_get).post(proxy_post))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES))
}

/// Where UMT is and who to be there.
///
/// Read per request rather than held on `AppState`, which is what the reference does — its route
/// reads `process.env` at module scope and its session module does the same — and which keeps the
/// download client out of the shared state of a service that mostly has nothing to do with it.
struct Upstream {
    base_url: String,
    username: String,
    password: String,
}

impl Upstream {
    fn from_env() -> Self {
        Self {
            base_url: std::env::var("UMT_URL")
                .unwrap_or_else(|_| "http://qbittorrent:8080".to_string())
                // Trailing slash removed so every path can start with one without doubling it.
                .trim_end_matches('/')
                .to_string(),
            username: std::env::var("UMT_USERNAME").unwrap_or_else(|_| "admin".to_string()),
            password: std::env::var("UMT_PASSWORD").unwrap_or_default(),
        }
    }
}

struct CachedSession {
    cookie: String,
    obtained: Instant,
}

/// One cached SID per upstream address.
///
/// Process-wide rather than per-request, which is deliberate and is what the reference does too:
/// UMT sessions are not user-scoped, there is one account, and re-authenticating per request
/// would put a login in front of every poll of the downloads page. Keyed by base URL so a test
/// pointing at a mock cannot inherit a production SID, and vice versa.
fn sessions() -> &'static Mutex<HashMap<String, CachedSession>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, CachedSession>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn http() -> &'static reqwest::Client {
    static HTTP: OnceLock<reqwest::Client> = OnceLock::new();
    HTTP.get_or_init(reqwest::Client::new)
}

/// A proxied call that never produced an upstream body. The string is what the caller sees, which
/// is why it names the method and path the way the reference's `Error` message does.
type ProxyResult<T> = Result<T, String>;

/// Pull the session cookie out of a `Set-Cookie` header.
///
/// The whole `NAME=VALUE` pair is kept, not just the value: it is handed straight back as the
/// `Cookie` header, and the name differs between client versions — v5 uses `QBT_SID_<port>` where
/// v4 used `SID`.
fn session_cookie(set_cookie: &str) -> Option<String> {
    set_cookie.split(';').find_map(|part| {
        let candidate = part.trim();
        let (name, value) = candidate.split_once('=')?;
        let versioned = name.starts_with("QBT_SID_")
            && name.len() > "QBT_SID_".len()
            && name["QBT_SID_".len()..].chars().all(|c| c.is_ascii_digit());
        if (versioned || name == "SID") && !value.is_empty() {
            Some(candidate.to_string())
        } else {
            None
        }
    })
}

/// The cached SID for this upstream, if it has not aged out.
fn cached(upstream: &Upstream) -> Option<String> {
    let sessions = sessions().lock().unwrap_or_else(|e| e.into_inner());
    sessions
        .get(&upstream.base_url)
        .filter(|session| session.obtained.elapsed() < SESSION_TTL)
        .map(|session| session.cookie.clone())
}

fn remember(upstream: &Upstream, cookie: &str) {
    sessions().lock().unwrap_or_else(|e| e.into_inner()).insert(
        upstream.base_url.clone(),
        CachedSession {
            cookie: cookie.to_string(),
            obtained: Instant::now(),
        },
    );
}

fn forget(upstream: &Upstream) {
    sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&upstream.base_url);
}

/// Authenticate and return the `NAME=VALUE` cookie pair.
async fn login(upstream: &Upstream) -> ProxyResult<String> {
    let response = http()
        .post(format!("{}/api/v2/auth/login", upstream.base_url))
        .form(&[
            ("username", upstream.username.as_str()),
            ("password", upstream.password.as_str()),
        ])
        .send()
        .await
        .map_err(|err| format!("UMT login failed: {err}"))?;

    let status = response.status();
    let set_cookie = response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect::<Vec<_>>()
        .join("; ");
    if !status.is_success() {
        return Err(format!("UMT login failed: {}", status.as_u16()));
    }

    // Wrong credentials come back as a 200 with the body `Fails.`, not as a 4xx.
    let body = response
        .text()
        .await
        .map_err(|err| format!("UMT login failed: {err}"))?;
    if body.trim() == "Fails." {
        return Err("UMT login failed: invalid credentials".to_string());
    }

    session_cookie(&set_cookie).ok_or_else(|| "UMT login: no SID in response".to_string())
}

/// The cached session, logging in if there is none or it has aged out.
async fn session(upstream: &Upstream) -> ProxyResult<String> {
    if let Some(cookie) = cached(upstream) {
        return Ok(cookie);
    }
    let cookie = login(upstream).await?;
    remember(upstream, &cookie);
    Ok(cookie)
}

/// One upstream request, with no retry.
async fn send(
    upstream: &Upstream,
    method: &str,
    target: &str,
    cookie: &str,
    body: Option<(&str, Bytes)>,
) -> ProxyResult<reqwest::Response> {
    let url = format!("{}{target}", upstream.base_url);
    let mut request = if method == "POST" {
        http().post(url)
    } else {
        http().get(url)
    };
    request = request.header(COOKIE, cookie);
    if let Some((content_type, bytes)) = body {
        // Forwarded verbatim, which for a multipart upload means the boundary parameter travels
        // with it. Rebuilding the form here would invalidate the body it describes.
        request = request
            .header(CONTENT_TYPE, content_type)
            .body(bytes.to_vec());
    }
    request
        .send()
        .await
        .map_err(|err| format!("UMT {method} {target}: {err}"))
}

/// One upstream call, re-authenticating exactly once on a 403.
///
/// A 403 from UMT is an evicted session far more often than a wrong password — it drops them on
/// restart and after its own idle timeout — so the SID is cleared and re-fetched before the call
/// is judged a failure. The response is returned whatever its status; the callers disagree about
/// what a non-2xx means and that disagreement is the reference's.
async fn call(
    upstream: &Upstream,
    method: &str,
    target: &str,
    body: Option<(&str, Bytes)>,
) -> ProxyResult<reqwest::Response> {
    let cookie = session(upstream).await?;
    let response = send(upstream, method, target, &cookie, body.clone()).await?;
    if response.status() != StatusCode::FORBIDDEN {
        return Ok(response);
    }

    forget(upstream);
    let cookie = session(upstream).await?;
    let retry = send(upstream, method, target, &cookie, body).await?;
    if !retry.status().is_success() {
        // A freshly issued SID was rejected too. Drop it, or every subsequent request reuses a
        // known-bad session, gets a 403 and logs in again — a login storm against the client.
        forget(upstream);
    }
    Ok(retry)
}

/// The upstream body as JSON when it says it is JSON, and as a string when it does not.
///
/// UMT's action endpoints answer `Ok.` in plain text rather than JSON, and the proxy re-wraps
/// whatever it got with `NextResponse.json` — so a caller sees the JSON string `"Ok."`. Copied,
/// because the client hooks on the other side parse exactly that.
async fn decode(response: reqwest::Response) -> ProxyResult<Value> {
    let is_json = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("application/json"));
    let text = response
        .text()
        .await
        .map_err(|err| format!("reading the UMT response: {err}"))?;
    if is_json {
        serde_json::from_str(&text).map_err(|err| format!("decoding the UMT response: {err}"))
    } else {
        Ok(Value::String(text))
    }
}

/// The reference's `qbitFetch`: a call, a status check, then a decode.
async fn qbit_fetch(
    upstream: &Upstream,
    method: &str,
    target: &str,
    body: Option<(&str, Bytes)>,
) -> ProxyResult<Value> {
    let response = call(upstream, method, target, body).await?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("UMT {method} {target}: {}", status.as_u16()));
    }
    decode(response).await
}

/// A failed proxy call, as the reference reports it.
///
/// **Always a 500, whatever UMT answered**, on every path but the `.torrent` download below. The
/// contract's `x-note` on this operation says the upstream status is "passed straight through on
/// non-2xx"; it is not — `qbitFetch` throws on a non-2xx and the route's `catch` turns every
/// throw into a 500. Reported rather than fixed: a caller that has been reading `res.status` to
/// tell a 404 from a 409 has never been able to.
fn proxy_error(message: &str) -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, message)
}

async fn proxy_get(
    _admin: RequireAdmin,
    Path(path): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let upstream = Upstream::from_env();
    let endpoint = format!("/api/v2/{path}");
    // Preserved verbatim — `?rid=0`, `?hash=…`, `?filter=…` are all load-bearing upstream.
    let search = query.map(|query| format!("?{query}")).unwrap_or_default();

    if endpoint == TORRENT_FILE {
        return torrent_file(&upstream, &endpoint, &search).await;
    }

    match qbit_fetch(&upstream, "GET", &format!("{endpoint}{search}"), None).await {
        Ok(value) => Json(value).into_response(),
        Err(message) => proxy_error(&message),
    }
}

/// The finished `.torrent` from the async create-torrent API.
///
/// The one path that does not go through [`decode`], and the reason is not cosmetic: that
/// function reads the body as UTF-8 text, and a `.torrent` is bencoded binary that a UTF-8 decode
/// silently mangles into replacement characters. Here the bytes are passed through untouched, and
/// the upstream status is passed through with them.
async fn torrent_file(upstream: &Upstream, endpoint: &str, search: &str) -> Response {
    let response = match call(upstream, "GET", &format!("{endpoint}{search}"), None).await {
        Ok(response) => response,
        Err(message) => return proxy_error(&message),
    };

    let status = response.status();
    if !status.is_success() {
        let status =
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return error(status, &format!("UMT GET {endpoint}: {}", status.as_u16()));
    }

    let content_type = header_or(
        response.headers(),
        &CONTENT_TYPE,
        "application/x-bittorrent",
    );
    let disposition = header_or(response.headers(), &CONTENT_DISPOSITION, "attachment");
    match response.bytes().await {
        Ok(bytes) => (
            [
                (CONTENT_TYPE, content_type),
                (CONTENT_DISPOSITION, disposition),
            ],
            bytes,
        )
            .into_response(),
        Err(err) => proxy_error(&format!("reading the UMT response: {err}")),
    }
}

/// One response header as a string, or a default when it is absent or not text.
fn header_or(
    headers: &reqwest::header::HeaderMap,
    name: &axum::http::HeaderName,
    fallback: &str,
) -> String {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or(fallback)
        .to_string()
}

async fn proxy_post(
    State(state): State<Arc<AppState>>,
    _admin: RequireAdmin,
    Path(path): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // After the admin gate rather than before it, because axum resolves extractors first. The
    // reference checks the origin first; both refuse, neither writes anything, and the session
    // this ordering consults was already resolved by the middleware. Noted in the report.
    if !state.auth.origins.permits(&headers) {
        return error(StatusCode::FORBIDDEN, "Forbidden");
    }

    let upstream = Upstream::from_env();
    let endpoint = format!("/api/v2/{path}");
    let search = query.map(|query| format!("?{query}")).unwrap_or_default();
    let target = format!("{endpoint}{search}");
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();

    if content_type.contains("multipart/form-data") {
        let response = match call(
            &upstream,
            "POST",
            &target,
            Some((content_type.as_str(), body)),
        )
        .await
        {
            Ok(response) => response,
            Err(message) => return proxy_error(&message),
        };
        // The status is deliberately not checked. The reference's multipart branch decodes and
        // returns the body whatever UMT answered, so a rejected torrent upload arrives as a 200
        // carrying UMT's error text — where the same failure on the form-encoded branch below is
        // a 500. Reproduced; the client hook reads the text either way.
        return match decode(response).await {
            Ok(value) => Json(value).into_response(),
            Err(message) => proxy_error(&message),
        };
    }

    match qbit_fetch(&upstream, "POST", &target, Some((FORM_CONTENT_TYPE, body))).await {
        Ok(value) => Json(value).into_response(),
        Err(message) => proxy_error(&message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_v5_session_cookie_is_read_with_its_name() {
        assert_eq!(
            session_cookie("QBT_SID_8080=abc123; path=/; HttpOnly").as_deref(),
            Some("QBT_SID_8080=abc123")
        );
    }

    #[test]
    fn a_v4_session_cookie_is_read_too() {
        assert_eq!(
            session_cookie("SID=abc123; path=/").as_deref(),
            Some("SID=abc123")
        );
    }

    #[test]
    fn an_unrelated_or_empty_cookie_is_not_a_session() {
        assert_eq!(session_cookie("other=abc; path=/"), None);
        assert_eq!(session_cookie("SID=; path=/"), None);
        // `QBT_SID_` has to be followed by a port, or it is somebody else's cookie.
        assert_eq!(session_cookie("QBT_SID_x=abc"), None);
    }
}
