//! Parity with the running reference over a real library, and a scan of a temporary one.

use std::path::{Path, PathBuf};

use um_db::testing::TestDb;
use um_library::parser::parse_filename;
use um_library::scanner::{row_id, scan_all, series_from_path, watch_pass, Duration};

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

    assert_eq!(watch_pass(db.pool(), &roots, &OneHour).await.unwrap(), 2);
    assert_eq!(titles(db.pool()).await, ["Elsewhere", "Gone", "Kept"]);

    std::fs::remove_file(&gone).unwrap();
    assert_eq!(watch_pass(db.pool(), &roots, &OneHour).await.unwrap(), 1);
    assert_eq!(titles(db.pool()).await, ["Elsewhere", "Kept"]);

    // Nothing left at all is a drive that is not mounted, not a library that was deleted.
    std::fs::remove_file(&kept).unwrap();
    assert_eq!(watch_pass(db.pool(), &roots, &OneHour).await.unwrap(), 0);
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

    watch_pass(db.pool(), &roots, &OneHour).await.unwrap();
    assert!(titles(db.pool()).await.is_empty());

    settled_file(&file);
    watch_pass(db.pool(), &roots, &OneHour).await.unwrap();
    assert_eq!(titles(db.pool()).await, ["Copying"]);
}
