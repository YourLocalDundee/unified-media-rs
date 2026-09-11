//! Quality profiles end to end: the admin editor, the per-user list, and the row-dependent gate
//! on `/api/quality-profiles/{id}`.
//!
//! The gate is what most of this file is about. Who may edit a profile depends on the profile,
//! not only on the caller, and the reference resolves that in an order no other route here uses —
//! origin, then **the row**, then the caller. A port that checked the session first would pass
//! every "can the owner edit it" test and still answer 401 where the reference answers 404.
//!
//! Note that the admin routes are behind the admin-network gate as well as the role, so every
//! admin request here carries [`ADMIN_IP`] through the proxy header. A request without it is
//! refused even for a real admin, which is the point of that gate.

mod common;

use axum::body::Body;
use axum::http::Request;
use serde_json::json;
use sqlx::{Row, SqlitePool};
use um_db::testing::TestDb;

use common::*;

/// The quality ladder the migrations seed. Asserted rather than ignored so a change to that seed
/// shows up here rather than silently changing what the admin editor renders.
const SEEDED_TIERS: usize = 19;

async fn seed(pool: &SqlitePool) {
    insert_user(pool, "u1", "alice", 0).await;
    insert_user(pool, "u2", "bob", 0).await;
    insert_user_as(pool, "admin1", "root", 0, "not-a-hash", "admin").await;
    insert_session(pool, "s-alice", "u1").await;
    insert_session(pool, "s-bob", "u2").await;
    insert_session(pool, "s-admin", "admin1").await;

    // One shared profile and one owned by alice.
    insert_profile(pool, 1, "Any", None).await;
    insert_profile(pool, 2, "Alice HD", Some("u1")).await;

    // The quality ladder is seeded by `20260821010000_seed_quality_tiers.sql`, not by this
    // fixture — all 19 rows of it, which is why the listing below expects that many.
    sqlx::query("INSERT INTO custom_formats (id, name, specs) VALUES (1, 'HDR', '[]')")
        .execute(pool)
        .await
        .expect("format");
}

async fn insert_profile(pool: &SqlitePool, id: i64, name: &str, user_id: Option<&str>) {
    sqlx::query(
        "INSERT INTO quality_profiles (id, name, conditions, upgrade_allowed, min_format_score,
                                       cutoff_format_score, language, user_id, delay_minutes,
                                       audio_mode)
         VALUES (?, ?, '[]', 0, 0, 0, 'any', ?, 0, 'any')",
    )
    .bind(id)
    .bind(name)
    .bind(user_id)
    .execute(pool)
    .await
    .expect("insert profile");
}

/// An admin request: the session cookie plus an address inside the admin network.
fn admin(method: &str, uri: &str, body: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("cookie", "unified-session=s-admin")
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", ORIGIN);
    if let Some(body) = body {
        builder = builder.header("content-type", "application/json");
        return builder.body(Body::from(body.to_string())).expect("build");
    }
    builder.body(Body::empty()).expect("build")
}

async fn column(pool: &SqlitePool, id: i64, name: &str) -> String {
    let row = sqlx::query(&format!("SELECT {name} FROM quality_profiles WHERE id = ?"))
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("read profile");
    row.try_get::<String, _>(0)
        .or_else(|_| row.try_get::<i64, _>(0).map(|n| n.to_string()))
        .unwrap_or_default()
}

// ── The admin editor ───────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_admin_listing_carries_profiles_tiers_and_formats() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("GET", "/api/quality-profiles", None)).await;

    assert_eq!(status, 200);
    let profiles = body["profiles"].as_array().expect("profiles");
    // Shared only: alice's own profile is not an admin-editor concern.
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0]["name"], "Any");
    // Parsed, not passed through as text — this is the one JSON column the reference parses.
    assert!(profiles[0]["conditions"].is_array());
    assert_eq!(body["tiers"].as_array().expect("tiers").len(), SEEDED_TIERS);
    assert_eq!(body["formats"].as_array().expect("formats").len(), 1);
}

