//! Parity with the running reference over a real library, and a scan of a temporary one.

use std::path::{Path, PathBuf};

use um_db::testing::TestDb;
use um_library::parser::parse_filename;
use um_library::scanner::{row_id, scan_all, series_from_path, watch_pass, Duration, Missing};

/// Every movie and episode row the reference holds, dumped as JSON, checked against what this
/// scanner would give the same path: the row id, the type, the season, the episode and the
/// series. Ignored by default because the dump is a file on the host, not a fixture:
/// `LIBRARY_DUMP=/path/to/library-dump.json cargo test -p um-library -- --ignored`.
///
/// Rows the reference was edited by hand after scanning (renumbered or retitled shows) differ in
/// season or episode by design, so those are counted and printed rather than failed on; the id,
/// the type and the series must always agree.
#[test]
#[ignore]
fn the_reference_library_scans_the_same() {
    let Ok(path) = std::env::var("LIBRARY_DUMP") else {
        return;
    };
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let roots = vec![
        PathBuf::from("/srv/media/movies"),
        PathBuf::from("/srv/media/tv"),
        PathBuf::from("/srv/media/music"),
    ];
    let (mut numbering_differs, mut checked) = (0, 0);
    for row in &rows {
        let file = row["file_path"].as_str().unwrap();
        let id = row["id"].as_str().unwrap();
        if id != row_id(file) {
            // Rows moved by hand keep their old id on purpose; those are not scanner output.
            continue;
        }
        checked += 1;
        let parsed = parse_filename(Path::new(file).file_name().unwrap().to_str().unwrap());
        let is_tv = file.starts_with("/srv/media/tv/");
        assert_eq!(row["type"] == "episode", is_tv, "{file}");
        if !is_tv {
            continue;
        }
        let (series, dir_season) = series_from_path(&roots, Path::new(file))
            .unwrap_or_else(|| (parsed.title.clone(), None));
        assert_eq!(row["series"].as_str(), Some(series.as_str()), "{file}");
        let season = dir_season.filter(|s| *s != 0).or(parsed.season);
        if row["s"].as_i64() != season || row["e"].as_i64() != parsed.episode {
            numbering_differs += 1;
            println!(
                "numbering differs: {file}: db S{}E{} vs scan {:?}/{:?}",
                row["s"], row["e"], season, parsed.episode
            );
        }
    }
    println!("checked {checked} rows; numbering differs on {numbering_differs}");
    assert!(checked > 0);
}

/// type, title, season, episode, runtime.
type Row = (String, String, Option<i64>, Option<i64>, Option<i64>);

struct OneHour;

#[async_trait::async_trait]
impl Duration for OneHour {
    async fn seconds(&self, _path: &Path) -> Option<f64> {
        Some(3600.0)
    }
}

#[tokio::test]
async fn a_scan_adds_movies_episodes_and_their_series_once() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().unwrap();
    let movies = dir.path().join("movies");
    let tv = dir.path().join("tv");
    for file in [
        movies.join("The.Matrix.1999.1080p.BluRay.x264.mkv"),
        movies.join("notes.txt"),
        tv.join("Show/Season 02/Show - S02E05 - Title.mkv"),
        tv.join("Show/Season 02/Show - S02E06 - Next.mkv"),
    ] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"x").unwrap();
    }
    let roots = vec![movies, tv];

    assert_eq!(
        scan_all(db.pool(), &roots, &OneHour).await.unwrap(),
        3,
        "media files only"
    );
    assert_eq!(scan_all(db.pool(), &roots, &OneHour).await.unwrap(), 3);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT type, title, season_number, episode_number, runtime_ticks FROM media_items ORDER BY type, episode_number",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                "episode".into(),
                "Show".into(),
                Some(2),
                Some(5),
                Some(36_000_000_000)
            ),
            (
                "episode".into(),
                "Show".into(),
                Some(2),
                Some(6),
                Some(36_000_000_000)
            ),
            (
                "movie".into(),
                "The Matrix".into(),
                None,
                None,
                Some(36_000_000_000)
            ),
            ("series".into(), "Show".into(), None, None, None),
        ],
        "a second scan adds nothing"
    );
}

