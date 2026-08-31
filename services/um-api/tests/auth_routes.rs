//! The three auth routes, end to end through the real router.
//!
//! Driven with `oneshot` against an in-process app rather than a live server, so each test gets
//! its own database and there is no port to coordinate.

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

const PASSWORD: &str = "Str0ng!Passphrase";
const ORIGIN: &str = "https://app.example.dev";

async fn insert_user(
    pool: &SqlitePool,
    id: &str,
    username: &str,
    role: &str,
    active: i64,
    force_pw: i64,
) {
    let hash = um_auth::password::hash_password(PASSWORD).expect("hash");
    sqlx::query(
        "INSERT INTO users (id, username, email, password_hash, role, created_at, updated_at,
                            is_active, force_pw_change, display_name)
         VALUES (?, ?, ?, ?, ?, 0, 0, ?, ?, ?)",
    )
    .bind(id)
    .bind(username)
    .bind(format!("{username}@example.test"))
    .bind(hash)
    .bind(role)
    .bind(active)
    .bind(force_pw)
    .bind(format!("{username} display"))
    .execute(pool)
    .await
    .expect("insert user");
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

fn login_request(username: &str, ip: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/api/auth/login")
        .header("content-type", "application/json")
        .header("origin", ORIGIN)
        .header("x-forwarded-for", ip)
        .body(Body::from(
            json!({ "username": username, "password": PASSWORD }).to_string(),
        ))
        .unwrap()
}

async fn body_json(response: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read body");
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

fn session_cookie(response: &axum::response::Response) -> Option<String> {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("unified-session="))
        .map(str::to_string)
}

#[tokio::test]
async fn a_correct_password_signs_in_and_sets_a_session_cookie() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;

    let response = app(db.pool().clone())
        .oneshot(login_request("joe", "10.0.0.5"))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let cookie = session_cookie(&response).expect("a session cookie");
    assert!(
        cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"),
        "{cookie}"
    );
    assert_eq!(
        body_json(response).await,
        json!({ "username": "joe", "role": "user" })
    );
}

#[tokio::test]
async fn the_username_is_case_insensitive() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;

    let response = app(db.pool().clone())
        .oneshot(login_request("JOE", "10.0.0.5"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_wrong_password_and_an_unknown_account_are_indistinguishable() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;

    let wrong = Request::builder()
        .method("POST")
        .uri("/api/auth/login")
        .header("content-type", "application/json")
        .header("origin", ORIGIN)
        .body(Body::from(
            json!({ "username": "joe", "password": "Wr0ng!Passphrase" }).to_string(),
        ))
        .unwrap();
    let wrong = app(db.pool().clone()).oneshot(wrong).await.unwrap();
    let wrong_status = wrong.status();
    let wrong_body = body_json(wrong).await;

    let unknown = app(db.pool().clone())
        .oneshot(login_request("nobody", "10.0.0.5"))
        .await
        .unwrap();
    let unknown_status = unknown.status();
    let unknown_body = body_json(unknown).await;

    assert_eq!(wrong_status, StatusCode::UNAUTHORIZED);
    assert_eq!(unknown_status, StatusCode::UNAUTHORIZED);
    // Byte-identical, so nothing distinguishes "no such account" from "wrong password".
    assert_eq!(wrong_body, unknown_body);
    assert_eq!(
        wrong_body,
        json!({ "error": "Invalid username or password" })
    );
}

#[tokio::test]
async fn a_cross_origin_attempt_is_refused_before_any_credential_is_read() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;

    let request = Request::builder()
        .method("POST")
        .uri("/api/auth/login")
        .header("content-type", "application/json")
        .header("origin", "https://evil.example")
        .body(Body::from(
            json!({ "username": "joe", "password": PASSWORD }).to_string(),
        ))
        .unwrap();
    let response = app(db.pool().clone()).oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(session_cookie(&response).is_none());

    // Nothing was recorded, which is what makes this safe to run against a live deployment.
    let attempts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM login_attempts")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(attempts, 0);
}

