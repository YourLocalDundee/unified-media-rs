//! Books: one `book_requests` row per book and format, from request to the folder in the library.
//!
//! Runtime queries rather than the checked macros: the table is newer than the `.sqlx/` cache.

use sqlx::{Row, SqlitePool};

use crate::Result;

/// A book request, in every state it passes through.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookRequest {
    pub id: i64,
    pub user_id: String,
    pub username: String,
    pub work_key: String,
    pub title: String,
    pub author: Option<String>,
    pub year: Option<i64>,
    pub cover_id: Option<i64>,
    pub format: String,
    pub status: String,
    pub release_title: Option<String>,
    pub info_hash: Option<String>,
    pub indexer: Option<String>,
    pub file_path: Option<String>,
    pub last_searched_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

const SELECT: &str = "SELECT b.*, COALESCE(u.username, '') AS username
     FROM book_requests b LEFT JOIN users u ON u.id = b.user_id";

fn row(r: &sqlx::sqlite::SqliteRow) -> BookRequest {
    BookRequest {
        id: r.try_get("id").unwrap_or_default(),
        user_id: r.try_get("user_id").unwrap_or_default(),
        username: r.try_get("username").unwrap_or_default(),
        work_key: r.try_get("work_key").unwrap_or_default(),
        title: r.try_get("title").unwrap_or_default(),
        author: r.try_get("author").ok().flatten(),
        year: r.try_get("year").ok().flatten(),
        cover_id: r.try_get("cover_id").ok().flatten(),
        format: r.try_get("format").unwrap_or_default(),
        status: r.try_get("status").unwrap_or_default(),
        release_title: r.try_get("release_title").ok().flatten(),
        info_hash: r.try_get("info_hash").ok().flatten(),
        indexer: r.try_get("indexer").ok().flatten(),
        file_path: r.try_get("file_path").ok().flatten(),
        last_searched_at: r.try_get("last_searched_at").ok().flatten(),
        created_at: r.try_get("created_at").unwrap_or_default(),
        updated_at: r.try_get("updated_at").unwrap_or_default(),
    }
}

/// Every book, newest first; only `user_id`'s when given.
pub async fn list(pool: &SqlitePool, user_id: Option<&str>) -> Result<Vec<BookRequest>> {
    let sql = format!("{SELECT} WHERE (?1 IS NULL OR b.user_id = ?1) ORDER BY b.created_at DESC");
    let rows = sqlx::query(&sql).bind(user_id).fetch_all(pool).await?;
    Ok(rows.iter().map(row).collect())
}

pub async fn get(pool: &SqlitePool, id: i64) -> Result<Option<BookRequest>> {
    let sql = format!("{SELECT} WHERE b.id = ?");
    let found = sqlx::query(&sql).bind(id).fetch_optional(pool).await?;
    Ok(found.as_ref().map(row))
}

/// The books in `status`, oldest first.
pub async fn with_status(pool: &SqlitePool, status: &str) -> Result<Vec<BookRequest>> {
    let sql = format!("{SELECT} WHERE b.status = ? ORDER BY b.created_at");
    let rows = sqlx::query(&sql).bind(status).fetch_all(pool).await?;
    Ok(rows.iter().map(row).collect())
}

/// The request rows for these works, whatever their format, for marking search results.
pub async fn for_works(pool: &SqlitePool, work_keys: &[String]) -> Result<Vec<BookRequest>> {
    if work_keys.is_empty() {
        return Ok(Vec::new());
    }
    let marks = vec!["?"; work_keys.len()].join(",");
    let sql = format!("{SELECT} WHERE b.work_key IN ({marks})");
    let mut query = sqlx::query(&sql);
    for key in work_keys {
        query = query.bind(key);
    }
    Ok(query.fetch_all(pool).await?.iter().map(row).collect())
}

