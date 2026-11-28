-- Baseline schema for unified-media.
--
-- This is the schema that exists in production today, taken verbatim from the live
-- database (`sqlite3 unified.db '.schema'`) and cross-checked against the old app
-- migration runner at app/src/lib/db/migrations.ts. Nothing here is a redesign: the
-- conversion keeps one database and one schema, and the old app stays the writer until
-- each phase cuts over.
--
-- Two deliberate edits to the dumped DDL:
--   * every CREATE is IF NOT EXISTS, so this migration can be stamped onto the existing
--     production database as a no-op instead of failing on the first CREATE TABLE.
--   * the internal sqlite_sequence table is omitted; SQLite creates it on demand for
--     AUTOINCREMENT tables.
-- Column order, types, defaults, CHECK constraints and comments are otherwise exactly
-- what the live database reports, including the artefacts of the old app runner's
-- table-rebuild migrations (the quoted "monitored_items" name, ALTER-appended columns
-- landing after a trailing comment on watch_parties.last_paused).
--
-- Schema changes belong between conversion phases, never inside one.

CREATE TABLE IF NOT EXISTS users (
      id            TEXT PRIMARY KEY,
      username      TEXT UNIQUE NOT NULL,
      email         TEXT UNIQUE,
      password_hash TEXT NOT NULL,
      role          TEXT NOT NULL DEFAULT 'user',
      created_at    INTEGER NOT NULL,
      updated_at    INTEGER NOT NULL,
      last_login    INTEGER,
      is_active     INTEGER NOT NULL DEFAULT 1,
      invite_used   TEXT,
      force_pw_change INTEGER DEFAULT 0
    , display_name TEXT, first_name TEXT, last_name TEXT, bio TEXT, location TEXT, default_quality_profile_id INTEGER, is_guest INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS invite_codes (
      code          TEXT PRIMARY KEY,
      created_by    TEXT NOT NULL,
      label         TEXT,
      max_uses      INTEGER DEFAULT 1,
      use_count     INTEGER DEFAULT 0,
      used_by       TEXT,
      used_at       INTEGER,
      expires_at    INTEGER,
      created_at    INTEGER NOT NULL
    );
CREATE TABLE IF NOT EXISTS sessions (
      id            TEXT PRIMARY KEY,
      user_id       TEXT NOT NULL,
      ip_address    TEXT,
      user_agent    TEXT,
      created_at    INTEGER NOT NULL,
      expires_at    INTEGER NOT NULL,
      last_seen     INTEGER NOT NULL
    , device_name TEXT);
CREATE TABLE IF NOT EXISTS audit_log (
      id            INTEGER PRIMARY KEY AUTOINCREMENT,
      user_id       TEXT,
      username      TEXT,
      event_type    TEXT NOT NULL,
      details       TEXT,
      ip_address    TEXT,
      country       TEXT,
      city          TEXT,
      created_at    INTEGER NOT NULL
    );
CREATE TABLE IF NOT EXISTS watch_events (
      id            INTEGER PRIMARY KEY AUTOINCREMENT,
      user_id       TEXT NOT NULL,
      item_id       TEXT NOT NULL,
      item_title    TEXT NOT NULL,
      series_title  TEXT,
      item_type     TEXT NOT NULL,
      season_num    INTEGER,
      episode_num   INTEGER,
      progress_pct  REAL,
      duration_sec  INTEGER,
      watched_sec   INTEGER,
      completed     INTEGER DEFAULT 0,
      started_at    INTEGER NOT NULL,
      ended_at      INTEGER
    , position_ticks INTEGER);
CREATE TABLE IF NOT EXISTS login_attempts (
      id            INTEGER PRIMARY KEY AUTOINCREMENT,
      ip_address    TEXT NOT NULL,
      username      TEXT,
      success       INTEGER NOT NULL,
      created_at    INTEGER NOT NULL
    );
CREATE TABLE IF NOT EXISTS rate_limits (
      key       TEXT PRIMARY KEY,
      count     INTEGER NOT NULL,
      reset_at  INTEGER NOT NULL
    );
CREATE INDEX IF NOT EXISTS idx_rate_limits_reset ON rate_limits(reset_at);
CREATE INDEX IF NOT EXISTS idx_users_role ON users(role);
CREATE INDEX IF NOT EXISTS idx_sessions_user_id ON sessions(user_id);
CREATE INDEX IF NOT EXISTS idx_sessions_expires_at ON sessions(expires_at);
CREATE INDEX IF NOT EXISTS idx_audit_log_user_created ON audit_log(user_id, created_at);
CREATE INDEX IF NOT EXISTS idx_watch_events_user_started ON watch_events(user_id, started_at);
CREATE UNIQUE INDEX IF NOT EXISTS idx_watch_events_user_item ON watch_events(user_id, item_id);
CREATE INDEX IF NOT EXISTS idx_login_attempts_ip_created ON login_attempts(ip_address, created_at);
CREATE TABLE IF NOT EXISTS password_resets (
      id          TEXT PRIMARY KEY,
      user_id     TEXT NOT NULL,
      token_hash  TEXT NOT NULL,
      expires_at  INTEGER NOT NULL,
      used        INTEGER NOT NULL DEFAULT 0,
      created_at  INTEGER NOT NULL
    );
CREATE INDEX IF NOT EXISTS idx_password_resets_user ON password_resets(user_id);
CREATE INDEX IF NOT EXISTS idx_password_resets_expires ON password_resets(expires_at);
CREATE TABLE IF NOT EXISTS pending_registrations (
      id            TEXT PRIMARY KEY,
      email         TEXT NOT NULL,
      username      TEXT NOT NULL,
      password_hash TEXT NOT NULL,
      code          TEXT NOT NULL,
      first_name    TEXT,
      last_name     TEXT,
      bio           TEXT,
      location      TEXT,
      attempts      INTEGER NOT NULL DEFAULT 0,
      expires_at    INTEGER NOT NULL,
      created_at    INTEGER NOT NULL
    );
CREATE INDEX IF NOT EXISTS idx_pending_reg_email ON pending_registrations(email);
CREATE INDEX IF NOT EXISTS idx_pending_reg_expires ON pending_registrations(expires_at);
CREATE TABLE IF NOT EXISTS indexers (
      id                INTEGER PRIMARY KEY AUTOINCREMENT,
      name              TEXT NOT NULL,
      torznab_url       TEXT NOT NULL,
      api_key           TEXT NOT NULL DEFAULT '',
      enabled           INTEGER NOT NULL DEFAULT 1,
      last_health_check INTEGER,
      health_status     TEXT
    , requires_auth INTEGER NOT NULL DEFAULT 0, requires_flaresolverr INTEGER NOT NULL DEFAULT 0, search_type TEXT NOT NULL DEFAULT 'torznab', description TEXT, pending_credentials TEXT, base_url TEXT, consecutive_failures INTEGER NOT NULL DEFAULT 0, disabled_until INTEGER, rate_limit_per_min INTEGER NOT NULL DEFAULT 0, rate_limit_queries_per_day INTEGER NOT NULL DEFAULT 0, rate_limit_grabs_per_day INTEGER NOT NULL DEFAULT 0, daily_query_count INTEGER NOT NULL DEFAULT 0, daily_grab_count INTEGER NOT NULL DEFAULT 0, daily_stats_date TEXT NOT NULL DEFAULT '', caps_categories TEXT, caps_checked_at INTEGER);
CREATE INDEX IF NOT EXISTS idx_indexers_enabled ON indexers(enabled);
CREATE UNIQUE INDEX IF NOT EXISTS idx_indexers_name ON indexers(name);
CREATE TABLE IF NOT EXISTS quality_profiles (
      id         INTEGER PRIMARY KEY AUTOINCREMENT,
      name       TEXT NOT NULL UNIQUE,
      conditions TEXT NOT NULL DEFAULT '[]'
    , upgrade_allowed INTEGER NOT NULL DEFAULT 0, cutoff_quality_id INTEGER, min_format_score INTEGER NOT NULL DEFAULT 0, cutoff_format_score INTEGER NOT NULL DEFAULT 0, language TEXT NOT NULL DEFAULT 'any', user_id TEXT, delay_minutes INTEGER NOT NULL DEFAULT 0, audio_mode TEXT NOT NULL DEFAULT 'any');
CREATE TABLE IF NOT EXISTS grab_history (
      id            INTEGER PRIMARY KEY AUTOINCREMENT,
      item_id       INTEGER NOT NULL,
      indexer       TEXT NOT NULL,
      release_title TEXT NOT NULL,
      info_hash     TEXT NOT NULL,
      grabbed_at    INTEGER NOT NULL,
      import_status TEXT NOT NULL DEFAULT 'pending'
    , superseded_at INTEGER);
CREATE INDEX IF NOT EXISTS idx_grab_history_item ON grab_history(item_id);
CREATE INDEX IF NOT EXISTS idx_grab_history_grabbed ON grab_history(grabbed_at);
CREATE TABLE IF NOT EXISTS grab_results (
      id                 INTEGER PRIMARY KEY AUTOINCREMENT,
      monitored_item_id  INTEGER NOT NULL,
      searched_at        INTEGER NOT NULL,
      candidates         TEXT NOT NULL DEFAULT '[]',
      selected_hash      TEXT,
      total_found        INTEGER NOT NULL DEFAULT 0
    , skip_reason TEXT);
CREATE INDEX IF NOT EXISTS idx_grab_results_item ON grab_results(monitored_item_id, searched_at);
CREATE TABLE IF NOT EXISTS grab_blocklist (
      info_hash  TEXT PRIMARY KEY,
      title      TEXT,
      reason     TEXT,
      blocked_at INTEGER NOT NULL
    );
CREATE TABLE IF NOT EXISTS pending_upgrades (
      id             INTEGER PRIMARY KEY AUTOINCREMENT,
      item_id        INTEGER NOT NULL,
      tmdb_id        INTEGER NOT NULL,
      media_type     TEXT NOT NULL,
      old_info_hash  TEXT,
      old_file_paths TEXT NOT NULL,          -- JSON array of file paths superseded by the upgrade
      old_score      INTEGER NOT NULL,       -- packed quality snapshot (logging only)
      new_info_hash  TEXT NOT NULL,
      new_release    TEXT NOT NULL,
      status         TEXT NOT NULL DEFAULT 'pending',  -- pending | completed | failed
      created_at     INTEGER NOT NULL,
      completed_at   INTEGER
    );
CREATE INDEX IF NOT EXISTS idx_pending_upgrades_item ON pending_upgrades(item_id);
CREATE INDEX IF NOT EXISTS idx_pending_upgrades_status ON pending_upgrades(status);
CREATE TABLE IF NOT EXISTS import_lists (
      id                 INTEGER PRIMARY KEY AUTOINCREMENT,
      name               TEXT NOT NULL,
      list_type          TEXT NOT NULL,                 -- 'trakt' | 'rss'
      url                TEXT NOT NULL,
      enabled            INTEGER NOT NULL DEFAULT 1,
      quality_profile_id INTEGER NOT NULL DEFAULT 1,
      media_type         TEXT NOT NULL DEFAULT 'movie', -- 'movie' | 'tv' (RSS resolution hint)
      last_sync_at       INTEGER,
      last_error         TEXT,
      added_count        INTEGER NOT NULL DEFAULT 0,
      created_at         INTEGER NOT NULL
    );
CREATE TABLE IF NOT EXISTS import_list_items (
      id          INTEGER PRIMARY KEY AUTOINCREMENT,
      list_id     INTEGER NOT NULL,
      tmdb_id     INTEGER NOT NULL,
      media_type  TEXT NOT NULL,
      added_at    INTEGER NOT NULL,
      UNIQUE(list_id, tmdb_id, media_type)
    );
CREATE INDEX IF NOT EXISTS idx_import_list_items_list ON import_list_items(list_id);
CREATE TABLE IF NOT EXISTS quality_tiers (
      id     INTEGER PRIMARY KEY,
      name   TEXT NOT NULL UNIQUE,
      label  TEXT NOT NULL,
      weight INTEGER NOT NULL
    );
CREATE TABLE IF NOT EXISTS custom_formats (
      id    INTEGER PRIMARY KEY AUTOINCREMENT,
      name  TEXT NOT NULL UNIQUE,
      specs TEXT NOT NULL DEFAULT '[]'
    );
CREATE TABLE IF NOT EXISTS quality_profile_formats (
      profile_id INTEGER NOT NULL,
      format_id  INTEGER NOT NULL,
      score      INTEGER NOT NULL DEFAULT 0,
      PRIMARY KEY (profile_id, format_id)
    );
CREATE TABLE IF NOT EXISTS subtitle_wants (
      id                   INTEGER PRIMARY KEY AUTOINCREMENT,
      media_item_id        TEXT NOT NULL,
      media_item_type      TEXT NOT NULL DEFAULT 'Movie',
      title                TEXT NOT NULL,
      imdb_id              TEXT,
      media_path           TEXT,
      language             TEXT NOT NULL DEFAULT 'en',
      forced               INTEGER NOT NULL DEFAULT 0,
      hi                   INTEGER NOT NULL DEFAULT 0,
      status               TEXT NOT NULL DEFAULT 'wanted'
        CHECK(status IN ('wanted','downloaded','skipped','failed')),
      subtitle_file_id     INTEGER,
      subtitle_path        TEXT,
      created_at           INTEGER NOT NULL,
      updated_at           INTEGER NOT NULL
    );
CREATE INDEX IF NOT EXISTS idx_subtitle_wants_status ON subtitle_wants(status);
CREATE INDEX IF NOT EXISTS idx_subtitle_wants_item ON subtitle_wants(media_item_id, language);
CREATE UNIQUE INDEX IF NOT EXISTS idx_subtitle_wants_unique
      ON subtitle_wants(media_item_id, language, forced, hi);
CREATE TABLE IF NOT EXISTS media_requests (
      id          INTEGER PRIMARY KEY AUTOINCREMENT,
      user_id     TEXT NOT NULL,
      tmdb_id     INTEGER NOT NULL,
      media_type  TEXT NOT NULL CHECK(media_type IN ('movie','tv')),
      title       TEXT NOT NULL,
      year        INTEGER,
      poster_path TEXT,
      overview    TEXT,
      seasons     TEXT,
      status      TEXT NOT NULL DEFAULT 'pending'
                    CHECK(status IN ('pending','approved','declined','available','expired')),
      created_at  INTEGER NOT NULL,
      updated_at  INTEGER NOT NULL,
      request_type TEXT DEFAULT 'longterm', auto_approved INTEGER DEFAULT 0, auto_delete_at INTEGER, available_at INTEGER, release_date TEXT, preferred_release TEXT, request_method TEXT NOT NULL DEFAULT 'auto-pick', language TEXT NOT NULL DEFAULT 'any', audio_mode TEXT NOT NULL DEFAULT 'any', scope_type TEXT DEFAULT 'full', scope_seasons TEXT, scope_episodes TEXT, monitor_future INTEGER DEFAULT 0, scope_label TEXT, quality_profile_id INTEGER,
      UNIQUE(user_id, tmdb_id, media_type)
    );
CREATE INDEX IF NOT EXISTS idx_media_requests_user ON media_requests(user_id);
CREATE INDEX IF NOT EXISTS idx_media_requests_status ON media_requests(status);
CREATE INDEX IF NOT EXISTS idx_media_requests_tmdb ON media_requests(tmdb_id, media_type);
CREATE TABLE IF NOT EXISTS app_settings (
      key   TEXT PRIMARY KEY,
      value TEXT NOT NULL
    );
CREATE TABLE IF NOT EXISTS media_items (
      id              TEXT PRIMARY KEY,           -- UUID
      type            TEXT NOT NULL               -- 'movie' | 'episode' | 'series' | 'season'
        CHECK(type IN ('movie','episode','series','season')),
      title           TEXT NOT NULL,
      sort_title      TEXT,
      year            INTEGER,
      overview        TEXT,
      runtime_ticks   INTEGER,                    -- duration in 100-nanosecond ticks
      tmdb_id         INTEGER,
      tvdb_id         INTEGER,
      imdb_id         TEXT,
      series_id       TEXT,                       -- FK to media_items.id for episodes
      season_number   INTEGER,
      episode_number  INTEGER,
      file_path       TEXT,                       -- absolute path to media file
      poster_path     TEXT,                       -- cached poster image path
      backdrop_path   TEXT,
      added_at        INTEGER NOT NULL,
      updated_at      INTEGER NOT NULL,
      scanned_at      INTEGER
    , episode_title TEXT, genres TEXT, popularity REAL, vote_average REAL, vote_count INTEGER, absolute_episode_number INTEGER, subtitle_numbering TEXT);
CREATE INDEX IF NOT EXISTS idx_media_type ON media_items(type);
CREATE INDEX IF NOT EXISTS idx_media_tmdb ON media_items(tmdb_id);
CREATE INDEX IF NOT EXISTS idx_media_series ON media_items(series_id);
CREATE INDEX IF NOT EXISTS idx_media_file ON media_items(file_path);
CREATE INDEX IF NOT EXISTS idx_media_series_season_ep ON media_items(series_id, season_number, episode_number);
CREATE TABLE IF NOT EXISTS media_watch_state (
      id              INTEGER PRIMARY KEY AUTOINCREMENT,
      user_id         TEXT NOT NULL,
      media_id        TEXT NOT NULL,
      position_ticks  INTEGER NOT NULL DEFAULT 0,
      played          INTEGER NOT NULL DEFAULT 0,
      play_count      INTEGER NOT NULL DEFAULT 0,
      last_played     INTEGER,
      updated_at      INTEGER NOT NULL
    );
CREATE UNIQUE INDEX IF NOT EXISTS idx_watch_state_user_media
      ON media_watch_state(user_id, media_id);
CREATE TABLE IF NOT EXISTS watch_parties (
      id                  TEXT PRIMARY KEY,           -- opaque 32-char id (makeId(32))
      join_code           TEXT UNIQUE NOT NULL,       -- short shareable 6-char code
      host_user_id        TEXT NOT NULL,              -- creator, host-only powers
      media_id            TEXT NOT NULL,              -- the item being watched
      status              TEXT NOT NULL DEFAULT 'active'
        CHECK(status IN ('active','ended')),
      created_at          INTEGER NOT NULL,
      updated_at          INTEGER NOT NULL,
      ended_at            INTEGER,
      last_position_ticks INTEGER NOT NULL DEFAULT 0, -- checkpoint for restart recovery only
      last_paused         INTEGER NOT NULL DEFAULT 1, control_locked INTEGER NOT NULL DEFAULT 0, -- checkpoint for restart recovery only
      FOREIGN KEY (host_user_id) REFERENCES users(id),
      FOREIGN KEY (media_id)     REFERENCES media_items(id)
    );
CREATE INDEX IF NOT EXISTS idx_watch_parties_status ON watch_parties(status);
CREATE TABLE IF NOT EXISTS watch_party_members (
      id            INTEGER PRIMARY KEY AUTOINCREMENT,
      party_id      TEXT NOT NULL,
      user_id       TEXT NOT NULL,
      joined_at     INTEGER NOT NULL,
      left_at       INTEGER,
      is_host       INTEGER NOT NULL DEFAULT 0, kicked_at INTEGER,
      UNIQUE(party_id, user_id),                      -- makes join idempotent (reactivate, not duplicate)
      FOREIGN KEY (party_id) REFERENCES watch_parties(id) ON DELETE CASCADE,
      FOREIGN KEY (user_id)  REFERENCES users(id)
    );
CREATE INDEX IF NOT EXISTS idx_watch_party_members_party ON watch_party_members(party_id);
CREATE TABLE IF NOT EXISTS watch_party_queue (
      id           TEXT PRIMARY KEY,                  -- queue item id (uuid)
      party_id     TEXT NOT NULL,
      media_id     TEXT NOT NULL,
      title        TEXT,
      position     INTEGER NOT NULL,
      added_by     TEXT NOT NULL,
      added_by_name TEXT,
      added_at     INTEGER NOT NULL,
      FOREIGN KEY (party_id) REFERENCES watch_parties(id) ON DELETE CASCADE
    );
CREATE INDEX IF NOT EXISTS idx_watch_party_queue_party ON watch_party_queue(party_id, position);
CREATE TABLE IF NOT EXISTS monitored_collections (
      id                  INTEGER PRIMARY KEY AUTOINCREMENT,
      tmdb_collection_id  INTEGER NOT NULL UNIQUE,
      name                TEXT NOT NULL,
      quality_profile_id  INTEGER NOT NULL DEFAULT 1,
      enabled             INTEGER NOT NULL DEFAULT 1,
      last_sync_at        INTEGER,
      last_error          TEXT,
      added_count         INTEGER NOT NULL DEFAULT 0,
      created_at          INTEGER NOT NULL
    );
CREATE TABLE IF NOT EXISTS collection_items (
      id             INTEGER PRIMARY KEY AUTOINCREMENT,
      collection_id  INTEGER NOT NULL,
      tmdb_id        INTEGER NOT NULL,
      added_at       INTEGER NOT NULL,
      UNIQUE(collection_id, tmdb_id),
      FOREIGN KEY (collection_id) REFERENCES monitored_collections(id) ON DELETE CASCADE
    );
CREATE INDEX IF NOT EXISTS idx_collection_items_col ON collection_items(collection_id);
CREATE TABLE IF NOT EXISTS release_seen_timestamps (
      id                 INTEGER PRIMARY KEY AUTOINCREMENT,
      monitored_item_id  INTEGER NOT NULL,
      release_guid       TEXT NOT NULL,
      first_seen_at      INTEGER NOT NULL,
      UNIQUE(monitored_item_id, release_guid)
    );
CREATE INDEX IF NOT EXISTS idx_release_seen_item ON release_seen_timestamps(monitored_item_id);
CREATE TABLE IF NOT EXISTS show_display_prefs (
      tmdb_id    INTEGER PRIMARY KEY,
      mode       TEXT NOT NULL CHECK(mode IN ('arcs', 'seasons')),
      updated_at INTEGER NOT NULL
    );
CREATE TABLE IF NOT EXISTS "monitored_items" (
            id                 INTEGER PRIMARY KEY AUTOINCREMENT,
            tmdb_id            INTEGER,
            tvdb_id            INTEGER,
            type               TEXT NOT NULL CHECK(type IN ('movie','tv')),
            title              TEXT NOT NULL,
            year               INTEGER,
            quality_profile_id INTEGER NOT NULL DEFAULT 1,
            root_path          TEXT NOT NULL DEFAULT '',
            monitored          INTEGER NOT NULL DEFAULT 1,
            status             TEXT NOT NULL DEFAULT 'wanted'
                                 CHECK(status IN ('wanted','grabbing','grabbed','imported','ignored','failed')),
            created_at         INTEGER NOT NULL,
            updated_at         INTEGER NOT NULL,
            download_completed_at INTEGER,
            scope_type         TEXT DEFAULT 'full',
            scope_seasons      TEXT,
            scope_episodes     TEXT,
            monitor_future     INTEGER DEFAULT 0,
            language           TEXT NOT NULL DEFAULT 'any',
            scope_label        TEXT,
            scope_key          TEXT NOT NULL DEFAULT '',
            audio_mode         TEXT NOT NULL DEFAULT 'any'
          , last_upgrade_scan_at INTEGER, alternative_titles TEXT);
CREATE INDEX IF NOT EXISTS idx_monitored_status ON monitored_items(status);
CREATE INDEX IF NOT EXISTS idx_monitored_tmdb ON monitored_items(tmdb_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_monitored_scope_unique ON monitored_items(tmdb_id, type, scope_key);
CREATE INDEX IF NOT EXISTS idx_media_added_at ON media_items(added_at);
CREATE TABLE IF NOT EXISTS push_subscriptions (
      id         INTEGER PRIMARY KEY AUTOINCREMENT,
      user_id    TEXT NOT NULL,
      endpoint   TEXT NOT NULL UNIQUE,
      p256dh     TEXT NOT NULL,
      auth       TEXT NOT NULL,
      created_at INTEGER NOT NULL
    );
CREATE INDEX IF NOT EXISTS idx_push_subscriptions_user ON push_subscriptions(user_id);
