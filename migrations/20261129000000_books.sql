-- Books: ebooks and audiobooks, found through Open Library and downloaded like movies.
--
-- Their own table rather than new values in media_requests / monitored_items: those tables only
-- allow 'movie' and 'tv' (CHECK constraints), and changing a CHECK in SQLite means rebuilding a
-- live table. One row is one book in one format, from request to the file in the library.
CREATE TABLE IF NOT EXISTS book_requests (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id         TEXT    NOT NULL,
    -- Open Library work id, e.g. OL45883W.
    work_key        TEXT    NOT NULL,
    title           TEXT    NOT NULL,
    author          TEXT,
    year            INTEGER,
    -- Open Library cover id, for covers.openlibrary.org.
    cover_id        INTEGER,
    format          TEXT    NOT NULL CHECK(format IN ('ebook','audiobook')),
    -- pending: waiting for an admin. approved: searching. grabbed: downloading.
    -- available: in the library at file_path. declined: an admin said no.
    status          TEXT    NOT NULL DEFAULT 'pending'
                      CHECK(status IN ('pending','approved','grabbed','available','declined')),
    release_title   TEXT,
    info_hash       TEXT,
    indexer         TEXT,
    -- The book's folder in the library once it is there.
    file_path       TEXT,
    -- When the last search ran, so a book nothing was found for waits before the next.
    last_searched_at INTEGER,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL,
    UNIQUE(work_key, format)
);
CREATE INDEX IF NOT EXISTS idx_book_requests_status ON book_requests(status);
