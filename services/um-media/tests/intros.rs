//! The opening finder end to end: the job writes what it finds, looks again only when it has a
//! reason to, and the player is told.

use std::path::{Path, PathBuf};

use um_media::intros::{known, scan, Listener};
use um_media::{playback::describe, probe::Prober};

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!("#!/bin/sh\n[ \"$1\" = --warmup ] && exit 0\n{body}\n"),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Another test forking while this was open for writing keeps it busy for a moment.
    while std::process::Command::new(&path)
        .arg("--warmup")
        .status()
        .is_err()
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    path
}

async fn episode(pool: &sqlx::SqlitePool, id: &str, number: i64, file: &Path) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, series_id, season_number, episode_number, \
         file_path, added_at, updated_at) VALUES (?, 'episode', ?, 'show', 1, ?, ?, 0, 0)",
    )
    .bind(id)
    .bind(id)
    .bind(number)
    .bind(file.to_string_lossy().as_ref())
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn openings_are_found_once_kept_and_given_to_the_player() {
    let db = um_db::testing::TestDb::new().await.unwrap();
    let pool = db.pool();
    let dir = tempfile::tempdir().unwrap();
    let calls = dir.path().join("calls");
    // The chaptered file has an opening; the others have no chapters and no sound.
    let ffprobe = script(
        dir.path(),
        "ffprobe",
        &format!(
            r#"for f in "$@"; do :; done
case "$*" in *show_chapters*) echo x >> {}
  case "$f" in *one*) echo '{{"chapters":[{{"start_time":"5","end_time":"95","tags":{{"title":"Opening"}}}}]}}';; *) echo '{{}}';; esac;;
*) echo '{{"streams":[],"format":{{}}}}';; esac"#,
            calls.display()
        ),
    );
    let ffmpeg = script(dir.path(), "ffmpeg", "exit 1");
    let listener = Listener {
        ffmpeg,
        ffprobe: ffprobe.clone(),
    };
    let looked = || std::fs::read_to_string(&calls).map_or(0, |s| s.lines().count());

    let (one, two) = (dir.path().join("one.mkv"), dir.path().join("two.mkv"));
    std::fs::write(&one, "1").unwrap();
    std::fs::write(&two, "2").unwrap();
    episode(pool, "one", 1, &one).await;
    episode(pool, "two", 2, &two).await;

    assert_eq!(scan(pool, &listener, 1).await.unwrap(), 1);
    assert_eq!(looked(), 2);
    let path = one.to_string_lossy().into_owned();
    assert_eq!(known(pool, "one", &path, 1).await, Some((5.0, 95.0)));
    assert_eq!(known(pool, "two", &two.to_string_lossy(), 1).await, None);
    // Another file by that name is not the one that was looked at.
    assert_eq!(known(pool, "one", &path, 2).await, None);

    let prober = Prober::new(ffprobe);
    let told = describe(pool, &prober, "one").await.unwrap().unwrap();
    assert_eq!(
        (&told["introStart"], &told["introEnd"]),
        (&5.0.into(), &95.0.into())
    );
    let told = describe(pool, &prober, "two").await.unwrap().unwrap();
    assert!(told["introStart"].is_null());

    // Nothing new: nothing is looked at again.
    assert_eq!(scan(pool, &listener, 2).await.unwrap(), 0);
    assert_eq!(looked(), 2);

    // A third episode is something to compare the unknown one with, so that one gets another go.
    let three = dir.path().join("three.mkv");
    std::fs::write(&three, "3").unwrap();
    episode(pool, "three", 3, &three).await;
    scan(pool, &listener, 3).await.unwrap();
    assert_eq!(looked(), 4);

    // An episode that is gone leaves nothing behind.
    sqlx::query("DELETE FROM media_items WHERE id = 'one'")
        .execute(pool)
        .await
        .unwrap();
    scan(pool, &listener, 4).await.unwrap();
    assert_eq!(known(pool, "one", &path, 1).await, None);
}
