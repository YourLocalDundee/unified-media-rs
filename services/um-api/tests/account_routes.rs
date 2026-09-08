//! The account surface end to end: profile fields, sessions, history, passwords and the
//! registration entry points.
//!
//! Driven with `oneshot` against the real router, as `auth_routes.rs` is. Sessions are inserted
//! directly rather than earned through `/api/auth/login`: these tests need to name a session id,
//! and a bcrypt verify per request would dominate the runtime without covering anything sign-in
//! does not already cover.
//!
//! Two things are deliberately repeated across the groups below, because they are the two
//! properties the whole surface rests on. Every mutating route is checked to refuse a
//! **cross-origin** request before it says anything about the session, and every route that names
//! a row is checked to be scoped to the **caller's own** user — an id belonging to somebody else
//! must not be reachable, and must survive the attempt.

use std::sync::{Arc, LazyLock};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use tower::ServiceExt;
use um_api::{router, AppState};
use um_auth::admin_network::AdminNetwork;
use um_auth::client_ip::ProxyConfig;
use um_auth::csrf::AllowedOrigins;
use um_auth::extract::AuthContext;
use um_db::testing::TestDb;

const ORIGIN: &str = "https://app.example.dev";
const PASSWORD: &str = "Str0ng!Passphrase";
const NEW_PASSWORD: &str = "N3w!Passphrase";

/// Hashed once for the whole binary. bcrypt at cost 12 in a debug build is the most expensive
/// thing in this file, and every account that needs a real password can share one hash.
static PASSWORD_HASH: LazyLock<String> =
    LazyLock::new(|| um_auth::password::hash_password(PASSWORD).expect("hash"));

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

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64
}

/// An account with an unusable password hash — enough for everything but the password routes.
async fn insert_user(pool: &SqlitePool, id: &str, username: &str, force_pw_change: i64) {
    insert_user_with_hash(pool, id, username, force_pw_change, "not-a-hash").await;
}

/// An account whose password is [`PASSWORD`].
async fn insert_user_with_password(
    pool: &SqlitePool,
    id: &str,
    username: &str,
    force_pw_change: i64,
) {
    insert_user_with_hash(pool, id, username, force_pw_change, &PASSWORD_HASH).await;
}

async fn insert_user_with_hash(
    pool: &SqlitePool,
    id: &str,
    username: &str,
    force_pw_change: i64,
    hash: &str,
) {
    sqlx::query(
        "INSERT INTO users (id, username, email, password_hash, role, created_at, updated_at,
                            is_active, force_pw_change)
         VALUES (?, ?, ?, ?, 'user', 0, 0, 1, ?)",
    )
    .bind(id)
    .bind(username)
    .bind(format!("{username}@example.test"))
    .bind(hash)
    .bind(force_pw_change)
    .execute(pool)
    .await
    .expect("insert user");
}

/// A session that resolves as current, so the id the test holds stays the id the server knows.
async fn insert_session(pool: &SqlitePool, id: &str, user_id: &str) {
    insert_session_row(pool, id, user_id, now_ms(), None, "curl/8").await;
}

async fn insert_session_row(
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

/// A request with the knobs every test in this file varies: method, cookie, origin and body.
fn request(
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

async fn raw(app: &axum::Router, request: Request<Body>) -> Response {
    app.clone().oneshot(request).await.expect("route")
}

async fn read(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn send(app: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    read(raw(app, request).await).await
}

/// A signed-in mutation from `s1`, the ordinary case in most of these tests.
async fn as_user(pool: &SqlitePool, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    send(
        &app(pool.clone()),
        request(
            method,
            uri,
            Some("s1"),
            Some(ORIGIN),
            Some(&body.to_string()),
        ),
    )
    .await
}

async fn get_as_user(pool: &SqlitePool, uri: &str) -> (StatusCode, Value) {
    send(
        &app(pool.clone()),
        request("GET", uri, Some("s1"), None, None),
    )
    .await
}

/// One column of the `users` row, as text — enough to assert NULL apart from a value.
async fn user_column(pool: &SqlitePool, user_id: &str, column: &str) -> Option<String> {
    let sql = format!("SELECT CAST({column} AS TEXT) FROM users WHERE id = ?");
    sqlx::query(&sql)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .expect("read user")
        .try_get::<Option<String>, _>(0)
        .expect("column as text")
}

async fn seed_one_user(pool: &SqlitePool) {
    insert_user(pool, "u1", "joe", 0).await;
    insert_session(pool, "s1", "u1").await;
}

// ---------------------------------------------------------------------------------------------
// The preamble every mutating account route shares
// ---------------------------------------------------------------------------------------------

/// Every mutating route in the group, with a body that would otherwise be accepted.
fn mutating_routes() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "PATCH",
            "/api/auth/profile/display-name",
            json!({ "displayName": "Joe" }),
        ),
        (
            "PATCH",
            "/api/auth/profile/email",
            json!({ "email": "joe@example.test" }),
        ),
        (
            "PATCH",
            "/api/auth/profile/demographics",
            json!({ "bio": "hello" }),
        ),
        (
            "PATCH",
            "/api/auth/profile/default-quality-profile",
            json!({ "profileId": null }),
        ),
        ("DELETE", "/api/auth/profile/sessions/other", json!({})),
        (
            "POST",
            "/api/auth/profile/sessions/revoke-others",
            json!({}),
        ),
    ]
}