#[tokio::test]
async fn the_admin_listing_is_admin_only() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (anonymous, _) = send(
        &app,
        request("GET", "/api/quality-profiles", None, None, None),
    )
    .await;
    let (user, _) = send(
        &app,
        request("GET", "/api/quality-profiles", Some("s-alice"), None, None),
    )
    .await;

    assert_eq!(anonymous, 401);
    assert_eq!(user, 403);
}

#[tokio::test]
async fn a_new_shared_profile_does_not_upgrade_by_default() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "POST",
            "/api/quality-profiles",
            Some(&json!({ "name": "  Remux  " }).to_string()),
        ),
    )
    .await;

    assert_eq!(status, 201);
    let id = body["id"].as_i64().expect("id");
    assert_eq!(column(&db, id, "name").await, "Remux", "trimmed");
    // Opt-in, not opt-out: a shared profile affects everyone's grabs.
    assert_eq!(column(&db, id, "upgrade_allowed").await, "0");
    assert_eq!(column(&db, id, "conditions").await, "[]");
}

#[tokio::test]
async fn a_shared_profile_needs_a_name() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    for body in [json!({}), json!({ "name": "   " })] {
        let (status, payload) = send(
            &app,
            admin("POST", "/api/quality-profiles", Some(&body.to_string())),
        )
        .await;
        assert_eq!(status, 400, "body: {body}");
        assert_eq!(payload["error"], "name is required");
    }
}

// ── The per-user listing ───────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_user_sees_the_shared_profiles_and_their_own() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    sqlx::query("UPDATE users SET default_quality_profile_id = 2 WHERE id = 'u1'")
        .execute(db.pool())
        .await
        .expect("set default");
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "GET",
            "/api/automation/profiles",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;

    assert_eq!(status, 200);
    let names: Vec<&str> = body["profiles"]
        .as_array()
        .expect("profiles")
        .iter()
        .map(|profile| profile["name"].as_str().expect("name"))
        .collect();
    // Shared first, then the caller's own — the reference's `user_id NULLS FIRST, id`.
    assert_eq!(names, vec!["Any", "Alice HD"]);
    assert_eq!(body["defaultProfileId"], 2);
}

#[tokio::test]
async fn one_user_does_not_see_anothers_profile() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (_, body) = send(
        &app,
        request("GET", "/api/automation/profiles", Some("s-bob"), None, None),
    )
    .await;

    let names: Vec<&str> = body["profiles"]
        .as_array()
        .expect("profiles")
        .iter()
        .map(|profile| profile["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, vec!["Any"]);
    assert!(body["defaultProfileId"].is_null());
}

#[tokio::test]
async fn a_user_created_profile_belongs_to_them_and_keeps_its_conditions() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/automation/profiles",
            Some("s-alice"),
            Some(ORIGIN),
            Some(
                &json!({
                    "name": "Bob's pick",
                    "conditions": [
                        { "type": "resolution", "value": "1080p", "required": true },
                        { "type": "resolution" },
                        "nonsense",
                    ],
                })
                .to_string(),
            ),
        ),
    )
    .await;

    assert_eq!(status, 201);
    assert_eq!(body["user_id"], "u1");
    // A user's own profile upgrades by default, where a shared one does not.
    assert_eq!(body["upgrade_allowed"], 1);
    // Malformed entries are dropped rather than failing the request.
    let stored = column(&db, body["id"].as_i64().expect("id"), "conditions").await;
    assert!(stored.contains("1080p"));
    assert_eq!(stored.matches("\"type\"").count(), 1);
}

