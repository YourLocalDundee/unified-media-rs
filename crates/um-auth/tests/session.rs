//! The session lifecycle against a real database.
//!
//! `decide` is unit-tested on its own; what needs a database is everything around it — the join
//! that refuses a suspended account, the rotation write, and the deletes.

use sqlx::SqlitePool;
use um_auth::session::{self, CookieAction};
use um_db::testing::TestDb;

const HOUR: i64 = 60 * 60 * 1000;
const DAY: i64 = 24 * HOUR;
/// An arbitrary fixed "now" so the tests do not depend on the wall clock.
const T0: i64 = 1_800_000_000_000;

async fn insert_user(pool: &SqlitePool, id: &str, username: &str, role: &str, active: i64) {
    sqlx::query(
        "INSERT INTO users (id, username, email, password_hash, role, created_at, updated_at,
                            is_active, display_name)
         VALUES (?, ?, ?, 'x', ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(username)
    .bind(format!("{username}@example.test"))
    .bind(role)
    .bind(T0)
    .bind(T0)
    .bind(active)
    .bind(format!("{username} display"))
    .execute(pool)
    .await
    .expect("insert user");
}

/// Backdate a session so a clock can be exercised without waiting for one.
async fn backdate(pool: &SqlitePool, id: &str, created_at: i64, rotated_at: Option<i64>) {
    sqlx::query("UPDATE sessions SET created_at = ?, rotated_at = ? WHERE id = ?")
        .bind(created_at)
        .bind(rotated_at)
        .bind(id)
        .execute(pool)
        .await
        .expect("backdate session");
}

async fn fixture(active: i64) -> (TestDb, String) {
    let db = TestDb::new().await.expect("test database");
    insert_user(db.pool(), "u1", "joe", "user", active).await;
    let id = session::create(db.pool(), "u1", Some("10.0.0.1"), None, T0)
        .await
        .expect("create session");
    (db, id)
}

#[tokio::test]
async fn a_fresh_session_resolves_to_its_owner() {
    let (db, id) = fixture(1).await;
    let outcome = session::resolve(db.pool(), Some(&id), T0 + 1000)
        .await
        .expect("resolve");
    let session = outcome.session.expect("a session");
    assert_eq!(session.user_id, "u1");
    assert_eq!(session.username, "joe");
    assert_eq!(session.display_name.as_deref(), Some("joe display"));
    assert!(!session.is_admin());
    assert!(!session.force_pw_change);
    // Nothing to tell the browser: the id it sent is still the id it should hold.
    assert_eq!(outcome.cookie, None);
}

#[tokio::test]
async fn no_cookie_is_simply_anonymous_and_not_an_error() {
    let (db, _) = fixture(1).await;
    let outcome = session::resolve(db.pool(), None, T0)
        .await
        .expect("resolve");
    assert_eq!(outcome.session, None);
    // No cookie was sent, so there is nothing to clear — the anonymous case has to stay
    // completely quiet, because it is the common one now that reading is public.
    assert_eq!(outcome.cookie, None);
}

#[tokio::test]
async fn an_unknown_id_clears_the_stale_cookie() {
    let (db, _) = fixture(1).await;
    let outcome = session::resolve(db.pool(), Some("nosuchsession"), T0)
        .await
        .expect("resolve");
    assert_eq!(outcome.session, None);
    assert_eq!(outcome.cookie, Some(CookieAction::Clear));
}

#[tokio::test]
async fn a_suspended_account_cannot_ride_a_session_minted_before_the_suspension() {
    let (db, id) = fixture(1).await;
    sqlx::query("UPDATE users SET is_active = 0 WHERE id = 'u1'")
        .execute(db.pool())
        .await
        .expect("suspend");

    let outcome = session::resolve(db.pool(), Some(&id), T0 + 1000)
        .await
        .expect("resolve");
    assert_eq!(outcome.session, None);
    assert_eq!(outcome.cookie, Some(CookieAction::Clear));
}

#[tokio::test]
async fn an_expired_session_does_not_resolve() {
    let (db, id) = fixture(1).await;
    // Past the 30-day rolling window with no activity in between.
    let outcome = session::resolve(db.pool(), Some(&id), T0 + 31 * DAY)
        .await
        .expect("resolve");
    assert_eq!(outcome.session, None);
    assert_eq!(outcome.cookie, Some(CookieAction::Clear));
}

#[tokio::test]
async fn a_day_old_session_rotates_and_the_old_id_works_only_for_the_grace_period() {
    let (db, id) = fixture(1).await;
    let now = T0 + DAY + HOUR;

    let outcome = session::resolve(db.pool(), Some(&id), now)
        .await
        .expect("resolve");
    let session = outcome.session.expect("a session");
    let new_id = match outcome.cookie {
        Some(CookieAction::Set(ref new_id)) => new_id.clone(),
        other => panic!("expected a new cookie, got {other:?}"),
    };

    assert_ne!(new_id, id, "rotation must issue a different id");
    assert_eq!(session.session_id, new_id, "the caller sees the new id");

    // A request already in flight with the replaced id still resolves, and is handed the new id
    // so the browser ends up with it whichever response arrives last.
    let in_flight = session::resolve(db.pool(), Some(&id), now + 500)
        .await
        .expect("resolve");
    assert_eq!(in_flight.session.expect("a session").session_id, new_id);
    assert_eq!(in_flight.cookie, Some(CookieAction::Set(new_id.clone())));

    // The new one works and does not immediately rotate again.
    let fresh = session::resolve(db.pool(), Some(&new_id), now + 1000)
        .await
        .expect("resolve");
    assert_eq!(fresh.cookie, None);
    assert_eq!(fresh.session.expect("a session").user_id, "u1");

    // Used once, and after the grace period, the replaced id is gone.
    let stale = session::resolve(
        db.pool(),
        Some(&id),
        now + session::ROTATION_GRACE.as_millis() as i64 + 1,
    )
    .await
    .expect("resolve");
    assert_eq!(stale.session, None);
    assert_eq!(stale.cookie, Some(CookieAction::Clear));
}

/// Rotate `id` and return the id that replaced it.
async fn rotated(db: &TestDb, id: &str, now: i64) -> String {
    let outcome = session::resolve(db.pool(), Some(id), now)
        .await
        .expect("resolve");
    match outcome.cookie {
        Some(CookieAction::Set(new_id)) => new_id,
        other => panic!("expected a new cookie, got {other:?}"),
    }
}

#[tokio::test]
async fn a_device_that_never_received_its_new_id_stays_signed_in() {
    let (db, id) = fixture(1).await;
    let rotated_at = T0 + DAY + HOUR;
    let new_id = rotated(&db, &id, rotated_at).await;

    // The response was lost. Two days later the device still presents the old id, and a page
    // sends several requests with it at once.
    let back = rotated_at + 2 * DAY;
    for offset in [0, 200, 5_000] {
        let outcome = session::resolve(db.pool(), Some(&id), back + offset)
            .await
            .expect("resolve");
        assert_eq!(outcome.session.expect("a session").session_id, new_id);
        assert_eq!(outcome.cookie, Some(CookieAction::Set(new_id.clone())));
        if offset == 200 {
            // One response has landed and the new id is in use; the third request was already
            // on its way with the old one.
            let used = session::resolve(db.pool(), Some(&new_id), back + 1_000)
                .await
                .expect("resolve");
            assert_eq!(used.cookie, None);
        }
    }

    // From here on the old id is worth nothing.
    let stale = session::resolve(db.pool(), Some(&id), back + 2 * 60_000)
        .await
        .expect("resolve");
    assert_eq!(stale.session, None);
}

#[tokio::test]
async fn an_unacknowledged_old_id_cannot_outlive_the_session() {
    let (db, id) = fixture(1).await;
    let rotated_at = T0 + DAY + HOUR;
    rotated(&db, &id, rotated_at).await;

    // Presented every day, which does not push the expiry out.
    for day in 1..30 {
        let outcome = session::resolve(db.pool(), Some(&id), rotated_at + day * DAY)
            .await
            .expect("resolve");
        assert!(outcome.session.is_some(), "day {day}");
    }
    let outcome = session::resolve(db.pool(), Some(&id), rotated_at + 30 * DAY)
        .await
        .expect("resolve");
    assert_eq!(outcome.session, None);
}

#[tokio::test]
async fn the_absolute_ceiling_applies_to_a_replaced_id_too() {
    let (db, id) = fixture(1).await;
    let now = T0 + 90 * DAY - 1_000;
    backdate(db.pool(), &id, T0, Some(now - 2 * DAY)).await;
    sqlx::query("UPDATE sessions SET expires_at = ?")
        .bind(now + DAY)
        .execute(db.pool())
        .await
        .expect("extend expiry");
    rotated(&db, &id, now).await;

    let outcome = session::resolve(db.pool(), Some(&id), now + 2_000)
        .await
        .expect("resolve");
    assert_eq!(outcome.session, None);
    assert_eq!(outcome.cookie, Some(CookieAction::Clear));
}

#[tokio::test]
async fn requests_that_rotate_at_the_same_moment_all_get_the_same_working_id() {
    let (db, id) = fixture(1).await;
    let now = T0 + DAY + HOUR;
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let (pool, id) = (db.pool().clone(), id.clone());
            tokio::spawn(async move { session::resolve(&pool, Some(&id), now).await })
        })
        .collect();
    let mut handed_out = std::collections::HashSet::new();
    for task in tasks {
        let outcome = task.await.expect("join").expect("resolve");
        let session = outcome.session.expect("a session");
        assert_eq!(
            outcome.cookie,
            Some(CookieAction::Set(session.session_id.clone()))
        );
        handed_out.insert(session.session_id);
    }
    assert_eq!(handed_out.len(), 1, "{handed_out:?}");

    let new_id = handed_out.into_iter().next().expect("an id");
    let next = session::resolve(db.pool(), Some(&new_id), now + 1_000)
        .await
        .expect("resolve");
    assert!(next.session.is_some());
}

