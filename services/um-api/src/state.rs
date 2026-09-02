//! What every handler shares.

use um_auth::extract::{AuthContext, HasAuth};
use um_auth::rate_limit::RateLimiter;
use um_clients::tmdb::TmdbClient;
use um_db::SqlitePool;

pub struct AppState {
    pub auth: AuthContext,
    /// The same pool the `AuthContext` holds — `SqlitePool` is a handle, so this is a clone of the
    /// handle rather than a second pool. Kept as its own field so a library read does not reach
    /// through the auth context for a connection it has nothing to do with.
    pub pool: SqlitePool,
    /// `None` when `TMDB_ACCESS_TOKEN` is unset. Optional rather than fatal at startup because
    /// the library reads work without it, and the reference behaves the same way: it fails the
    /// individual TMDB route and serves the rest.
    pub tmdb: Option<TmdbClient>,
    /// In-process, so it resets on restart and is not shared between replicas. Sized as a speed
    /// bump on credential stuffing rather than a lockout, which is what makes that acceptable.
    pub rate_limiter: RateLimiter,
}

impl AppState {
    /// State with no TMDB client — every library read works, every TMDB route fails the way it
    /// does in the reference with the token unset.
    pub fn new(auth: AuthContext) -> Self {
        Self {
            pool: auth.pool.clone(),
            auth,
            tmdb: None,
            rate_limiter: RateLimiter::new(),
        }
    }

    /// Attach a TMDB client.
    pub fn with_tmdb(mut self, tmdb: Option<TmdbClient>) -> Self {
        self.tmdb = tmdb;
        self
    }
}

impl HasAuth for AppState {
    fn auth(&self) -> &AuthContext {
        &self.auth
    }
}
