//! `/api/automation/*` admin pages: monitored items, a forced grab, the grab queue, the library
//! sync, upgrades, the blocklist, the bridge list and import lists.
//!
//! All admin: reads as `RequireAdmin`, writes through `admin_refusal`. The work behind the
//! buttons — a grab, an availability sweep, an upgrade scan, a list sync — is the automation
//! service's own code (`um_automation`), run on demand here with this service's clients. A button
//! whose client is not configured answers `503` and says which.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use um_auth::extract::{MaybeSession, RequireAdmin};
use um_auth::middleware::now_ms;
use um_db::queries::automation_admin::{self as admin_db, Edit, ManualItem};

use crate::routes::account::{json_body, rate_limited};
use crate::routes::params::js_parse_int;
use crate::routes::{admin_refusal, error, server_error};
use crate::state::AppState;

/// The reference's default quality profile for a hand-added item: the 1080p one, not "Any".
const DEFAULT_QUALITY_PROFILE_ID: i64 = 1;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/automation/items", get(list_items).post(create_item))
        .route(
            "/api/automation/items/{id}",
            get(item_detail).patch(edit_item).delete(remove_item),
        )
        .route("/api/automation/items/{id}/grab", post(force_grab))
        .route("/api/automation/queue", get(queue))
        .route("/api/automation/sync", post(sync))
        .route(
            "/api/automation/upgrades",
            get(upgrades).post(scan_upgrades),
        )
        .route(
            "/api/automation/blocklist",
            get(blocklist).post(block).delete(unblock),
        )
        .route("/api/automation/bridge", get(bridge))
        .route(
            "/api/automation/import-lists",
            get(import_lists).post(create_list),
        )
        .route(
            "/api/automation/import-lists/{id}",
            patch(edit_list).delete(remove_list),
        )
        .route("/api/automation/import-lists/{id}/sync", post(sync_list))
}

fn path_id(raw: &str) -> Option<i64> {
    let id = js_parse_int(raw);
    (id.is_finite() && id.abs() <= i64::MAX as f64).then_some(id as i64)
}

fn unconfigured(what: &str) -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        &format!("{what} is not configured"),
    )
}

/// A JSON value as a column value; `None` for an object or array, which SQLite cannot store.
fn edit_value(value: &Value) -> Option<Edit> {
    match value {
        Value::Null => Some(Edit::Null),
        Value::Bool(b) => Some(Edit::Integer(i64::from(*b))),
        Value::Number(n) => Some(match n.as_i64() {
            Some(i) => Edit::Integer(i),
            None => Edit::Real(n.as_f64().unwrap_or(0.0)),
        }),
        Value::String(s) => Some(Edit::Text(s.clone())),
        Value::Array(_) | Value::Object(_) => None,
    }
}

/// A number field as the reference reads it: `typeof x === 'number'`, integers only here.
fn number(body: &Value, key: &str) -> Option<i64> {
    body.get(key).and_then(Value::as_f64).map(|n| n as i64)
}

// ── items ────────────────────────────────────────────────────────────────────────────────────

/// `GET /api/automation/items` — every item, newest first, with its latest search.
async fn list_items(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    let items = match admin_db::all_items(&state.pool).await {
        Ok(items) => items,
        Err(err) => return server_error("listing monitored items", err),
    };
    let last: HashMap<i64, admin_db::LastSearch> = match admin_db::last_searches(&state.pool).await
    {
        Ok(rows) => rows.into_iter().map(|r| (r.monitored_item_id, r)).collect(),
        Err(err) => return server_error("reading the latest searches", err),
    };
    let rows: Vec<Value> = items
        .iter()
        .map(|item| {
            let mut row = serde_json::to_value(item).unwrap_or(Value::Null);
            let search = last.get(&item.id);
            if let Value::Object(map) = &mut row {
                map.insert(
                    "last_searched_at".into(),
                    json!(search.and_then(|s| s.searched_at)),
                );
                map.insert(
                    "last_skip_reason".into(),
                    json!(search.and_then(|s| s.skip_reason.clone())),
                );
                map.insert(
                    "last_selected_hash".into(),
                    json!(search.and_then(|s| s.selected_hash.clone())),
                );
            }
            row
        })
        .collect();
    Json(rows).into_response()
}

