//! Books: `/api/books/*`, the Books page's search, requests and delete.
//!
//! Finding a book searches Open Library; requesting one writes a `book_requests` row, approved at
//! once for an admin and waiting for one otherwise, as movie requests do. The automation's `books`
//! job does the searching for a release, the download and the move into the Books folder.

use std::path::Path as FsPath;
use std::sync::{Arc, LazyLock};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use um_auth::extract::{MaybeSession, RequireUser};
use um_auth::middleware::now_ms;
use um_clients::openlibrary::OpenLibraryClient;
use um_db::queries::books::{self, NewBook};

use crate::routes::account::{json_body, mutating_session};
use crate::routes::{admin_gate, error, server_error, AdminLimit};
use crate::state::AppState;

static OPEN_LIBRARY: LazyLock<OpenLibraryClient> = LazyLock::new(OpenLibraryClient::default);

const ADMIN_WINDOW_MS: i64 = 5 * 60 * 1000;
const ADMIN_BOOKS: AdminLimit = AdminLimit {
    bucket: "admin-books",
    limit: 60,
    window_ms: ADMIN_WINDOW_MS,
    message: "Too many requests",
};

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/books", get(list).post(create))
        .route("/api/books/search", get(search))
        .route("/api/books/{id}", axum::routing::delete(remove))
        .route("/api/books/{id}/approve", post(approve))
        .route("/api/books/{id}/decline", post(decline))
}

#[derive(Debug, Default, Deserialize)]
pub struct SearchQuery {
    q: Option<String>,
}

/// `GET /api/books/search?q=` — Open Library's works for a title or author, each marked with the
/// requests that already exist for it.
async fn search(
    State(state): State<Arc<AppState>>,
    RequireUser(_session): RequireUser,
    Query(query): Query<SearchQuery>,
) -> Response {
    let q = query.q.unwrap_or_default();
    let q = q.trim();
    if q.is_empty() {
        return Json(json!([])).into_response();
    }
    let hits = match OPEN_LIBRARY.search(q).await {
        Ok(hits) => hits,
        Err(err) => {
            tracing::warn!(error = %err, "Open Library search failed");
            return error(
                StatusCode::BAD_GATEWAY,
                "Book search is unavailable right now",
            );
        }
    };
    let keys: Vec<String> = hits.iter().map(|hit| hit.work_key.clone()).collect();
    let existing = match books::for_works(&state.pool, &keys).await {
        Ok(rows) => rows,
        Err(err) => return server_error("reading book requests", err),
    };
    let out: Vec<Value> = hits
        .into_iter()
        .map(|hit| {
            let requests: Vec<Value> = existing
                .iter()
                .filter(|row| row.work_key == hit.work_key)
                .map(|row| json!({ "id": row.id, "format": row.format, "status": row.status }))
                .collect();
            let mut value = json!(hit);
            value["requests"] = Value::Array(requests);
            value
        })
        .collect();
    Json(out).into_response()
}

/// `GET /api/books` — every book for an admin, the caller's own otherwise.
async fn list(State(state): State<Arc<AppState>>, RequireUser(session): RequireUser) -> Response {
    let owner = (!session.is_admin()).then_some(session.user_id.as_str());
    match books::list(&state.pool, owner).await {
        Ok(rows) => Json(rows).into_response(),
        Err(err) => server_error("listing books", err),
    }
}

