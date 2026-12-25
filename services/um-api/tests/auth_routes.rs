//! The three auth routes, end to end through the real router.
//!
//! Driven with `oneshot` against an in-process app rather than a live server, so each test gets
//! its own database and there is no port to coordinate.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tower::ServiceExt;
use um_db::testing::TestDb;

use common::*;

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

/// Every audit row, oldest first: event, account id, username, details, address, country, city.
type AuditRow = (
    String,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    String,
    String,
);

async fn audit_rows(pool: &SqlitePool) -> Vec<AuditRow> {
    sqlx::query_as(
        "SELECT event_type, user_id, username, details, ip_address, country, city
         FROM audit_log ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .expect("audit rows")
}

#[tokio::test]
async fn a_failed_sign_in_is_filed_under_the_account_it_was_aimed_at() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;
    let app = app(db.pool().clone());

    for username in ["JOE", "Nobody"] {
        let mut request = login_request(username, "203.0.113.9");
        *request.body_mut() =
            Body::from(json!({ "username": username, "password": "Wr0ng!Passphrase" }).to_string());
        let (status, _) = send(&app, request).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    let ip = || Some("203.0.113.9".to_string());
    let row = |id: Option<&str>, details: Value| {
        (
            "login_failure".to_string(),
            id.map(|_| "u1".to_string()),
            id.map(|_| "joe".to_string()),
            details.to_string(),
            ip(),
            // No lookup file here, so a public address is somewhere unknown.
            "Unknown".to_string(),
            String::new(),
        )
    };
    assert_eq!(
        audit_rows(db.pool()).await,
        [
            row(Some("u1"), json!({ "username": "joe" })),
            row(None, json!({ "username": "Nobody" })),
        ]
    );
}

#[tokio::test]
async fn signing_in_and_out_are_both_in_the_audit_trail() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;
    let app = app(db.pool().clone());

    let signed_in = raw(&app, login_request("joe", "10.0.0.5")).await;
    let cookie = session_cookie(&signed_in).unwrap();
    let id = cookie
        .split(';')
        .next()
        .unwrap()
        .trim_start_matches("unified-session=");
    let logout = || request("POST", "/api/auth/logout", Some(id), Some(ORIGIN), None);
    assert_eq!(raw(&app, logout()).await.status(), StatusCode::OK);
    // Nobody was signed in the second time, so there is nothing to record.
    assert_eq!(raw(&app, logout()).await.status(), StatusCode::OK);

    let rows = audit_rows(db.pool()).await;
    let events: Vec<_> = rows.iter().map(|row| row.0.as_str()).collect();
    assert_eq!(events, ["login_success", "logout"]);
    assert_eq!(rows[0].5, "Local");
    let logout = &rows[1];
    assert_eq!(logout.1.as_deref(), Some("u1"));
    assert_eq!(logout.2.as_deref(), Some("joe"));
    // No address is recorded with a sign-out, so there is no place either.
    assert_eq!((logout.4.as_deref(), logout.5.as_str()), (None, ""));
}

#[tokio::test]
async fn sign_in_reads_the_body_whatever_its_content_type() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;
    let app = app(db.pool().clone());

    let attempt = |body: &str| {
        Request::builder()
            .method("POST")
            .uri("/api/auth/login")
            .header("content-type", "text/plain")
            .header("origin", ORIGIN)
            .body(Body::from(body.to_owned()))
            .unwrap()
    };
    let good = json!({ "username": "joe", "password": PASSWORD }).to_string();
    assert_eq!(raw(&app, attempt(&good)).await.status(), StatusCode::OK);
    assert_eq!(
        send(&app, attempt("not json")).await,
        (
            StatusCode::BAD_REQUEST,
            json!({ "error": "Invalid request" })
        )
    );
    // A field of the wrong type is as good as missing, and says no more than a wrong password.
    for body in [json!({}), json!({ "username": 7, "password": PASSWORD })] {
        assert_eq!(
            send(&app, attempt(&body.to_string())).await,
            (
                StatusCode::UNAUTHORIZED,
                json!({ "error": "Invalid username or password" })
            ),
            "{body}"
        );
    }
}

#[tokio::test]
async fn me_still_answers_an_account_that_owes_a_password_change_and_says_so() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 1).await;
    insert_session(db.pool(), "s1", "u1").await;

    let (status, body) = send(
        &app(db.pool().clone()),
        request("GET", "/api/auth/me", Some("s1"), None, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["username"], "joe");
    assert_eq!(body["requiresPasswordChange"], true);
}

/// Every `Set-Cookie` of the session cookie a response carries, as `id` or nothing for a clear.
fn session_cookies(response: &axum::response::Response) -> Vec<String> {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok()?.strip_prefix("unified-session="))
        .map(|rest| rest.split(';').next().unwrap_or_default().to_owned())
        .collect()
}

/// A browser still holding a dead cookie signs in: the clearing of the old one must not follow the
/// new one and undo it.
#[tokio::test]
async fn signing_in_with_a_dead_cookie_leaves_only_the_new_one() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;
    let mut request = login_request("joe", "10.0.0.5");
    request
        .headers_mut()
        .insert("cookie", "unified-session=long-gone".parse().unwrap());
    let response = app(db.pool().clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let id: String = sqlx::query_scalar("SELECT id FROM sessions")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(session_cookies(&response), [id]);
}

/// Signing out on the request that rotates the id: the rotated id must not be set after the clear.
#[tokio::test]
async fn signing_out_when_a_rotation_is_due_leaves_no_cookie() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", "user", 1, 0).await;
    insert_session(db.pool(), "s1", "u1").await;
    sqlx::query("UPDATE sessions SET created_at = created_at - 2 * 86400000")
        .execute(db.pool())
        .await
        .unwrap();
    let response = app(db.pool().clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/logout")
                .header("origin", ORIGIN)
                .header("cookie", "unified-session=s1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(session_cookies(&response), [""]);
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(left, 0);
}
