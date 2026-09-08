//! The UMT proxy, end to end through the real router against a mock download client.
//!
//! Driven with `oneshot` against an in-process app, as `auth_routes.rs` is. Two things make this
//! file's setup unlike the others'.
//!
//! The proxy reads `UMT_URL` from the environment per request, which the reference does too, so a
//! test has to set it — and the environment is process-wide while cargo runs tests in threads.
//! Every test therefore takes [`UMT_ENV`] for its whole body, so nothing reads the variable while
//! another test is writing it. That serializes this file; they are all sub-millisecond.
//!
//! The session cache is process-wide as well, keyed by upstream base URL. Each test starts its own
//! `MockServer` on its own port, so each gets a cache entry nothing else has touched and the
//! login-count assertions mean what they say.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tower::ServiceExt;
use um_api::{router, AppState};
use um_auth::admin_network::AdminNetwork;
use um_auth::client_ip::ProxyConfig;
use um_auth::csrf::AllowedOrigins;
use um_auth::extract::AuthContext;
use um_db::testing::TestDb;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ORIGIN: &str = "https://app.example.dev";
/// Inside the admin network the test app is configured with.
const ADMIN_IP: &str = "10.0.0.5";

/// Serializes every test in this file against the shared `UMT_*` environment.
///
/// A tokio mutex rather than a `std` one because the guard is held across awaits: the handler
/// reads `UMT_URL` while serving the request, so the whole request has to sit inside the section.
static UMT_ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A mock download client that outlives the test that started it.
///
/// Leaked on purpose. Dropping a `MockServer` releases its port, the proxy caches one UMT session
/// per upstream address, and a later server handed a recycled port would inherit the earlier
/// test's cached SID — which is exactly what the login counts below are measuring. Holding every
/// server for the life of the process makes each test's address its own.
async fn mock_umt() -> &'static MockServer {
    Box::leak(Box::new(MockServer::start().await))
}

fn point_at(upstream: &MockServer) {
    std::env::set_var("UMT_URL", upstream.uri());
    std::env::set_var("UMT_USERNAME", "admin");
    std::env::set_var("UMT_PASSWORD", "hunter2");
}

fn app(pool: SqlitePool) -> axum::Router {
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

/// A user and a live session for them, returning the cookie value to present.
///
/// Written straight into the tables rather than through `/api/auth/login`, because what these
/// tests are about starts after authentication and a bcrypt verify per test is the slowest thing
/// in the file.
async fn session_for(pool: &SqlitePool, id: &str, username: &str, role: &str) -> String {
    sqlx::query(
        "INSERT INTO users (id, username, password_hash, role, created_at, updated_at, is_active)
         VALUES (?, ?, '', ?, 0, 0, 1)",
    )
    .bind(id)
    .bind(username)
    .bind(role)
    .execute(pool)
    .await
    .expect("insert user");

    let session_id = format!("session-{id}");
    let now = um_auth::middleware::now_ms();
    sqlx::query(
        "INSERT INTO sessions (id, user_id, created_at, expires_at, last_seen)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&session_id)
    .bind(id)
    .bind(now)
    .bind(now + 86_400_000)
    .bind(now)
    .execute(pool)
    .await
    .expect("insert session");

    format!("unified-session={session_id}")
}

async fn admin(pool: &SqlitePool) -> String {
    session_for(pool, "a1", "root", "admin").await
}

/// A GET through the proxy as whoever `cookie` is, from `ip`.
fn get(uri: &str, cookie: Option<&str>, ip: &str) -> Request<Body> {
    let mut builder = Request::builder().uri(uri).header("x-forwarded-for", ip);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    builder.body(Body::empty()).expect("build request")
}

/// A POST through the proxy, with an explicit content type and body.
fn post(uri: &str, cookie: &str, content_type: &str, body: &'static [u8]) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", ORIGIN)
        .header("cookie", cookie)
        .header("content-type", content_type)
        .body(Body::from(body))
        .expect("build request")
}

async fn send(pool: &SqlitePool, request: Request<Body>) -> (StatusCode, Vec<u8>) {
    let response = app(pool.clone()).oneshot(request).await.expect("route");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    (status, bytes.to_vec())
}

async fn send_json(pool: &SqlitePool, request: Request<Body>) -> (StatusCode, Value) {
    let (status, bytes) = send(pool, request).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// A login endpoint that always succeeds, handing back a v5-style cookie.
async fn mount_login(upstream: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).insert_header("set-cookie", "QBT_SID_8080=sid; path=/"),
        )
        .mount(upstream)
        .await;
}

/// How many times the upstream was asked for something at `target`.
async fn hits(upstream: &MockServer, target: &str) -> usize {
    upstream
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .filter(|request| request.url.path() == target)
        .count()
}

// ── who may use it ────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_anonymous_caller_gets_a_json_401_where_the_reference_redirects() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);

    let (status, body) = send_json(db.pool(), get("/api/qbit/torrents/info", None, ADMIN_IP)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, json!({ "error": "Unauthorized" }));

    // Nothing was asked of the download client on the way to being refused.
    assert!(upstream
        .received_requests()
        .await
        .expect("recorded requests")
        .is_empty());
}