/// `POST /api/automation/items` — add an item by hand. `201` with the row (or the existing one).
async fn create_item(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let media_type = match body.get("type").and_then(Value::as_str) {
        Some(kind @ ("movie" | "tv")) => kind,
        _ => return error(StatusCode::BAD_REQUEST, "type must be \"movie\" or \"tv\""),
    };
    let Some(title) = body
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
    else {
        return error(StatusCode::BAD_REQUEST, "title must be a non-empty string");
    };
    let scope_type = if media_type == "movie" {
        "movie"
    } else {
        "full"
    };
    let scope_key = um_rank::scope_key::compute_scope_key(media_type, Some(scope_type), None, None);
    let item = ManualItem {
        media_type,
        title,
        tmdb_id: number(&body, "tmdb_id"),
        tvdb_id: number(&body, "tvdb_id"),
        year: number(&body, "year"),
        quality_profile_id: number(&body, "quality_profile_id")
            .unwrap_or(DEFAULT_QUALITY_PROFILE_ID),
        root_path: body.get("root_path").and_then(Value::as_str).unwrap_or(""),
        scope_type,
        scope_key: &scope_key,
    };
    let id = match admin_db::create_item(&state.pool, &item, now_ms()).await {
        Ok(id) => id,
        Err(err) => return server_error("adding a monitored item", err),
    };
    match um_db::queries::monitored_items::by_id(&state.pool, id).await {
        Ok(Some(row)) => (StatusCode::CREATED, Json(row)).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "Item not found"),
        Err(err) => server_error("reading a new monitored item", err),
    }
}

/// `GET /api/automation/items/{id}`.
async fn item_detail(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
    Path(id): Path<String>,
) -> Response {
    let Some(id) = path_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    match um_db::queries::monitored_items::by_id(&state.pool, id).await {
        Ok(Some(row)) => Json(row).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "Item not found"),
        Err(err) => server_error("reading a monitored item", err),
    }
}

/// `PATCH /api/automation/items/{id}` — edit any allowed column. Answers the row.
async fn edit_item(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(id) = path_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    match um_db::queries::monitored_items::by_id(&state.pool, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "Item not found"),
        Err(err) => return server_error("reading a monitored item", err),
    }
    let Some(Value::Object(body)) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let mut edits = Vec::new();
    for (column, value) in &body {
        if !admin_db::ITEM_EDITABLE.contains(&column.as_str()) {
            continue;
        }
        let Some(value) = edit_value(value) else {
            return error(StatusCode::BAD_REQUEST, "Invalid request");
        };
        edits.push((column.clone(), value));
    }
    if let Err(err) = admin_db::update_item(&state.pool, id, &edits, now_ms()).await {
        return server_error("editing a monitored item", err);
    }
    match um_db::queries::monitored_items::by_id(&state.pool, id).await {
        Ok(row) => Json(row).into_response(),
        Err(err) => server_error("reading a monitored item", err),
    }
}

/// `DELETE /api/automation/items/{id}` — stop monitoring. Grab history is kept.
async fn remove_item(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(id) = path_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    match admin_db::delete_item(&state.pool, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "Item not found"),
        Err(err) => server_error("deleting a monitored item", err),
    }
}

/// Forced grabs an admin may start in five minutes.
const FORCE_GRABS_PER_WINDOW: u32 = 30;
const FORCE_GRAB_WINDOW_MS: i64 = 5 * 60 * 1000;