/// Put a file in place as if it had been there for a minute.
fn settled_file(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
    let minute_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(minute_ago)
        .unwrap();
}

async fn titles(pool: &sqlx::SqlitePool) -> Vec<String> {
    sqlx::query_scalar("SELECT title FROM media_items ORDER BY title")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_timed_pass_drops_the_rows_of_files_that_are_gone() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().unwrap();
    let movies = dir.path().join("movies");
    let (kept, gone) = (movies.join("Kept.2001.mkv"), movies.join("Gone.2002.mkv"));
    settled_file(&kept);
    settled_file(&gone);
    // A row outside the roots is not this scan's to judge.
    sqlx::query(
        "INSERT INTO media_items (id, type, title, file_path, added_at, updated_at)
         VALUES ('x', 'movie', 'Elsewhere', '/no/such/file.mkv', 0, 0)",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let roots = vec![movies];

    assert_eq!(
        watch_pass(db.pool(), &roots, &OneHour, &Missing::default())
            .await
            .unwrap(),
        2
    );
    assert_eq!(titles(db.pool()).await, ["Elsewhere", "Gone", "Kept"]);

    std::fs::remove_file(&gone).unwrap();
    assert_eq!(
        watch_pass(db.pool(), &roots, &OneHour, &Missing::default())
            .await
            .unwrap(),
        1
    );
    assert_eq!(titles(db.pool()).await, ["Elsewhere", "Kept"]);

    // Nothing left at all is a drive that is not mounted, not a library that was deleted.
    std::fs::remove_file(&kept).unwrap();
    assert_eq!(
        watch_pass(db.pool(), &roots, &OneHour, &Missing::default())
            .await
            .unwrap(),
        0
    );
    assert_eq!(titles(db.pool()).await, ["Elsewhere", "Kept"]);
}

#[tokio::test]
async fn a_timed_pass_leaves_a_file_that_is_still_being_written() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().unwrap();
    let movies = dir.path().join("movies");
    let file = movies.join("Copying.2003.mkv");
    std::fs::create_dir_all(&movies).unwrap();
    std::fs::write(&file, b"the first half").unwrap();
    let roots = vec![movies];

    watch_pass(db.pool(), &roots, &OneHour, &Missing::default())
        .await
        .unwrap();
    assert!(titles(db.pool()).await.is_empty());

    settled_file(&file);
    watch_pass(db.pool(), &roots, &OneHour, &Missing::default())
        .await
        .unwrap();
    assert_eq!(titles(db.pool()).await, ["Copying"]);
}

/// Watch progress for one user, and the title's own details, to see what survives.
async fn give_history(pool: &sqlx::SqlitePool, title: &str) -> String {
    let id: String = sqlx::query_scalar(
        "UPDATE media_items SET added_at = 1000, tmdb_id = 77, poster_path = '/p.jpg'
         WHERE title = ? AND file_path IS NOT NULL RETURNING id",
    )
    .bind(title)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO media_watch_state (user_id, media_id, position_ticks, updated_at)
         VALUES ('alice', ?, 500, 1)",
    )
    .bind(&id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO watch_events (user_id, item_id, item_title, item_type, started_at)
         VALUES ('alice', ?, 'x', 'Movie', 1)",
    )
    .bind(&id)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// Path, added at, catalog id, alice's position and how many of her history rows point at it.
type Kept = (String, i64, Option<i64>, Option<i64>, i64);

