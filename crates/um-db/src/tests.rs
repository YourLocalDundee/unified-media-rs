//! Tests run against a real migrated SQLite file, not a mock. Each one gets its own temp database
//! from [`crate::testing::TestDb`], so the baseline migration is exercised on every run.

use crate::migrate::MIGRATOR;
use crate::pool::DbConfig;
use crate::queries;
use crate::testing::TestDb;

const NOW: i64 = 1_760_000_000_000;

#[tokio::test]
async fn baseline_migration_creates_the_production_schema() {
    let db = TestDb::new().await.unwrap();

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
         AND name <> '_sqlx_migrations' ORDER BY name",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();

    // 34 tables in the live database as of the snapshot the baseline was taken from, plus
    // `job_runs`, `book_requests` and `media_intros`, which this app owns and the old app knows
    // nothing about.
    assert_eq!(tables.len(), 37, "tables: {tables:?}");
    assert!(tables.iter().any(|name| name == "job_runs"));
    assert!(tables.iter().any(|name| name == "book_requests"));
    for expected in [
        "grab_blocklist",
        "grab_history",
        "grab_results",
        "indexers",
        "media_items",
        "monitored_items",
        "quality_profiles",
        "sessions",
        "users",
    ] {
        assert!(tables.contains(&expected.to_string()), "missing {expected}");
    }
}

#[tokio::test]
async fn migrations_are_idempotent() {
    let db = TestDb::new().await.unwrap();
    // TestDb already migrated; running again must be a no-op rather than an error.
    MIGRATOR.run(db.pool()).await.unwrap();
    crate::migrate::assert_up_to_date(db.pool()).await.unwrap();
}

#[tokio::test]
async fn pool_applies_the_same_pragmas_as_the_ts_app() {
    let db = TestDb::new().await.unwrap();

    let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(journal, "wal");

    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1);

    let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(synchronous, 1, "NORMAL");
}

#[tokio::test]
async fn a_read_only_pool_opens_a_wal_database_without_writing_to_it() {
    // um-indexer reads a database the old app owns and writes. Opening read-only is what stops a
    // stray write, but setting the journal mode is itself a write, so a read-only connection must
    // not try — it used to, and failed the whole startup with "attempt to write a readonly
    // database" before serving a single request.
    let db = TestDb::new().await.unwrap();
    let path = db.path().to_string_lossy().to_string();

    let pool = crate::connect(&DbConfig::from_path(&path).read_only(true))
        .await
        .expect("a read-only pool must open a WAL database");

    let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        journal, "wal",
        "the mode the owning process set is inherited"
    );

    let write =
        sqlx::query("INSERT INTO indexers (name, torznab_url, api_key) VALUES ('x','y','')")
            .execute(&pool)
            .await;
    assert!(write.is_err(), "a read-only pool must refuse writes");
}

#[tokio::test]
async fn assert_up_to_date_rejects_an_unmigrated_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.db");
    let config =
        crate::DbConfig::from_path(path.to_string_lossy().as_ref()).create_if_missing(true);
    let pool = crate::connect(&config).await.unwrap();

    let err = crate::migrate::assert_up_to_date(&pool).await.unwrap_err();
    assert!(
        matches!(err, crate::DbError::PendingMigrations { .. }),
        "unexpected error: {err}"
    );
}

async fn insert_indexer(db: &TestDb, name: &str, enabled: i64, disabled_until: Option<i64>) -> i64 {
    sqlx::query!(
        r#"INSERT INTO indexers (name, torznab_url, enabled, disabled_until)
           VALUES (?, ?, ?, ?)"#,
        name,
        "http://example.invalid/api",
        enabled,
        disabled_until
    )
    .execute(db.pool())
    .await
    .unwrap()
    .last_insert_rowid()
}