#[tokio::test]
async fn a_cross_origin_mutation_is_refused_before_the_session_is_considered() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    for (method, uri, body) in mutating_routes() {
        // Signed in, wrong origin.
        let (status, answer) = send(
            &app(db.pool().clone()),
            request(
                method,
                uri,
                Some("s1"),
                Some("https://evil.example"),
                Some(&body.to_string()),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
        assert_eq!(answer, json!({ "error": "Forbidden" }), "{method} {uri}");

        // Not signed in, wrong origin: the identical 403, so a cross-origin probe cannot tell a
        // signed-in browser from a signed-out one.
        let (status, answer) = send(
            &app(db.pool().clone()),
            request(
                method,
                uri,
                None,
                Some("https://evil.example"),
                Some(&body.to_string()),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
        assert_eq!(answer, json!({ "error": "Forbidden" }), "{method} {uri}");
    }

    assert_eq!(user_column(db.pool(), "u1", "display_name").await, None);
}

#[tokio::test]
async fn every_account_route_that_changes_something_needs_a_session() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    for (method, uri, body) in mutating_routes() {
        let (status, answer) = send(
            &app(db.pool().clone()),
            request(method, uri, None, Some(ORIGIN), Some(&body.to_string())),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
        assert_eq!(answer, json!({ "error": "Unauthorized" }), "{method} {uri}");
    }
}

#[tokio::test]
async fn an_account_owing_a_password_change_reaches_nothing_but_the_handover_route() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 1).await;
    insert_session(db.pool(), "s1", "u1").await;

    for (method, uri, body) in mutating_routes() {
        let (status, answer) = as_user(db.pool(), method, uri, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
        assert_eq!(
            answer,
            json!({ "error": "Password change required" }),
            "{method} {uri}"
        );
    }

    // The two reads are gated the same way — `requireAuth()` funnels the session away from both.
    for uri in ["/api/auth/profile/sessions", "/api/auth/history"] {
        let (status, _) = get_as_user(db.pool(), uri).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
}

// ---------------------------------------------------------------------------------------------
// Display name
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_display_name_is_trimmed_and_an_empty_one_is_stored_as_null() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    let (status, body) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/display-name",
        json!({ "displayName": "  Joe Bloggs  " }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(
        user_column(db.pool(), "u1", "display_name").await,
        Some("Joe Bloggs".to_string())
    );

    // NULL rather than '', so the UI's `display_name ?? username` fallback works with a plain
    // null test.
    let (status, _) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/display-name",
        json!({ "displayName": "   " }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(user_column(db.pool(), "u1", "display_name").await, None);
}

#[tokio::test]
async fn a_display_name_is_measured_in_characters_not_bytes() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    // 64 multi-byte characters is 128 bytes and must be accepted: JavaScript counts UTF-16 units,
    // and a byte count would refuse a name the reference stores.
    let sixty_four = "é".repeat(64);
    let (status, _) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/display-name",
        json!({ "displayName": sixty_four.clone() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        user_column(db.pool(), "u1", "display_name").await,
        Some(sixty_four)
    );

    let (status, body) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/display-name",
        json!({ "displayName": "x".repeat(65) }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({ "error": "Display name must be 64 characters or fewer" })
    );
}

#[tokio::test]
async fn a_display_name_of_the_wrong_type_is_a_field_error_not_a_parse_error() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    for body in [json!({ "displayName": 7 }), json!({})] {
        let (status, answer) = as_user(
            db.pool(),
            "PATCH",
            "/api/auth/profile/display-name",
            body.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            answer,
            json!({ "error": "displayName must be a string" }),
            "{body}"
        );
    }

    // A body that is not JSON at all is the other message, as it is in the reference.
    let (status, answer) = send(
        &app(db.pool().clone()),
        request(
            "PATCH",
            "/api/auth/profile/display-name",
            Some("s1"),
            Some(ORIGIN),
            Some("{ not json"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer, json!({ "error": "Invalid request" }));
}

// ---------------------------------------------------------------------------------------------
// Email
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_new_address_is_lowercased_before_it_is_stored() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    let (status, body) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/email",
        json!({ "email": "  Joe.Bloggs@Example.TEST " }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(
        user_column(db.pool(), "u1", "email").await,
        Some("joe.bloggs@example.test".to_string())
    );
}

#[tokio::test]
async fn an_address_another_account_holds_is_a_conflict_and_your_own_is_not() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;
    insert_user(db.pool(), "u2", "ada", 0).await;

    let (status, body) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/email",
        json!({ "email": "ada@example.test" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body,
        json!({ "error": "That email address is already in use" })
    );
    // Nothing moved, on either account.
    assert_eq!(
        user_column(db.pool(), "u1", "email").await,
        Some("joe@example.test".to_string())
    );

    // Re-submitting your own address in a different case normalizes rather than conflicting.
    let (status, _) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/email",
        json!({ "email": "JOE@EXAMPLE.TEST" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        user_column(db.pool(), "u1", "email").await,
        Some("joe@example.test".to_string())
    );
}

#[tokio::test]
async fn an_address_that_fails_the_shape_test_is_refused() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    for address in [
        json!("joe@example"),
        json!("@example.test"),
        json!("joe@a@b.test"),
        json!("jo e@example.test"),
        json!(""),
        json!(7),
        json!(null),
    ] {
        let (status, body) = as_user(
            db.pool(),
            "PATCH",
            "/api/auth/profile/email",
            json!({ "email": address }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{address}");
        assert_eq!(
            body,
            json!({ "error": "A valid email address is required" }),
            "{address}"
        );
    }
    assert_eq!(
        user_column(db.pool(), "u1", "email").await,
        Some("joe@example.test".to_string())
    );
}

#[tokio::test]
async fn the_email_route_is_rate_limited_per_user() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;
    insert_user(db.pool(), "u2", "ada", 0).await;
    insert_session(db.pool(), "s2", "u2").await;
    // One app across every attempt, because the limiter lives in its state.
    let app = app(db.pool().clone());

    // The 409 on a taken address is an enumeration oracle; ten an hour is what bounds it.
    let body = json!({ "email": "ada@example.test" }).to_string();
    for i in 0..10 {
        let (status, _) = send(
            &app,
            request(
                "PATCH",
                "/api/auth/profile/email",
                Some("s1"),
                Some(ORIGIN),
                Some(&body),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "attempt {i}");
    }

    let refused = raw(
        &app,
        request(
            "PATCH",
            "/api/auth/profile/email",
            Some("s1"),
            Some(ORIGIN),
            Some(&body),
        ),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(refused.headers().contains_key("retry-after"));

    // Keyed by user, so the other account is unaffected — users behind one NAT must not lock
    // each other out.
    let (status, _) = send(
        &app,
        request(
            "PATCH",
            "/api/auth/profile/email",
            Some("s2"),
            Some(ORIGIN),
            Some(&json!({ "email": "ada2@example.test" }).to_string()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

// ---------------------------------------------------------------------------------------------
// Demographics
// ---------------------------------------------------------------------------------------------

async fn demographics(pool: &SqlitePool, user_id: &str) -> Value {
    let row = sqlx::query("SELECT first_name, last_name, bio, location FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_one(pool)
        .await
        .expect("read demographics");
    json!({
        "first_name": row.get::<Option<String>, _>("first_name"),
        "last_name": row.get::<Option<String>, _>("last_name"),
        "bio": row.get::<Option<String>, _>("bio"),
        "location": row.get::<Option<String>, _>("location"),
    })
}

#[tokio::test]
async fn demographics_writes_all_four_columns_so_omitting_one_clears_it() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    let (status, _) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/demographics",
        json!({ "firstName": " Joe ", "lastName": "Bloggs", "bio": "hi", "location": "Leeds" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        demographics(db.pool(), "u1").await,
        json!({ "first_name": "Joe", "last_name": "Bloggs", "bio": "hi", "location": "Leeds" })
    );

    // The reference logs this edit, and the admin activity view reads that table.
    let audit = sqlx::query("SELECT event_type, details, user_id, username FROM audit_log")
        .fetch_all(db.pool())
        .await
        .expect("read the audit trail");
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].get::<String, _>("event_type"), "profile_updated");
    assert_eq!(
        audit[0].get::<Option<String>, _>("user_id").as_deref(),
        Some("u1")
    );
    assert_eq!(
        audit[0].get::<Option<String>, _>("username").as_deref(),
        Some("joe")
    );
    assert_eq!(
        serde_json::from_str::<Value>(&audit[0].get::<String, _>("details")).expect("json details"),
        json!({ "fields": ["first_name", "last_name", "bio", "location"] })
    );

    // The form always submits the whole set, so a partial body clears what it left out. That is
    // the reference's behaviour and the route owns the full set on purpose.
    let (status, _) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/demographics",
        json!({ "bio": "still here" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        demographics(db.pool(), "u1").await,
        json!({
            "first_name": null, "last_name": null, "bio": "still here", "location": null
        })
    );
}

#[tokio::test]
async fn the_demographic_length_limits_are_reported_in_the_references_order() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    // Every field over its limit at once: bio is reported first, which is the order the
    // reference's if-chain produces.
    let (status, body) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/demographics",
        json!({
            "firstName": "x".repeat(65),
            "lastName": "x".repeat(65),
            "bio": "x".repeat(257),
            "location": "x".repeat(129),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({ "error": "Bio must be 256 characters or less." })
    );

    for (field, value, message) in [
        (
            "firstName",
            "x".repeat(65),
            "First name must be 64 characters or less.",
        ),
        (
            "lastName",
            "x".repeat(65),
            "Last name must be 64 characters or less.",
        ),
        (
            "location",
            "x".repeat(129),
            "Location must be 128 characters or less.",
        ),
    ] {
        let (status, body) = as_user(
            db.pool(),
            "PATCH",
            "/api/auth/profile/demographics",
            json!({ field: value }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
        assert_eq!(body, json!({ "error": message }), "{field}");
    }

    // The limit is checked before the trim, so leading space counts against it.
    let (status, _) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/demographics",
        json!({ "bio": format!("   {}", "x".repeat(254)) }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(demographics(db.pool(), "u1").await["bio"], Value::Null);
}

#[tokio::test]
async fn a_demographic_field_of_the_wrong_type_is_refused_rather_than_thrown_on() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    // A departure. The reference's length guard passes a number through (`(7).length` is
    // undefined) and then calls `.trim()` on it, which throws — a 500 on a body its own type
    // annotation says is impossible. Refusing is the same resolution PLAN.md records for a
    // malformed query parameter.
    let (status, body) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/demographics",
        json!({ "bio": 7 }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "Invalid request" }));

    // An explicit null is not a type error: it is the same as omitting the field.
    let (status, _) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/demographics",
        json!({ "bio": null, "firstName": "Joe" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(demographics(db.pool(), "u1").await["first_name"], "Joe");
}

// ---------------------------------------------------------------------------------------------
// Default quality profile
// ---------------------------------------------------------------------------------------------

async fn insert_profile(pool: &SqlitePool, id: i64, name: &str, user_id: Option<&str>) {
    sqlx::query("INSERT INTO quality_profiles (id, name, user_id) VALUES (?, ?, ?)")
        .bind(id)
        .bind(name)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("insert quality profile");
}

async fn default_profile(pool: &SqlitePool, user_id: &str) -> Option<i64> {
    sqlx::query("SELECT default_quality_profile_id FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_one(pool)
        .await
        .expect("read default profile")
        .try_get::<Option<i64>, _>(0)
        .expect("column")
}

#[tokio::test]
async fn a_shared_profile_or_your_own_may_be_chosen_and_null_clears_it() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;
    insert_profile(db.pool(), 1, "Shared", None).await;
    insert_profile(db.pool(), 2, "Joe's", Some("u1")).await;

    for id in [1_i64, 2_i64] {
        let (status, body) = as_user(
            db.pool(),
            "PATCH",
            "/api/auth/profile/default-quality-profile",
            json!({ "profileId": id }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "profile {id}");
        assert_eq!(body, json!({ "defaultProfileId": id }));
        assert_eq!(default_profile(db.pool(), "u1").await, Some(id));
    }

    let (status, body) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/default-quality-profile",
        json!({ "profileId": null }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "defaultProfileId": null }));
    assert_eq!(default_profile(db.pool(), "u1").await, None);
}

#[tokio::test]
async fn a_missing_profile_and_someone_elses_are_told_apart() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;
    insert_user(db.pool(), "u2", "ada", 0).await;
    insert_profile(db.pool(), 3, "Ada's", Some("u2")).await;

    // An ownership check, not just an existence check — 404 and 403 both have to be reachable.
    let (status, body) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/default-quality-profile",
        json!({ "profileId": 3 }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({ "error": "Forbidden" }));

    let (status, body) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/default-quality-profile",
        json!({ "profileId": 99 }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({ "error": "Profile not found" }));

    // A fraction passes the reference's `typeof === 'number'` guard and then matches no row, so
    // it lands on the same 404 rather than on the type error.
    let (status, body) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/default-quality-profile",
        json!({ "profileId": 3.5 }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({ "error": "Profile not found" }));

    assert_eq!(default_profile(db.pool(), "u1").await, None);
}

#[tokio::test]
async fn a_profile_id_that_is_neither_a_number_nor_null_is_refused() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    // Omitting the field is a 400 too: `undefined` is not `null`, and the reference says so.
    for body in [
        json!({}),
        json!({ "profileId": "1" }),
        json!({ "profileId": true }),
    ] {
        let (status, answer) = as_user(
            db.pool(),
            "PATCH",
            "/api/auth/profile/default-quality-profile",
            body.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            answer,
            json!({ "error": "profileId must be a number or null" }),
            "{body}"
        );
    }
}

#[tokio::test]
async fn choosing_a_default_profile_does_not_touch_updated_at() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;
    insert_profile(db.pool(), 1, "Shared", None).await;

    // The one profile write in the reference that leaves `updated_at` alone. The admin user list
    // sorts by that column, so moving it would make the two implementations disagree on order.
    let (status, _) = as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/default-quality-profile",
        json!({ "profileId": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        user_column(db.pool(), "u1", "updated_at").await,
        Some("0".to_string())
    );

    // Where a display-name change does move it.
    as_user(
        db.pool(),
        "PATCH",
        "/api/auth/profile/display-name",
        json!({ "displayName": "Joe" }),
    )
    .await;
    assert_ne!(
        user_column(db.pool(), "u1", "updated_at").await,
        Some("0".to_string())
    );
}

// ---------------------------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------------------------

async fn session_ids(pool: &SqlitePool, user_id: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT id FROM sessions WHERE user_id = ? ORDER BY id")
        .bind(user_id)
        .fetch_all(pool)
        .await
        .expect("read sessions")
}

#[tokio::test]
async fn the_session_list_is_the_callers_own_with_a_device_name_derived_when_it_is_missing() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 0).await;
    insert_user(db.pool(), "u2", "ada", 0).await;
    insert_session(db.pool(), "s1", "u1").await;
    // A row from before the column existed: no stored name, so one is derived on read.
    insert_session_row(
        db.pool(),
        "old",
        "u1",
        2_000,
        None,
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/140.0.0.0 \
         Safari/537.36",
    )
    .await;
    // A stored name is left alone.
    insert_session_row(
        db.pool(),
        "named",
        "u1",
        1_000,
        Some("Joe's phone"),
        "curl/8",
    )
    .await;
    insert_session_row(db.pool(), "hers", "u2", 9_999, None, "curl/8").await;

    let (status, body) = get_as_user(db.pool(), "/api/auth/profile/sessions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["currentSessionId"], "s1");

    let sessions = body["sessions"].as_array().expect("a list");
    // Newest first. The current session was just touched, so it leads; the rest follow by
    // `last_seen`. The other account's session is absent.
    let ids: Vec<&str> = sessions
        .iter()
        .map(|s| s["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, ["s1", "old", "named"]);
    // The wire names are the reference's column names, straight out of its SELECT — renaming
    // any of them here would quietly break the settings page.
    let mut keys: Vec<&str> = sessions[0]
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "created_at",
            "device_name",
            "expires_at",
            "id",
            "ip_address",
            "last_seen",
            "user_agent"
        ]
    );
    assert_eq!(sessions[1]["device_name"], "Chrome on Windows");
    assert_eq!(sessions[2]["device_name"], "Joe's phone");
    // Derived on read, not backfilled.
    let stored: Option<String> =
        sqlx::query_scalar("SELECT device_name FROM sessions WHERE id = ?")
            .bind("old")
            .fetch_one(db.pool())
            .await
            .expect("read device name");
    assert_eq!(stored, None);
}

#[tokio::test]
async fn the_current_session_cannot_be_revoked_from_the_settings_page() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    let (status, body) = send(
        &app(db.pool().clone()),
        request(
            "DELETE",
            "/api/auth/profile/sessions/s1",
            Some("s1"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "Cannot revoke current session" }));
    assert_eq!(session_ids(db.pool(), "u1").await, ["s1"]);
}

#[tokio::test]
async fn another_accounts_session_is_not_found_and_survives_the_attempt() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;
    insert_user(db.pool(), "u2", "ada", 0).await;
    insert_session_row(db.pool(), "hers", "u2", 1_000, None, "curl/8").await;

    let (status, body) = send(
        &app(db.pool().clone()),
        request(
            "DELETE",
            "/api/auth/profile/sessions/hers",
            Some("s1"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    // 404, not 403 — one account cannot even learn that another's session id exists.
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({ "error": "Session not found" }));
    assert_eq!(session_ids(db.pool(), "u2").await, ["hers"]);

    // An id that names nothing is the same answer.
    let (status, _) = send(
        &app(db.pool().clone()),
        request(
            "DELETE",
            "/api/auth/profile/sessions/nothing",
            Some("s1"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn revoking_one_of_your_own_sessions_removes_it() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;
    insert_session_row(db.pool(), "other", "u1", 1_000, None, "curl/8").await;

    let (status, body) = send(
        &app(db.pool().clone()),
        request(
            "DELETE",
            "/api/auth/profile/sessions/other",
            Some("s1"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(session_ids(db.pool(), "u1").await, ["s1"]);
}

#[tokio::test]
async fn revoke_others_keeps_the_current_session_and_nothing_else() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;
    insert_session_row(db.pool(), "a", "u1", 1_000, None, "curl/8").await;
    insert_session_row(db.pool(), "b", "u1", 2_000, None, "curl/8").await;
    insert_user(db.pool(), "u2", "ada", 0).await;
    insert_session_row(db.pool(), "hers", "u2", 3_000, None, "curl/8").await;

    let (status, body) = send(
        &app(db.pool().clone()),
        request(
            "POST",
            "/api/auth/profile/sessions/revoke-others",
            Some("s1"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(session_ids(db.pool(), "u1").await, ["s1"]);
    // Scoped by user: the other account keeps its session.
    assert_eq!(session_ids(db.pool(), "u2").await, ["hers"]);
}

// ---------------------------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------------------------

async fn insert_event(
    pool: &SqlitePool,
    user_id: &str,
    item_id: &str,
    item_type: &str,
    completed: i64,
    started_at: i64,
) {
    sqlx::query(
        "INSERT INTO watch_events (user_id, item_id, item_title, item_type, completed, started_at)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(user_id)
    .bind(item_id)
    .bind(format!("Title {item_id}"))
    .bind(item_type)
    .bind(completed)
    .bind(started_at)
    .execute(pool)
    .await
    .expect("insert watch event");
}

#[tokio::test]
async fn history_is_the_callers_own_thirty_rows_at_a_time_newest_first() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;
    insert_user(db.pool(), "u2", "ada", 0).await;
    for i in 0..35 {
        insert_event(db.pool(), "u1", &format!("i{i}"), "movie", 0, i64::from(i)).await;
    }
    insert_event(db.pool(), "u2", "hers", "movie", 0, 999).await;

    let (status, body) = get_as_user(db.pool(), "/api/auth/history").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 35);
    assert_eq!(body["page"], 1);
    assert_eq!(body["pages"], 2);
    let events = body["events"].as_array().expect("a list");
    assert_eq!(events.len(), 30);
    assert_eq!(events[0]["item_id"], "i34");
    // The reference hands its rows straight out, so these are the contract.
    let mut keys: Vec<&str> = events[0]
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "completed",
            "duration_sec",
            "ended_at",
            "episode_num",
            "id",
            "item_id",
            "item_title",
            "item_type",
            "progress_pct",
            "season_num",
            "series_title",
            "started_at",
            "watched_sec"
        ]
    );

    let (_, body) = get_as_user(db.pool(), "/api/auth/history?page=2").await;
    assert_eq!(body["events"].as_array().expect("a list").len(), 5);
    assert_eq!(body["page"], 2);

    // Past the end is an empty page, not an error.
    let (status, body) = get_as_user(db.pool(), "/api/auth/history?page=99").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["events"], json!([]));
    assert_eq!(body["total"], 35);
}

#[tokio::test]
async fn history_filters_on_type_and_completion_and_ignores_anything_else() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;
    insert_event(db.pool(), "u1", "m1", "movie", 0, 1).await;
    insert_event(db.pool(), "u1", "m2", "movie", 1, 2).await;
    insert_event(db.pool(), "u1", "e1", "episode", 0, 3).await;

    for (filter, expected) in [
        ("movies", 2),
        ("episodes", 1),
        ("completed", 1),
        ("all", 3),
        // An unrecognised filter is `all`, which is what the reference's final unguarded branch
        // does with it.
        ("nonsense", 3),
    ] {
        let (status, body) =
            get_as_user(db.pool(), &format!("/api/auth/history?filter={filter}")).await;
        assert_eq!(status, StatusCode::OK, "{filter}");
        assert_eq!(body["total"], expected, "{filter}");
        assert_eq!(
            body["events"].as_array().expect("a list").len(),
            expected,
            "{filter}"
        );
    }
}

#[tokio::test]
async fn a_history_page_number_is_floored_at_one_and_a_word_falls_back_to_it() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;
    insert_event(db.pool(), "u1", "m1", "movie", 0, 1).await;

    for query in ["?page=0", "?page=-3", "?page=1.9"] {
        let (status, body) = get_as_user(db.pool(), &format!("/api/auth/history{query}")).await;
        assert_eq!(status, StatusCode::OK, "{query}");
        assert_eq!(body["page"], 1, "{query}");
        assert_eq!(
            body["events"].as_array().expect("a list").len(),
            1,
            "{query}"
        );
    }

    // A departure, measured against the running app: `Math.max(1, parseInt('abc'))` is NaN there,
    // which reaches SQLite as the OFFSET and answers 500.
    let (status, body) = get_as_user(db.pool(), "/api/auth/history?page=abc").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["page"], 1);
}

#[tokio::test]
async fn history_needs_a_session() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    let (status, body) = send(
        &app(db.pool().clone()),
        request("GET", "/api/auth/history", None, None, None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, json!({ "error": "Unauthorized" }));
}

// ---------------------------------------------------------------------------------------------
// Passwords
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn the_handover_route_is_the_one_a_forced_change_can_reach_and_it_clears_the_flag() {
    let db = TestDb::new().await.unwrap();
    insert_user_with_password(db.pool(), "u1", "joe", 1).await;
    insert_session(db.pool(), "s1", "u1").await;
    insert_session_row(db.pool(), "old", "u1", 1_000, None, "curl/8").await;

    // The self-service route is closed to this account, or it would have no way out at all.
    let (status, _) = as_user(
        db.pool(),
        "POST",
        "/api/auth/profile/change-password",
        json!({
            "currentPassword": PASSWORD,
            "newPassword": NEW_PASSWORD,
            "confirmPassword": NEW_PASSWORD,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = as_user(
        db.pool(),
        "POST",
        "/api/auth/change-password",
        json!({ "currentPassword": PASSWORD, "newPassword": NEW_PASSWORD }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));

    assert_eq!(
        user_column(db.pool(), "u1", "force_pw_change").await,
        Some("0".to_string())
    );
    // The current session survives; every other one goes, in case the temporary credential was
    // shared.
    assert_eq!(session_ids(db.pool(), "u1").await, ["s1"]);
    // And the stored hash is a new one that the old password no longer opens.
    let stored = user_column(db.pool(), "u1", "password_hash")
        .await
        .expect("a hash");
    assert!(um_auth::password::verify_password(NEW_PASSWORD, &stored));
    assert!(!um_auth::password::verify_password(PASSWORD, &stored));
}

#[tokio::test]
async fn a_wrong_current_password_is_refused_before_the_policy_is_consulted() {
    let db = TestDb::new().await.unwrap();
    insert_user_with_password(db.pool(), "u1", "joe", 0).await;
    insert_session(db.pool(), "s1", "u1").await;

    // The new password here breaks every rule there is. The answer is still the current-password
    // error, so a policy failure can never be used to test a guess.
    let (status, body) = as_user(
        db.pool(),
        "POST",
        "/api/auth/profile/change-password",
        json!({ "currentPassword": "wrong", "newPassword": "a", "confirmPassword": "a" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "Current password is incorrect" }));
}

#[tokio::test]
async fn a_weak_new_password_comes_back_with_every_rule_it_broke() {
    let db = TestDb::new().await.unwrap();
    insert_user_with_password(db.pool(), "u1", "joe", 0).await;
    insert_session(db.pool(), "s1", "u1").await;

    let (status, body) = as_user(
        db.pool(),
        "POST",
        "/api/auth/profile/change-password",
        json!({ "currentPassword": PASSWORD, "newPassword": "aaa", "confirmPassword": "aaa" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // `errors`, plural: the form lists every rule at once rather than one at a time.
    let errors = body["errors"].as_array().expect("a list of rules");
    assert!(errors.len() >= 4, "{errors:?}");
    assert!(errors.contains(&json!("Password must be between 8 and 64 characters")));
    assert!(errors.contains(&json!(
        "Password cannot contain 3 or more identical characters in a row"
    )));
    // Nothing changed.
    assert_eq!(
        user_column(db.pool(), "u1", "password_hash").await,
        Some(PASSWORD_HASH.clone())
    );
}

#[tokio::test]
async fn the_self_service_route_needs_the_confirmation_to_match() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;

    // Checked before the current password is looked at, so this costs no bcrypt at all.
    let (status, body) = as_user(
        db.pool(),
        "POST",
        "/api/auth/profile/change-password",
        json!({
            "currentPassword": PASSWORD,
            "newPassword": NEW_PASSWORD,
            "confirmPassword": "something else",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "New passwords do not match" }));

    for body in [
        json!({ "newPassword": NEW_PASSWORD, "confirmPassword": NEW_PASSWORD }),
        json!({ "currentPassword": PASSWORD, "confirmPassword": NEW_PASSWORD }),
        json!({ "currentPassword": PASSWORD, "newPassword": NEW_PASSWORD }),
        json!({ "currentPassword": "", "newPassword": NEW_PASSWORD, "confirmPassword": NEW_PASSWORD }),
    ] {
        let (status, answer) = as_user(
            db.pool(),
            "POST",
            "/api/auth/profile/change-password",
            body.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            answer,
            json!({ "error": "All fields are required" }),
            "{body}"
        );
    }
}

#[tokio::test]
async fn both_change_password_routes_share_one_bucket() {
    let db = TestDb::new().await.unwrap();
    seed_one_user(db.pool()).await;
    let app = app(db.pool().clone());

    // The limiter runs above the body parse, so an empty body still spends an attempt — which is
    // what stops a guesser buying a cheaper request. Five attempts, alternating between the two
    // routes: if they had a bucket each, neither would be spent.
    let routes = [
        "/api/auth/change-password",
        "/api/auth/profile/change-password",
    ];
    for i in 0..5 {
        let (status, _) = send(
            &app,
            request("POST", routes[i % 2], Some("s1"), Some(ORIGIN), Some("{}")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "attempt {i}");
    }

    for (route, message) in [
        (
            routes[0],
            "Too many attempts. Please wait before trying again.",
        ),
        (routes[1], "Too many attempts. Please try again later."),
    ] {
        let refused = raw(
            &app,
            request("POST", route, Some("s1"), Some(ORIGIN), Some("{}")),
        )
        .await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS, "{route}");
        assert!(refused.headers().contains_key("retry-after"), "{route}");
        assert_eq!(
            read(refused).await.1,
            json!({ "error": message }),
            "{route}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// The unauthenticated entry points
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn username_availability_covers_accounts_and_live_pending_registrations() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 0).await;
    let now = now_ms();
    insert_pending(
        db.pool(),
        "p1",
        "ada",
        "ada@example.test",
        "123456",
        0,
        now + 60_000,
    )
    .await;
    // An abandoned registration releases the name.
    insert_pending(
        db.pool(),
        "p2",
        "gone",
        "gone@example.test",
        "123456",
        0,
        now - 1,
    )
    .await;

    for (username, available) in [
        ("zzz_free", true),
        ("joe", false),
        // Case-insensitive on both halves.
        ("JOE", false),
        ("ADA", false),
        ("gone", true),
        // Malformed is `available: false` rather than a 400: the field is asking one question.
        ("jo", false),
        ("joe-smith", false),
        ("", false),
    ] {
        let (status, body) = send(
            &app(db.pool().clone()),
            request(
                "GET",
                &format!("/api/auth/check-username?username={username}"),
                None,
                None,
                None,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{username}");
        assert_eq!(body, json!({ "available": available }), "{username}");
    }

    // No parameter at all is the same answer.
    let (status, body) = send(
        &app(db.pool().clone()),
        request("GET", "/api/auth/check-username", None, None, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "available": false }));
}

#[tokio::test]
async fn check_username_is_rate_limited_per_address() {
    let db = TestDb::new().await.unwrap();
    let app = app(db.pool().clone());

    for i in 0..20 {
        let (status, _) = send(
            &app,
            request(
                "GET",
                &format!("/api/auth/check-username?username=name{i:04}"),
                None,
                None,
                None,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "attempt {i}");
    }

    let refused = raw(
        &app,
        request(
            "GET",
            "/api/auth/check-username?username=onemore",
            None,
            None,
            None,
        ),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(refused.headers().contains_key("retry-after"));
}

#[tokio::test]
async fn registration_is_closed_and_the_config_route_still_answers() {
    let db = TestDb::new().await.unwrap();

    let (status, body) = send(
        &app(db.pool().clone()),
        request("POST", "/api/auth/register", None, Some(ORIGIN), Some("{}")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body,
        json!({ "error": "Registration is closed. Ask the site owner for an account." })
    );

    let (status, body) = send(
        &app(db.pool().clone()),
        request("GET", "/api/auth/register-config", None, None, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // Unset in the test environment, which is the deployed value too.
    assert_eq!(body, json!({ "emailVerificationRequired": false }));
}

#[tokio::test]
async fn forgot_password_says_the_same_thing_about_every_address() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 0).await;

    // A registered address, an unknown one, a malformed body and no body at all: one answer, so
    // nothing here says which addresses exist.
    let bodies = [
        json!({ "email": "joe@example.test" }).to_string(),
        json!({ "email": "nobody@example.test" }).to_string(),
        json!({ "email": "   " }).to_string(),
        json!({}).to_string(),
        "not json".to_string(),
    ];
    for body in bodies {
        let (status, answer) = send(
            &app(db.pool().clone()),
            request(
                "POST",
                "/api/auth/forgot-password",
                None,
                Some(ORIGIN),
                Some(&body),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(answer, json!({ "ok": true }), "{body}");
    }

    // Cross-origin is the exception, and it is checked first.
    let (status, body) = send(
        &app(db.pool().clone()),
        request(
            "POST",
            "/api/auth/forgot-password",
            None,
            Some("https://evil.example"),
            Some(&json!({ "email": "joe@example.test" }).to_string()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({ "error": "Forbidden" }));
}

#[tokio::test]
async fn a_breached_forgot_password_limit_is_still_a_two_hundred() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 0).await;
    let app = app(db.pool().clone());

    // Five per fifteen minutes, and the sixth is refused — but silently. This is the one
    // rate-limited route in the service that does not answer 429: a status that changed on
    // breach would confirm that an address is being targeted, and the threshold with it.
    let body = json!({ "email": "joe@example.test" }).to_string();
    for i in 0..8 {
        let refused = raw(
            &app,
            request(
                "POST",
                "/api/auth/forgot-password",
                None,
                Some(ORIGIN),
                Some(&body),
            ),
        )
        .await;
        assert_eq!(refused.status(), StatusCode::OK, "attempt {i}");
        assert!(
            !refused.headers().contains_key("retry-after"),
            "attempt {i}"
        );
        assert_eq!(read(refused).await.1, json!({ "ok": true }), "attempt {i}");
    }
}

#[tokio::test]
async fn every_reset_token_is_refused_because_none_can_have_been_issued() {
    let db = TestDb::new().await.unwrap();

    let cases = [
        (json!({}), "All fields are required."),
        (
            json!({ "token": "t", "password": "a", "confirmPassword": "b" }),
            "Passwords do not match.",
        ),
        (
            json!({ "token": "t", "password": NEW_PASSWORD, "confirmPassword": NEW_PASSWORD }),
            "Reset link is invalid or expired.",
        ),
    ];
    for (body, message) in cases {
        let (status, answer) = send(
            &app(db.pool().clone()),
            request(
                "POST",
                "/api/auth/reset-password",
                None,
                Some(ORIGIN),
                Some(&body.to_string()),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(answer, json!({ "error": message }), "{body}");
    }

    let (status, body) = send(
        &app(db.pool().clone()),
        request(
            "POST",
            "/api/auth/reset-password",
            None,
            Some(ORIGIN),
            Some("not json"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "Invalid request." }));
}

// ---------------------------------------------------------------------------------------------
// Verification, for the pending rows a seeded database can still carry
// ---------------------------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn insert_pending(
    pool: &SqlitePool,
    id: &str,
    username: &str,
    email: &str,
    code: &str,
    attempts: i64,
    expires_at: i64,
) {
    sqlx::query(
        "INSERT INTO pending_registrations
             (id, email, username, password_hash, code, first_name, attempts, expires_at,
              created_at)
         VALUES (?, ?, ?, 'stored-hash', ?, 'Ada', ?, ?, 0)",
    )
    .bind(id)
    .bind(email)
    .bind(username)
    .bind(code)
    .bind(attempts)
    .bind(expires_at)
    .execute(pool)
    .await
    .expect("insert pending registration");
}

async fn pending_count(pool: &SqlitePool, id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM pending_registrations WHERE id = ?")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("count pending")
}

#[tokio::test]
async fn a_pending_registration_is_completed_by_its_code_and_signs_the_account_in() {
    let db = TestDb::new().await.unwrap();
    insert_pending(
        db.pool(),
        "p1",
        "ada",
        "ada@example.test",
        "123456",
        0,
        now_ms() + 600_000,
    )
    .await;

    let response = raw(
        &app(db.pool().clone()),
        request(
            "POST",
            "/api/auth/verify-email",
            None,
            Some(ORIGIN),
            // The code is compared after a trim, as it is in the reference.
            Some(&json!({ "pendingId": "p1", "code": " 123456 " }).to_string()),
        ),
    )
    .await;

    let cookie = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("unified-session="))
        .map(str::to_string)
        .expect("a session cookie");
    assert!(cookie.contains("HttpOnly"), "{cookie}");

    let (status, body) = read(response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "username": "ada", "role": "user" }));

    // The account exists, carries the pending row's details, and the pending row is gone.
    let row = sqlx::query(
        "SELECT id, email, password_hash, role, is_active, first_name FROM users
         WHERE username = 'ada'",
    )
    .fetch_one(db.pool())
    .await
    .expect("the new account");
    assert_eq!(row.get::<String, _>("email"), "ada@example.test");
    assert_eq!(row.get::<String, _>("password_hash"), "stored-hash");
    assert_eq!(row.get::<String, _>("role"), "user");
    assert_eq!(row.get::<i64, _>("is_active"), 1);
    assert_eq!(
        row.get::<Option<String>, _>("first_name").as_deref(),
        Some("Ada")
    );
    assert_eq!(pending_count(db.pool(), "p1").await, 0);

    // And the cookie resolves to the account it just made.
    let session = cookie.split(';').next().expect("cookie value");
    let (status, body) = send(
        &app(db.pool().clone()),
        Request::builder()
            .uri("/api/auth/me")
            .header("cookie", session)
            .body(Body::empty())
            .expect("build"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["username"], "ada");
}

#[tokio::test]
async fn a_wrong_code_counts_down_and_the_last_attempt_destroys_the_registration() {
    let db = TestDb::new().await.unwrap();
    let app = app(db.pool().clone());
    insert_pending(
        db.pool(),
        "p1",
        "ada",
        "ada@example.test",
        "123456",
        0,
        now_ms() + 600_000,
    )
    .await;

    let wrong = json!({ "pendingId": "p1", "code": "000000" }).to_string();
    for expected in [
        "Incorrect code. 4 attempts remaining.",
        "Incorrect code. 3 attempts remaining.",
        "Incorrect code. 2 attempts remaining.",
        // Singular at one, which is what the reference's ternary produces.
        "Incorrect code. 1 attempt remaining.",
        "Incorrect code. 0 attempts remaining.",
    ] {
        let (status, body) = send(
            &app,
            request(
                "POST",
                "/api/auth/verify-email",
                None,
                Some(ORIGIN),
                Some(&wrong),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{expected}");
        assert_eq!(body, json!({ "error": expected }));
    }

    // The sixth attempt is out of guesses, and the row goes so the registration must restart.
    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/auth/verify-email",
            None,
            Some(ORIGIN),
            Some(&wrong),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({ "error": "Too many incorrect attempts. Please register again." })
    );
    assert_eq!(pending_count(db.pool(), "p1").await, 0);
    // No account was created along the way.
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(users, 0);
}

#[tokio::test]
async fn an_expired_registration_is_deleted_rather_than_left_to_be_ground_down() {
    let db = TestDb::new().await.unwrap();
    insert_pending(
        db.pool(),
        "p1",
        "ada",
        "ada@example.test",
        "123456",
        0,
        now_ms() - 1,
    )
    .await;

    // Even with the right code: expiry is checked first.
    let (status, body) = send(
        &app(db.pool().clone()),
        request(
            "POST",
            "/api/auth/verify-email",
            None,
            Some(ORIGIN),
            Some(&json!({ "pendingId": "p1", "code": "123456" }).to_string()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({ "error": "Verification code expired. Please register again." })
    );
    assert_eq!(pending_count(db.pool(), "p1").await, 0);
}

#[tokio::test]
async fn a_name_taken_while_a_registration_sat_pending_is_refused_at_the_last_moment() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "ada", 0).await;
    insert_pending(
        db.pool(),
        "p1",
        "ADA",
        "different@example.test",
        "123456",
        0,
        now_ms() + 600_000,
    )
    .await;

    let (status, body) = send(
        &app(db.pool().clone()),
        request(
            "POST",
            "/api/auth/verify-email",
            None,
            Some(ORIGIN),
            Some(&json!({ "pendingId": "p1", "code": "123456" }).to_string()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({ "error": "That username was taken while you were registering. Please try again." })
    );
    assert_eq!(pending_count(db.pool(), "p1").await, 0);
}

#[tokio::test]
async fn an_unknown_pending_id_says_nothing_about_whether_one_ever_existed() {
    let db = TestDb::new().await.unwrap();

    let (status, body) = send(
        &app(db.pool().clone()),
        request(
            "POST",
            "/api/auth/verify-email",
            None,
            Some(ORIGIN),
            Some(&json!({ "pendingId": "nothing", "code": "123456" }).to_string()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({ "error": "Verification session not found or expired. Please register again." })
    );

    let (status, body) = send(
        &app(db.pool().clone()),
        request(
            "POST",
            "/api/auth/verify-email",
            None,
            Some(ORIGIN),
            Some(&json!({ "code": "123456" }).to_string()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "Missing pendingId or code." }));
}

#[tokio::test]
async fn resending_a_verification_leaves_the_existing_code_in_place() {
    let db = TestDb::new().await.unwrap();
    insert_pending(
        db.pool(),
        "p1",
        "ada",
        "ada@example.test",
        "123456",
        2,
        now_ms() + 600_000,
    )
    .await;

    let (status, body) = send(
        &app(db.pool().clone()),
        request(
            "POST",
            "/api/auth/resend-verification",
            None,
            Some(ORIGIN),
            Some(&json!({ "pendingId": "p1" }).to_string()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));

    // Nothing rotated: with no mail transport, replacing the code would replace one the user may
    // still have with one nobody can learn. Recorded as unimplemented rather than faked.
    let row = sqlx::query("SELECT code, attempts FROM pending_registrations WHERE id = 'p1'")
        .fetch_one(db.pool())
        .await
        .expect("the pending row");
    assert_eq!(row.get::<String, _>("code"), "123456");
    assert_eq!(row.get::<i64, _>("attempts"), 2);

    // An expired row and an unknown one are the same refusal, which is what stops the route
    // saying whether a registration was ever started.
    insert_pending(
        db.pool(),
        "p2",
        "bob",
        "bob@example.test",
        "999999",
        0,
        now_ms() - 1,
    )
    .await;
    for id in ["p2", "nothing"] {
        let (status, body) = send(
            &app(db.pool().clone()),
            request(
                "POST",
                "/api/auth/resend-verification",
                None,
                Some(ORIGIN),
                Some(&json!({ "pendingId": id }).to_string()),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{id}");
        assert_eq!(
            body,
            json!({ "error": "Verification session expired. Please register again." }),
            "{id}"
        );
    }
}
