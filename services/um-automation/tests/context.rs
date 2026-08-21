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

    // The rows are seeded by the TS app at runtime, not by the baseline migration, so a freshly
    // migrated database has an empty ladder and this has to seed its own. Worth knowing before
    // Phase 2 cutover: a Rust-only deployment would start with no tiers at all.
    sqlx::query(
        "INSERT INTO quality_tiers (id, name, label, weight) VALUES
         (14, 'Bluray-1080p', 'Bluray-1080p', 15),
         (12, 'WEBDL-1080p', 'WEBDL-1080p', 13)",
    )
    .execute(db.pool())
    .await
    .expect("tiers");

    let tiers = tier_table(db.pool()).await.expect("tiers");
    let (id, weight) = tiers.get("Bluray-1080p").expect("Bluray-1080p");
    assert_eq!((id, weight), (14, 15));
    assert!(tiers.get("Nonexistent-Tier").is_none());
}