#[tokio::test]
async fn searchable_indexers_skip_disabled_and_backed_off_rows() {
    let db = TestDb::new().await.unwrap();
    insert_indexer(&db, "alpha", 1, None).await;
    insert_indexer(&db, "bravo", 0, None).await;
    insert_indexer(&db, "charlie", 1, Some(NOW + 60_000)).await;
    insert_indexer(&db, "delta", 1, Some(NOW - 60_000)).await;

    let rows = queries::indexers::searchable(db.pool(), NOW).await.unwrap();
    let names: Vec<&str> = rows.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "delta"]);

    // Defaults from the schema, not from Rust.
    assert_eq!(rows[0].api_key, "");
    assert_eq!(rows[0].search_type, "torznab");
    assert_eq!(rows[0].consecutive_failures, 0);
    assert_eq!(rows[0].daily_stats_date, "");
    assert!(rows[0].caps_categories.is_none());

    assert_eq!(
        queries::indexers::count_enabled(db.pool()).await.unwrap(),
        3
    );

    let alpha = queries::indexers::by_id(db.pool(), rows[0].id)
        .await
        .unwrap()
        .expect("indexer by id");
    assert_eq!(alpha, rows[0]);
    assert!(alpha.is_searchable_at(NOW));

    let charlie = queries::indexers::searchable(db.pool(), NOW + 120_000)
        .await
        .unwrap();
    assert_eq!(charlie.len(), 3, "backoff expires with time");
}

async fn insert_monitored_item(db: &TestDb, title: &str, status: &str, scope_key: &str) -> i64 {
    sqlx::query!(
        r#"INSERT INTO monitored_items (tmdb_id, type, title, status, scope_key, created_at, updated_at)
           VALUES (?, 'tv', ?, ?, ?, ?, ?)"#,
        550,
        title,
        status,
        scope_key,
        NOW,
        NOW
    )
    .execute(db.pool())
    .await
    .unwrap()
    .last_insert_rowid()
}

