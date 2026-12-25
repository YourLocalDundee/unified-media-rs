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
//! The `POST` refuses in the reference's order — `verifyOrigin()` above `requireAdmin()` — which
//! is why it takes [`MaybeSession`] and calls `routes::admin_refusal` rather than taking the
//! [`RequireAdmin`] extractor. The `GET` has no `verifyOrigin()` to be above and keeps the
//! extractor. See `routes::admin_refusal` for what the order buys.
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
//! ### The path a request may address
//!
//! The one dangerous move a proxy makes is building an upstream URL out of a caller's string.
//! `format!("{base}/api/v2/{path}")` handed to a URL parser resolves `..` segments before the
//! request goes out, so `/api/qbit/%2e%2e%2f%2e%2e%2fadmin` addresses `{base}/admin` and has left
//! the API namespace entirely. That is not hypothetical here: with the paste in place, the
//! integration test for this pointed the proxy at a mock and got the mock's answer for `/admin`.
//!
//! The reference looks to have the same hole, and what was measured of it is worth separating
//! from what was not. Measured: `/api/qbit/%2e%2e%2f%2e%2e%2fadmin` reaches its route handler on
//! the running app, where a raw `../` does not — the Next server collapses one before routing and
//! leaves the percent-encoded form alone. Not measured, because the route is admin-gated and
//! those credentials are not available from here: what it does after that. Its own source joins
//! the decoded segments into `../../admin` and hands the result to `fetch()`, which resolves URLs
//! by the same rules the `url` crate does.
//!
//! `%3F` in a segment is the same shape from the other end: it decodes to a `?` and appends a
//! query parameter the caller never put in the query string.
//!
//! Closed here the way `um-media` closed it for HLS, by construction rather than by a check.
//! `ApiPath` can only be built by parsing, its parser is an allowlist that admits no separator,
//! dot, percent or question mark, and `ApiPath::endpoint` is the only way to get a string back
//! out. No code path pastes a piece of a request onto the base URL, so the traversal is not
//! blocked — it cannot be written. A path that does not parse is a 400, where the reference
//! forwards it and reports whatever UMT made of it; that is a departure, and it is in the report.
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
use um_auth::extract::{MaybeSession, RequireAdmin};

use crate::links::{Expired, Links};
use crate::routes::{admin_refusal, error};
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

/// Longest one path segment may be. UMT's longest is `setPreferences`, at fourteen.
const MAX_SEGMENT_LEN: usize = 64;
/// How many segments a UMT endpoint may have. Every one of them is two — `torrents/info`,
/// `app/preferences`, `sync/maindata` — so this is slack, not a limit anything runs into.
const MAX_SEGMENTS: usize = 8;

/// A path under UMT's `/api/v2/`, in a form that cannot name anything else.
///
/// Built only by [`ApiPath::parse`], whose allowlist is letters, digits, `-` and `_` per segment.
/// No dot, so `..` is not expressible; no separator or percent, so no segment can smuggle one in;
/// no `?` or `#`, so a segment cannot reach the query. See the module header for why that is the
/// design rather than a check.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ApiPath(String);

impl ApiPath {
    /// Parse the wildcard capture. `None` for anything that is not a plain sequence of segments.
    ///
    /// The capture arrives percent-decoded, so this sees `../..` where the request said
    /// `%2e%2e%2f%2e%2e` and refuses both the same way.
    fn parse(raw: &str) -> Option<Self> {
        let mut segments = Vec::new();
        for segment in raw.split('/') {
            if segment.is_empty() || segment.len() > MAX_SEGMENT_LEN {
                return None;
            }
            if !segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return None;
            }
            segments.push(segment);
            if segments.len() > MAX_SEGMENTS {
                return None;
            }
        }
        if segments.is_empty() {
            return None;
        }
        Some(Self(segments.join("/")))
    }

    /// The upstream path, always under `/api/v2/`.
    fn endpoint(&self) -> String {
        format!("/api/v2/{}", self.0)
    }
}

/// What a path that is not a UMT endpoint gets.
///
/// The reference has no equivalent — it forwards whatever it was given and reports UMT's answer,
/// which for a traversal is UMT's answer to a *different* endpoint. A 400 here says the request
/// was malformed rather than inventing an upstream failure that did not happen.
fn not_an_api_path() -> Response {
    error(StatusCode::BAD_REQUEST, "Not a UMT API path")
}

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
    let Some(path) = ApiPath::parse(&path) else {
        return not_an_api_path();
    };
    let upstream = Upstream::from_env();
    // Canonical, so the binary special case below cannot be walked past with a `.` or a `//`.
    let endpoint = path.endpoint();
    // The query is preserved verbatim — `?rid=0`, `?hash=…` and `?filter=…` all select what UMT
    // answers with.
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
        // The one path where UMT's status reaches the caller rather than becoming a 500.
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

