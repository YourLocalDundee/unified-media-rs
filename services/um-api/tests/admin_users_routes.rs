//! The admin user surface end to end.
//!
//! Every request here carries [`ADMIN_IP`] through the proxy header as well as a session cookie,
//! because the admin gate is network *and* role: a real admin from the wrong address is refused
//! exactly as a non-admin is, and both look identical from outside.
//!
//! Three groups of assertion, in rough order of how much they would cost to get wrong:
//!
//! 1. **Who is refused**, and with which status. A 401 where the reference says 403 tells a probe
//!    whether a browser is signed in; `refusal_ordering.rs` owns the cross-origin half of that and
//!    this file owns the rest.
//! 2. **What a change does to the target's sessions.** Demotion, suspension and a forced password
//!    change all have to end them; a test that only checked the row would pass while a demoted
//!    admin kept admin until their next request.
//! 3. **The reference's quirks**, pinned so a later tidy-up is a deliberate act: `?role=bogus`
//!    matches nobody, `?status=bogus` matches everybody, and activate / suspend /
//!    reset-password answer `{ ok: true }` for an account that does not exist.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use um_db::testing::TestDb;

use common::*;

/// The page size `GET /api/admin/users` is fixed at.
const PAGE_SIZE: usize = 25;

async fn seed(pool: &SqlitePool) {
    insert_dated_user(pool, "admin1", "root", "admin", 1, 3_000).await;
    insert_dated_user(pool, "u1", "alice", "user", 1, 2_000).await;
    insert_dated_user(pool, "u2", "bob", "user", 1, 1_000).await;
    insert_session(pool, "s-admin", "admin1").await;
    insert_session(pool, "s-alice", "u1").await;
    insert_session(pool, "s-bob", "u2").await;
}

/// An account with a `created_at` the caller chooses, because the roster orders by it and the
/// shared fixture writes `0` for everybody.
async fn insert_dated_user(
    pool: &SqlitePool,
    id: &str,
    username: &str,
    role: &str,
    is_active: i64,
    created_at: i64,
) {
    sqlx::query(
        "INSERT INTO users (id, username, email, password_hash, role, created_at, updated_at,
                            is_active, force_pw_change)
         VALUES (?, ?, ?, 'not-a-hash', ?, ?, ?, ?, 0)",
    )
    .bind(id)
    .bind(username)
    .bind(format!("{username}@example.test"))
    .bind(role)
    .bind(created_at)
    .bind(created_at)
    .bind(is_active)
    .execute(pool)
    .await
    .expect("insert user");
}

/// An admin request: the session cookie, an address inside the admin network, and the origin.
fn admin(method: &str, uri: &str, body: Option<Value>) -> Request<Body> {
    signed_as("s-admin", method, uri, body)
}

fn signed_as(cookie: &str, method: &str, uri: &str, body: Option<Value>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("cookie", format!("unified-session={cookie}"))
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", ORIGIN);
    if let Some(body) = body {
        builder = builder.header("content-type", "application/json");
        return builder.body(Body::from(body.to_string())).expect("build");
    }
    builder.body(Body::empty()).expect("build")
}

async fn column(pool: &SqlitePool, id: &str, name: &str) -> String {
    let row = sqlx::query(&format!("SELECT {name} FROM users WHERE id = ?"))
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("read column");
    row.try_get::<i64, _>(0)
        .map(|value| value.to_string())
        .or_else(|_| row.try_get::<String, _>(0))
        .expect("column as text or integer")
}

async fn count(pool: &SqlitePool, sql: &str, bind: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(sql)
        .bind(bind)
        .fetch_one(pool)
        .await
        .expect("count")
}

async fn usernames(body: &Value) -> Vec<String> {
    body["users"]
        .as_array()
        .expect("users")
        .iter()
        .map(|user| user["username"].as_str().expect("username").to_owned())
        .collect()
}

// ── who may ask ────────────────────────────────────────────────────────────────────────────────