#[tokio::test]
async fn steady_use_is_written_down_once_a_minute() {
    let (db, id) = fixture(1).await;
    let mut written = std::collections::BTreeSet::new();
    for second in 0..120 {
        session::resolve(db.pool(), Some(&id), T0 + second * 1000)
            .await
            .expect("resolve");
        let last_seen: i64 = sqlx::query_scalar("SELECT last_seen FROM sessions WHERE id = ?")
            .bind(&id)
            .fetch_one(db.pool())
            .await
            .expect("read row");
        written.insert(last_seen);
    }
    assert_eq!(written.into_iter().collect::<Vec<_>>(), [T0, T0 + 60_000]);
}

#[tokio::test]
async fn the_absolute_ceiling_fires_on_a_continuously_rotated_session() {
    // The case the reference cannot reach: rotated a minute ago, so by its rotation clock it is
    // brand new, but created 91 days back.
    let (db, id) = fixture(1).await;
    let now = T0 + 91 * DAY;
    backdate(db.pool(), &id, T0, Some(now - 60_000)).await;
    // Keep it inside the rolling window so it is the ceiling being tested and nothing else.
    sqlx::query("UPDATE sessions SET expires_at = ? WHERE id = ?")
        .bind(now + DAY)
        .bind(&id)
        .execute(db.pool())
        .await
        .expect("extend expiry");

    let outcome = session::resolve(db.pool(), Some(&id), now)
        .await
        .expect("resolve");
    assert_eq!(outcome.session, None);
    assert_eq!(outcome.cookie, Some(CookieAction::Clear));

    // Expiring it deletes the row rather than leaving it to be found again.
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE id = ?")
        .bind(&id)
        .fetch_one(db.pool())
        .await
        .expect("count");
    assert_eq!(remaining, 0);
}