#[tokio::test]
async fn creating_a_profile_is_rate_limited_per_user() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    for n in 0..20 {
        let (status, _) = send(
            &app,
            request(
                "POST",
                "/api/automation/profiles",
                Some("s-alice"),
                Some(ORIGIN),
                Some(&json!({ "name": format!("P{n}") }).to_string()),
            ),
        )
        .await;
        assert_eq!(status, 201, "profile {n}");
    }

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/automation/profiles",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&json!({ "name": "One too many" }).to_string()),
        ),
    )
    .await;
    assert_eq!(status, 429);
    assert!(body["error"]
        .as_str()
        .expect("error")
        .contains("Too many quality profiles"));
}

// ── The row-dependent gate ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_unknown_profile_is_not_found_before_any_auth_check() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    // No session at all, and the answer is still 404 rather than 401. This is the reference's
    // order and the thing a session-first port gets wrong.
    let (status, _) = send(
        &app,
        request(
            "PATCH",
            "/api/quality-profiles/999",
            None,
            Some(ORIGIN),
            Some(&json!({ "name": "x" }).to_string()),
        ),
    )
    .await;

    assert_eq!(status, 404);
}

#[tokio::test]
async fn a_shared_profile_needs_an_admin_to_edit() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "PATCH",
            "/api/quality-profiles/1",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&json!({ "name": "Renamed" }).to_string()),
        ),
    )
    .await;

    assert_eq!(status, 403);
    assert_eq!(body["error"], "Admin required for shared profiles");
    assert_eq!(column(&db, 1, "name").await, "Any");
}

#[tokio::test]
async fn an_owned_profile_refuses_an_anonymous_caller_and_a_stranger_differently() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let body = json!({ "name": "Renamed" }).to_string();
    let (anonymous, anon_payload) = send(
        &app,
        request(
            "PATCH",
            "/api/quality-profiles/2",
            None,
            Some(ORIGIN),
            Some(&body),
        ),
    )
    .await;
    let (stranger, stranger_payload) = send(
        &app,
        request(
            "PATCH",
            "/api/quality-profiles/2",
            Some("s-bob"),
            Some(ORIGIN),
            Some(&body),
        ),
    )
    .await;

    // No session is 401 Unauthorised; a session that is not the owner is 403 Forbidden.
    assert_eq!(anonymous, 401);
    assert_eq!(anon_payload["error"], "Unauthorised");
    assert_eq!(stranger, 403);
    assert_eq!(stranger_payload["error"], "Forbidden");
}

#[tokio::test]
async fn the_owner_may_edit_their_own_profile() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "PATCH",
            "/api/quality-profiles/2",
            Some("s-alice"),
            Some(ORIGIN),
            Some(
                &json!({
                    "name": "Alice UHD",
                    "upgrade_allowed": true,
                    "language": "  ",
                    "delay_minutes": -5.9,
                    "cutoff_quality_id": 1,
                })
                .to_string(),
            ),
        ),
    )
    .await;

    assert_eq!(status, 200);
    assert_eq!(body["name"], "Alice UHD");
    assert_eq!(body["upgrade_allowed"], 1);
    // A blank language means no constraint.
    assert_eq!(body["language"], "any");
    // Floored and clamped: a negative delay would make every release instantly eligible.
    assert_eq!(body["delay_minutes"], 0);
    assert_eq!(body["cutoff_quality_id"], 1);
}

#[tokio::test]
async fn an_admin_may_edit_anyones_profile() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        admin(
            "PATCH",
            "/api/quality-profiles/2",
            Some(&json!({ "name": "Moderated" }).to_string()),
        ),
    )
    .await;

    assert_eq!(status, 200);
    assert_eq!(column(&db, 2, "name").await, "Moderated");
}