/// The role and the network are one gate with one answer, and an anonymous caller is the only one
/// told anything different.
#[tokio::test]
async fn the_roster_needs_an_admin_session_from_an_admin_network() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (anonymous, _) = send(&app, request("GET", "/api/admin/users", None, None, None)).await;
    assert_eq!(anonymous, StatusCode::UNAUTHORIZED);

    let (user, body) = send(&app, signed_as("s-alice", "GET", "/api/admin/users", None)).await;
    assert_eq!(user, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({ "error": "Forbidden" }));

    // A real admin, from outside the admin network: refused identically, so the two failures
    // cannot be told apart and route existence does not leak.
    let off_network = Request::builder()
        .method("GET")
        .uri("/api/admin/users")
        .header("cookie", "unified-session=s-admin")
        .header("x-forwarded-for", "203.0.113.9")
        .body(Body::empty())
        .expect("build");
    let (off, off_body) = send(&app, off_network).await;
    assert_eq!(off, StatusCode::FORBIDDEN);
    assert_eq!(off_body, json!({ "error": "Forbidden" }));

    let (ok, _) = send(&app, admin("GET", "/api/admin/users", None)).await;
    assert_eq!(ok, StatusCode::OK);
}

// ── the roster ─────────────────────────────────────────────────────────────────────────────────

/// Newest account first, twenty-five to a page, with the page count following the total.
#[tokio::test]
async fn the_roster_pages_at_twenty_five_newest_first() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    for index in 0..30 {
        insert_dated_user(
            db.pool(),
            &format!("bulk{index}"),
            &format!("bulk{index}"),
            "user",
            1,
            10_000 + index,
        )
        .await;
    }
    let app = app(db.pool().clone());

    let (status, first) = send(&app, admin("GET", "/api/admin/users?page=1", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["total"], 33);
    assert_eq!(first["page"], 1);
    assert_eq!(first["pages"], 2);
    let names = usernames(&first).await;
    assert_eq!(names.len(), PAGE_SIZE);
    assert_eq!(names[0], "bulk29", "the newest account leads");

    let (_, second) = send(&app, admin("GET", "/api/admin/users?page=2", None)).await;
    assert_eq!(usernames(&second).await.len(), 8);
    assert_eq!(second["page"], 2);
}

/// Search matches either column, folded on both sides.
#[tokio::test]
async fn a_search_matches_a_username_or_an_email_case_insensitively() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (_, by_name) = send(&app, admin("GET", "/api/admin/users?search=ALI", None)).await;
    assert_eq!(usernames(&by_name).await, vec!["alice"]);

    let (_, by_email) = send(&app, admin("GET", "/api/admin/users?search=bob%40", None)).await;
    assert_eq!(usernames(&by_email).await, vec!["bob"]);

    // Present but empty is no filter at all, not a search for the empty string.
    let (_, empty) = send(&app, admin("GET", "/api/admin/users?search=", None)).await;
    assert_eq!(empty["total"], 3);
}

/// The two filter quirks, pinned. Neither is a bug being fixed here.
#[tokio::test]
async fn a_bogus_role_matches_nobody_and_a_bogus_status_matches_everybody() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (_, role) = send(&app, admin("GET", "/api/admin/users?role=bogus", None)).await;
    assert_eq!(
        role["total"], 0,
        "an unknown role is compared, so it matches nothing"
    );
    assert_eq!(role["pages"], 0, "Math.ceil(0 / 25) is 0, not 1");

    let (_, status) = send(&app, admin("GET", "/api/admin/users?status=bogus", None)).await;
    assert_eq!(
        status["total"], 3,
        "only `active` and `suspended` add a clause; anything else filters nothing"
    );
}

#[tokio::test]
async fn the_role_and_status_filters_split_the_roster() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_dated_user(db.pool(), "u3", "carol", "user", 0, 500).await;
    let app = app(db.pool().clone());

    let (_, admins) = send(&app, admin("GET", "/api/admin/users?role=admin", None)).await;
    assert_eq!(usernames(&admins).await, vec!["root"]);

    let (_, active) = send(&app, admin("GET", "/api/admin/users?status=active", None)).await;
    assert_eq!(active["total"], 3);

    let (_, suspended) = send(
        &app,
        admin("GET", "/api/admin/users?status=suspended", None),
    )
    .await;
    assert_eq!(usernames(&suspended).await, vec!["carol"]);

    // The filters compose.
    let (_, both) = send(
        &app,
        admin("GET", "/api/admin/users?role=user&status=suspended", None),
    )
    .await;
    assert_eq!(usernames(&both).await, vec!["carol"]);
}

/// A departure, and the same one already recorded for `/api/search` and `/api/media/items`: the
/// reference reaches SQLite with `NaN` and answers 500.
#[tokio::test]
async fn an_unreadable_page_falls_back_to_the_first_rather_than_failing() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    for uri in [
        "/api/admin/users?page=abc",
        "/api/admin/users?page=",
        "/api/admin/users?page=-4",
        "/api/admin/users?page=0",
    ] {
        let (status, body) = send(&app, admin("GET", uri, None)).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(body["page"], 1, "{uri}");
        assert_eq!(body["total"], 3, "{uri}");
    }
}