#[tokio::test]
async fn an_authenticated_non_admin_cannot_read_the_queue() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    let cookie = session_for(db.pool(), "u1", "joe", "user").await;

    // The read is admin-gated for the same reason the write is: this proxy carries UMT's own
    // session, so a non-admin reaching it would read the queue with the service's credentials.
    let (status, body) = send_json(
        db.pool(),
        get("/api/qbit/torrents/info", Some(&cookie), ADMIN_IP),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({ "error": "Forbidden" }));
    assert_eq!(hits(upstream, "/api/v2/torrents/info").await, 0);
}

#[tokio::test]
async fn an_admin_off_the_allowed_network_is_refused_identically() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    let cookie = admin(db.pool()).await;

    let (status, body) = send_json(
        db.pool(),
        get("/api/qbit/torrents/info", Some(&cookie), "203.0.113.9"),
    )
    .await;
    // Byte-identical to the wrong-role refusal above, so neither tells the caller which gate shut.
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({ "error": "Forbidden" }));
}

#[tokio::test]
async fn a_cross_origin_write_is_refused() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    let cookie = admin(db.pool()).await;

    let request = Request::builder()
        .method("POST")
        .uri("/api/qbit/torrents/delete")
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", "https://evil.example")
        .header("cookie", &cookie)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from("hashes=abc"))
        .expect("build request");
    let (status, body) = send_json(db.pool(), request).await;

    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({ "error": "Forbidden" }));
    assert_eq!(hits(upstream, "/api/v2/torrents/delete").await, 0);
    // Nothing was authenticated against UMT either, so a refused write costs no upstream state.
    assert_eq!(hits(upstream, "/api/v2/auth/login").await, 0);
}

#[tokio::test]
async fn a_cross_origin_write_is_forbidden_before_it_is_unauthorized() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    let root = admin(db.pool()).await;
    let plain = session_for(db.pool(), "u1", "joe", "user").await;

    // The reference puts `verifyOrigin()` above `requireAdmin()`, so the origin alone decides and
    // all three of these are one answer. Taking `RequireAdmin` as an extractor answered 401 to
    // the first, which tells a cross-origin probe whether the browser it came from was signed in.
    for cookie in [None, Some(plain.as_str()), Some(root.as_str())] {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/api/qbit/torrents/delete")
            .header("x-forwarded-for", ADMIN_IP)
            .header("origin", "https://evil.example")
            .header("content-type", "application/x-www-form-urlencoded");
        if let Some(cookie) = cookie {
            builder = builder.header("cookie", cookie);
        }
        let request = builder
            .body(Body::from("hashes=abc"))
            .expect("build request");
        let (status, body) = send_json(db.pool(), request).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{cookie:?}");
        assert_eq!(body, json!({ "error": "Forbidden" }), "{cookie:?}");
    }

    // A good origin with no session is the 401 those must not be mistaken for.
    let request = Request::builder()
        .method("POST")
        .uri("/api/qbit/torrents/delete")
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", ORIGIN)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from("hashes=abc"))
        .expect("build request");
    let (status, body) = send_json(db.pool(), request).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, json!({ "error": "Unauthorized" }));

    assert_eq!(hits(upstream, "/api/v2/torrents/delete").await, 0);
    assert_eq!(hits(upstream, "/api/v2/auth/login").await, 0);
}

// ── the path a request may address ────────────────────────────────────────────

