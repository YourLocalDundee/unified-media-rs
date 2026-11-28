//! `/api/indexer/*` — the admin indexer settings: list, add, read, edit, delete, test, activate.
//!
//! All admin. No route here ever sends an `api_key`: every row goes out through `redacted`,
//! which swaps the key for `has_api_key`. The edit form therefore submits the key empty unless the
//! admin typed a new one, and an empty key in an edit means "leave it as it is".
//!
//! Testing an indexer needs its adapter, and the adapters live in um-indexer, so `test` and
//! `activate` ask it over HTTP (`POST /test`), the same way the comparison does. um-indexer
//! records nothing; what to write back is decided here, as the reference does it.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};
use um_auth::extract::{MaybeSession, RequireAdmin};
use um_auth::middleware::now_ms;
use um_clients::indexer::{HealthStatus, IndexerHealth};
use um_db::writes::indexers::EditValue;
use um_models::Indexer;

use crate::routes::account::json_body;
use crate::routes::params::js_parse_int;
use crate::routes::{admin_refusal, error, server_error};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/indexer", get(list).post(create))
        .route("/api/indexer/{id}", get(detail).patch(edit).delete(remove))
        .route("/api/indexer/{id}/test", post(test))
        .route("/api/indexer/{id}/activate", post(activate))
}

/// A row as the browser may see it: every column but the key, plus whether there is one.
pub(crate) fn redacted(indexer: &Indexer) -> Value {
    let mut value = serde_json::to_value(indexer).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut value {
        map.remove("api_key");
        map.insert(
            "has_api_key".to_owned(),
            Value::Bool(!indexer.api_key.is_empty()),
        );
    }
    value
}

fn indexer_id(raw: &str) -> Option<i64> {
    let id = js_parse_int(raw);
    (id.is_finite() && id.abs() <= i64::MAX as f64).then_some(id as i64)
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "Indexer not found")
}

/// A non-empty trimmed string field, or `None`.
fn trimmed<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// `GET /api/indexer` — every indexer, by name, redacted.
async fn list(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match um_db::queries::indexers::all(&state.pool).await {
        Ok(rows) => Json(rows.iter().map(redacted).collect::<Vec<_>>()).into_response(),
        Err(err) => server_error("listing indexers", err),
    }
}

/// `POST /api/indexer` — add a Torznab indexer by hand. `201` with the new row.
async fn create(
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
    let Some(name) = trimmed(&body, "name") else {
        return error(StatusCode::BAD_REQUEST, "name is required");
    };
    let Some(url) = trimmed(&body, "torznab_url") else {
        return error(StatusCode::BAD_REQUEST, "torznab_url is required");
    };
    let api_key = body.get("api_key").and_then(Value::as_str).unwrap_or("");

    let id = match um_db::writes::indexers::create(&state.pool, name, url, api_key).await {
        Ok(id) => id,
        // The name is unique; the reference lets that throw, which is a 500 there too.
        Err(err) => return server_error("adding an indexer", err),
    };
    match um_db::queries::indexers::by_id(&state.pool, id).await {
        Ok(Some(row)) => (StatusCode::CREATED, Json(redacted(&row))).into_response(),
        Ok(None) => not_found(),
        Err(err) => server_error("reading a new indexer", err),
    }
}

/// `GET /api/indexer/{id}` — one indexer, redacted.
async fn detail(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
    Path(id): Path<String>,
) -> Response {
    let Some(id) = indexer_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    match um_db::queries::indexers::by_id(&state.pool, id).await {
        Ok(Some(row)) => Json(redacted(&row)).into_response(),
        Ok(None) => not_found(),
        Err(err) => server_error("reading an indexer", err),
    }
}

/// A JSON value as a column value. `None` for what SQLite cannot store (an object or array),
/// which the reference passed to better-sqlite3 and saw thrown back.
fn edit_value(value: &Value) -> Option<EditValue> {
    match value {
        Value::Null => Some(EditValue::Null),
        Value::Bool(b) => Some(EditValue::Integer(i64::from(*b))),
        Value::Number(n) => Some(match n.as_i64() {
            Some(i) => EditValue::Integer(i),
            None => EditValue::Real(n.as_f64().unwrap_or(0.0)),
        }),
        Value::String(s) => Some(EditValue::Text(s.clone())),
        Value::Array(_) | Value::Object(_) => None,
    }
}

