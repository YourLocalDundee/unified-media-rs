//! um-api — the server-side surface that is not indexing, automation or playback.
//!
//! `contracts/openapi.yaml` describes the routes this is built against, and `tools/um-contract`
//! checks an implementation against it one route group at a time.
//!
//! Authentication is not defined here. It lives in `um-auth` so the other services reach the same
//! answer, and the model it implements — public by default, with a short gated list — is written
//! up in `docs/auth-model.md`.

// A route helper here returns its refusal as `Err(Response)`: the refusal is the answer, built
// once on a path that ends the request. Boxing it would add an allocation and a deref at every
// call site for no gain, so the size lint is off for this crate rather than allowed per helper.
#![allow(clippy::result_large_err)]

use std::sync::Arc;

use axum::routing::get;
use axum::Router;

pub mod party_ws;
pub mod routes;
pub mod state;

pub use state::AppState;

/// The whole service.
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(|| async { "ok" }))
        .merge(routes::admin::router())
        .merge(routes::auth::router())
        .merge(routes::media::router())
        .merge(routes::library::router())
        .merge(routes::subtitles::router())
        .merge(routes::indexers::router())
        .merge(routes::automation::router())
        .merge(routes::playback::router())
        .merge(routes::torrent_search::router())
        .merge(routes::media_subtitles::router())
        .merge(routes::push::router())
        .merge(routes::browse::router())
        .merge(routes::search::router())
        .merge(routes::tmdb::router())
        .merge(routes::account::router())
        .merge(routes::watch::router())
        .merge(routes::party::router())
        .merge(routes::qbit::router())
        .merge(routes::requests::router())
        .merge(routes::books::router())
        .merge(routes::profiles::router())
        .merge(routes::grab::router())
        .merge(routes::jobs::router())
        .merge(routes::season::router())
        // Session resolution wraps everything, including /health, so there is one place a
        // cookie is read and one place a rotated one is written back.
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            um_auth::middleware::resolve_session::<Arc<AppState>>,
        ))
        .with_state(state)
}