#[tokio::test]
async fn a_traversal_cannot_address_anything_outside_the_api_namespace() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    // A catch-all for anything the traversal might reach, so a leak shows up as a 200 rather
    // than as a mock miss that happens to look like a refusal.
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("escaped"))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    // `%2e%2e%2f` is the form that survives: a raw `../` is collapsed by the client or the server
    // before routing, an encoded one is not. Measured against the running reference, this exact
    // request reaches its handler there and `fetch()` resolves it to `{base}/admin`.
    for uri in [
        "/api/qbit/%2e%2e%2f%2e%2e%2fadmin",
        "/api/qbit/torrents/%2e%2e%2f%2e%2e%2fadmin",
        "/api/qbit/%2e%2e/%2e%2e/admin",
        "/api/qbit/torrents/%2e/info",
    ] {
        let (status, body) = send_json(db.pool(), get(uri, Some(&cookie), ADMIN_IP)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        assert_eq!(body, json!({ "error": "Not a UMT API path" }), "{uri}");
    }

    // The point of the assertion: not one of them left the process.
    assert!(
        upstream
            .received_requests()
            .await
            .expect("recorded requests")
            .is_empty(),
        "a refused path still reached the download client"
    );
}

#[tokio::test]
async fn a_path_segment_cannot_add_a_query_parameter() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    let cookie = admin(db.pool()).await;

    // `%3F` decodes to `?`. Pasted onto the endpoint it would smuggle `deleteFiles=true` past a
    // caller that only controls the path.
    let (status, _) = send_json(
        db.pool(),
        get(
            "/api/qbit/torrents/delete%3FdeleteFiles=true",
            Some(&cookie),
            ADMIN_IP,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(hits(upstream, "/api/v2/torrents/delete").await, 0);
}

#[tokio::test]
async fn the_binary_special_case_cannot_be_walked_past() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    let cookie = admin(db.pool()).await;

    // `torrentcreator/./torrentFile` is the same upstream endpoint after URL resolution but is
    // not equal to the string the binary branch tests, so pasting the path would have sent a
    // `.torrent` through the UTF-8 decode that mangles it. It does not parse, so it cannot.
    let (status, _) = send_json(
        db.pool(),
        get(
            "/api/qbit/torrentcreator/%2e/torrentFile",
            Some(&cookie),
            ADMIN_IP,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_route_is_spelled_with_an_i() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    let cookie = admin(db.pool()).await;

    // `/api/qbt` is a 404 in the reference too — measured, against `CLAUDE.md`'s claim of a 200 —
    // but there it is an HTML page. Here it is this service's own empty 404.
    let (status, body) = send(
        db.pool(),
        get("/api/qbt/torrents/info", Some(&cookie), ADMIN_IP),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.is_empty(), "{body:?}");
}

// ── forwarding ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_path_and_query_reach_the_download_client_unchanged() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/sync/maindata"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "rid": 4 })))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    let (status, body) = send_json(
        db.pool(),
        get(
            "/api/qbit/sync/maindata?rid=0&filter=downloading",
            Some(&cookie),
            ADMIN_IP,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "rid": 4 }));

    let requests = upstream
        .received_requests()
        .await
        .expect("recorded requests");
    let proxied = requests
        .iter()
        .find(|request| request.url.path() == "/api/v2/sync/maindata")
        .expect("the proxied request");
    // Verbatim, including order — `rid` selects an incremental update and dropping it would make
    // every poll a full sync.
    assert_eq!(proxied.url.query(), Some("rid=0&filter=downloading"));
    assert_eq!(
        proxied.headers.get("cookie").expect("the UMT session"),
        "QBT_SID_8080=sid"
    );
}

#[tokio::test]
async fn a_plain_text_upstream_answer_comes_back_as_a_json_string() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    // UMT's action endpoints answer `Ok.` in plain text. The reference re-wraps whatever it got
    // with `NextResponse.json`, so the client hook sees the JSON string `"Ok."` and parses that.
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/pause"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    let (status, body) = send_json(
        db.pool(),
        post(
            "/api/qbit/torrents/pause",
            &cookie,
            "application/x-www-form-urlencoded",
            b"hashes=abc",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!("Ok."));
}