/// The other departure on this route: the reference selects `u.*`, which includes the hash.
#[tokio::test]
async fn the_roster_does_not_carry_password_hashes() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (_, body) = send(&app, admin("GET", "/api/admin/users", None)).await;
    let first = &body["users"][0];
    assert!(
        first.get("password_hash").is_none(),
        "the admin roster must not serve password hashes: {first}"
    );
    // The rest of the projection is still there, including the count the page renders.
    assert!(first.get("watch_count").is_some());
    assert!(first.get("is_active").is_some());
    assert!(first.get("email").is_some());
}

#[tokio::test]
async fn the_watch_count_is_per_account() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    for index in 0..3 {
        insert_watch(db.pool(), "u1", &format!("item{index}"), 100 + index).await;
    }
    let app = app(db.pool().clone());

    let (_, body) = send(&app, admin("GET", "/api/admin/users?search=alice", None)).await;
    assert_eq!(body["users"][0]["watch_count"], 3);
}

// ── creating an account ────────────────────────────────────────────────────────────────────────

/// The whole of the happy path: the row, the handover flag, the audit trail, and what comes back.
#[tokio::test]
async fn creating_an_account_writes_a_handover_credential() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "POST",
            "/api/admin/users",
            Some(json!({
                "username": "dana",
                "email": "  DANA@Example.TEST  ",
                "password": PASSWORD,
            })),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["username"], "dana");
    assert_eq!(body["role"], "user", "the default role is user");
    assert_eq!(
        body["email"], "dana@example.test",
        "the email is trimmed and folded before it is stored"
    );
    let id = body["id"].as_str().expect("id").to_owned();
    assert_eq!(id.len(), 8);

    assert_eq!(column(db.pool(), &id, "force_pw_change").await, "1");
    assert_eq!(column(db.pool(), &id, "is_active").await, "1");
    assert_eq!(column(db.pool(), &id, "role").await, "user");
    assert_ne!(
        column(db.pool(), &id, "password_hash").await,
        PASSWORD,
        "the password is stored hashed"
    );

    // No session is minted for the new account: the admin stays signed in as themselves.
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM sessions WHERE user_id = ?",
            &id
        )
        .await,
        0
    );

    let audited = count(
        db.pool(),
        "SELECT COUNT(*) FROM audit_log WHERE event_type = 'user_created' AND user_id = ?",
        &id,
    )
    .await;
    assert_eq!(audited, 1);
}

/// `role` is coerced rather than validated, so only the exact string makes an admin.
#[tokio::test]
async fn only_the_exact_role_admin_creates_an_admin() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (_, made_admin) = send(
        &app,
        admin(
            "POST",
            "/api/admin/users",
            Some(json!({
                "username": "erin",
                "email": "erin@example.test",
                "password": PASSWORD,
                "role": "admin",
            })),
        ),
    )
    .await;
    assert_eq!(made_admin["role"], "admin");

    let (_, not_admin) = send(
        &app,
        admin(
            "POST",
            "/api/admin/users",
            Some(json!({
                "username": "frank",
                "email": "frank@example.test",
                "password": PASSWORD,
                "role": "Admin",
            })),
        ),
    )
    .await;
    assert_eq!(
        not_admin["role"], "user",
        "`Admin` is not `admin`, and the reference coerces rather than refusing"
    );
}

/// The order the validations run in is observable, so it is asserted rather than assumed.
#[tokio::test]
async fn the_validation_order_is_username_then_email_then_password() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    // Wrong in all three ways: the username is what it complains about.
    let (status, body) = send(
        &app,
        admin(
            "POST",
            "/api/admin/users",
            Some(json!({ "username": "x", "email": "nope", "password": "" })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        "Username must be 3-20 characters (letters, numbers, underscores)."
    );

    // Username fixed: now the email.
    let (_, email) = send(
        &app,
        admin(
            "POST",
            "/api/admin/users",
            Some(json!({ "username": "gordon", "email": "nope", "password": "" })),
        ),
    )
    .await;
    assert_eq!(email["error"], "A valid email address is required.");

    // Email fixed: now the missing password.
    let (_, password) = send(
        &app,
        admin(
            "POST",
            "/api/admin/users",
            Some(json!({ "username": "gordon", "email": "g@example.test" })),
        ),
    )
    .await;
    assert_eq!(password["error"], "A password is required.");
}

/// The one 400 on this route that is not `{ error: ... }`.
#[tokio::test]
async fn a_weak_password_answers_with_every_rule_it_breaks() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "POST",
            "/api/admin/users",
            Some(json!({
                "username": "gordon",
                "email": "g@example.test",
                "password": "short",
            })),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.get("error").is_none(), "this shape is plural: {body}");
    let errors = body["errors"].as_array().expect("errors");
    assert!(
        errors.len() > 1,
        "every broken rule is reported: {errors:?}"
    );
}