/// What a new request carries.
pub struct NewBook<'a> {
    pub user_id: &'a str,
    pub work_key: &'a str,
    pub title: &'a str,
    pub author: Option<&'a str>,
    pub year: Option<i64>,
    pub cover_id: Option<i64>,
    pub format: &'a str,
    pub status: &'a str,
}

/// Insert a request. `None` when this book is already requested in this format.
pub async fn create(pool: &SqlitePool, book: &NewBook<'_>, now_ms: i64) -> Result<Option<i64>> {
    let done = sqlx::query(
        "INSERT OR IGNORE INTO book_requests
             (user_id, work_key, title, author, year, cover_id, format, status, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(book.user_id)
    .bind(book.work_key)
    .bind(book.title)
    .bind(book.author)
    .bind(book.year)
    .bind(book.cover_id)
    .bind(book.format)
    .bind(book.status)
    .bind(now_ms)
    .bind(now_ms)
    .execute(pool)
    .await?;
    Ok((done.rows_affected() == 1).then(|| done.last_insert_rowid()))
}

/// Move a request from `from` to `to`. False when it was not in `from`.
pub async fn transition(
    pool: &SqlitePool,
    id: i64,
    from: &str,
    to: &str,
    now_ms: i64,
) -> Result<bool> {
    let done = sqlx::query(
        "UPDATE book_requests SET status = ?, updated_at = ? WHERE id = ? AND status = ?",
    )
    .bind(to)
    .bind(now_ms)
    .bind(id)
    .bind(from)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// A search ran; the next waits a while if it found nothing.
pub async fn searched(pool: &SqlitePool, id: i64, now_ms: i64) -> Result<()> {
    sqlx::query("UPDATE book_requests SET last_searched_at = ? WHERE id = ?")
        .bind(now_ms)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// The release that was sent to the download client.
pub async fn grabbed(
    pool: &SqlitePool,
    id: i64,
    release_title: &str,
    info_hash: &str,
    indexer: &str,
    now_ms: i64,
) -> Result<()> {
    sqlx::query(
        "UPDATE book_requests
         SET status = 'grabbed', release_title = ?, info_hash = ?, indexer = ?,
             last_searched_at = ?, updated_at = ?
         WHERE id = ?",
    )
    .bind(release_title)
    .bind(info_hash)
    .bind(indexer)
    .bind(now_ms)
    .bind(now_ms)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// The download is in the library at `file_path`.
pub async fn available(pool: &SqlitePool, id: i64, file_path: &str, now_ms: i64) -> Result<()> {
    sqlx::query(
        "UPDATE book_requests SET status = 'available', file_path = ?, updated_at = ? WHERE id = ?",
    )
    .bind(file_path)
    .bind(now_ms)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// The download went away without finishing: search again, for a different release.
pub async fn regrab(pool: &SqlitePool, id: i64, now_ms: i64) -> Result<()> {
    sqlx::query(
        "UPDATE book_requests
         SET status = 'approved', release_title = NULL, info_hash = NULL, indexer = NULL,
             updated_at = ?
         WHERE id = ? AND status = 'grabbed'",
    )
    .bind(now_ms)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete(pool: &SqlitePool, id: i64) -> Result<bool> {
    let done = sqlx::query("DELETE FROM book_requests WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Whether another book request holds the same release, and whether another one's files are in the
/// same folder: Open Library can list one book as two works, and both then get the same folder.
pub async fn shared_with_others(pool: &SqlitePool, book: &BookRequest) -> Result<(bool, bool)> {
    Ok(sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM book_requests
                         WHERE id <> ?1 AND info_hash <> '' AND lower(info_hash) = lower(?2)),
                EXISTS (SELECT 1 FROM book_requests
                         WHERE id <> ?1 AND file_path <> '' AND file_path = ?3)",
    )
    .bind(book.id)
    .bind(book.info_hash.as_deref())
    .bind(book.file_path.as_deref())
    .fetch_one(pool)
    .await?)
}