#[tokio::test]
async fn a_form_post_forwards_its_body_and_its_encoding() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    let (status, _) = send_json(
        db.pool(),
        post(
            "/api/qbit/torrents/delete?deleteFiles=true",
            &cookie,
            "application/x-www-form-urlencoded",
            b"hashes=abc|def",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let requests = upstream
        .received_requests()
        .await
        .expect("recorded requests");
    let proxied = requests
        .iter()
        .find(|request| request.url.path() == "/api/v2/torrents/delete")
        .expect("the proxied request");
    assert_eq!(proxied.body, b"hashes=abc|def");
    // Query params survive a POST, which a naive proxy drops.
    assert_eq!(proxied.url.query(), Some("deleteFiles=true"));
    assert_eq!(
        proxied.headers.get("content-type").expect("content type"),
        "application/x-www-form-urlencoded"
    );
}

#[tokio::test]
async fn a_multipart_upload_is_forwarded_byte_for_byte_with_its_boundary() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    const BODY: &[u8] = b"--xyz\r\nContent-Disposition: form-data; name=\"torrents\"; \
filename=\"a.torrent\"\r\nContent-Type: application/x-bittorrent\r\n\r\nd8:announce\xff\xfe\r\n--xyz--\r\n";
    let (status, _) = send_json(
        db.pool(),
        post(
            "/api/qbit/torrents/add",
            &cookie,
            "multipart/form-data; boundary=xyz",
            BODY,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let requests = upstream
        .received_requests()
        .await
        .expect("recorded requests");
    let proxied = requests
        .iter()
        .find(|request| request.url.path() == "/api/v2/torrents/add")
        .expect("the proxied request");
    // Rebuilding the form here would invalidate the body it describes, so both travel untouched —
    // including the non-UTF-8 bytes of the `.torrent` itself.
    assert_eq!(proxied.body, BODY);
    assert_eq!(
        proxied.headers.get("content-type").expect("content type"),
        "multipart/form-data; boundary=xyz"
    );
}

// ── failure ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_upstream_failure_is_a_500_whatever_the_download_client_said() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/properties"))
        .respond_with(ResponseTemplate::new(404))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    // The contract's `x-note` on this operation says the upstream status is passed straight
    // through on a non-2xx. It is not: `qbitFetch` throws on one and the route's `catch` turns
    // every throw into a 500, so a caller reading `res.status` to tell a 404 from a 409 never
    // could. Reproduced, and reported rather than fixed.
    let (status, body) = send_json(
        db.pool(),
        get(
            "/api/qbit/torrents/properties?hash=abc",
            Some(&cookie),
            ADMIN_IP,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        body,
        json!({ "error": "UMT GET /api/v2/torrents/properties?hash=abc: 404" })
    );
}

#[tokio::test]
async fn a_download_client_that_is_not_answering_is_a_500_not_a_panic() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    // Port 1 on loopback: nothing binds it, so the connection is refused rather than answered.
    // A just-dropped mock server is not a substitute — its listener is still closing.
    std::env::set_var("UMT_URL", "http://127.0.0.1:1");
    std::env::set_var("UMT_USERNAME", "admin");
    std::env::set_var("UMT_PASSWORD", "hunter2");
    let cookie = admin(db.pool()).await;

    let (status, body) = send_json(
        db.pool(),
        get("/api/qbit/torrents/info", Some(&cookie), ADMIN_IP),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        body["error"]
            .as_str()
            .expect("an error message")
            .starts_with("UMT login failed:"),
        "{body}"
    );
}

// ── the session ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn one_login_serves_every_later_request() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    for _ in 0..3 {
        let (status, _) = send_json(
            db.pool(),
            get("/api/qbit/torrents/info", Some(&cookie), ADMIN_IP),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    // Re-authenticating per request would put a login in front of every poll of the downloads
    // page, which polls `sync/maindata` on a timer.
    assert_eq!(hits(upstream, "/api/v2/auth/login").await, 1);
    assert_eq!(hits(upstream, "/api/v2/torrents/info").await, 3);
}

#[tokio::test]
async fn a_403_re_authenticates_once_and_retries() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    // Mounted first, so it is the one that matches until its single use is spent.
    Mock::given(method("GET"))
        .and(path("/api/v2/app/preferences"))
        .respond_with(ResponseTemplate::new(403))
        .up_to_n_times(1)
        .mount(upstream)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/preferences"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "save_path": "/d" })))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    // A 403 from UMT is an evicted session far more often than a wrong password — it drops them
    // on restart and after its own idle timeout — so the caller sees the retry's answer, not the
    // 403.
    let (status, body) = send_json(
        db.pool(),
        get("/api/qbit/app/preferences", Some(&cookie), ADMIN_IP),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "save_path": "/d" }));
    assert_eq!(hits(upstream, "/api/v2/auth/login").await, 2);
    assert_eq!(hits(upstream, "/api/v2/app/preferences").await, 2);
}

#[tokio::test]
async fn a_second_403_is_reported_and_does_not_start_a_login_storm() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/preferences"))
        .respond_with(ResponseTemplate::new(403))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    let (status, body) = send_json(
        db.pool(),
        get("/api/qbit/app/preferences", Some(&cookie), ADMIN_IP),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        body,
        json!({ "error": "UMT GET /api/v2/app/preferences: 403" })
    );
    // Exactly two: the initial login and the one re-auth. The retry is not itself retried.
    assert_eq!(hits(upstream, "/api/v2/auth/login").await, 2);

    // The freshly issued SID was rejected too, so it was dropped rather than cached. Without
    // that, every later request reuses a known-bad session, gets a 403 and logs in again.
    let (status, _) = send_json(
        db.pool(),
        get("/api/qbit/app/preferences", Some(&cookie), ADMIN_IP),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(hits(upstream, "/api/v2/auth/login").await, 4);
}