/// Username uniqueness folds case; email uniqueness does not. The asymmetry is the reference's.
#[tokio::test]
async fn a_taken_username_or_email_is_a_conflict() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "POST",
            "/api/admin/users",
            Some(json!({
                "username": "ALICE",
                "email": "new@example.test",
                "password": PASSWORD,
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "That username is taken.");

    let (email_status, email_body) = send(
        &app,
        admin(
            "POST",
            "/api/admin/users",
            Some(json!({
                "username": "newname",
                "email": "alice@example.test",
                "password": PASSWORD,
            })),
        ),
    )
    .await;
    assert_eq!(email_status, StatusCode::CONFLICT);
    assert_eq!(email_body["error"], "That email is already registered.");
}

#[tokio::test]
async fn a_malformed_body_is_one_refusal() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let broken = Request::builder()
        .method("POST")
        .uri("/api/admin/users")
        .header("cookie", "unified-session=s-admin")
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .body(Body::from("{not json"))
        .expect("build");
    let (status, body) = send(&app, broken).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Invalid request");
}

// ── editing an account ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn patching_an_account_that_does_not_exist_is_a_404() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "PATCH",
            "/api/admin/users/ghost",
            Some(json!({ "role": "user" })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "User not found");
}

/// The lockout guards, both halves.
#[tokio::test]
async fn an_admin_cannot_demote_or_suspend_or_delete_themselves() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (demote, demote_body) = send(
        &app,
        admin(
            "PATCH",
            "/api/admin/users/admin1",
            Some(json!({ "role": "user" })),
        ),
    )
    .await;
    assert_eq!(demote, StatusCode::BAD_REQUEST);
    assert_eq!(demote_body["error"], "Cannot demote yourself");

    let (suspend, suspend_body) =
        send(&app, admin("POST", "/api/admin/users/admin1/suspend", None)).await;
    assert_eq!(suspend, StatusCode::BAD_REQUEST);
    assert_eq!(suspend_body["error"], "Cannot suspend yourself");

    let (patch, patch_body) = send(
        &app,
        admin(
            "PATCH",
            "/api/admin/users/admin1",
            Some(json!({ "is_active": false })),
        ),
    )
    .await;
    assert_eq!(patch, StatusCode::BAD_REQUEST);
    assert_eq!(patch_body["error"], "Cannot suspend yourself");

    let (delete, delete_body) = send(&app, admin("DELETE", "/api/admin/users/admin1", None)).await;
    assert_eq!(delete, StatusCode::BAD_REQUEST);
    assert_eq!(delete_body["error"], "Cannot delete yourself");

    assert_eq!(column(db.pool(), "admin1", "role").await, "admin");
    assert_eq!(column(db.pool(), "admin1", "is_active").await, "1");
}

