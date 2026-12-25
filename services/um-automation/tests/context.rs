//! The database side of the decision chain, against a real migrated database.
//!
//! What is worth testing here is not SQL syntax — the query macros check that at build time — but
//! the decisions the loaders make: what a deleted profile falls back to, what an unset threshold
//! defaults to, and that a setting of 0 means "no cap" rather than "cap everything".

use um_automation::{blocklist, gate_config, tier_table, ProfileContext};
use um_db::testing::TestDb;
use um_rank::MediaType;

async fn seed_profile(db: &TestDb) -> i64 {
    sqlx::query(
        "INSERT INTO quality_profiles (name, conditions, language, audio_mode, delay_minutes)
         VALUES ('1080p', '[{\"type\":\"resolution\",\"value\":\"1080p\",\"required\":true}]',
                 'en', 'sub', 30)",
    )
    .execute(db.pool())
    .await
    .expect("profile");
    sqlx::query_scalar::<_, i64>("SELECT id FROM quality_profiles WHERE name = '1080p'")
        .fetch_one(db.pool())
        .await
        .expect("profile id")
}

#[tokio::test]
async fn a_profile_loads_with_its_custom_formats() {
    let db = TestDb::new().await.expect("db");
    let profile_id = seed_profile(&db).await;

    sqlx::query("INSERT INTO custom_formats (id, name, specs) VALUES (900, 'HDR', '[]')")
        .execute(db.pool())
        .await
        .expect("format");
    sqlx::query(
        "INSERT INTO quality_profile_formats (profile_id, format_id, score) VALUES (?, 900, 25)",
    )
    .bind(profile_id)
    .execute(db.pool())
    .await
    .expect("link");

    let context = ProfileContext::load(db.pool(), profile_id)
        .await
        .expect("load");
    assert_eq!(context.id, profile_id);
    assert_eq!(context.delay_minutes, 30);
    assert_eq!(context.language, "en");
    assert_eq!(context.audio_mode, "sub");
    assert_eq!(context.formats.len(), 1);
    assert_eq!(context.formats[0].name, "HDR");
    assert_eq!(context.formats[0].score, 25);
    // The specs column is carried through unparsed; the scorer owns that shape.
    assert_eq!(context.formats[0].specs, "[]");
}

#[tokio::test]
async fn a_deleted_profile_falls_back_to_one_that_grabs_anything() {
    let db = TestDb::new().await.expect("db");

    // A profile that was deleted after an item was pointed at it must not leave that item
    // permanently unable to be grabbed.
    let context = ProfileContext::load(db.pool(), 4242).await.expect("load");
    assert_eq!(context.id, 0);
    assert_eq!(context.conditions, "[]");
    assert_eq!(context.delay_minutes, 0);
    assert_eq!(context.language, "any");
    assert!(context.formats.is_empty());
}

#[tokio::test]
async fn gate_thresholds_come_from_settings_and_default_per_media_type() {
    let db = TestDb::new().await.expect("db");

    // Nothing configured: the documented defaults, and they differ by media type.
    let movie = gate_config(db.pool(), MediaType::Movie)
        .await
        .expect("movie");
    assert_eq!(movie.min_seeders, 1);
    assert_eq!(movie.max_size_bytes, 100 * 1024 * 1024 * 1024);
    let tv = gate_config(db.pool(), MediaType::Tv).await.expect("tv");
    assert_eq!(tv.max_size_bytes, 200 * 1024 * 1024 * 1024);

    sqlx::query("INSERT INTO app_settings (key, value) VALUES ('gate_min_seeders', '5')")
        .execute(db.pool())
        .await
        .expect("setting");
    let movie = gate_config(db.pool(), MediaType::Movie)
        .await
        .expect("movie");
    assert_eq!(movie.min_seeders, 5);
}

#[tokio::test]
async fn a_size_cap_of_zero_disables_the_cap_rather_than_capping_everything() {
    let db = TestDb::new().await.expect("db");
    sqlx::query("INSERT INTO app_settings (key, value) VALUES ('gate_max_size_movie_gb', '0')")
        .execute(db.pool())
        .await
        .expect("setting");

    let movie = gate_config(db.pool(), MediaType::Movie)
        .await
        .expect("movie");
    assert_eq!(movie.max_size_bytes, 0, "0 means no cap");
}

#[tokio::test]
async fn a_nonsense_threshold_falls_back_instead_of_gating_everything() {
    let db = TestDb::new().await.expect("db");
    sqlx::query("INSERT INTO app_settings (key, value) VALUES ('gate_min_seeders', 'lots')")
        .execute(db.pool())
        .await
        .expect("setting");

    let movie = gate_config(db.pool(), MediaType::Movie)
        .await
        .expect("movie");
    assert_eq!(
        movie.min_seeders, 1,
        "unparseable falls back to the default"
    );
}

#[tokio::test]
async fn the_blocklist_is_lowercased_for_comparison() {
    let db = TestDb::new().await.expect("db");
    sqlx::query(
        "INSERT INTO grab_blocklist (info_hash, title, reason, blocked_at)
         VALUES ('AABBCCDDEEFF00112233445566778899AABBCCDD', 't', 'r', 0)",
    )
    .execute(db.pool())
    .await
    .expect("blocklist row");

    let blocked = blocklist(db.pool()).await.expect("blocklist");
    assert!(blocked.contains("aabbccddeeff00112233445566778899aabbccdd"));
}

