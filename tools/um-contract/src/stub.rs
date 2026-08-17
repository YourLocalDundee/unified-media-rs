//! A mock of the TS app's contract slice.
//!
//! It exists for two reasons. CI has no docker-compose stack with the real Next.js app and a
//! seeded database yet, so without this there is nothing to run the suite against and the job
//! would be a decorative `echo`. And a second, deliberately drifted instance gives compare mode
//! something to catch, which is the only way to prove the differ works before two real
//! implementations exist.
//!
//! It is not a reimplementation of the app. It answers exactly the cases in
//! `manifests/unified-media.toml` and nothing else, and where the app has a documented quirk
//! (307 to /login instead of 401, admin redirect to /, the `/api/qbt` typo trap) the stub
//! reproduces the quirk rather than the sensible behaviour.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

/// Fallback credentials. Overridden by the same environment variables the runner reads, so a real
/// deployment's credentials never end up in this file or in the manifest.
pub const DEFAULT_USER: (&str, &str) = ("stub-user", "stub-pass");
pub const DEFAULT_ADMIN: (&str, &str) = ("stub-admin", "stub-pass");

const SESSION_COOKIE: &str = "unified-session";

#[derive(Debug, Clone)]
pub struct StubConfig {
    pub user: (String, String),
    pub admin: (String, String),
    /// Origins accepted by the CSRF check. Empty means "accept any", which the stub never does by
    /// default — the bind origin is always added.
    pub allowed_origins: Vec<String>,
    /// Change a handful of responses so compare mode has real drift to find: an extra field, a
    /// changed value, a reordered collection.
    pub drift: bool,
}

impl StubConfig {
    pub fn from_env() -> StubConfig {
        let var = |name: &str, fallback: &str| {
            std::env::var(name)
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| fallback.to_string())
        };
        StubConfig {
            user: (
                var("UMC_USER_USERNAME", DEFAULT_USER.0),
                var("UMC_USER_PASSWORD", DEFAULT_USER.1),
            ),
            admin: (
                var("UMC_ADMIN_USERNAME", DEFAULT_ADMIN.0),
                var("UMC_ADMIN_PASSWORD", DEFAULT_ADMIN.1),
            ),
            allowed_origins: std::env::var("UMC_STUB_ALLOWED_ORIGINS")
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            drift: false,
        }
    }
}

impl Default for StubConfig {
    fn default() -> Self {
        StubConfig {
            user: (DEFAULT_USER.0.into(), DEFAULT_USER.1.into()),
            admin: (DEFAULT_ADMIN.0.into(), DEFAULT_ADMIN.1.into()),
            allowed_origins: Vec::new(),
            drift: false,
        }
    }
}

pub struct StubState {
    config: StubConfig,
    sessions: Mutex<HashMap<String, Session>>,
    counter: AtomicU64,
    /// Requests created through the mutating tier, so a POST has somewhere to land.
    requests: Mutex<Vec<Value>>,
}

#[derive(Debug, Clone)]
struct Session {
    username: String,
    role: &'static str,
}

/// Routes the app's proxy.ts treats as public. Everything else redirects when no session cookie is
/// present.
const PUBLIC_PREFIXES: &[&str] = &[
    "/api/health",
    "/api/auth/login",
    "/api/auth/logout",
    "/api/auth/me",
];

pub fn router(config: StubConfig) -> Router {
    let state = Arc::new(StubState {
        config,
        sessions: Mutex::new(HashMap::new()),
        counter: AtomicU64::new(1),
        requests: Mutex::new(Vec::new()),
    });

    Router::new()
        .route("/api/health", get(health))
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/me", get(me))
        .route("/api/media/items", get(media_items))
        .route("/api/media/stats", get(media_stats))
        .route("/api/requests", get(list_requests).post(create_request))
        .route("/api/search", get(search))
        .route("/api/torznab/search", get(torznab_search))
        .route("/api/qbit/{*path}", get(qbit_get).post(qbit_post))
        .route("/api/qbt/{*path}", get(qbt_typo).post(qbt_typo))
        .fallback(not_found)
        .with_state(state)
}

/// Bind and serve in the background. The bound origin is added to the CSRF allowlist, which is
/// what makes `--addr 127.0.0.1:0` usable: the runner derives its `Origin` from the base URL.
pub async fn spawn(
    addr: SocketAddr,
    mut config: StubConfig,
) -> anyhow::Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    config.allowed_origins.push(format!("http://{bound}"));
    config
        .allowed_origins
        .push(format!("http://localhost:{}", bound.port()));
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router(config)).await;
    });
    Ok((bound, handle))
}