/// `POST /api/automation/items/{id}/grab` — search and grab now, whatever the item's status.
/// Answers `{ result: "grabbed" | "not_found" | "error" }`.
async fn force_grab(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    let user_id = session.user_id().unwrap_or_default().to_owned();
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let decision = state.rate_limiter.check(
        &format!("admin-grab:{user_id}"),
        FORCE_GRABS_PER_WINDOW,
        FORCE_GRAB_WINDOW_MS,
        now_ms(),
    );
    if !decision.allowed {
        return rate_limited(decision, "Too many requests. Please try again later.");
    }
    let Some(id) = path_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    let item = match um_db::queries::monitored_items::by_id(&state.pool, id).await {
        Ok(Some(item)) => item,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Item not found"),
        Err(err) => return server_error("reading a monitored item", err),
    };
    let Some(indexer) = state.indexer.as_ref() else {
        return unconfigured("The indexer service");
    };
    let Some(downloads) = state.downloads.as_ref() else {
        return unconfigured("The download client");
    };
    let client = downloads.as_ref() as &dyn um_clients::download::DownloadClient;
    let outcome = async {
        let shared = um_grab::search::shared_inputs(&state.pool).await?;
        um_automation::grab::grab_item(&state.pool, indexer, client, &item, &shared, true, now_ms())
            .await
    }
    .await;
    let result = match outcome {
        Ok(um_automation::grab::Outcome::Grabbed) => "grabbed",
        Ok(um_automation::grab::Outcome::NotFound) => "not_found",
        Ok(um_automation::grab::Outcome::Failed) => "error",
        Err(err) => {
            tracing::warn!(item_id = id, error = %err, "forced grab failed");
            "error"
        }
    };
    Json(json!({ "result": result })).into_response()
}

// ── queue, sync, upgrades ───────────────────────────────────────────────────────────────────

/// `GET /api/automation/queue` — the latest 100 grabs.
async fn queue(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match admin_db::recent_grabs(&state.pool).await {
        Ok(rows) => Json(rows).into_response(),
        Err(err) => server_error("listing recent grabs", err),
    }
}

/// `POST /api/automation/sync` — run the availability sweep now. `{ updated }` is how many items
/// became imported.
async fn sync(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(downloads) = state.downloads.as_ref() else {
        return unconfigured("The download client");
    };
    let sink = um_automation::notify::Configured::new(state.pool.clone(), reqwest::Client::new());
    let lister = Listing(downloads.as_ref());
    match um_automation::check_availability(&state.pool, &lister, &sink, now_ms()).await {
        Ok(updated) => Json(json!({ "updated": updated })).into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

/// The configured client as the sweep's narrower listing handle. `dyn TorrentDetail` already
/// implements `TorrentLister`, but a trait object cannot be re-pointed at a trait that is not its
/// supertrait, so this is the one-line bridge.
struct Listing<'a>(&'a dyn um_clients::download::TorrentDetail);

#[async_trait::async_trait]
impl um_automation::TorrentLister for Listing<'_> {
    async fn list_torrents(
        &self,
    ) -> um_clients::download::Result<Vec<um_clients::download::DetailedTorrent>> {
        self.0.detailed_torrents().await
    }
}

/// `GET /api/automation/upgrades` — the latest 50 upgrades.
async fn upgrades(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match admin_db::recent_upgrades(&state.pool).await {
        Ok(rows) => Json(json!({ "upgrades": rows })).into_response(),
        Err(err) => server_error("listing upgrades", err),
    }
}

/// `POST /api/automation/upgrades` — scan for upgrades now: one movie with `{ itemId }`, else the
/// batch the schedule would take.
async fn scan_upgrades(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    // An unreadable body is no body here, as in the reference.
    let item_id = json_body(&body).and_then(|body| number(&body, "itemId"));
    let Some(indexer) = state.indexer.as_ref() else {
        return unconfigured("The indexer service");
    };
    let Some(downloads) = state.downloads.as_ref() else {
        return unconfigured("The download client");
    };
    let client = downloads.as_ref() as &dyn um_clients::download::DownloadClient;
    let counts = match item_id {
        Some(id) => {
            um_automation::upgrade::scan_item(&state.pool, indexer, client, id, now_ms()).await
        }
        None => um_automation::upgrade::scan_due(&state.pool, indexer, client, now_ms()).await,
    };
    match counts {
        Ok(counts) => Json(json!({
            "ok": true,
            "scanned": counts.scanned,
            "upgraded": counts.upgraded,
            "skipped": counts.skipped,
        }))
        .into_response(),
        Err(err) => server_error("scanning for upgrades", err),
    }
}