async fn kept(pool: &sqlx::SqlitePool) -> Vec<Kept> {
    sqlx::query_as(
        "SELECT m.file_path, m.added_at, m.tmdb_id, w.position_ticks,
                (SELECT COUNT(*) FROM watch_events e WHERE e.item_id = m.id)
         FROM media_items m LEFT JOIN media_watch_state w ON w.media_id = m.id
         WHERE m.file_path IS NOT NULL ORDER BY m.file_path",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_renamed_film_keeps_its_progress_history_match_and_age() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().unwrap();
    let movies = dir.path().join("movies");
    let old = movies.join("The.Matrix.1999.1080p.mkv");
    let new = movies.join("The Matrix (1999)/The Matrix (1999).mkv");
    settled_file(&old);
    let roots = vec![movies];
    let missing = Missing::default();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();
    give_history(db.pool(), "The Matrix").await;

    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    std::fs::rename(&old, &new).unwrap();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();

    assert_eq!(
        kept(db.pool()).await,
        [(
            new.to_string_lossy().into_owned(),
            1000,
            Some(77),
            Some(500),
            1
        )]
    );
}

#[tokio::test]
async fn a_renamed_show_folder_keeps_every_episodes_progress_and_the_shows_match() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().unwrap();
    let tv = dir.path().join("tv");
    for episode in ["Show - S01E01.mkv", "Show - S01E02.mkv"] {
        settled_file(&tv.join("Show/Season 01").join(episode));
    }
    let roots = vec![tv.clone()];
    let missing = Missing::default();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE media_items SET tmdb_id = 9, subtitle_numbering = 'absolute' WHERE type = 'series'",
    )
    .execute(db.pool())
    .await
    .unwrap();
    // Renumbered by hand; the rename on disk is not a reason to undo that.
    sqlx::query(
        "UPDATE media_items SET episode_number = 12, added_at = 1000 WHERE episode_number = 2",
    )
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO media_watch_state (user_id, media_id, position_ticks, updated_at)
         SELECT 'alice', id, 500, 1 FROM media_items WHERE type = 'episode'",
    )
    .execute(db.pool())
    .await
    .unwrap();

    std::fs::rename(tv.join("Show"), tv.join("Show (2011)")).unwrap();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();

    let shows: Vec<(String, Option<i64>, Option<String>)> = sqlx::query_as(
        "SELECT title, tmdb_id, subtitle_numbering FROM media_items WHERE type = 'series'",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        shows,
        [("Show (2011)".into(), Some(9), Some("absolute".into()))]
    );
    let episodes: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT m.title, m.episode_number, w.position_ticks
         FROM media_items m JOIN media_watch_state w ON w.media_id = m.id
         WHERE m.type = 'episode' ORDER BY m.episode_number",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        episodes,
        [
            ("Show (2011)".into(), 1, 500),
            ("Show (2011)".into(), 12, 500)
        ]
    );
}

#[tokio::test]
async fn an_episode_moved_to_the_right_season_takes_its_new_number() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().unwrap();
    let tv = dir.path().join("tv");
    let old = tv.join("Show/Season 01/Show - 05 - Title.mkv");
    let new = tv.join("Show/Season 02/Show - 05 - Title.mkv");
    settled_file(&old);
    settled_file(&tv.join("Show/Season 01/Show - 06 - Next.mkv"));
    let roots = vec![tv];
    let missing = Missing::default();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();

    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    std::fs::rename(&old, &new).unwrap();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();

    let seasons: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT season_number, episode_number FROM media_items
         WHERE type = 'episode' ORDER BY episode_number",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(seasons, [(2, 5), (1, 6)]);
}