#[tokio::test]
async fn a_suspended_account_is_only_revealed_after_a_correct_password() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 0, 0).await;

    // Correct password: the suspension is disclosed.
    let response = app(db.pool().clone())
        .oneshot(login_request("joe", "10.0.0.5"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(session_cookie(&response).is_none());

    // Wrong password on the same account: the ordinary 401, giving nothing away.
    let wrong = Request::builder()
        .method("POST")
        .uri("/api/auth/login")
        .header("content-type", "application/json")
        .header("origin", ORIGIN)
        .body(Body::from(
            json!({ "username": "joe", "password": "Wr0ng!Passphrase" }).to_string(),
        ))
        .unwrap();
    let wrong = app(db.pool().clone()).oneshot(wrong).await.unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_admin_cannot_sign_in_from_outside_the_allowed_network() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "a1", "root", "admin", 1, 0).await;

    let blocked = app(db.pool().clone())
        .oneshot(login_request("root", "203.0.113.9"))
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::FORBIDDEN);
    assert!(session_cookie(&blocked).is_none());

    // Same credentials from the tailnet succeed, so it is the network being refused.
    let allowed = app(db.pool().clone())
        .oneshot(login_request("root", "10.0.0.5"))
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_non_admin_is_unaffected_by_the_network_gate() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;

    let response = app(db.pool().clone())
        .oneshot(login_request("joe", "203.0.113.9"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn an_account_owing_a_password_change_still_gets_a_session() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 1).await;

    let response = app(db.pool().clone())
        .oneshot(login_request("joe", "10.0.0.5"))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    // It needs one to authenticate the change itself.
    assert!(session_cookie(&response).is_some());
    assert_eq!(
        body_json(response).await,
        json!({ "requiresPasswordChange": true })
    );
}

#[tokio::test]
async fn me_is_a_json_401_when_anonymous_and_an_identity_when_not() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;

    let anonymous = app(db.pool().clone())
        .oneshot(
            Request::builder()
                .uri("/api/auth/me")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        body_json(anonymous).await,
        json!({ "error": "Unauthorized" })
    );

    let signed_in = app(db.pool().clone())
        .oneshot(login_request("joe", "10.0.0.5"))
        .await
        .unwrap();
    let cookie = session_cookie(&signed_in).unwrap();
    let cookie = cookie.split(';').next().unwrap().to_string();

    let identified = app(db.pool().clone())
        .oneshot(
            Request::builder()
                .uri("/api/auth/me")
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(identified.status(), StatusCode::OK);
    assert_eq!(
        body_json(identified).await,
        json!({ "userId": "u1", "username": "joe", "displayName": "joe display", "role": "user" })
    );
}

#[tokio::test]
async fn logging_out_invalidates_the_session_and_is_idempotent() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;

    let signed_in = app(db.pool().clone())
        .oneshot(login_request("joe", "10.0.0.5"))
        .await
        .unwrap();
    let cookie = session_cookie(&signed_in).unwrap();
    let cookie = cookie.split(';').next().unwrap().to_string();

    let out = app(db.pool().clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/logout")
                .header("origin", ORIGIN)
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(out.status(), StatusCode::OK);
    assert!(session_cookie(&out).unwrap().contains("Max-Age=0"));

    // The cookie value no longer resolves to anything.
    let after = app(db.pool().clone())
        .oneshot(
            Request::builder()
                .uri("/api/auth/me")
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);

    // Signing out with no session at all is still a 200.
    let again = app(db.pool().clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/logout")
                .header("origin", ORIGIN)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(again.status(), StatusCode::OK);
}

#[tokio::test]
async fn repeated_attempts_from_one_address_are_eventually_refused() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;
    // One app across every attempt, because the limiter lives in its state.
    let app = app(db.pool().clone());

    // A distinct unknown username each time. The bucket is keyed on the address, so this still
    // fills it — while the repeated-failure delay is counted per *username* and so never fires,
    // which keeps the test fast. Correct credentials would not work here at all: a successful
    // sign-in clears the bucket by design.
    for i in 0..10 {
        let response = app
            .clone()
            .oneshot(login_request(&format!("nobody{i}"), "10.0.0.9"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "attempt {i}");
    }

    let refused = app
        .clone()
        .oneshot(login_request("nobody10", "10.0.0.9"))
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(refused.headers().contains_key("retry-after"));

    // Keyed per address, so another caller is unaffected.
    let other = app
        .clone()
        .oneshot(login_request("joe", "10.0.0.10"))
        .await
        .unwrap();
    assert_eq!(other.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_successful_sign_in_clears_the_bucket() {
    // Ten legitimate sign-ins in a window — several devices, or an app re-authenticating —
    // must not trip the same lockout as ten wrong guesses.
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;
    let app = app(db.pool().clone());

    for i in 0..12 {
        let response = app
            .clone()
            .oneshot(login_request("joe", "10.0.0.11"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "sign-in {i}");
    }
}
