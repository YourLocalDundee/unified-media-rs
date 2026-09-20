//! What every handler shares.

use std::sync::Arc;
use um_auth::extract::{AuthContext, HasAuth};
use um_auth::rate_limit::RateLimiter;

use um_clients::download::TorrentDetail;
use um_clients::indexer::IndexerService;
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
    /// The torrent client, behind the trait so nothing here knows which one is configured.
    ///
    /// `None` when `UMT_URL` is unset, and optional for the same reason `tmdb` is: the routes that
    /// do not need it keep working. What a `None` costs is narrow and worth naming — deleting a
    /// request still removes every row, and only the torrents are left in the client. That is the
    /// reference's behaviour when its own client call throws, which it logs and carries on from.
    pub downloads: Option<Arc<dyn TorrentDetail>>,
    /// The indexer fan-out, reached over HTTP rather than duplicated: `um-indexer` owns the
    /// adapters, the circuit breaker and the rate limits, and this service asks it.
    ///
    /// `None` when `UM_INDEXER_URL` is unset, on the same terms as the other two. The grab
    /// routes are the only thing that needs it, and they answer 503 rather than 500 when it is
    /// missing — an unconfigured dependency is not a bug in the request.
    pub indexer: Option<IndexerService>,
    /// Background jobs somebody started and is watching. In-process and unpersisted, which is
    /// what the reference's is — see [`crate::routes::jobs`].
    pub jobs: crate::routes::jobs::JobRegistry,
    /// In-process, so it resets on restart and is not shared between replicas. Sized as a speed
    /// bump on credential stuffing rather than a lockout, which is what makes that acceptable.
    pub rate_limiter: RateLimiter,
    /// When this process came up, for `GET /api/admin/server-status`.
    ///
    /// An `Instant` rather than a wall-clock time because the question is "how long has this been
    /// running", and a clock that steps — an NTP correction, a container resuming — must not make
    /// the answer jump or go negative.
    pub started_at: std::time::Instant,
}

impl AppState {
    /// State with no TMDB client — every library read works, every TMDB route fails the way it
    /// does in the reference with the token unset.
    pub fn new(auth: AuthContext) -> Self {
        Self {
            pool: auth.pool.clone(),
            auth,
            tmdb: None,
            downloads: None,
            indexer: None,
            jobs: crate::routes::jobs::JobRegistry::new(),
            rate_limiter: RateLimiter::new(),
            started_at: std::time::Instant::now(),
        }
    }

    /// Attach a TMDB client.
    pub fn with_tmdb(mut self, tmdb: Option<TmdbClient>) -> Self {
        self.tmdb = tmdb;
        self
    }

    /// Attach a download client.
    pub fn with_downloads(mut self, downloads: Option<Arc<dyn TorrentDetail>>) -> Self {
        self.downloads = downloads;
        self
    }

    /// Attach the indexer service.
    pub fn with_indexer(mut self, indexer: Option<IndexerService>) -> Self {
        self.indexer = indexer;
        self
    }
}

impl HasAuth for AppState {
    fn auth(&self) -> &AuthContext {
        &self.auth
    }
}