pub async fn serve(addr: SocketAddr, config: StubConfig) -> anyhow::Result<()> {
    let (bound, handle) = spawn(addr, config).await?;
    eprintln!("um-contract-stub listening on http://{bound}");
    handle.await?;
    Ok(())
}

// ---- helpers -------------------------------------------------------------------------------

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|raw| raw.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// `verifyOrigin`: no Origin header is allowed through (same-origin or server-to-server), a
/// present one must match the allowlist exactly.
fn origin_ok(state: &StubState, headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    state
        .config
        .allowed_origins
        .iter()
        .any(|allowed| allowed == origin)
}

fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, Json(json!({"error": "Forbidden"}))).into_response()
}

/// The app answers an unauthenticated API call with a 307 to /login, not a 401 — proxy.ts and
/// `requireAuth()` both redirect. Any client that only checks `res.ok` sees an HTML login page.
fn redirect_to_login(path: &str) -> Response {
    let encoded: String = url::form_urlencoded::byte_serialize(path.as_bytes()).collect();
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, format!("/login?from={encoded}"))],
        Body::empty(),
    )
        .into_response()
}

/// `requireAdmin()` sends non-admins to `/` rather than returning 403, so route existence is not
/// leaked.
fn redirect_home() -> Response {
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, "/")],
        Body::empty(),
    )
        .into_response()
}

enum Caller {
    Anonymous,
    User(Session),
}

fn caller(state: &StubState, headers: &HeaderMap) -> Caller {
    match cookie_value(headers, SESSION_COOKIE)
        .and_then(|id| state.sessions.lock().unwrap().get(&id).cloned())
    {
        Some(session) => Caller::User(session),
        None => Caller::Anonymous,
    }
}

/// Gate a request the way the app does: anonymous → /login, non-admin on an admin route → /.
fn require(
    state: &StubState,
    headers: &HeaderMap,
    path: &str,
    admin: bool,
) -> Result<Session, Box<Response>> {
    match caller(state, headers) {
        Caller::Anonymous => Err(Box::new(redirect_to_login(path))),
        Caller::User(session) => {
            if admin && session.role != "admin" {
                Err(Box::new(redirect_home()))
            } else {
                Ok(session)
            }
        }
    }
}

// ---- handlers ------------------------------------------------------------------------------

async fn health(State(state): State<Arc<StubState>>) -> Response {
    let body = if state.config.drift {
        // Drift the volatile field only. A tolerance rule must hide this one.
        json!({"status": "ok", "db": true, "media": true, "timestamp": "2020-01-01T00:00:00.000Z"})
    } else {
        json!({"status": "ok", "db": true, "media": true, "timestamp": now_iso()})
    };
    (StatusCode::OK, Json(body)).into_response()
}

async fn login(State(state): State<Arc<StubState>>, headers: HeaderMap, body: String) -> Response {
    if !origin_ok(&state, &headers) {
        return forbidden();
    }
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let username = parsed
        .get("username")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let password = parsed
        .get("password")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let role = if username.eq_ignore_ascii_case(&state.config.admin.0)
        && password == state.config.admin.1
    {
        "admin"
    } else if username.eq_ignore_ascii_case(&state.config.user.0) && password == state.config.user.1
    {
        "user"
    } else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "Invalid username or password"})),
        )
            .into_response();
    };

    let id = format!(
        "stubsession{:021}",
        state.counter.fetch_add(1, Ordering::Relaxed)
    );
    state.sessions.lock().unwrap().insert(
        id.clone(),
        Session {
            username: username.to_string(),
            role,
        },
    );
    (
        StatusCode::OK,
        [(
            header::SET_COOKIE,
            format!("{SESSION_COOKIE}={id}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000"),
        )],
        Json(json!({"username": username, "role": role})),
    )
        .into_response()
}

async fn logout(State(state): State<Arc<StubState>>, headers: HeaderMap) -> Response {
    if !origin_ok(&state, &headers) {
        return forbidden();
    }
    if let Some(id) = cookie_value(&headers, SESSION_COOKIE) {
        state.sessions.lock().unwrap().remove(&id);
    }
    (
        StatusCode::OK,
        [(
            header::SET_COOKIE,
            format!("{SESSION_COOKIE}=; Path=/; Max-Age=0"),
        )],
        Json(json!({"ok": true})),
    )
        .into_response()
}

async fn me(State(state): State<Arc<StubState>>, headers: HeaderMap) -> Response {
    match caller(&state, &headers) {
        // /api/auth/me is public in proxy.ts and answers 401 itself — the one API route that does.
        Caller::Anonymous => (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "Unauthorized"})),
        )
            .into_response(),
        Caller::User(session) => (
            StatusCode::OK,
            Json(json!({
                "userId": format!("stub-{}", session.username),
                "username": session.username,
                "displayName": session.username,
                "role": session.role,
            })),
        )
            .into_response(),
    }
}