#[tokio::test]
async fn rotation_preserves_the_original_creation_time() {
    // The whole point of the extra column: rotating must not move the ceiling out.
    let (db, id) = fixture(1).await;
    let now = T0 + DAY + HOUR;
    let outcome = session::resolve(db.pool(), Some(&id), now)
        .await
        .expect("resolve");
    let new_id = match outcome.cookie {
        Some(CookieAction::Set(id)) => id,
        other => panic!("expected rotation, got {other:?}"),
    };

    let (created_at, rotated_at): (i64, Option<i64>) =
        sqlx::query_as("SELECT created_at, rotated_at FROM sessions WHERE id = ?")
            .bind(&new_id)
            .fetch_one(db.pool())
            .await
            .expect("read row");
    assert_eq!(created_at, T0, "created_at must not move on rotation");
    assert_eq!(rotated_at, Some(now));
}

#[tokio::test]
async fn a_destroyed_session_stops_resolving_and_destroying_twice_is_fine() {
    let (db, id) = fixture(1).await;
    session::destroy(db.pool(), &id).await.expect("destroy");

    let outcome = session::resolve(db.pool(), Some(&id), T0 + 1000)
        .await
        .expect("resolve");
    assert_eq!(outcome.session, None);

    // Idempotent: signing out twice is not an error.
    session::destroy(db.pool(), &id)
        .await
        .expect("destroy again");
}

#[tokio::test]
async fn an_admin_is_reported_as_one() {
    let db = TestDb::new().await.expect("test database");
    insert_user(db.pool(), "a1", "root", "admin", 1).await;
    let id = session::create(db.pool(), "a1", None, None, T0)
        .await
        .expect("create session");

    let session = session::resolve(db.pool(), Some(&id), T0 + 1000)
        .await
        .expect("resolve")
        .session
        .expect("a session");
    assert!(session.is_admin());
}

#[tokio::test]
async fn a_session_records_the_device_it_was_created_from() {
    let db = TestDb::new().await.expect("test database");
    insert_user(db.pool(), "u1", "joe", "user", 1).await;
    let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
              Chrome/140.0.0.0 Safari/537.36";
    let id = session::create(db.pool(), "u1", Some("10.0.0.1"), Some(ua), T0)
        .await
        .expect("create session");

    let (device, ip): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT device_name, ip_address FROM sessions WHERE id = ?")
            .bind(&id)
            .fetch_one(db.pool())
            .await
            .expect("read row");
    assert_eq!(device.as_deref(), Some("Chrome on Windows"));
    assert_eq!(ip.as_deref(), Some("10.0.0.1"));
}
