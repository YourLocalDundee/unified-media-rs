//! Watch parties, end to end through the real router.
//!
//! Driven with `oneshot` against an in-process app, as `auth_routes.rs` is: each test gets its own
//! database and there is no port to coordinate. One `Router` per test, cloned per request, because
//! the rate limiter lives in its state and several of these are about the limiter.
//!
//! The realtime half — the socket server the reference runs on :3002 — does not exist in this
//! service, so what is covered here is the durable lifecycle the socket half would rehydrate from:
//! who is in a party, what a member sees, and what happens to everyone else when one of them
//! leaves or the host ends it.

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

const ORIGIN: &str = "https://app.example.dev";
const IP: &str = "10.0.0.5";
/// Eight hours in milliseconds — a guest session's whole life.
const GUEST_TTL_MS: i64 = 8 * 60 * 60 * 1000;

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

// ── fixtures ──────────────────────────────────────────────────────────────────

/// A user, and a live session for them; returns the cookie value to present.
async fn user(pool: &SqlitePool, id: &str, display_name: &str) -> String {
    sqlx::query(
        "INSERT INTO users (id, username, password_hash, role, created_at, updated_at, is_active,
                            display_name)
         VALUES (?, ?, '', 'user', 0, 0, 1, ?)",
    )
    .bind(id)
    .bind(id)
    .bind(display_name)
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

/// The same, for an account the reference's `requireAuth()` would funnel to `/change-password`.
async fn user_owing_a_password_change(pool: &SqlitePool, id: &str) -> String {
    let cookie = user(pool, id, "Owing").await;
    sqlx::query("UPDATE users SET force_pw_change = 1 WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await
        .expect("set force_pw_change");
    cookie
}

/// A playable item, or a container with no file — the distinction a party turns on.
async fn item(pool: &SqlitePool, id: &str, media_type: &str, file_path: Option<&str>) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, file_path, added_at, updated_at)
         VALUES (?, ?, ?, ?, 0, 0)",
    )
    .bind(id)
    .bind(media_type)
    .bind(id)
    .bind(file_path)
    .execute(pool)
    .await
    .expect("insert media item");
}

/// A party with a join code the test chooses, so a case-sensitivity assertion cannot pass by
/// accident on a generated code that happens to be all digits.
async fn party_row(pool: &SqlitePool, id: &str, code: &str, host: &str, media_id: &str) {
    let now = um_auth::middleware::now_ms();
    sqlx::query(
        "INSERT INTO watch_parties (id, join_code, host_user_id, media_id, status, created_at,
                                    updated_at, last_position_ticks, last_paused)
         VALUES (?, ?, ?, ?, 'active', ?, ?, 0, 1)",
    )
    .bind(id)
    .bind(code)
    .bind(host)
    .bind(media_id)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await
    .expect("insert party");
    sqlx::query(
        "INSERT INTO watch_party_members (party_id, user_id, joined_at, left_at, is_host)
         VALUES (?, ?, ?, NULL, 1)",
    )
    .bind(id)
    .bind(host)
    .bind(now)
    .execute(pool)
    .await
    .expect("insert host member");
}

// ── requests ──────────────────────────────────────────────────────────────────

fn get(uri: &str, cookie: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().uri(uri).header("x-forwarded-for", IP);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    builder.body(Body::empty()).expect("build request")
}

fn post(uri: &str, cookie: Option<&str>, body: Value) -> Request<Body> {
    raw_post(uri, cookie, "application/json", body.to_string(), IP)
}

/// A POST with the content type and body given verbatim, for the routes that must not care.
fn raw_post(
    uri: &str,
    cookie: Option<&str>,
    content_type: &str,
    body: String,
    ip: &str,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("origin", ORIGIN)
        .header("x-forwarded-for", ip)
        .header("content-type", content_type);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    builder.body(Body::from(body)).expect("build request")
}

/// A request from an origin the allowlist does not carry, with or without a session, for the
/// assertion that the origin is what decides the answer.
fn cross_origin(method: &str, uri: &str, cookie: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("origin", "https://evil.example")
        .header("x-forwarded-for", IP)
        .header("content-type", "application/json");
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    builder.body(Body::from("{}")).expect("build request")
}

fn delete(uri: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .method("DELETE")
        .uri(uri)
        .header("origin", ORIGIN)
        .header("x-forwarded-for", IP)
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("build request")
}

async fn send(app: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.expect("route");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// The `Set-Cookie` a response carries for the session cookie, if any.
async fn send_with_cookie(
    app: &axum::Router,
    request: Request<Body>,
) -> (StatusCode, Value, Option<String>) {
    let response = app.clone().oneshot(request).await.expect("route");
    let status = response.status();
    let cookie = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("unified-session="))
        .map(str::to_string);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        cookie,
    )
}