/// A drive mounted inside a media root leaves an empty folder, or none, while it is away.
#[tokio::test]
async fn a_folder_that_is_away_for_a_while_loses_nothing() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().unwrap();
    let movies = dir.path().join("movies");
    let away = movies.join("drive2");
    let film = away.join("Heat (1995)/Heat (1995).mkv");
    settled_file(&film);
    settled_file(&movies.join("Kept (2001)/Kept (2001).mkv"));
    let roots = vec![movies.clone()];
    let missing = Missing::default();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();
    give_history(db.pool(), "Heat").await;
    let before = kept(db.pool()).await;

    let parked = dir.path().join("parked");
    std::fs::rename(&away, &parked).unwrap();
    std::fs::create_dir(&away).unwrap();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();
    assert_eq!(kept(db.pool()).await, before);

    std::fs::remove_dir(&away).unwrap();
    std::fs::rename(&parked, &away).unwrap();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();
    assert_eq!(kept(db.pool()).await, before);

    // Gone for the whole wait, the title goes.
    std::fs::remove_dir_all(&away).unwrap();
    let no_wait = Missing::new(std::time::Duration::ZERO);
    watch_pass(db.pool(), &roots, &OneHour, &no_wait)
        .await
        .unwrap();
    assert_eq!(titles(db.pool()).await, ["Kept"]);
}

#[tokio::test]
async fn an_old_watch_party_does_not_stop_a_missing_file_from_being_dropped() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().unwrap();
    let movies = dir.path().join("movies");
    let gone = movies.join("Gone.2002.mkv");
    settled_file(&gone);
    settled_file(&movies.join("Kept.2001.mkv"));
    let roots = vec![movies];
    let missing = Missing::default();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();
    for sql in [
        "INSERT INTO users (id, username, password_hash, created_at, updated_at)
         VALUES ('alice', 'alice', 'x', 0, 0)",
        "INSERT INTO watch_parties (id, join_code, host_user_id, media_id, status, created_at, updated_at)
         SELECT 'p', 'CODE', 'alice', id, 'ended', 0, 0 FROM media_items WHERE title = 'Gone'",
    ] {
        sqlx::query(sql).execute(db.pool()).await.unwrap();
    }

    std::fs::remove_file(&gone).unwrap();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();
    assert_eq!(titles(db.pool()).await, ["Kept"]);
}

/// A file moved by hand together with its row keeps the id of its old path.
#[tokio::test]
async fn a_new_file_at_a_moved_titles_old_path_does_not_overwrite_it() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().unwrap();
    let movies = dir.path().join("movies");
    let (old, new) = (
        movies.join("First.2001.mkv"),
        movies.join("moved/First.2001.mkv"),
    );
    settled_file(&old);
    settled_file(&new);
    sqlx::query(
        "INSERT INTO media_items (id, type, title, file_path, added_at, updated_at)
         VALUES (?, 'movie', 'First', ?, 0, 0)",
    )
    .bind(row_id(old.to_str().unwrap()))
    .bind(new.to_str().unwrap())
    .execute(db.pool())
    .await
    .unwrap();

    scan_all(db.pool(), &[movies], &OneHour).await.unwrap();
    let mut paths: Vec<String> = sqlx::query_scalar("SELECT file_path FROM media_items")
        .fetch_all(db.pool())
        .await
        .unwrap();
    paths.sort();
    assert_eq!(paths, [old.to_str().unwrap(), new.to_str().unwrap()]);
}

/// The old show's row goes with its last episode, not with the first one moved.
#[tokio::test]
async fn a_show_with_episodes_left_in_its_old_folder_keeps_its_row() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().unwrap();
    let tv = dir.path().join("tv");
    for episode in ["Show - S01E01.mkv", "Show - S01E02.mkv"] {
        settled_file(&tv.join("Show/Season 01").join(episode));
    }
    let roots = vec![tv.clone()];
    let missing = Missing::default();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();

    std::fs::create_dir_all(tv.join("Show (2011)/Season 01")).unwrap();
    std::fs::rename(
        tv.join("Show/Season 01/Show - S01E01.mkv"),
        tv.join("Show (2011)/Season 01/Show - S01E01.mkv"),
    )
    .unwrap();
    watch_pass(db.pool(), &roots, &OneHour, &missing)
        .await
        .unwrap();

    let shows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT s.title, (SELECT COUNT(*) FROM media_items e WHERE e.series_id = s.id)
         FROM media_items s WHERE s.type = 'series' ORDER BY s.title",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(shows, [("Show".into(), 1), ("Show (2011)".into(), 1)]);
}