/// Patching one's own account is only refused for the demotion itself.
#[tokio::test]
async fn an_admin_may_still_patch_their_own_other_fields() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        admin(
            "PATCH",
            "/api/admin/users/admin1",
            Some(json!({ "role": "admin", "force_pw_change": 1 })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(column(db.pool(), "admin1", "force_pw_change").await, "1");
}

#[tokio::test]
async fn a_patch_that_changes_nothing_is_refused() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    for body in [
        json!({}),
        json!({ "username": "renamed" }),
        json!({ "role": "wizard" }),
    ] {
        let (status, payload) = send(
            &app,
            admin("PATCH", "/api/admin/users/u2", Some(body.clone())),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(payload["error"], "Nothing to update", "{body}");
    }

    // The allowlist really did drop them rather than applying them.
    assert_eq!(column(db.pool(), "u2", "username").await, "bob");
    assert_eq!(column(db.pool(), "u2", "role").await, "user");
}

/// The three changes that must not leave an existing login usable.
#[tokio::test]
async fn suspension_demotion_and_a_forced_change_all_end_the_targets_sessions() {
    for (patch, name) in [
        (json!({ "is_active": 0 }), "suspension"),
        (json!({ "force_pw_change": 1 }), "a forced password change"),
    ] {
        let db = TestDb::new().await.expect("db");
        seed(db.pool()).await;
        let app = app(db.pool().clone());

        let (status, _) = send(&app, admin("PATCH", "/api/admin/users/u2", Some(patch))).await;
        assert_eq!(status, StatusCode::OK, "{name}");
        assert_eq!(
            count(
                db.pool(),
                "SELECT COUNT(*) FROM sessions WHERE user_id = ?",
                "u2"
            )
            .await,
            0,
            "{name} must end the target's sessions"
        );
        // The acting admin's own session is untouched.
        assert_eq!(
            count(
                db.pool(),
                "SELECT COUNT(*) FROM sessions WHERE user_id = ?",
                "admin1"
            )
            .await,
            1,
            "{name}"
        );
    }

    // Demotion is the third, and needs an admin to demote who is not the caller.
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_dated_user(db.pool(), "admin2", "second", "admin", 1, 900).await;
    insert_session(db.pool(), "s-second", "admin2").await;
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        admin(
            "PATCH",
            "/api/admin/users/admin2",
            Some(json!({ "role": "user" })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(column(db.pool(), "admin2", "role").await, "user");
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM sessions WHERE user_id = ?",
            "admin2"
        )
        .await,
        0,
        "a demoted admin must not keep a live session"
    );
}

/// A patch that changes something harmless leaves the target signed in.
#[tokio::test]
async fn a_promotion_does_not_end_the_targets_sessions() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        admin(
            "PATCH",
            "/api/admin/users/u2",
            Some(json!({ "role": "admin" })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(column(db.pool(), "u2", "role").await, "admin");
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM sessions WHERE user_id = ?",
            "u2"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_patch_stamps_updated_at() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let before = column(db.pool(), "u2", "updated_at").await;
    let (status, _) = send(
        &app,
        admin(
            "PATCH",
            "/api/admin/users/u2",
            Some(json!({ "role": "admin" })),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_ne!(column(db.pool(), "u2", "updated_at").await, before);
}

// ── deleting an account ────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn no_admin_account_can_be_deleted() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_dated_user(db.pool(), "admin2", "second", "admin", 1, 900).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("DELETE", "/api/admin/users/admin2", None)).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Cannot delete admin accounts");
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM users WHERE id = ?",
            "admin2"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn deleting_an_account_takes_its_sessions_and_its_history() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_watch(db.pool(), "u2", "item1", 100).await;
    insert_watch(db.pool(), "u1", "item2", 200).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("DELETE", "/api/admin/users/u2", None)).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM users WHERE id = ?", "u2").await,
        0
    );
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM sessions WHERE user_id = ?",
            "u2"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM watch_events WHERE user_id = ?",
            "u2"
        )
        .await,
        0
    );
    // Nobody else's history went with it.
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM watch_events WHERE user_id = ?",
            "u1"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn deleting_an_account_that_does_not_exist_is_a_404() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("DELETE", "/api/admin/users/ghost", None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "User not found");
}

// ── suspend, activate, reset ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn suspending_blocks_the_account_and_ends_its_sessions() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/admin/users/u2/suspend", None)).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(column(db.pool(), "u2", "is_active").await, "0");
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM sessions WHERE user_id = ?",
            "u2"
        )
        .await,
        0
    );

    let (activated, _) = send(&app, admin("POST", "/api/admin/users/u2/activate", None)).await;
    assert_eq!(activated, StatusCode::OK);
    assert_eq!(column(db.pool(), "u2", "is_active").await, "1");
}

/// A reference quirk: neither route reads the row, so an id nothing owns is a success.
#[tokio::test]
async fn activating_or_suspending_an_unknown_account_still_answers_ok() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    for uri in [
        "/api/admin/users/ghost/activate",
        "/api/admin/users/ghost/suspend",
    ] {
        let (status, body) = send(&app, admin("POST", uri, None)).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(body, json!({ "ok": true }), "{uri}");
    }
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM users WHERE id = ?",
            "ghost"
        )
        .await,
        0
    );
}

