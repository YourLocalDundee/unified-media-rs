//! Downloaded external subtitle files.
//!
//! Embedded subtitles are read out of the media file itself and never appear here; this is only
//! what the OpenSubtitles downloader has fetched and written beside it.

use sqlx::SqlitePool;

use crate::error::Result;

/// One downloaded subtitle file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedSubtitle {
    pub subtitle_path: String,
    pub language: String,
    pub forced: bool,
    pub hi: bool,
}

/// Every downloaded subtitle for a media file, in the order the player numbers them.
///
/// The player addresses these by **position in this list**, not by any id, so the ordering is part
/// of the contract: change it and every subtitle URL a client is holding points at a different
/// track. `language, forced, hi` is what the TypeScript ordered by and is what the unique index
/// on the table already keys on.
///
/// Keyed on `media_path` rather than `media_item_id` because that is what the TypeScript route
/// used, and the two disagree for a file that has been rescanned into a new row.
pub async fn downloaded_for_path(
    pool: &SqlitePool,
    media_path: &str,
) -> Result<Vec<DownloadedSubtitle>> {
    let rows = sqlx::query!(
        r#"
        SELECT subtitle_path AS "subtitle_path!: String",
               language      AS "language!: String",
               forced        AS "forced!: i64",
               hi            AS "hi!: i64"
        FROM subtitle_wants
        WHERE media_path = ?
          AND status = 'downloaded'
          AND subtitle_path IS NOT NULL
        ORDER BY language, forced, hi
        "#,
        media_path
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| DownloadedSubtitle {
            subtitle_path: r.subtitle_path,
            language: r.language,
            forced: r.forced == 1,
            hi: r.hi == 1,
        })
        .collect())
}
