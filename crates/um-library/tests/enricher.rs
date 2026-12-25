//! Episode stills on both shapes of `media_items`: with and without the episode group column.

use um_clients::tmdb::TmdbClient;
use um_db::testing::TestDb;
use um_library::enricher::enrich_episode_stills;

#[tokio::test]
async fn stills_run_with_and_without_the_episode_group_column() {
    let db = TestDb::new().await.unwrap();
    let pool = db.pool();
    // A matched series with no episodes: every query runs and TMDB is never asked.
    sqlx::query(
        "INSERT INTO media_items (id, type, title, tmdb_id, added_at, updated_at)
         VALUES ('s', 'series', 'Show', 1, 0, 0)",
    )
    .execute(pool)
    .await
    .unwrap();
    let tmdb = TmdbClient::new("t", reqwest::Client::new()).with_base_url("http://127.0.0.1:9");

    let fresh = enrich_episode_stills(pool, &tmdb).await.unwrap();
    assert_eq!((fresh.enriched, fresh.failed), (0, 0));

    sqlx::query("ALTER TABLE media_items ADD COLUMN tmdb_episode_group TEXT")
        .execute(pool)
        .await
        .unwrap();
    let live = enrich_episode_stills(pool, &tmdb).await.unwrap();
    assert_eq!((live.enriched, live.failed), (0, 0));
}
