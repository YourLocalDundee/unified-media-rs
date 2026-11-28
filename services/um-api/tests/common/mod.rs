//! Shared support for the `um-api` route suites.
//!
//! Each suite is its own test binary, so this module is compiled once per binary and every one of
//! them uses a different subset — hence the blanket `dead_code` allow, which is the usual price of
//! a shared `tests/common`.
//!
//! What lives here is the part that was identical everywhere: the app under test, the user and
//! session fixtures, and the request and response plumbing. Helpers whose signature differs
//! between suites stay in the suite that needs them. A glob `use common::*` is shadowed by a
//! local definition of the same name, so a suite can keep its own `send` or `get` alongside these.

#![allow(dead_code)]

use std::sync::{Arc, LazyLock};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use serde_json::Value;
use sqlx::SqlitePool;
use tower::ServiceExt;
use um_api::{router, AppState};
use um_auth::admin_network::AdminNetwork;
use um_auth::client_ip::ProxyConfig;
use um_auth::csrf::AllowedOrigins;
use um_auth::extract::AuthContext;

/// The one origin the app under test accepts. Anything else is cross-origin.
pub const ORIGIN: &str = "https://app.example.dev";

/// An address inside the admin network the app is built with.
pub const ADMIN_IP: &str = "10.0.0.5";

pub const PASSWORD: &str = "Str0ng!Passphrase";

/// Hashed once per test binary. bcrypt at cost 12 in a debug build is the most expensive thing in
/// these suites, and every account that needs a real password can share one hash.
pub static PASSWORD_HASH: LazyLock<String> =
    LazyLock::new(|| um_auth::password::hash_password(PASSWORD).expect("hash"));

/// The router under test, with the same auth context every suite uses.
pub fn app(pool: SqlitePool) -> axum::Router {
    let auth = AuthContext {
        pool,
        proxy: ProxyConfig {
            trusted_proxy_count: 1,
        },
        admin_network: AdminNetwork::from_specs(["10.0.0.0/8"]),
        origins: AllowedOrigins::new([ORIGIN]),
        secure_cookies: true,
    };
    router(Arc::new(AppState::new(auth)))
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64
}

/// An account with an unusable password hash — enough for everything but the password routes.
pub async fn insert_user(pool: &SqlitePool, id: &str, username: &str, force_pw_change: i64) {
    insert_user_with_hash(pool, id, username, force_pw_change, "not-a-hash").await;
}

/// An account whose password is [`PASSWORD`].
pub async fn insert_user_with_password(
    pool: &SqlitePool,
    id: &str,
    username: &str,
    force_pw_change: i64,
) {
    insert_user_with_hash(pool, id, username, force_pw_change, &PASSWORD_HASH).await;
}

pub async fn insert_user_with_hash(
    pool: &SqlitePool,
    id: &str,
    username: &str,
    force_pw_change: i64,
    hash: &str,
) {
    insert_user_as(pool, id, username, force_pw_change, hash, "user").await;
}

/// The same, with the role named — `admin` for the routes behind the network gate.
pub async fn insert_user_as(
    pool: &SqlitePool,
    id: &str,
    username: &str,
    force_pw_change: i64,
    hash: &str,
    role: &str,
) {
    sqlx::query(
        "INSERT INTO users (id, username, email, password_hash, role, created_at, updated_at,
                            is_active, force_pw_change)
         VALUES (?, ?, ?, ?, ?, 0, 0, 1, ?)",
    )
    .bind(id)
    .bind(username)
    .bind(format!("{username}@example.test"))
    .bind(hash)
    .bind(role)
    .bind(force_pw_change)
    .execute(pool)
    .await
    .expect("insert user");
}

/// A session that resolves as current, so the id the test holds stays the id the server knows.
pub async fn insert_session(pool: &SqlitePool, id: &str, user_id: &str) {
    insert_session_row(pool, id, user_id, now_ms(), None, "curl/8").await;
}

pub async fn insert_session_row(
    pool: &SqlitePool,
    id: &str,
    user_id: &str,
    last_seen: i64,
    device_name: Option<&str>,
    user_agent: &str,
) {
    let now = now_ms();
    sqlx::query(
        "INSERT INTO sessions (id, user_id, ip_address, user_agent, device_name, created_at,
                               expires_at, last_seen)
         VALUES (?, ?, '10.0.0.5', ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(user_id)
    .bind(user_agent)
    .bind(device_name)
    .bind(now)
    .bind(now + 30 * 24 * 60 * 60 * 1000)
    .bind(last_seen)
    .execute(pool)
    .await
    .expect("insert session");
}

/// A request with the knobs these suites vary: method, cookie, origin and body.
///
/// A body implies `content-type: application/json`. Suites that need a different content type, or
/// a raw byte body, build the request themselves.
pub fn request(
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    origin: Option<&str>,
    body: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", format!("unified-session={cookie}"));
    }
    if let Some(origin) = origin {
        builder = builder.header("origin", origin);
    }
    match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("build"),
        None => builder.body(Body::empty()).expect("build"),
    }
}

/// A request carrying an origin the app does not accept.
pub fn cross_origin(
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    body: Option<&str>,
) -> Request<Body> {
    request(method, uri, cookie, Some("https://evil.example"), body)
}

pub async fn raw(app: &axum::Router, request: Request<Body>) -> Response {
    app.clone().oneshot(request).await.expect("route")
}

pub async fn read(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

pub async fn send(app: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    read(raw(app, request).await).await
}

/// The router under test with extra state attached by `attach` (an indexer service, a download
/// client, …), on the same auth context as [`app`].
pub fn app_with_state(pool: SqlitePool, attach: impl FnOnce(AppState) -> AppState) -> axum::Router {
    let auth = AuthContext {
        pool,
        proxy: ProxyConfig {
            trusted_proxy_count: 1,
        },
        admin_network: AdminNetwork::from_specs(["10.0.0.0/8"]),
        origins: AllowedOrigins::new([ORIGIN]),
        secure_cookies: true,
    };
    router(Arc::new(attach(AppState::new(auth))))
}

/// An admin request from the admin network and the app's own origin, with an optional JSON body.
/// Needs a session `s-admin` belonging to an admin.
pub fn admin_request(method: &str, uri: &str, body: Option<&str>) -> Request<Body> {
    let mut request = request(method, uri, Some("s-admin"), Some(ORIGIN), body);
    request
        .headers_mut()
        .insert("x-forwarded-for", ADMIN_IP.parse().expect("ip"));
    request
}

/// The usual cast: `admin1` (admin, session `s-admin`) and `u1` (user, session `s-alice`).
pub async fn seed_admin_and_user(pool: &SqlitePool) {
    insert_user_as(pool, "admin1", "root", 0, "not-a-hash", "admin").await;
    insert_user(pool, "u1", "alice", 0).await;
    insert_session(pool, "s-admin", "admin1").await;
    insert_session(pool, "s-alice", "u1").await;
}

/// Every `(method, uri)` answers 401 with no session and 403 for a signed-in non-admin.
pub async fn assert_admin_only(app: &axum::Router, routes: &[(&str, &str)]) {
    for (method, uri) in routes {
        let (status, _) = send(app, request(method, uri, None, Some(ORIGIN), None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri} anonymous");
        let (status, _) = send(
            app,
            request(method, uri, Some("s-alice"), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri} as a user");
    }
}

/// Every `(method, uri)` refuses a request from another origin with 403, before any session.
pub async fn assert_cross_origin_refused(app: &axum::Router, routes: &[(&str, &str)]) {
    for (method, uri) in routes {
        let (status, _) = send(app, cross_origin(method, uri, None, None)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
}
