//! User media requests, grab confirmation and job status.
//!
//! STUB - owned by the requests lane. Routes are added here; nothing else in the tree needs to
//! change to wire them up, because `routes::requests::router()` is already merged in `lib.rs`.

use std::sync::Arc;

use axum::Router;

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
}