fn stub_items(drift: bool) -> Value {
    let a = json!({
        "id": "item-a", "type": "movie", "title": "Alpha", "sort_title": "Alpha",
        "year": 1999, "overview": null, "runtime_ticks": 81_000_000_000i64,
        "tmdb_id": 603, "series_id": null, "season_number": null, "episode_number": null,
        "file_path": "/media/movies/Alpha (1999)/Alpha.mkv", "added_at": 1_700_000_000_000i64
    });
    let b = json!({
        "id": "item-b", "type": "series", "title": "Beta", "sort_title": "Beta",
        "year": 2020, "overview": null, "runtime_ticks": null,
        "tmdb_id": 1396, "series_id": null, "season_number": null, "episode_number": null,
        // Series containers have file_path = NULL; the suite asserts that quirk.
        "file_path": null, "added_at": 1_700_000_001_000i64
    });
    if drift {
        json!([b, a])
    } else {
        json!([a, b])
    }
}

async fn media_items(State(state): State<Arc<StubState>>, headers: HeaderMap) -> Response {
    if let Err(boxed) = require(&state, &headers, "/api/media/items", false) {
        return *boxed;
    }
    (StatusCode::OK, Json(stub_items(state.config.drift))).into_response()
}

async fn media_stats(State(state): State<Arc<StubState>>, headers: HeaderMap) -> Response {
    if let Err(boxed) = require(&state, &headers, "/api/media/stats", true) {
        return *boxed;
    }
    let body = if state.config.drift {
        json!({"movies": 1, "episodes": 0, "series": 9})
    } else {
        json!({"movies": 1, "episodes": 0, "series": 1})
    };
    (StatusCode::OK, Json(body)).into_response()
}

async fn list_requests(State(state): State<Arc<StubState>>, headers: HeaderMap) -> Response {
    if let Err(boxed) = require(&state, &headers, "/api/requests", false) {
        return *boxed;
    }
    (StatusCode::OK, Json(json!([]))).into_response()
}

async fn create_request(
    State(state): State<Arc<StubState>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if !origin_ok(&state, &headers) {
        return forbidden();
    }
    if let Err(boxed) = require(&state, &headers, "/api/requests", false) {
        return *boxed;
    }
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let id = state.counter.fetch_add(1, Ordering::Relaxed) as i64;
    let created = json!({
        "id": id,
        "user_id": "stub-user",
        "tmdb_id": parsed.get("tmdbId").and_then(|v| v.as_i64()).unwrap_or(0),
        "media_type": parsed.get("mediaType").and_then(|v| v.as_str()).unwrap_or("movie"),
        "title": parsed.get("title").and_then(|v| v.as_str()).unwrap_or(""),
        "status": "pending",
        "request_type": "longterm",
        "request_method": "auto-pick",
        "created_at": 1_700_000_000_000i64,
    });
    state.requests.lock().unwrap().push(created.clone());
    (StatusCode::CREATED, Json(created)).into_response()
}

#[derive(serde::Deserialize)]
struct SearchQuery {
    q: Option<String>,
}

async fn search(
    State(state): State<Arc<StubState>>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> Response {
    if let Err(boxed) = require(&state, &headers, "/api/search", false) {
        return *boxed;
    }
    let q = query.q.unwrap_or_default();
    if q.trim().is_empty() {
        // The TS route returns an empty envelope rather than a 400 when q is blank.
        return (
            StatusCode::OK,
            Json(json!({"results": [], "totalResults": 0, "totalPages": 0, "page": 1})),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "results": [{"id": 603, "mediaType": "movie", "title": "Alpha", "year": 1999}],
            "totalResults": 1,
            "totalPages": 1,
            "page": 1
        })),
    )
        .into_response()
}

#[derive(serde::Deserialize)]
struct TorznabQuery {
    q: Option<String>,
    imdbid: Option<String>,
}

/// The TS route this stub models is `app/src/app/api/torznab/search/route.ts`, which um-indexer's
/// `/search` now reproduces. Keeping it here is what lets compare mode diff the two for real.
async fn torznab_search(
    State(state): State<Arc<StubState>>,
    headers: HeaderMap,
    Query(query): Query<TorznabQuery>,
) -> Response {
    if let Err(boxed) = require(&state, &headers, "/api/torznab/search", false) {
        return *boxed;
    }
    let q = query.q.filter(|v| !v.is_empty());
    let imdbid = query.imdbid.filter(|v| !v.is_empty());
    if q.is_none() && imdbid.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "At least one of q or imdbid is required"})),
        )
            .into_response();
    }
    // No indexers configured in the stub, same as a test database with no enabled rows.
    (StatusCode::OK, Json(json!({"results": [], "count": 0}))).into_response()
}