/// `PATCH /api/indexer/{id}` — edit any of the editable columns. Answers the row, redacted.
async fn edit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(id) = indexer_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    let Some(Value::Object(body)) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let mut edits = Vec::new();
    for (column, value) in &body {
        if !um_db::writes::indexers::EDITABLE.contains(&column.as_str()) {
            continue;
        }
        // The form sends the key empty unless a new one was typed: empty means unchanged.
        if column == "api_key" && value.as_str().is_some_and(|key| key.trim().is_empty()) {
            continue;
        }
        let Some(value) = edit_value(value) else {
            return error(StatusCode::BAD_REQUEST, "Invalid request");
        };
        edits.push((column.as_str(), value));
    }
    if let Err(err) = um_db::writes::indexers::update(&state.pool, id, &edits).await {
        return server_error("editing an indexer", err);
    }
    match um_db::queries::indexers::by_id(&state.pool, id).await {
        Ok(Some(row)) => Json(redacted(&row)).into_response(),
        Ok(None) => not_found(),
        Err(err) => server_error("reading an indexer", err),
    }
}

/// `DELETE /api/indexer/{id}` — `204`, or `404` when there was none.
async fn remove(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(id) = indexer_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    match um_db::writes::indexers::delete(&state.pool, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(),
        Err(err) => server_error("deleting an indexer", err),
    }
}

/// Run the health check through um-indexer. A service that cannot be reached is reported as the
/// indexer failing, which is what the admin would see from the reference if its own fetch threw.
async fn run_health(state: &AppState, indexer: &Indexer) -> Result<IndexerHealth, Box<Response>> {
    let Some(service) = state.indexer.as_ref() else {
        return Err(Box::new(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The indexer service is not configured",
        )));
    };
    Ok(service
        .test(indexer)
        .await
        .unwrap_or_else(|err| IndexerHealth {
            status: HealthStatus::Error,
            response_time_ms: 0,
            result_count: None,
            error_message: Some(err.to_string()),
            categories: None,
        }))
}

/// `POST /api/indexer/{id}/test` — test the saved row, record the result, answer it.
async fn test(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(id) = indexer_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    let indexer = match um_db::queries::indexers::by_id(&state.pool, id).await {
        Ok(Some(row)) => row,
        Ok(None) => return not_found(),
        Err(err) => return server_error("reading an indexer", err),
    };
    let health = match run_health(&state, &indexer).await {
        Ok(health) => health,
        Err(refusal) => return *refusal,
    };
    let now = now_ms();
    let status = match health.status {
        HealthStatus::Ok => "ok",
        HealthStatus::Error => "error",
    };
    if let Err(err) = um_db::writes::indexers::record_health(&state.pool, id, status, now).await {
        return server_error("recording an indexer test", err);
    }
    if let Some(categories) = health.categories.as_ref().filter(|c| !c.is_empty()) {
        let json = um_clients::indexer::categories::caps_categories_to_json(categories);
        if let Err(err) = um_db::writes::indexers::record_caps(&state.pool, id, &json, now).await {
            return server_error("recording an indexer's categories", err);
        }
    }
    Json(json!({
        "status": status,
        "responseTimeMs": health.response_time_ms,
        "errorMessage": health.error_message,
        "categories": health.categories,
    }))
    .into_response()
}

/// `POST /api/indexer/{id}/activate` — test new credentials, and save them and switch the
/// indexer on only if the test passes. `422` with the health when it does not.
async fn activate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(id) = indexer_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    let indexer = match um_db::queries::indexers::by_id(&state.pool, id).await {
        Ok(Some(row)) => row,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => return server_error("reading an indexer", err),
    };
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let empty = Map::new();
    let credentials = body
        .get("credentials")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let field = |key: &str| {
        credentials
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let torznab_url = field("torznab_url");
    let api_key = field("api_key");
    if torznab_url.is_empty() {
        return error(StatusCode::BAD_REQUEST, "torznab_url is required");
    }

    let candidate = Indexer {
        torznab_url: torznab_url.clone(),
        api_key: api_key.clone(),
        ..indexer
    };
    let health = match run_health(&state, &candidate).await {
        Ok(health) => health,
        Err(refusal) => return *refusal,
    };
    if health.status == HealthStatus::Error {
        let message = format!(
            "Indexer test failed: {}",
            health.error_message.as_deref().unwrap_or("unreachable")
        );
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": message, "health": health })),
        )
            .into_response();
    }
    if let Err(err) =
        um_db::writes::indexers::activate(&state.pool, id, &torznab_url, &api_key).await
    {
        return server_error("activating an indexer", err);
    }
    Json(json!({ "ok": true, "health": health })).into_response()
}