/// A form with the links put back where the browser only had references to them, as the manual
/// search does when it adds a release. Any other form is passed on untouched.
fn opened(links: &Links, body: Bytes) -> Result<Bytes, Expired> {
    let Ok(form) = std::str::from_utf8(&body) else {
        return Ok(body);
    };
    if !form.contains("release%3A") && !form.contains("release:") {
        return Ok(body);
    }
    // The URL type is what is at hand to read and write a form with.
    let mut url = reqwest::Url::parse("http://form/").expect("a constant");
    url.set_query(Some(form));
    let mut fields: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    for (name, value) in &mut fields {
        if name == "urls" {
            let lines: Result<Vec<String>, Expired> =
                value.lines().map(|line| links.open_url(line)).collect();
            *value = lines?.join("\n");
        }
    }
    url.query_pairs_mut().clear().extend_pairs(fields);
    Ok(url.query().unwrap_or_default().to_owned().into())
}

async fn proxy_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(path): Path<String>,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }

    let Some(path) = ApiPath::parse(&path) else {
        return not_an_api_path();
    };
    let upstream = Upstream::from_env();
    let search = query.map(|query| format!("?{query}")).unwrap_or_default();
    let target = format!("{}{search}", path.endpoint());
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

    let body = match opened(&state.links, body) {
        Ok(body) => body,
        Err(expired) => return expired.response(),
    };
    match qbit_fetch(&upstream, "POST", &target, Some((FORM_CONTENT_TYPE, body))).await {
        Ok(value) => Json(value).into_response(),
        Err(message) => proxy_error(&message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_in_a_form_becomes_the_link_and_other_forms_are_untouched() {
        let links = Links::default();
        let url = "https://indexer.test/dl?apikey=a b&id=1";
        let sealed = links.sealed(serde_json::json!({ "downloadUrl": url }));
        let reference = sealed["downloadUrl"].as_str().unwrap();
        let form = format!(
            "category=tv&urls={}%0Amagnet%3A%3Fxt%3D1",
            reference.replace(':', "%3A")
        );
        let body = opened(&links, form.into()).unwrap();
        let mut read = reqwest::Url::parse("http://form/").unwrap();
        read.set_query(Some(std::str::from_utf8(&body).unwrap()));
        let fields: Vec<(String, String)> = read.query_pairs().into_owned().collect();
        assert_eq!(
            fields,
            [
                ("category".to_owned(), "tv".to_owned()),
                ("urls".to_owned(), format!("{url}\nmagnet:?xt=1")),
            ]
        );

        let plain = Bytes::from_static(b"hashes=a%7Cb&deleteFiles=true");
        assert_eq!(opened(&links, plain.clone()), Ok(plain));
        assert_eq!(
            opened(&links, Bytes::from_static(b"urls=release%3Anothing")),
            Err(Expired)
        );
    }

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
    fn an_ordinary_umt_endpoint_parses_and_stays_under_the_namespace() {
        for raw in [
            "torrents/info",
            "app/preferences",
            "sync/maindata",
            "torrentcreator/torrentFile",
            "torrents/filePrio",
            "auth/login",
        ] {
            let parsed = ApiPath::parse(raw).unwrap_or_else(|| panic!("{raw} should parse"));
            assert_eq!(parsed.endpoint(), format!("/api/v2/{raw}"));
        }
    }

    #[test]
    fn nothing_shaped_like_a_traversal_parses() {
        // The decoded forms of `..`, `%2e%2e`, `%2e%2e%2f`, a trailing slash and a bare dot.
        for raw in [
            "..",
            "../..",
            "../../admin",
            "torrents/../../admin",
            "torrents/./info",
            "torrents//info",
            "torrents/info/",
            "/torrents/info",
            ".",
        ] {
            assert_eq!(ApiPath::parse(raw), None, "{raw} must not parse");
        }
    }

    #[test]
    fn a_segment_cannot_reach_the_query_or_the_fragment() {
        // `%3F` and `%23` arrive decoded. Appending either to the endpoint would let a path
        // segment add a query parameter or truncate the URL.
        for raw in [
            "torrents/info?filter=all",
            "torrents/info#x",
            "torrents/i%2e",
        ] {
            assert_eq!(ApiPath::parse(raw), None, "{raw} must not parse");
        }
    }

    #[test]
    fn an_absurd_path_is_refused_rather_than_forwarded() {
        assert_eq!(ApiPath::parse(&"a".repeat(MAX_SEGMENT_LEN + 1)), None);
        assert!(ApiPath::parse(&"a".repeat(MAX_SEGMENT_LEN)).is_some());
        let deep = ["a"; MAX_SEGMENTS + 1].join("/");
        assert_eq!(ApiPath::parse(&deep), None);
        assert!(ApiPath::parse(&["a"; MAX_SEGMENTS].join("/")).is_some());
        assert_eq!(ApiPath::parse(""), None);
    }

    #[test]
    fn an_unrelated_or_empty_cookie_is_not_a_session() {
        assert_eq!(session_cookie("other=abc; path=/"), None);
        assert_eq!(session_cookie("SID=; path=/"), None);
        // `QBT_SID_` has to be followed by a port, or it is somebody else's cookie.
        assert_eq!(session_cookie("QBT_SID_x=abc"), None);
    }
}