fn text(body: &Value, key: &str) -> String {
    body[key]
        .as_str()
        .unwrap_or_else(|| panic!("{key} missing from {body}"))
        .to_string()
}

/// Open a party as `cookie` and return its id and join code.
async fn open_party(app: &axum::Router, cookie: &str, media_id: &str) -> (String, String) {
    let (status, body) = send(
        app,
        post("/api/party", Some(cookie), json!({ "mediaId": media_id })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    (text(&body, "partyId"), text(&body, "joinCode"))
}

async fn party_status(pool: &SqlitePool, party_id: &str) -> String {
    sqlx::query_scalar::<_, String>("SELECT status FROM watch_parties WHERE id = ?")
        .bind(party_id)
        .fetch_one(pool)
        .await
        .expect("party row")
}

async fn count(pool: &SqlitePool, sql: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

// ── opening a party ───────────────────────────────────────────────────────────

#[tokio::test]
async fn opening_a_party_seats_the_host_and_hands_back_a_join_link() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;

    let (status, body) = send(
        &app,
        post("/api/party", Some(&host), json!({ "mediaId": "m1" })),
    )
    .await;

    assert_eq!(status, StatusCode::CREATED);
    let party_id = text(&body, "partyId");
    let join_code = text(&body, "joinCode");
    assert_eq!(party_id.len(), 32);
    assert_eq!(join_code.len(), 6);
    assert!(
        join_code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
        "{join_code} is outside the invite-code alphabet"
    );
    // The invite link points at the player with the code already in it, which is what makes it
    // one-tap for someone who is not signed in.
    assert!(
        text(&body, "joinUrl").ends_with(&format!("/play/m1?party={join_code}")),
        "{body}"
    );

    assert_eq!(party_status(db.pool(), &party_id).await, "active");
    // The host's member row goes in with the party or neither does: `GET /api/party/{id}` checks
    // membership, so a party without one would 404 to the person who just opened it.
    let host_row: (i64, Option<i64>) = sqlx::query_as(
        "SELECT is_host, left_at FROM watch_party_members WHERE party_id = ? AND user_id = 'u1'",
    )
    .bind(&party_id)
    .fetch_one(db.pool())
    .await
    .expect("host member row");
    assert_eq!(host_row, (1, None));

    let audited: String =
        sqlx::query_scalar("SELECT event_type FROM audit_log WHERE user_id = 'u1'")
            .fetch_one(db.pool())
            .await
            .expect("audit row");
    assert_eq!(audited, "party_created");
}

#[tokio::test]
async fn a_container_with_no_file_cannot_host_a_party() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    // A series row is an FK target for its episodes and has nothing to play, so there is nothing
    // for a party to stay in sync on.
    item(db.pool(), "s1", "series", None).await;
    // An empty path is as unplayable as a missing one, which is what the reference's `!file_path`
    // test means.
    item(db.pool(), "s2", "movie", Some("")).await;

    for id in ["s1", "s2"] {
        let (status, body) = send(
            &app,
            post("/api/party", Some(&host), json!({ "mediaId": id })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{id}");
        assert_eq!(
            body,
            json!({ "error": "This item is not directly playable" })
        );
    }
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM watch_parties").await,
        0
    );
}

#[tokio::test]
async fn an_item_that_does_not_exist_is_a_different_400() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;

    let (status, body) = send(
        &app,
        post("/api/party", Some(&host), json!({ "mediaId": "nope" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "Media item not found" }));
}

#[tokio::test]
async fn every_shape_of_missing_media_id_gets_the_same_400() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    let expected = json!({ "error": "mediaId is required" });

    // An absent body, a body with the field missing, and an empty string.
    for body in [json!(null), json!({}), json!({ "mediaId": "" })] {
        let (status, answer) = send(&app, post("/api/party", Some(&host), body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(answer, expected, "{body}");
    }

    // A malformed body under `application/json`. Measured against the running reference this is
    // `400 {"error":"joinCode is required"}` on the sibling route — the parse failure is folded
    // into the missing-field answer, not reported as a parse failure. axum's `Json` extractor
    // would answer a plain-text 400 here, which is not the error envelope the contract uses.
    let (status, answer) = send(
        &app,
        raw_post(
            "/api/party",
            Some(&host),
            "application/json",
            "not json".to_string(),
            IP,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer, expected);

    // And the other half of the same rule: the reference consults no `Content-Type` at all, so a
    // JSON body labelled `text/plain` is parsed. `Json` would answer 415.
    let (status, _) = send(
        &app,
        raw_post(
            "/api/party",
            Some(&host),
            "text/plain",
            json!({ "mediaId": "m1" }).to_string(),
            IP,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn hosting_needs_a_session_and_a_same_origin_request() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;

    let (status, body) = send(&app, post("/api/party", None, json!({ "mediaId": "m1" }))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, json!({ "error": "Unauthorized" }));

    let cross = Request::builder()
        .method("POST")
        .uri("/api/party")
        .header("origin", "https://evil.example")
        .header("content-type", "application/json")
        .header("cookie", &host)
        .body(Body::from(json!({ "mediaId": "m1" }).to_string()))
        .expect("build request");
    let (status, body) = send(&app, cross).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({ "error": "Forbidden" }));

    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM watch_parties").await,
        0
    );
}

// ── the preamble the four mutating routes share ───────────────────────────────

#[tokio::test]
async fn a_cross_origin_request_is_forbidden_before_it_is_unauthorized() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AB12CD", "u1", "m1").await;

    // Measured at the reference: `POST /api/party/join` from a foreign origin with no cookie is
    // 403, and the same request from a good origin with no cookie is the auth refusal. So the
    // answer is decided by the origin alone, and a cross-origin probe never learns whether the
    // browser it came from was signed in. Taking `RequireUser` as an extractor would put the
    // session check first and answer 401 to half of these.
    for (method, uri) in [
        ("POST", "/api/party"),
        ("POST", "/api/party/join"),
        ("DELETE", "/api/party/p1"),
        ("POST", "/api/party/p1/leave"),
    ] {
        for cookie in [None, Some(host.as_str())] {
            let signed_in = cookie.is_some();
            let (status, body) = send(&app, cross_origin(method, uri, cookie)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri} {signed_in}");
            assert_eq!(
                body,
                json!({ "error": "Forbidden" }),
                "{method} {uri} {signed_in}"
            );
        }
    }

    // The 401 the anonymous half of that must not be mistaken for.
    let (status, body) = send(
        &app,
        post("/api/party/join", None, json!({ "joinCode": "AB12CD" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, json!({ "error": "Unauthorized" }));

    // Nothing moved through any of it.
    assert_eq!(party_status(db.pool(), "p1").await, "active");
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM watch_party_members WHERE left_at IS NULL"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn an_account_owing_a_password_change_can_do_nothing_with_a_party() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AB12CD", "u1", "m1").await;
    let owing = user_owing_a_password_change(db.pool(), "u2").await;

    // `requireAuth()` funnels such a session to /change-password, so none of the five gated
    // routes is reachable until the password is changed — including the GET, which the reference
    // guards with `requireAuth()` and not with `verifyOrigin()`. Rendered as a 403 rather than
    // the redirect, under the departure in docs/auth-model.md.
    let expected = json!({ "error": "Password change required" });
    let requests = [
        post("/api/party", Some(&owing), json!({ "mediaId": "m1" })),
        post(
            "/api/party/join",
            Some(&owing),
            json!({ "joinCode": "AB12CD" }),
        ),
        get("/api/party/p1", Some(&owing)),
        delete("/api/party/p1", &owing),
        post("/api/party/p1/leave", Some(&owing), json!({})),
    ];
    for request in requests {
        let uri = request.uri().to_string();
        let method = request.method().to_string();
        let (status, body) = send(&app, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
        assert_eq!(body, expected, "{method} {uri}");
    }

    // An account that owes nothing still gets through, so the gate is the flag and not the route.
    let (status, _) = send(&app, get("/api/party/p1", Some(&host))).await;
    assert_eq!(status, StatusCode::OK);

    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM watch_parties WHERE status = 'active'"
        )
        .await,
        1
    );
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM watch_party_members").await,
        1
    );
}

#[tokio::test]
async fn ten_parties_an_hour_and_then_a_429() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    let other = user(db.pool(), "u2", "Ann").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;

    for i in 0..10 {
        let (status, _) = send(
            &app,
            post("/api/party", Some(&host), json!({ "mediaId": "m1" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "party {i}");
    }

    let response = app
        .clone()
        .oneshot(post("/api/party", Some(&host), json!({ "mediaId": "m1" })))
        .await
        .expect("route");
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    // Floored at one second: `Retry-After: 0` reads as "retry immediately".
    let retry: i64 = response
        .headers()
        .get("retry-after")
        .expect("retry-after")
        .to_str()
        .expect("ascii")
        .parse()
        .expect("seconds");
    assert!(retry >= 1, "{retry}");

    // Keyed per user, so nobody else is caught by it.
    let (status, _) = send(
        &app,
        post("/api/party", Some(&other), json!({ "mediaId": "m1" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

// ── joining ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn joining_by_code_is_idempotent() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    let guest = user(db.pool(), "u2", "Ann").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    let (party_id, code) = open_party(&app, &host, "m1").await;

    for _ in 0..3 {
        let (status, body) = send(
            &app,
            post("/api/party/join", Some(&guest), json!({ "joinCode": code })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({ "partyId": party_id, "mediaId": "m1", "joinCode": code })
        );
    }

    // `UNIQUE(party_id, user_id)` turns a repeat join into a reactivation rather than a duplicate.
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM watch_party_members WHERE user_id = 'u2'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_party_can_be_joined_by_id_and_the_code_wins_when_both_are_given() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    // The host has only to exist here: the party row has a foreign key to a real user.
    user(db.pool(), "u1", "Joe").await;
    let guest = user(db.pool(), "u2", "Ann").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    item(db.pool(), "m2", "movie", Some("/films/b.mkv")).await;
    party_row(db.pool(), "p1", "AAA111", "u1", "m1").await;
    party_row(db.pool(), "p2", "BBB222", "u1", "m2").await;

    let (status, body) = send(
        &app,
        post("/api/party/join", Some(&guest), json!({ "partyId": "p1" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text(&body, "partyId"), "p1");

    // The reference's ternary tests `joinCode` first, so a request carrying both lands in the
    // party the code names.
    let (status, body) = send(
        &app,
        post(
            "/api/party/join",
            Some(&guest),
            json!({ "joinCode": "BBB222", "partyId": "p1" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text(&body, "partyId"), "p2");
}

#[tokio::test]
async fn a_lowercase_code_is_refused_on_join_and_accepted_on_the_guest_route() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    // The host has only to exist here: the party row has a foreign key to a real user.
    user(db.pool(), "u1", "Joe").await;
    let member = user(db.pool(), "u2", "Ann").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AB12CD", "u1", "m1").await;

    // Reproduced, not reconciled: `/api/party/join` compares the code exactly and
    // `/api/party/guest-session` upper-cases it first. So the same code typed into the join box
    // fails where it works from an invite link.
    let (status, body) = send(
        &app,
        post(
            "/api/party/join",
            Some(&member),
            json!({ "joinCode": "ab12cd" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({ "error": "Party not found or already ended" }));

    let (status, body) = send(
        &app,
        post(
            "/api/party/guest-session",
            None,
            json!({ "joinCode": "ab12cd" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text(&body, "partyId"), "p1");
}

#[tokio::test]
async fn failed_lookups_are_throttled_on_their_own_bucket() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    let scanner = user(db.pool(), "u2", "Ann").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    let (_, code) = open_party(&app, &host, "m1").await;

    // Ten misses are answered as misses. Without a bucket of their own, throttling a scan of the
    // 36^6 code space would mean throttling joining, and eight people joining at once looks
    // exactly like the start of a scan.
    for i in 0..10 {
        let (status, body) = send(
            &app,
            post(
                "/api/party/join",
                Some(&scanner),
                json!({ "joinCode": format!("ZZZ{i:03}") }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "attempt {i}");
        assert_eq!(body, json!({ "error": "Party not found or already ended" }));
    }

    let (status, body) = send(
        &app,
        post(
            "/api/party/join",
            Some(&scanner),
            json!({ "joinCode": "ZZZ999" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        body,
        json!({ "error": "Too many failed join attempts. Try again later." })
    );

    // The join allowance is 30 an hour and eleven of it is spent, so a real code still works.
    let (status, _) = send(
        &app,
        post(
            "/api/party/join",
            Some(&scanner),
            json!({ "joinCode": code }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn joining_with_neither_field_is_a_400() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let member = user(db.pool(), "u2", "Ann").await;
    let expected = json!({ "error": "joinCode or partyId is required" });

    for body in [
        json!(null),
        json!({}),
        json!({ "joinCode": "", "partyId": "" }),
    ] {
        let (status, answer) =
            send(&app, post("/api/party/join", Some(&member), body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(answer, expected, "{body}");
    }

    let (status, answer) = send(
        &app,
        raw_post(
            "/api/party/join",
            Some(&member),
            "application/json",
            "{oops".to_string(),
            IP,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer, expected);
}

#[tokio::test]
async fn an_ended_party_cannot_be_joined_by_code_or_by_id() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    let member = user(db.pool(), "u2", "Ann").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    let (party_id, code) = open_party(&app, &host, "m1").await;

    let (status, _) = send(&app, delete(&format!("/api/party/{party_id}"), &host)).await;
    assert_eq!(status, StatusCode::OK);

    for body in [json!({ "joinCode": code }), json!({ "partyId": party_id })] {
        let (status, answer) =
            send(&app, post("/api/party/join", Some(&member), body.clone())).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(
            answer,
            json!({ "error": "Party not found or already ended" })
        );
    }
}

// ── who can see a party ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_member_sees_the_party_and_an_outsider_cannot_tell_it_exists() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    let outsider = user(db.pool(), "u3", "Eve").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    let (party_id, code) = open_party(&app, &host, "m1").await;

    let (status, body) = send(&app, get(&format!("/api/party/{party_id}"), Some(&host))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], json!(party_id));
    assert_eq!(body["joinCode"], json!(code));
    assert_eq!(body["mediaId"], json!("m1"));
    assert_eq!(body["hostUserId"], json!("u1"));
    assert_eq!(body["status"], json!("active"));

    // A non-member gets the answer a missing party gets, byte for byte. A 403 would confirm that
    // a guessed id is real, which is the only thing an outsider could learn from this route.
    let (member_missing, missing_body) = send(
        &app,
        get(&format!("/api/party/{party_id}"), Some(&outsider)),
    )
    .await;
    let (absent, absent_body) = send(&app, get("/api/party/nosuchparty", Some(&outsider))).await;
    assert_eq!(member_missing, StatusCode::NOT_FOUND);
    assert_eq!(absent, StatusCode::NOT_FOUND);
    assert_eq!(missing_body, absent_body);
    assert_eq!(
        missing_body,
        json!({ "error": "Party not found or already ended" })
    );

    // And it is still a gated route.
    let (status, _) = send(&app, get(&format!("/api/party/{party_id}"), None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_member_list_is_in_join_order_and_flags_the_host() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    let ann = user(db.pool(), "u2", "Ann").await;
    let bob = user(db.pool(), "u3", "").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AAA111", "u1", "m1").await;

    // Distinct join timestamps, because the ordering column is a millisecond clock.
    for (cookie, at) in [(&ann, 10), (&bob, 20)] {
        send(
            &app,
            post("/api/party/join", Some(cookie), json!({ "partyId": "p1" })),
        )
        .await;
        sqlx::query(
            "UPDATE watch_party_members SET joined_at = ? WHERE user_id = ? AND party_id = 'p1'",
        )
        .bind(at)
        .bind(if std::ptr::eq(cookie, &ann) {
            "u2"
        } else {
            "u3"
        })
        .execute(db.pool())
        .await
        .expect("stamp join time");
    }
    sqlx::query("UPDATE watch_party_members SET joined_at = 5 WHERE user_id = 'u1'")
        .execute(db.pool())
        .await
        .expect("stamp host join time");

    let (status, body) = send(&app, get("/api/party/p1", Some(&host))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["members"],
        json!([
            { "userId": "u1", "displayName": "Joe", "isHost": true },
            { "userId": "u2", "displayName": "Ann", "isHost": false },
            // An empty display name is a value, so `COALESCE` keeps it rather than falling back
            // to the username. Only a NULL falls back.
            { "userId": "u3", "displayName": "", "isHost": false },
        ])
    );
}

#[tokio::test]
async fn a_kicked_member_is_out_and_rejoining_does_not_bring_them_back() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    let ann = user(db.pool(), "u2", "Ann").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AAA111", "u1", "m1").await;
    send(
        &app,
        post("/api/party/join", Some(&ann), json!({ "partyId": "p1" })),
    )
    .await;

    sqlx::query(
        "UPDATE watch_party_members SET kicked_at = 99 WHERE party_id = 'p1' AND user_id = 'u2'",
    )
    .execute(db.pool())
    .await
    .expect("kick");

    // `upsert_member` clears `left_at` and deliberately leaves `kicked_at` alone, so the rejoin
    // is answered 200 and still does not put them back in the party.
    let (status, _) = send(
        &app,
        post("/api/party/join", Some(&ann), json!({ "partyId": "p1" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = send(&app, get("/api/party/p1", Some(&ann))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (_, body) = send(&app, get("/api/party/p1", Some(&host))).await;
    assert_eq!(body["members"].as_array().expect("members").len(), 1);
}

// ── leaving and ending ────────────────────────────────────────────────────────

#[tokio::test]
async fn the_host_leaving_does_not_end_the_party_for_the_others() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    let ann = user(db.pool(), "u2", "Ann").await;
    let bob = user(db.pool(), "u3", "Bob").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AAA111", "u1", "m1").await;
    for cookie in [&ann, &bob] {
        send(
            &app,
            post("/api/party/join", Some(cookie), json!({ "partyId": "p1" })),
        )
        .await;
    }

    let (status, body) = send(&app, post("/api/party/p1/leave", Some(&host), json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));

    // Only an empty party ends. The host is not special here, and the two who stayed are
    // unaffected — same party, same id, still active.
    assert_eq!(party_status(db.pool(), "p1").await, "active");
    let (status, body) = send(&app, get("/api/party/p1", Some(&ann))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["hostUserId"], json!("u1"));
    let remaining: Vec<String> = body["members"]
        .as_array()
        .expect("members")
        .iter()
        .map(|member| member["userId"].as_str().expect("user id").to_string())
        .collect();
    assert_eq!(remaining, vec!["u2".to_string(), "u3".to_string()]);

    // The host who walked out is a non-member now, so the route is opaque to them too.
    let (status, _) = send(&app, get("/api/party/p1", Some(&host))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_last_member_out_ends_the_party() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    let ann = user(db.pool(), "u2", "Ann").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AAA111", "u1", "m1").await;
    send(
        &app,
        post("/api/party/join", Some(&ann), json!({ "partyId": "p1" })),
    )
    .await;

    send(&app, post("/api/party/p1/leave", Some(&host), json!({}))).await;
    assert_eq!(party_status(db.pool(), "p1").await, "active");

    send(&app, post("/api/party/p1/leave", Some(&ann), json!({}))).await;
    assert_eq!(party_status(db.pool(), "p1").await, "ended");
    let ended_at: Option<i64> =
        sqlx::query_scalar("SELECT ended_at FROM watch_parties WHERE id = 'p1'")
            .fetch_one(db.pool())
            .await
            .expect("party row");
    assert!(ended_at.is_some());

    // The code is dead with it.
    let (status, _) = send(
        &app,
        post(
            "/api/party/join",
            Some(&ann),
            json!({ "joinCode": "AAA111" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn ending_a_party_removes_it_for_every_member_at_once() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    let ann = user(db.pool(), "u2", "Ann").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AAA111", "u1", "m1").await;
    send(
        &app,
        post("/api/party/join", Some(&ann), json!({ "partyId": "p1" })),
    )
    .await;
    assert_eq!(
        send(&app, get("/api/party/p1", Some(&ann))).await.0,
        StatusCode::OK
    );

    let (status, body) = send(&app, delete("/api/party/p1", &host)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));

    // Ending is not leaving: the member rows are left alone and the party is what stops
    // resolving, so everyone still in it loses it at the same moment.
    for cookie in [&host, &ann] {
        let (status, answer) = send(&app, get("/api/party/p1", Some(cookie))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            answer,
            json!({ "error": "Party not found or already ended" })
        );
    }
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM watch_party_members WHERE party_id = 'p1' AND left_at IS NULL"
        )
        .await,
        2
    );

    // Ending it again is a no-op rather than an error: the update is guarded on `status =
    // 'active'` and the host still resolves.
    let (status, body) = send(&app, delete("/api/party/p1", &host)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
}

#[tokio::test]
async fn only_the_host_can_end_a_party() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    let ann = user(db.pool(), "u2", "Ann").await;
    let outsider = user(db.pool(), "u3", "Eve").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AAA111", "u1", "m1").await;
    send(
        &app,
        post("/api/party/join", Some(&ann), json!({ "partyId": "p1" })),
    )
    .await;

    for cookie in [&ann, &outsider] {
        let (status, body) = send(&app, delete("/api/party/p1", cookie)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, json!({ "error": "Only the host can end the party" }));
    }
    assert_eq!(party_status(db.pool(), "p1").await, "active");

    // A party that does not exist is a 404, so unlike `GET`, `DELETE` tells any signed-in caller
    // whether a party id is real. That is the reference's behaviour and it is reproduced.
    let (status, body) = send(&app, delete("/api/party/nosuchparty", &outsider)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({ "error": "Party not found" }));

    let (status, _) = send(&app, delete("/api/party/p1", &host)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn leaving_a_party_you_were_never_in_changes_nothing() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    // The host has only to exist here: the party row has a foreign key to a real user.
    user(db.pool(), "u1", "Joe").await;
    let outsider = user(db.pool(), "u3", "Eve").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AAA111", "u1", "m1").await;

    // No existence check and no membership check, in the reference either. Nothing is disclosed
    // and nothing is written.
    for uri in ["/api/party/p1/leave", "/api/party/nosuchparty/leave"] {
        let (status, body) = send(&app, post(uri, Some(&outsider), json!({}))).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(body, json!({ "ok": true }));
    }
    assert_eq!(party_status(db.pool(), "p1").await, "active");
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM watch_party_members WHERE user_id = 'u3'"
        )
        .await,
        0
    );

    // Still gated, and still origin-checked.
    let (status, _) = send(&app, post("/api/party/p1/leave", None, json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ── guests ────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_guest_session_mints_a_throwaway_account_seats_it_and_signs_it_in() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    // The host has only to exist here: the party row has a foreign key to a real user.
    user(db.pool(), "u1", "Joe").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AB12CD", "u1", "m1").await;

    let (status, body, cookie) = send_with_cookie(
        &app,
        post(
            "/api/party/guest-session",
            None,
            json!({ "joinCode": "AB12CD", "displayName": "Ann" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "mediaId": "m1", "partyId": "p1", "joinCode": "AB12CD" })
    );

    let cookie = cookie.expect("a session cookie");
    assert!(
        cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"),
        "{cookie}"
    );
    assert!(
        cookie.contains(&format!("Max-Age={}", GUEST_TTL_MS / 1000)),
        "{cookie}"
    );

    // What keeps this from being an open registration endpoint is the shape of what it makes: an
    // empty password hash that nothing verifies against, an opaque username, and the guest flag.
    let (username, hash, is_guest, display): (String, String, i64, Option<String>) =
        sqlx::query_as(
            "SELECT username, password_hash, is_guest, display_name FROM users WHERE is_guest = 1",
        )
        .fetch_one(db.pool())
        .await
        .expect("guest user");
    assert!(username.starts_with("guest_"), "{username}");
    assert_eq!(username.len(), "guest_".len() + 12);
    assert_eq!(hash, "");
    assert_eq!(is_guest, 1);
    assert_eq!(display.as_deref(), Some("Ann"));

    // The session it set actually authenticates, and the guest is already in the party.
    let presented = cookie.split(';').next().expect("cookie pair").to_string();
    let (status, detail) = send(&app, get("/api/party/p1", Some(&presented))).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<&str> = detail["members"]
        .as_array()
        .expect("members")
        .iter()
        .map(|member| member["displayName"].as_str().expect("name"))
        .collect();
    assert_eq!(names, vec!["Joe", "Ann"]);
}

#[tokio::test]
async fn a_guest_name_is_trimmed_truncated_and_falls_back_to_guest() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    // The host has only to exist here: the party row has a foreign key to a real user.
    user(db.pool(), "u1", "Joe").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AB12CD", "u1", "m1").await;

    let long = "x".repeat(40);
    let cases: [(Value, &str); 4] = [
        (json!({ "joinCode": "AB12CD" }), "Guest"),
        (
            json!({ "joinCode": "AB12CD", "displayName": "   " }),
            "Guest",
        ),
        (
            json!({ "joinCode": "AB12CD", "displayName": "  Ann  " }),
            "Ann",
        ),
        (
            json!({ "joinCode": "AB12CD", "displayName": long }),
            &"x".repeat(32),
        ),
    ];
    for (body, expected) in cases {
        let before = count(db.pool(), "SELECT COUNT(*) FROM users WHERE is_guest = 1").await;
        let (status, _) = send(&app, post("/api/party/guest-session", None, body.clone())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let name: Option<String> = sqlx::query_scalar(
            "SELECT display_name FROM users WHERE is_guest = 1 ORDER BY rowid DESC LIMIT 1",
        )
        .fetch_one(db.pool())
        .await
        .expect("guest user");
        assert_eq!(name.as_deref(), Some(expected), "{body}");
        assert_eq!(
            count(db.pool(), "SELECT COUNT(*) FROM users WHERE is_guest = 1").await,
            before + 1
        );
    }
}

#[tokio::test]
async fn a_guest_session_is_refused_before_anything_is_created() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());

    // No code, an empty code, an unparseable body — all the same 400.
    for body in [json!(null), json!({}), json!({ "joinCode": "" })] {
        let (status, answer) =
            send(&app, post("/api/party/guest-session", None, body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(answer, json!({ "error": "joinCode is required" }), "{body}");
    }

    // A code no party has: a 404 rather than an account.
    let (status, answer) = send(
        &app,
        post(
            "/api/party/guest-session",
            None,
            json!({ "joinCode": "ZZZ999" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        answer,
        json!({ "error": "Party not found or already ended" })
    );

    // A cross-origin attempt is refused ahead of the rate limit, so it cannot spend somebody
    // else's allowance.
    let cross = Request::builder()
        .method("POST")
        .uri("/api/party/guest-session")
        .header("origin", "https://evil.example")
        .header("content-type", "application/json")
        .body(Body::from(json!({ "joinCode": "ZZZ999" }).to_string()))
        .expect("build request");
    let (status, _) = send(&app, cross).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    assert_eq!(count(db.pool(), "SELECT COUNT(*) FROM users").await, 0);
    assert_eq!(count(db.pool(), "SELECT COUNT(*) FROM sessions").await, 0);
}

#[tokio::test]
async fn a_field_of_the_wrong_type_is_refused_rather_than_carried_forward() {
    // The one place the typed bodies stop matching `req.json().catch(() => null)`. Each of these
    // was sent at the running reference; the status it answered is in the comment beside it. All
    // three are refusals there too, and none of them writes a row on either side, so the typed
    // structs stay and the difference is recorded instead.
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let host = user(db.pool(), "u1", "Joe").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AB12CD", "u1", "m1").await;

    // Reference: 400 `Media item not found` — the number reaches the lookup and misses.
    let (status, answer) = send(
        &app,
        post("/api/party", Some(&host), json!({ "mediaId": 5 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer, json!({ "error": "mediaId is required" }));

    // Reference: 404 `Party not found or already ended`, for the same reason.
    let (status, answer) = send(
        &app,
        post("/api/party/join", Some(&host), json!({ "joinCode": 5 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        answer,
        json!({ "error": "joinCode or partyId is required" })
    );

    // Reference: **500**. It reaches `body.joinCode.toUpperCase()` on a number and throws. This
    // is the one of the three where refusing beats reproducing.
    let (status, answer) = send(
        &app,
        post("/api/party/guest-session", None, json!({ "joinCode": 5 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer, json!({ "error": "joinCode is required" }));

    // Nothing was created by any of them.
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM watch_parties").await,
        1
    );
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM users WHERE is_guest = 1").await,
        0
    );
}

#[tokio::test]
async fn guest_sessions_are_throttled_per_address() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());

    // Ten an address per fifteen minutes. Counted whether or not the code was real, so a scan
    // for live invite codes from one address runs out before it gets anywhere.
    for i in 0..10 {
        let (status, _) = send(
            &app,
            raw_post(
                "/api/party/guest-session",
                None,
                "application/json",
                json!({ "joinCode": format!("ZZZ{i:03}") }).to_string(),
                "10.0.0.7",
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "attempt {i}");
    }
    let (status, body) = send(
        &app,
        raw_post(
            "/api/party/guest-session",
            None,
            "application/json",
            json!({ "joinCode": "ZZZ999" }).to_string(),
            "10.0.0.7",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        body,
        json!({ "error": "Too many attempts. Try again later." })
    );

    // Another address is unaffected.
    let (status, _) = send(
        &app,
        raw_post(
            "/api/party/guest-session",
            None,
            "application/json",
            json!({ "joinCode": "ZZZ999" }).to_string(),
            "10.0.0.8",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_guest_session_lasts_eight_hours_rather_than_thirty_days() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    // The host has only to exist here: the party row has a foreign key to a real user.
    user(db.pool(), "u1", "Joe").await;
    item(db.pool(), "m1", "movie", Some("/films/a.mkv")).await;
    party_row(db.pool(), "p1", "AB12CD", "u1", "m1").await;

    let request = Request::builder()
        .method("POST")
        .uri("/api/party/guest-session")
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .header("x-forwarded-for", "10.0.0.9")
        .header(
            "user-agent",
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X)",
        )
        .body(Body::from(json!({ "joinCode": "AB12CD" }).to_string()))
        .expect("build request");
    let (status, _) = send(&app, request).await;
    assert_eq!(status, StatusCode::OK);

    // The row expires on its own, so no cleanup job is needed for stale guests.
    let (created, expires, ip, device): (i64, i64, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT s.created_at, s.expires_at, s.ip_address, s.device_name
         FROM sessions s JOIN users u ON u.id = s.user_id WHERE u.is_guest = 1",
        )
        .fetch_one(db.pool())
        .await
        .expect("guest session row");
    assert_eq!(expires - created, GUEST_TTL_MS);
    // Written directly rather than through the standard session helper, so the columns that
    // helper fills are filled here too and a guest is not a hole in the sessions list.
    assert_eq!(ip.as_deref(), Some("10.0.0.9"));
    assert!(device.is_some_and(|name| !name.is_empty()));
}

// ── routing ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_named_routes_are_not_shadowed_by_the_party_id_route() {
    let db = TestDb::new().await.expect("test db");
    let app = app(db.pool().clone());
    let member = user(db.pool(), "u2", "Ann").await;

    // `/api/party/join` and `/api/party/guest-session` sit where `{party_id}` would match. The
    // static paths win, so a GET on one is a 405 rather than a lookup for a party called "join".
    for uri in ["/api/party/join", "/api/party/guest-session"] {
        let (status, _) = send(&app, get(uri, Some(&member))).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{uri}");
    }

    // And `/api/party` itself takes no GET.
    let (status, _) = send(&app, get("/api/party", Some(&member))).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}
