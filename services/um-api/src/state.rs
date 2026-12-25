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
    /// `None` when `UMT_URL` is unset and `DOWNLOAD_CLIENT` selects no other client. Optional for the
    /// same reason `tmdb` is: the routes that do not need it keep working. What a `None` costs is narrow and worth naming — deleting a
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
    pub jobs: Arc<crate::routes::jobs::JobRegistry>,
    /// The download links the browser only holds references to.
    pub links: crate::links::Links,
    /// The subtitle pipeline, for the admin page's manual passes. `None` in a bare state (tests);
    /// `main` always attaches one, because the scan needs no credentials.
    pub subtitles: Option<Arc<um_media::subtitle_jobs::SubtitleService>>,
    /// OpenSubtitles credentials as configured, for the account check. `None` reads as unset.
    pub opensubtitles: Option<um_clients::opensubtitles::Config>,
    /// Where um-media listens (`UM_MEDIA_URL`), for the HLS and subtitle-track routes passed
    /// through to it. `None` answers those routes `503`.
    pub media_url: Option<String>,
    /// The VAPID identity for Web Push. `None` means push is off.
    pub vapid: Option<Arc<um_clients::webpush::Vapid>>,
    /// Password-reset links and registration codes. Writes them to the log when no mail server is
    /// configured, see [`crate::mail`].
    pub mailer: crate::mail::Mailer,
    /// Where an address is, for the audit trail.
    pub geo: um_auth::geo::GeoLookup,
    /// The library's folders (`MEDIA_ROOTS`), which decide what a delete may take from disk.
    pub media_roots: um_storage::MediaRoots,
    /// Where the app is reached, for the link in a reset mail (`NEXT_PUBLIC_APP_URL`).
    pub app_url: String,
    /// `main` attaches one that is saved to the database, so a restart does not forgive a limit
    /// in force; a bare state (tests) counts in memory only.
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
            jobs: Arc::new(crate::routes::jobs::JobRegistry::new()),
            links: crate::links::Links::default(),
            subtitles: None,
            opensubtitles: None,
            media_url: None,
            vapid: None,
            mailer: crate::mail::Mailer::default(),
            geo: um_auth::geo::GeoLookup::default(),
            media_roots: um_storage::MediaRoots::from_env(),
            app_url: "http://localhost:3001".to_owned(),
            rate_limiter: RateLimiter::new(),
            started_at: std::time::Instant::now(),
        }
    }

    /// Attach the subtitle pipeline and the OpenSubtitles configuration it was built from.
    pub fn with_subtitles(
        mut self,
        subtitles: Option<Arc<um_media::subtitle_jobs::SubtitleService>>,
        config: Option<um_clients::opensubtitles::Config>,
    ) -> Self {
        self.subtitles = subtitles;
        self.opensubtitles = config;
        self
    }

    /// Attach um-media's base URL. A trailing slash is dropped.
    pub fn with_media_url(mut self, url: Option<String>) -> Self {
        self.media_url = url.map(|url| url.trim_end_matches('/').to_owned());
        self
    }

    /// Attach the VAPID identity, switching Web Push on.
    pub fn with_vapid(mut self, vapid: Option<um_clients::webpush::Vapid>) -> Self {
        self.vapid = vapid.map(Arc::new);
        self
    }

    /// Attach the mail server, and the address reset links point at.
    pub fn with_mail(mut self, mailer: crate::mail::Mailer, app_url: Option<String>) -> Self {
        self.mailer = mailer;
        if let Some(url) = app_url {
            self.app_url = url.trim_end_matches('/').to_owned();
        }
        self
    }

    /// Attach the address lookup behind the audit trail's country and city.
    pub fn with_geo(mut self, geo: um_auth::geo::GeoLookup) -> Self {
        self.geo = geo;
        self
    }

    /// Attach a limiter, in place of the empty in-memory one.
    pub fn with_rate_limiter(mut self, rate_limiter: RateLimiter) -> Self {
        self.rate_limiter = rate_limiter;
        self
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

    /// Use these library folders rather than the environment's.
    pub fn with_media_roots(mut self, roots: um_storage::MediaRoots) -> Self {
        self.media_roots = roots;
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