fn text(body: &Value, key: &str) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// `POST /api/books` — `{ workKey, title, author?, year?, coverId?, format }`.
async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let (Some(work_key), Some(title), Some(format)) = (
        text(&body, "workKey"),
        text(&body, "title"),
        text(&body, "format"),
    ) else {
        return error(
            StatusCode::BAD_REQUEST,
            "workKey, title and format are required",
        );
    };
    if !matches!(format.as_str(), "ebook" | "audiobook") {
        return error(StatusCode::BAD_REQUEST, "format must be ebook or audiobook");
    }
    let author = text(&body, "author");
    let status = if session.is_admin() {
        "approved"
    } else {
        "pending"
    };
    let created = books::create(
        &state.pool,
        &NewBook {
            user_id: &session.user_id,
            work_key: &work_key,
            title: &title,
            author: author.as_deref(),
            year: body.get("year").and_then(Value::as_i64),
            cover_id: body.get("coverId").and_then(Value::as_i64),
            format: &format,
            status,
        },
        now_ms(),
    )
    .await;
    match created {
        Ok(Some(id)) => match books::get(&state.pool, id).await {
            Ok(Some(row)) => (StatusCode::CREATED, Json(row)).into_response(),
            Ok(None) => server_error("re-reading a book request", "row vanished"),
            Err(err) => server_error("re-reading a book request", err),
        },
        Ok(None) => error(
            StatusCode::CONFLICT,
            "This book has already been requested in that format",
        ),
        Err(err) => server_error("requesting a book", err),
    }
}

async fn decide(
    state: Arc<AppState>,
    headers: HeaderMap,
    session: MaybeSession,
    id: String,
    to: &str,
) -> Response {
    if let Err(refusal) = admin_gate(&state, &headers, session, &ADMIN_BOOKS) {
        return *refusal;
    }
    let Ok(id) = id.parse::<i64>() else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    match books::transition(&state.pool, id, "pending", to, now_ms()).await {
        Ok(true) => match books::get(&state.pool, id).await {
            Ok(Some(row)) => Json(row).into_response(),
            Ok(None) => error(StatusCode::NOT_FOUND, "Not found"),
            Err(err) => server_error("reading a book request", err),
        },
        Ok(false) => error(
            StatusCode::CONFLICT,
            "This request is not waiting for a decision",
        ),
        Err(err) => server_error("deciding a book request", err),
    }
}

async fn approve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    decide(state, headers, session, id, "approved").await
}

async fn decline(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    decide(state, headers, session, id, "declined").await
}

/// `DELETE /api/books/{id}` — a book gone everywhere: its torrent and that torrent's files, its
/// folder in the library, and the request.
///
/// Its owner may delete a book that has not reached the library yet; once it is there, deleting it
/// from the server is an admin's call, as it is for movies.
async fn remove(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(id) = id.parse::<i64>() else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    let book = match books::get(&state.pool, id).await {
        Ok(Some(book)) => book,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => return server_error("reading a book request", err),
    };
    let owner_may = book.user_id == session.user_id && book.status != "available";
    if !session.is_admin() && !owner_may {
        return error(StatusCode::FORBIDDEN, "Forbidden");
    }

    let (shared_torrent, shared_folder) = match books::shared_with_others(&state.pool, &book).await
    {
        Ok(shared) => shared,
        Err(err) => return server_error("reading what other books hold", err),
    };

    let mut problems = Vec::new();
    // What another book request also holds is not this one's to delete.
    if let Some(hash) = book
        .info_hash
        .as_deref()
        .filter(|hash| !hash.is_empty() && !shared_torrent)
    {
        match state.downloads.as_ref() {
            Some(client) => {
                if let Err(err) = client
                    .delete_torrents(&[hash.to_string()], !shared_folder)
                    .await
                {
                    problems.push(format!("torrent: {err}"));
                }
            }
            None => problems.push("torrent: no download client is configured".to_string()),
        }
    }
    if let Some(folder) = book
        .file_path
        .as_deref()
        .filter(|path| !path.is_empty() && !shared_folder)
    {
        if let Err(err) =
            um_storage::remove_book_folder(&um_storage::books_root(), FsPath::new(folder))
        {
            problems.push(format!("folder {folder}: {err}"));
        }
    }
    if let Err(err) = books::delete(&state.pool, id).await {
        return server_error("deleting a book request", err);
    }
    tracing::info!(book = id, title = %book.title, ?problems, "book deleted");
    Json(json!({ "ok": true, "errors": problems })).into_response()
}