// ── blocklist ────────────────────────────────────────────────────────────────────────────────

/// `GET /api/automation/blocklist`.
async fn blocklist(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match admin_db::blocklist(&state.pool).await {
        Ok(rows) => Json(json!({ "blocklist": rows })).into_response(),
        Err(err) => server_error("listing the blocklist", err),
    }
}

/// The trimmed `infoHash` from a body, or the reference's answer for a bad one.
fn info_hash(body: &Bytes) -> Result<(String, Value), Response> {
    let Some(body) = json_body(body) else {
        return Err(error(StatusCode::BAD_REQUEST, "Invalid JSON"));
    };
    let hash = body
        .get("infoHash")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    if hash.is_empty() {
        return Err(error(StatusCode::BAD_REQUEST, "infoHash required"));
    }
    Ok((hash, body))
}

/// `POST /api/automation/blocklist` — block a release by hash.
async fn block(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let (hash, body) = match info_hash(&body) {
        Ok(parsed) => parsed,
        Err(refusal) => return refusal,
    };
    let title = body.get("title").and_then(Value::as_str);
    let reason = body
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .unwrap_or("blocked by admin");
    match um_db::writes::grab_blocklist::add(&state.pool, &hash, title, reason, now_ms()).await {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(err) => server_error("blocking a release", err),
    }
}

/// `DELETE /api/automation/blocklist` — unblock a hash. `{ ok, removed }`.
async fn unblock(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let (hash, _) = match info_hash(&body) {
        Ok(parsed) => parsed,
        Err(refusal) => return refusal,
    };
    match admin_db::unblock(&state.pool, &hash).await {
        Ok(removed) => Json(json!({ "ok": true, "removed": removed })).into_response(),
        Err(err) => server_error("unblocking a release", err),
    }
}

/// `GET /api/automation/bridge` — items with a TMDB id, in the bridge page's projection.
async fn bridge(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match admin_db::bridged_items(&state.pool).await {
        Ok(items) => Json(
            items
                .iter()
                .map(|item| {
                    json!({
                        "id": item.id,
                        "tmdb_id": item.tmdb_id,
                        "tvdb_id": item.tvdb_id,
                        "type": item.r#type,
                        "title": item.title,
                        "year": item.year,
                        "status": item.status,
                        "quality_profile_id": item.quality_profile_id,
                        "created_at": item.created_at,
                        "updated_at": item.updated_at,
                    })
                })
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(err) => server_error("listing bridged items", err),
    }
}

// ── import lists ────────────────────────────────────────────────────────────────────────────

/// `GET /api/automation/import-lists`.
async fn import_lists(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match admin_db::import_lists(&state.pool).await {
        Ok(lists) => Json(json!({ "lists": lists })).into_response(),
        Err(err) => server_error("listing import lists", err),
    }
}

/// Whether a URL is an absolute `http:` or `https:` URL, as `new URL()` plus the protocol check.
fn is_web_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

/// `POST /api/automation/import-lists` — follow a list. `201` with `{ ok, list }`.
async fn create_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
    };
    let name = text("name");
    let list_type = match body.get("listType").and_then(Value::as_str) {
        Some(kind @ ("trakt" | "rss")) => Some(kind),
        _ => None,
    };
    let url = text("url");
    let media_type = if body.get("mediaType").and_then(Value::as_str) == Some("tv") {
        "tv"
    } else {
        "movie"
    };
    let profile = number(&body, "qualityProfileId").unwrap_or(DEFAULT_QUALITY_PROFILE_ID);
    let (Some(list_type), false, false) = (list_type, name.is_empty(), url.is_empty()) else {
        return error(
            StatusCode::BAD_REQUEST,
            "name, listType (trakt|rss), and url are required",
        );
    };
    if !is_web_url(url) {
        return error(StatusCode::BAD_REQUEST, "url must be a valid http(s) URL");
    }
    let id = match admin_db::create_import_list(
        &state.pool,
        name,
        list_type,
        url,
        profile,
        media_type,
        now_ms(),
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return server_error("adding an import list", err),
    };
    match admin_db::import_list(&state.pool, id).await {
        Ok(list) => (
            StatusCode::CREATED,
            Json(json!({ "ok": true, "list": list })),
        )
            .into_response(),
        Err(err) => server_error("reading a new import list", err),
    }
}