async fn qbit_get(
    State(state): State<Arc<StubState>>,
    headers: HeaderMap,
    Path(path): Path<String>,
) -> Response {
    // Both GET and POST on the UMT proxy are admin-only: the proxy attaches the server-side UMT
    // session, so any authed caller could otherwise read the whole queue.
    if let Err(boxed) = require(&state, &headers, &format!("/api/qbit/{path}"), true) {
        return *boxed;
    }
    match path.as_str() {
        "transfer/info" => (
            StatusCode::OK,
            // Upload fields are up_*, not ul_* — reading ul_* gives "NaN undefined/s".
            Json(json!({
                "dl_info_speed": 0, "dl_info_data": 0,
                "up_info_speed": 0, "up_info_data": 0, "up_rate_limit": 0,
                "connection_status": "connected"
            })),
        )
            .into_response(),
        _ => (StatusCode::OK, Json(json!({}))).into_response(),
    }
}

async fn qbit_post(
    State(state): State<Arc<StubState>>,
    headers: HeaderMap,
    Path(path): Path<String>,
    _body: String,
) -> Response {
    if !origin_ok(&state, &headers) {
        return forbidden();
    }
    if let Err(boxed) = require(&state, &headers, &format!("/api/qbit/{path}"), true) {
        return *boxed;
    }
    (StatusCode::OK, Json(json!({}))).into_response()
}

/// `/api/qbt/...` (no `i`) is not a route. In the real app the request falls through to the page
/// router and comes back as HTML, which any caller checking only `res.ok` reads as success.
async fn qbt_typo(
    State(state): State<Arc<StubState>>,
    headers: HeaderMap,
    req: Request,
) -> Response {
    let path = req.uri().path().to_string();
    if let Caller::Anonymous = caller(&state, &headers) {
        return redirect_to_login(&path);
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        Body::from("<!DOCTYPE html><html><body>404 — This page could not be found.</body></html>"),
    )
        .into_response()
}

async fn not_found(headers: HeaderMap, req: Request) -> Response {
    let _ = headers;
    let path = req.uri().path().to_string();
    if PUBLIC_PREFIXES.iter().any(|p| path.starts_with(p)) {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "Not found"}))).into_response();
    }
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        Body::from("<!DOCTYPE html><html><body>404</body></html>"),
    )
        .into_response()
}

fn now_iso() -> String {
    // RFC 3339 with millisecond precision, matching `new Date().toISOString()`. Computed by hand
    // to keep a date crate out of the dependency list for one stub field.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let millis = now.subsec_millis();
    let days = secs / 86_400;
    let time = secs % 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        time / 3600,
        (time % 3600) / 60,
        time % 60
    )
}

/// Howard Hinnant's days-from-civil, inverted. Pure arithmetic, no leap-second nonsense.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_parsing_finds_the_session() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            "other=1; unified-session=abc123; more=2".parse().unwrap(),
        );
        assert_eq!(
            cookie_value(&headers, SESSION_COOKIE).as_deref(),
            Some("abc123")
        );
        assert_eq!(cookie_value(&HeaderMap::new(), SESSION_COOKIE), None);
    }

    #[test]
    fn absent_origin_passes_the_csrf_check() {
        let state = StubState {
            config: StubConfig {
                allowed_origins: vec!["http://localhost:3001".into()],
                ..Default::default()
            },
            sessions: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(1),
            requests: Mutex::new(Vec::new()),
        };
        assert!(origin_ok(&state, &HeaderMap::new()));

        let mut ok = HeaderMap::new();
        ok.insert(header::ORIGIN, "http://localhost:3001".parse().unwrap());
        assert!(origin_ok(&state, &ok));

        // Exact match only — a suffix domain must not pass.
        let mut evil = HeaderMap::new();
        evil.insert(
            header::ORIGIN,
            "http://localhost:3001.evil.com".parse().unwrap(),
        );
        assert!(!origin_ok(&state, &evil));
    }

    #[test]
    fn login_redirect_encodes_the_original_path() {
        let response = redirect_to_login("/api/media/items");
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            "/login?from=%2Fapi%2Fmedia%2Fitems"
        );
    }

    #[test]
    fn iso_timestamp_is_well_formed() {
        let stamp = now_iso();
        assert_eq!(stamp.len(), 24, "{stamp}");
        assert!(stamp.ends_with('Z'));
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_000), (2022, 1, 8));
    }
}