/// The generated password has to be one the app will actually accept afterwards.
#[tokio::test]
async fn a_reset_hands_back_a_usable_password_once_and_forces_a_change() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin("POST", "/api/admin/users/u2/reset-password", None),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    let temp = body["tempPassword"].as_str().expect("tempPassword");
    assert_eq!(temp.len(), 14);
    assert!(
        um_auth::password::validate(temp, "bob").is_empty(),
        "a generated password the policy would then refuse is useless: {temp}"
    );

    // Stored hashed, and it is the hash of what came back.
    let stored = column(db.pool(), "u2", "password_hash").await;
    assert_ne!(stored, temp);
    assert!(um_auth::password::verify_password(temp, &stored));

    assert_eq!(column(db.pool(), "u2", "force_pw_change").await, "1");
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM sessions WHERE user_id = ?",
            "u2"
        )
        .await,
        0,
        "an already-signed-in user would otherwise ride past the forced change"
    );
}

// ── the detail page ────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn monitoring_an_account_that_does_not_exist_is_a_404() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin("GET", "/api/admin/users/ghost/monitoring", None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "User not found");
}

#[tokio::test]
async fn the_detail_page_carries_every_tab_it_renders() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_watch(db.pool(), "u1", "item1", 100).await;
    insert_watch(db.pool(), "u1", "item2", 200).await;
    sqlx::query(
        "INSERT INTO audit_log (user_id, username, event_type, details, ip_address, country, city,
                                created_at)
         VALUES ('u1', 'alice', 'login', '{}', '10.0.0.9', 'GB', 'Dundee', 50)",
    )
    .execute(db.pool())
    .await
    .expect("audit row");
    sqlx::query(
        "INSERT INTO login_attempts (ip_address, username, success, created_at)
         VALUES ('10.0.0.9', 'alice', 1, 60)",
    )
    .execute(db.pool())
    .await
    .expect("attempt row");
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("GET", "/api/admin/users/u1/monitoring", None)).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["user"]["username"], "alice");
    assert!(
        body["user"].get("password_hash").is_none(),
        "the detail projection names its columns and the hash is not one of them"
    );
    assert_eq!(body["sessions"].as_array().expect("sessions").len(), 1);
    // A session's id is its sign-in cookie, so the page gets something else to tell them apart.
    let id: String = sqlx::query_scalar("SELECT id FROM sessions WHERE user_id = 'u1'")
        .fetch_one(db.pool())
        .await
        .expect("session");
    assert_ne!(body["sessions"][0]["id"], json!(id));
    assert_eq!(body["watches"].as_array().expect("watches").len(), 2);
    assert_eq!(body["auditLog"].as_array().expect("auditLog").len(), 1);
    assert_eq!(
        body["loginAttempts"]
            .as_array()
            .expect("loginAttempts")
            .len(),
        1
    );
    assert_eq!(body["stats"]["total_watches"], 2);
    // Newest first, in every list.
    assert_eq!(body["watches"][0]["item_id"], "item2");
}

/// `SUM` over no rows is `NULL`, and the reference serves that rather than a zero.
#[tokio::test]
async fn the_totals_are_null_for_an_account_that_has_watched_nothing() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (_, body) = send(&app, admin("GET", "/api/admin/users/u2/monitoring", None)).await;

    assert_eq!(body["stats"]["total_watches"], 0);
    assert!(body["stats"]["completed_watches"].is_null());
    assert!(body["stats"]["total_watched_sec"].is_null());
}

// ── the editing ceiling ────────────────────────────────────────────────────────────────────────

/// Thirty account changes per admin per ten minutes, `PATCH` and `DELETE` sharing the bucket.
#[tokio::test]
async fn the_editing_bucket_stops_at_thirty_and_says_when_to_come_back() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    for attempt in 0..30 {
        let (status, _) = send(
            &app,
            admin(
                "PATCH",
                "/api/admin/users/u2",
                Some(json!({ "role": "user" })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "attempt {attempt}");
    }

    // The thirty-first is refused, and DELETE shares the bucket rather than getting its own.
    let response = raw(&app, admin("DELETE", "/api/admin/users/u2", None)).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        response.headers().contains_key("retry-after"),
        "a caller cannot back off correctly without this"
    );
    let (_, body) = read(response).await;
    assert_eq!(body["error"], "Too many requests. Try again later.");

    // And it really did not run: the account is still there.
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM users WHERE id = ?", "u2").await,
        1
    );
}

async fn insert_watch(pool: &SqlitePool, user_id: &str, item_id: &str, started_at: i64) {
    sqlx::query(
        "INSERT INTO watch_events (user_id, item_id, item_title, item_type, started_at,
                                   watched_sec, completed)
         VALUES (?, ?, ?, 'movie', ?, 120, 0)",
    )
    .bind(user_id)
    .bind(item_id)
    .bind(format!("Title {item_id}"))
    .bind(started_at)
    .execute(pool)
    .await
    .expect("insert watch");
}