/// `PATCH /api/automation/import-lists/{id}` — rename, re-point, switch on or off, change the
/// profile or the media type. Fields of the wrong type are ignored, as in the reference.
async fn edit_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let found = match path_id(&id) {
        Some(id) => match admin_db::import_list(&state.pool, id).await {
            Ok(found) => found.map(|_| id),
            Err(err) => return server_error("reading an import list", err),
        },
        None => None,
    };
    let Some(id) = found else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let mut edits = Vec::new();
    if let Some(name) = body.get("name").and_then(Value::as_str) {
        edits.push(("name".to_owned(), Edit::Text(name.trim().to_owned())));
    }
    if let Some(url) = body.get("url").and_then(Value::as_str) {
        edits.push(("url".to_owned(), Edit::Text(url.trim().to_owned())));
    }
    if let Some(enabled) = body.get("enabled").and_then(Value::as_bool) {
        edits.push(("enabled".to_owned(), Edit::Integer(i64::from(enabled))));
    }
    if let Some(profile) = number(&body, "qualityProfileId") {
        edits.push(("quality_profile_id".to_owned(), Edit::Integer(profile)));
    }
    if let Some(kind @ ("movie" | "tv")) = body.get("mediaType").and_then(Value::as_str) {
        edits.push(("media_type".to_owned(), Edit::Text(kind.to_owned())));
    }
    if let Err(err) = admin_db::update_import_list(&state.pool, id, &edits).await {
        return server_error("editing an import list", err);
    }
    match admin_db::import_list(&state.pool, id).await {
        Ok(list) => Json(json!({ "ok": true, "list": list })).into_response(),
        Err(err) => server_error("reading an import list", err),
    }
}

/// `DELETE /api/automation/import-lists/{id}` — `{ ok }`, with `404` when there was none.
async fn remove_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(id) = path_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    match admin_db::delete_import_list(&state.pool, id).await {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, Json(json!({ "ok": false }))).into_response(),
        Err(err) => server_error("deleting an import list", err),
    }
}

/// `POST /api/automation/import-lists/{id}/sync` — pull one list now. `{ ok, added }`, or `502`
/// with the list's error when the source could not be read.
async fn sync_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let list = match path_id(&id) {
        Some(id) => match admin_db::import_list(&state.pool, id).await {
            Ok(list) => list,
            Err(err) => return server_error("reading an import list", err),
        },
        None => None,
    };
    let Some(list) = list else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    let Some(tmdb) = state.tmdb.as_ref() else {
        return unconfigured("TMDB");
    };
    let http = reqwest::Client::new();
    // The Trakt client id is a setting, changed from the admin page, so it is read per sync.
    let trakt = match um_db::queries::settings::get(&state.pool, "trakt_client_id").await {
        Ok(id) => id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .map(|id| um_clients::trakt::TraktClient::new(id, http.clone())),
        Err(err) => return server_error("reading the Trakt client id", err),
    };
    let sources = um_automation::import_lists::Sources {
        http: &http,
        tmdb,
        trakt: trakt.as_ref(),
    };
    let added =
        match um_automation::import_lists::sync_one(&state.pool, &sources, &list, now_ms()).await {
            Ok(added) => added,
            Err(err) => return server_error("syncing an import list", err),
        };
    // `sync_one` records a source failure on the list rather than returning it; read it back.
    match admin_db::import_list(&state.pool, list.id).await {
        Ok(Some(after)) => match after.last_error {
            Some(message) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "added": 0, "error": message })),
            )
                .into_response(),
            None => Json(json!({ "ok": true, "added": added })).into_response(),
        },
        Ok(None) => error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => server_error("reading an import list", err),
    }
}