#[tokio::test]
async fn an_explicit_null_clears_the_cutoff_and_an_absent_field_leaves_it() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    sqlx::query("UPDATE quality_profiles SET cutoff_quality_id = 1 WHERE id = 2")
        .execute(db.pool())
        .await
        .expect("set cutoff");
    let app = app(db.pool().clone());

    // Absent: untouched.
    let (_, after_absent) = send(
        &app,
        admin(
            "PATCH",
            "/api/quality-profiles/2",
            Some(&json!({ "name": "Still" }).to_string()),
        ),
    )
    .await;
    assert_eq!(after_absent["cutoff_quality_id"], 1);

    // Present and null: cleared.
    let (_, after_null) = send(
        &app,
        admin(
            "PATCH",
            "/api/quality-profiles/2",
            Some(&json!({ "cutoff_quality_id": null }).to_string()),
        ),
    )
    .await;
    assert!(after_null["cutoff_quality_id"].is_null());
}

#[tokio::test]
async fn formats_are_replaced_wholesale_and_a_new_one_is_attached_at_zero() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "PATCH",
            "/api/quality-profiles/1",
            Some(&json!({ "formats": [{ "format_id": 1, "score": 25 }] }).to_string()),
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["formats"][0]["score"], 25);

    // A new custom format is created and attached at zero, alongside what is already there.
    let (_, with_new) = send(
        &app,
        admin(
            "PATCH",
            "/api/quality-profiles/1",
            Some(&json!({ "new_format": { "name": "DV", "specs": [] } }).to_string()),
        ),
    )
    .await;
    let formats = with_new["formats"].as_array().expect("formats");
    assert_eq!(formats.len(), 2);
    // Sorted by name: DV before HDR.
    assert_eq!(formats[0]["name"], "DV");
    assert_eq!(formats[0]["score"], 0);

    // Replacing clears what was not named.
    let (_, replaced) = send(
        &app,
        admin(
            "PATCH",
            "/api/quality-profiles/1",
            Some(&json!({ "formats": [] }).to_string()),
        ),
    )
    .await;
    assert!(replaced["formats"].as_array().expect("formats").is_empty());
}

#[tokio::test]
async fn deleting_a_profile_takes_its_format_attachments_with_it() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    sqlx::query(
        "INSERT INTO quality_profile_formats (profile_id, format_id, score) VALUES (2, 1, 5)",
    )
    .execute(db.pool())
    .await
    .expect("attach");
    let app = app(db.pool().clone());

    let response = raw(
        &app,
        request(
            "DELETE",
            "/api/quality-profiles/2",
            Some("s-alice"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;

    assert_eq!(response.status(), 204);
    let profiles: i64 = sqlx::query("SELECT COUNT(*) FROM quality_profiles WHERE id = 2")
        .fetch_one(db.pool())
        .await
        .expect("count")
        .get(0);
    let attachments: i64 =
        sqlx::query("SELECT COUNT(*) FROM quality_profile_formats WHERE profile_id = 2")
            .fetch_one(db.pool())
            .await
            .expect("count")
            .get(0);
    assert_eq!(profiles, 0);
    assert_eq!(attachments, 0);
}

#[tokio::test]
async fn a_stranger_cannot_delete_someone_elses_profile() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        request(
            "DELETE",
            "/api/quality-profiles/2",
            Some("s-bob"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;

    assert_eq!(status, 403);
    let survived: i64 = sqlx::query("SELECT COUNT(*) FROM quality_profiles WHERE id = 2")
        .fetch_one(db.pool())
        .await
        .expect("count")
        .get(0);
    assert_eq!(survived, 1);
}

#[tokio::test]
async fn fetching_one_profile_by_id_is_admin_only_even_for_its_owner() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    // The inconsistency the contract records: alice may PATCH and DELETE profile 2 but not GET it
    // here. Ported as-is rather than quietly widened.
    let (owner, _) = send(
        &app,
        request(
            "GET",
            "/api/quality-profiles/2",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;
    let (as_admin, body) = send(&app, admin("GET", "/api/quality-profiles/2", None)).await;

    assert_eq!(owner, 403);
    assert_eq!(as_admin, 200);
    assert_eq!(body["name"], "Alice HD");
}