#[tokio::test]
async fn wrong_credentials_are_a_200_upstream_and_still_a_failure_here() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    // UMT answers a bad password with `200 Fails.`, not a 4xx, so a status check alone would
    // cache an empty session and 500 on every request after it.
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    let (status, body) = send_json(
        db.pool(),
        get("/api/qbit/torrents/info", Some(&cookie), ADMIN_IP),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        body,
        json!({ "error": "UMT login failed: invalid credentials" })
    );
}

#[tokio::test]
async fn a_login_that_hands_back_no_session_cookie_is_a_failure() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).insert_header("set-cookie", "theme=dark; path=/"))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    let (status, body) = send_json(
        db.pool(),
        get("/api/qbit/torrents/info", Some(&cookie), ADMIN_IP),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body, json!({ "error": "UMT login: no SID in response" }));
}

// ── the binary download ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_finished_torrent_file_is_not_decoded_as_text() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    // Bencoded bytes that are not valid UTF-8. The ordinary proxy path reads the body as text,
    // which replaces these with U+FFFD and produces a `.torrent` no client will load.
    const TORRENT: &[u8] = b"d8:announce\xff\xfe\x00\x801:xe";
    Mock::given(method("GET"))
        .and(path("/api/v2/torrentcreator/torrentFile"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/x-bittorrent")
                .insert_header("content-disposition", "attachment; filename=\"a.torrent\"")
                .set_body_bytes(TORRENT),
        )
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    let response = app(db.pool().clone())
        .oneshot(get(
            "/api/qbit/torrentcreator/torrentFile?taskID=1",
            Some(&cookie),
            ADMIN_IP,
        ))
        .await
        .expect("route");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .expect("content type"),
        "application/x-bittorrent"
    );
    assert_eq!(
        response
            .headers()
            .get("content-disposition")
            .expect("content disposition"),
        "attachment; filename=\"a.torrent\""
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    assert_eq!(body.as_ref(), TORRENT);
}

#[tokio::test]
async fn a_torrent_file_download_without_the_headers_still_names_itself() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrentcreator/torrentFile"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"d1:xe".to_vec()))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    let response = app(db.pool().clone())
        .oneshot(get(
            "/api/qbit/torrentcreator/torrentFile",
            Some(&cookie),
            ADMIN_IP,
        ))
        .await
        .expect("route");
    assert_eq!(
        response
            .headers()
            .get("content-disposition")
            .expect("content disposition"),
        "attachment"
    );
}

#[tokio::test]
async fn a_failed_torrent_file_download_reports_the_upstream_status() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrentcreator/torrentFile"))
        .respond_with(ResponseTemplate::new(409))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    // The one route in this file where UMT's status reaches the caller. Everything else is a 500
    // whatever happened, which is the reference's behaviour and this is the reference's exception
    // to it.
    let (status, body) = send_json(
        db.pool(),
        get(
            "/api/qbit/torrentcreator/torrentFile?taskID=1",
            Some(&cookie),
            ADMIN_IP,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body,
        json!({ "error": "UMT GET /api/v2/torrentcreator/torrentFile: 409" })
    );
}

// ── the reproduced oddity ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_rejected_upload_answers_200_where_the_same_failure_on_a_form_post_is_a_500() {
    let _env = UMT_ENV.lock().await;
    let db = TestDb::new().await.expect("test db");
    let upstream = mock_umt().await;
    point_at(upstream);
    mount_login(upstream).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(415).set_body_string("Torrent file is not valid."))
        .mount(upstream)
        .await;
    let cookie = admin(db.pool()).await;

    // The reference's multipart branch never checks the status: it decodes the body and returns
    // it whatever UMT answered. So a rejected upload arrives as a 200 carrying UMT's error text,
    // while the identical failure on the form-encoded branch is a 500. Reproduced — the client
    // hook reads the text either way.
    let (status, body) = send_json(
        db.pool(),
        post(
            "/api/qbit/torrents/add",
            &cookie,
            "multipart/form-data; boundary=xyz",
            b"--xyz--\r\n",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!("Torrent file is not valid."));
}