#[tokio::test]
async fn the_tier_table_is_indexed_by_the_names_the_scorer_uses() {
    let db = TestDb::new().await.expect("db");

    // The ladder is seeded by a migration now. It used to be written only by the old app at
    // runtime, so a database built from the schema alone had none and every release resolved to no
    // tier at all — invisible for as long as this app read the old app's database.
    let tiers = tier_table(db.pool()).await.expect("tiers");
    let (id, weight) = tiers.get("Bluray-1080p").expect("Bluray-1080p");
    assert_eq!((id, weight), (14, 13));
    // Weights are not unique, which is why ordering elsewhere breaks ties on id.
    assert_eq!(tiers.get("WEBRip-480p").expect("WEBRip-480p").1, 3);
    assert_eq!(tiers.get("WEBDL-480p").expect("WEBDL-480p").1, 3);
    assert!(tiers.get("Nonexistent-Tier").is_none());
}

#[tokio::test]
async fn job_runs_are_persisted_so_the_history_outlives_a_restart() {
    use std::time::Duration;
    use um_automation::{JobHistory, JobRun, Outcome};

    let db = TestDb::new().await.expect("db");
    let history = JobHistory::persisted(db.pool().clone());

    history
        .record(JobRun {
            name: "grab",
            started_at: 1_000,
            duration: Duration::from_millis(250),
            outcome: Outcome::Ok(4),
            error: None,
        })
        .await;
    history
        .record(JobRun {
            name: "reaper",
            started_at: 2_000,
            duration: Duration::from_millis(10),
            outcome: Outcome::Failed,
            error: Some("download client unreachable".to_string()),
        })
        .await;

    // In memory for the health endpoint to read cheaply...
    assert_eq!(history.snapshot().await.len(), 2);

    // ...and on disk, so a restart does not empty the record of what happened before it.
    let rows = um_db::writes::job_runs::latest_per_job(db.pool())
        .await
        .expect("rows");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "grab");
    assert_eq!(rows[0].outcome, "ok");
    assert_eq!(rows[0].item_count, 4);
    assert_eq!(rows[0].duration_ms, 250);
    assert_eq!(rows[1].name, "reaper");
    assert_eq!(rows[1].outcome, "failed");
    assert_eq!(
        rows[1].error.as_deref(),
        Some("download client unreachable")
    );
}

#[tokio::test]
async fn only_the_latest_run_of_each_job_is_reported_and_old_ones_can_be_pruned() {
    use std::time::Duration;
    use um_automation::{JobHistory, JobRun, Outcome};

    let db = TestDb::new().await.expect("db");
    let history = JobHistory::persisted(db.pool().clone());
    for started_at in [1_000, 2_000, 3_000] {
        history
            .record(JobRun {
                name: "grab",
                started_at,
                duration: Duration::from_millis(1),
                outcome: Outcome::Ok(0),
                error: None,
            })
            .await;
    }

    let rows = um_db::writes::job_runs::latest_per_job(db.pool())
        .await
        .expect("rows");
    assert_eq!(rows.len(), 1, "one row per job, the most recent");
    assert_eq!(rows[0].started_at, 3_000);

    // Eight jobs ticking as often as every two minutes is roughly 800 rows a day, forever, unless
    // something prunes.
    let pruned = um_db::writes::job_runs::prune(db.pool(), 2_500)
        .await
        .expect("prune");
    assert_eq!(pruned, 2);
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM job_runs")
        .fetch_one(db.pool())
        .await
        .expect("count");
    assert_eq!(remaining, 1);
}

#[tokio::test]
async fn maintenance_keeps_a_month_of_job_runs_and_the_last_run_of_every_job() {
    const DAY_MS: i64 = 24 * 60 * 60 * 1000;
    let now = 1_787_400_000_000;
    let db = TestDb::new().await.expect("db");
    for (name, days_ago) in [
        ("grab", 40),
        ("grab", 29),
        ("grab", 0),
        ("retired", 90),
        ("retired", 60),
    ] {
        um_db::writes::job_runs::record(db.pool(), name, now - days_ago * DAY_MS, 1, "ok", 0, None)
            .await
            .expect("record");
    }

    um_automation::maintenance::run(db.pool(), now)
        .await
        .expect("maintenance");

    let left: Vec<(String, i64)> =
        sqlx::query_as("SELECT name, (? - started_at) / ? FROM job_runs ORDER BY id")
            .bind(now)
            .bind(DAY_MS)
            .fetch_all(db.pool())
            .await
            .expect("rows");
    let left: Vec<(&str, i64)> = left.iter().map(|(name, d)| (name.as_str(), *d)).collect();
    assert_eq!(left, [("grab", 29), ("grab", 0), ("retired", 60)]);
}

#[tokio::test]
async fn availability_messages_are_on_only_when_unset_or_one() {
    let db = TestDb::new().await.expect("db");
    let on = || um_automation::config::notifications_enabled(db.pool());
    assert!(on().await.expect("unset"));
    for (value, expected) in [("1", true), ("0", false), ("", false), ("false", false)] {
        sqlx::query(
            "INSERT OR REPLACE INTO app_settings (key, value) VALUES ('notify_on_available', ?)",
        )
        .bind(value)
        .execute(db.pool())
        .await
        .expect("set");
        assert_eq!(on().await.expect("read"), expected, "{value:?}");
    }
}