#[tokio::test]
async fn monitored_items_read_back_with_schema_defaults() {
    let db = TestDb::new().await.unwrap();
    let wanted_id = insert_monitored_item(&db, "Wanted Show", "wanted", "s1").await;
    insert_monitored_item(&db, "Grabbed Show", "grabbed", "s2").await;

    let rows = queries::monitored_items::wanted(db.pool(), 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let item = &rows[0];
    assert_eq!(item.id, wanted_id);
    assert_eq!(item.r#type, "tv");
    assert_eq!(item.quality_profile_id, 1);
    assert_eq!(item.monitored, 1);
    assert_eq!(item.root_path, "");
    assert_eq!(item.language, "any");
    assert_eq!(item.audio_mode, "any");
    assert_eq!(item.scope_type.as_deref(), Some("full"));
    assert_eq!(item.monitor_future, Some(0));
    assert!(item.last_upgrade_scan_at.is_none());

    let by_id = queries::monitored_items::by_id(db.pool(), wanted_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&by_id, item);

    let by_scope = queries::monitored_items::by_scope(db.pool(), 550, "tv", "s1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_scope.id, wanted_id);
    assert!(
        queries::monitored_items::by_scope(db.pool(), 550, "tv", "nope")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn monitored_items_unique_scope_index_is_enforced() {
    let db = TestDb::new().await.unwrap();
    insert_monitored_item(&db, "One Piece", "wanted", "arc-impel-down").await;

    let err = sqlx::query!(
        r#"INSERT INTO monitored_items (tmdb_id, type, title, status, scope_key, created_at, updated_at)
           VALUES (?, 'tv', ?, 'wanted', ?, ?, ?)"#,
        550,
        "One Piece (dup)",
        "arc-impel-down",
        NOW,
        NOW
    )
    .execute(db.pool())
    .await
    .unwrap_err();

    let err = crate::DbError::from(err);
    assert!(err.is_unique_violation(), "unexpected error: {err}");
}

#[tokio::test]
async fn latest_grab_ignores_superseded_rows() {
    let db = TestDb::new().await.unwrap();
    let item_id = insert_monitored_item(&db, "Dune", "grabbed", "full").await;

    // The superseded row is the newest one: without the filter it would win MAX(grabbed_at),
    // and its torrent no longer exists.
    for (title, hash, grabbed_at, superseded_at) in [
        ("Dune.2021.1080p", "aaa", NOW - 20_000, None),
        ("Dune.2021.2160p", "bbb", NOW - 10_000, Some(NOW)),
    ] {
        sqlx::query!(
            r#"INSERT INTO grab_history (item_id, indexer, release_title, info_hash, grabbed_at, superseded_at)
               VALUES (?, 'demo', ?, ?, ?, ?)"#,
            item_id,
            title,
            hash,
            grabbed_at,
            superseded_at
        )
        .execute(db.pool())
        .await
        .unwrap();
    }

    let live = queries::grab_history::latest_live_for_item(db.pool(), item_id)
        .await
        .unwrap()
        .expect("a live grab");
    assert_eq!(live.release_title, "Dune.2021.1080p");
    assert_eq!(live.import_status, "pending");
    assert!(live.superseded_at.is_none());

    let all = queries::grab_history::all_for_item(db.pool(), item_id)
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].release_title, "Dune.2021.2160p", "newest first");

    assert!(
        queries::grab_history::latest_live_for_item(db.pool(), 999_999)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn blocklist_lookup_is_case_insensitive() {
    let db = TestDb::new().await.unwrap();
    sqlx::query!(
        r#"INSERT INTO grab_blocklist (info_hash, title, reason, blocked_at) VALUES (?, ?, ?, ?)"#,
        "deadbeef",
        "Some.Release",
        "stalled metadata",
        NOW
    )
    .execute(db.pool())
    .await
    .unwrap();

    assert!(queries::grab_blocklist::is_blocked(db.pool(), "DEADBEEF")
        .await
        .unwrap());
    assert!(queries::grab_blocklist::is_blocked(db.pool(), "deadbeef")
        .await
        .unwrap());
    assert!(!queries::grab_blocklist::is_blocked(db.pool(), "cafe")
        .await
        .unwrap());

    let all = queries::grab_blocklist::all(db.pool()).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].info_hash, "deadbeef");
    assert_eq!(all[0].reason.as_deref(), Some("stalled metadata"));
}

#[tokio::test]
async fn quality_profiles_and_formats() {
    let db = TestDb::new().await.unwrap();
    sqlx::query!(r#"INSERT INTO quality_profiles (id, name, conditions) VALUES (1, 'Any', '[]')"#)
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query!(
        r#"INSERT INTO quality_profiles (id, name, conditions, user_id) VALUES (2, 'Mine', '[]', 'user-1')"#
    )
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query!(r#"INSERT INTO custom_formats (id, name, specs) VALUES (1, 'Remux', '[]')"#)
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query!(
        r#"INSERT INTO quality_profile_formats (profile_id, format_id, score) VALUES (1, 1, 250)"#
    )
    .execute(db.pool())
    .await
    .unwrap();

    let any = queries::quality::profile_by_id(db.pool(), 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(any.name, "Any");
    assert_eq!(any.upgrade_allowed, 0);
    assert_eq!(any.language, "any");
    assert_eq!(any.delay_minutes, 0);
    assert!(any.user_id.is_none());
    assert!(any.cutoff_quality_id.is_none());

    let mine = queries::quality::profiles_for_user(db.pool(), "user-1")
        .await
        .unwrap();
    assert_eq!(mine.len(), 2, "shared plus own");
    let other = queries::quality::profiles_for_user(db.pool(), "user-2")
        .await
        .unwrap();
    assert_eq!(other.len(), 1, "shared only");

    let scores = queries::quality::format_scores(db.pool(), 1).await.unwrap();
    assert_eq!(scores.len(), 1);
    assert_eq!(scores[0].score, 250);
}

#[tokio::test]
async fn quality_tiers_order_best_first() {
    let db = TestDb::new().await.unwrap();

    // The ladder is seeded by a migration. It used to be written only by the old app at runtime, so
    // a database built from the schema alone had none and every release resolved to no tier.
    let tiers = queries::quality::tiers(db.pool()).await.unwrap();
    assert_eq!(tiers.len(), 19);

    // Best first, and weights are not unique — WEBRip-480p and WEBDL-480p are both 3, HDTV-720p
    // ties with WEBRip-720p — so id breaks the tie for a stable order.
    assert_eq!(tiers[0].name, "Bluray-2160p-Remux");
    assert_eq!(tiers[0].weight, 18);
    assert_eq!(tiers.last().unwrap().name, "Unknown");
    assert!(
        tiers
            .windows(2)
            .all(|pair| pair[0].weight >= pair[1].weight),
        "weights descend"
    );
}

#[tokio::test]
async fn media_items_read_back_and_order_by_season_then_episode() {
    let db = TestDb::new().await.unwrap();
    sqlx::query!(
        r#"INSERT INTO media_items (id, type, title, tmdb_id, added_at, updated_at)
           VALUES ('series-1', 'series', 'Firefly', 1437, ?, ?)"#,
        NOW,
        NOW
    )
    .execute(db.pool())
    .await
    .unwrap();

    for (id, season, episode, title) in [
        ("ep-2", 1, 2, "The Train Job"),
        ("ep-1", 1, 1, "Serenity"),
        ("ep-3", 2, 1, "Later"),
    ] {
        sqlx::query!(
            r#"INSERT INTO media_items
               (id, type, title, series_id, season_number, episode_number, file_path, added_at, updated_at)
               VALUES (?, 'episode', ?, 'series-1', ?, ?, '/media/x.mkv', ?, ?)"#,
            id,
            title,
            season,
            episode,
            NOW,
            NOW
        )
        .execute(db.pool())
        .await
        .unwrap();
    }

    let series = queries::media::item_by_id(db.pool(), "series-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(series.r#type, "series");
    assert!(
        series.file_path.is_none(),
        "series containers have no playable file"
    );
    assert!(series.popularity.is_none());

    let episodes = queries::media::episodes_of_series(db.pool(), "series-1")
        .await
        .unwrap();
    let ids: Vec<&str> = episodes.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, vec!["ep-1", "ep-2", "ep-3"]);

    let owned = queries::media::owned_tmdb_ids(db.pool(), "series")
        .await
        .unwrap();
    assert_eq!(owned, vec![1437]);
    assert!(queries::media::owned_tmdb_ids(db.pool(), "movie")
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn users_and_sessions() {
    let db = TestDb::new().await.unwrap();
    sqlx::query!(
        r#"INSERT INTO users (id, username, password_hash, created_at, updated_at)
           VALUES ('u1', 'joe', 'hash', ?, ?)"#,
        NOW,
        NOW
    )
    .execute(db.pool())
    .await
    .unwrap();

    let user = queries::users::by_username(db.pool(), "joe")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user.id, "u1");
    assert_eq!(user.role, "user");
    assert_eq!(user.is_active, 1);
    assert_eq!(user.is_guest, 0);
    assert_eq!(user.force_pw_change, Some(0));
    assert!(user.email.is_none());
    assert!(queries::users::by_username(db.pool(), "nobody")
        .await
        .unwrap()
        .is_none());

    sqlx::query!(
        r#"INSERT INTO sessions (id, user_id, created_at, expires_at, last_seen, device_name)
           VALUES ('s-live', 'u1', ?, ?, ?, 'Chrome on Windows'),
                  ('s-dead', 'u1', ?, ?, ?, NULL)"#,
        NOW,
        NOW + 1_000,
        NOW,
        NOW,
        NOW - 1_000,
        NOW
    )
    .execute(db.pool())
    .await
    .unwrap();

    let live = queries::users::live_session(db.pool(), "s-live", NOW)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(live.device_name.as_deref(), Some("Chrome on Windows"));
    assert!(queries::users::live_session(db.pool(), "s-dead", NOW)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn foreign_keys_are_enforced_on_a_fresh_database() {
    let db = TestDb::new().await.unwrap();
    // collection_items has a real FK to monitored_collections on a database created from the
    // baseline.
    let err = sqlx::query!(
        r#"INSERT INTO collection_items (collection_id, tmdb_id, added_at) VALUES (999, 1, ?)"#,
        NOW
    )
    .execute(db.pool())
    .await
    .unwrap_err();
    assert!(
        err.to_string().to_lowercase().contains("foreign key"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn one_release_per_item_is_enforced_by_the_database_not_by_a_check() {
    use crate::writes::grab_history::{already_grabbed, record, GrabRecord};

    let db = TestDb::new().await.unwrap();
    let item = insert_monitored_item(&db, "A Film", "wanted", "movie").await;
    let hash = "aabbccddeeff00112233445566778899aabbccdd";

    assert!(!already_grabbed(db.pool(), item, hash).await.unwrap());
    let first = record(db.pool(), item, "YTS", "A.Film.2019.1080p", hash, NOW)
        .await
        .unwrap();
    assert!(matches!(first, GrabRecord::Recorded(_)));
    assert!(already_grabbed(db.pool(), item, hash).await.unwrap());

    // The second caller is told it lost rather than being handed an error, and no second row is
    // written — this is the duplicate download that cost 14.6 GB when only application code
    // guarded it.
    let second = record(
        db.pool(),
        item,
        "Knaben",
        "A.Film.2019.1080p",
        hash,
        NOW + 1,
    )
    .await
    .unwrap();
    assert_eq!(second, GrabRecord::AlreadyGrabbed);

    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM grab_history WHERE item_id = ?")
        .bind(item)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn a_different_release_for_the_same_item_is_still_allowed() {
    use crate::writes::grab_history::{record, GrabRecord};

    let db = TestDb::new().await.unwrap();
    let item = insert_monitored_item(&db, "A Film", "imported", "movie").await;

    // An upgrade deliberately has two releases in flight for one item, so the constraint must be
    // per release and not per item.
    let first = record(
        db.pool(),
        item,
        "YTS",
        "A.Film.1080p",
        "a".repeat(40).as_str(),
        NOW,
    )
    .await
    .unwrap();
    let second = record(
        db.pool(),
        item,
        "YTS",
        "A.Film.2160p",
        "b".repeat(40).as_str(),
        NOW,
    )
    .await
    .unwrap();
    assert!(matches!(first, GrabRecord::Recorded(_)));
    assert!(matches!(second, GrabRecord::Recorded(_)));
}

#[tokio::test]
async fn hashless_releases_do_not_collide_with_each_other() {
    use crate::writes::grab_history::{record, GrabRecord};

    let db = TestDb::new().await.unwrap();
    let item = insert_monitored_item(&db, "A Bootleg", "wanted", "movie").await;

    // BT.etree and Shana Project serve plain .torrent files with no info hash anywhere, so their
    // rows carry an empty one. A non-partial index would make the second of those a duplicate of
    // the first.
    let first = record(db.pool(), item, "BT.etree", "Show 1999-01-01", "", NOW)
        .await
        .unwrap();
    let second = record(db.pool(), item, "Shana Project", "Show 1999-01-02", "", NOW)
        .await
        .unwrap();
    assert!(matches!(first, GrabRecord::Recorded(_)));
    assert!(matches!(second, GrabRecord::Recorded(_)));
}

#[tokio::test]
async fn auth_rows_are_dropped_only_once_past_their_keep_time() {
    const HOUR: i64 = 60 * 60 * 1000;
    const DAY: i64 = 24 * HOUR;
    let db = TestDb::new().await.unwrap();

    // One row of each just past its keep time and one just inside it.
    for (label, slack) in [("old", -HOUR), ("kept", HOUR)] {
        for (statement, at) in [
            (
                "INSERT INTO login_attempts (ip_address, username, success, created_at)
                 VALUES ('192.0.2.1', ?, 0, ?)",
                NOW - DAY + slack,
            ),
            (
                "INSERT INTO audit_log (event_type, username, created_at) VALUES ('login', ?, ?)",
                NOW - 90 * DAY + slack,
            ),
            (
                "INSERT INTO sessions (id, user_id, created_at, expires_at, last_seen)
                 VALUES (?1, 'u1', 0, ?2, 0)",
                NOW - 7 * DAY + slack,
            ),
            (
                "INSERT INTO pending_registrations
                     (id, email, username, password_hash, code, expires_at, created_at)
                 VALUES (?1, 'a@example.com', 'a', 'h', 'c', ?2, 0)",
                NOW - DAY + slack,
            ),
        ] {
            sqlx::query(statement)
                .bind(label)
                .bind(at)
                .execute(db.pool())
                .await
                .unwrap();
        }
    }

    let pruned = crate::writes::auth::prune_auth_tables(db.pool(), NOW)
        .await
        .unwrap();
    assert_eq!(pruned, 4);

    let left: Vec<String> = sqlx::query_scalar(
        "SELECT username FROM login_attempts UNION ALL SELECT username FROM audit_log
         UNION ALL SELECT id FROM sessions UNION ALL SELECT id FROM pending_registrations",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(left, ["kept"; 4]);
}

#[tokio::test]
async fn grabbing_a_superseded_release_again_makes_it_the_live_one() {
    use crate::writes::grab_history::{record, supersede};
    let db = TestDb::new().await.unwrap();
    let item = insert_monitored_item(&db, "A Film", "wanted", "movie").await;
    for (hash, at) in [("aa", NOW), ("bb", NOW + 1)] {
        record(db.pool(), item, "YTS", "A.Film", hash, at)
            .await
            .unwrap();
    }
    supersede(db.pool(), item, "aa", NOW + 2).await.unwrap();

    record(db.pool(), item, "YTS", "A.Film", "aa", NOW + 3)
        .await
        .unwrap();
    let live = crate::queries::grab_history::latest_live_for_item(db.pool(), item)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((live.info_hash.as_str(), live.grabbed_at), ("aa", NOW + 3));
}
