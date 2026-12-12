# unified-media-rs

A Rust rewrite of [unified-media](https://github.com/YourLocalDundee/unified-media), my self-hosted media server. The goal is to replace the TypeScript app completely. Until this version does everything the TypeScript one does, the TypeScript app keeps running and serves as the reference for how every route and job should behave.

The plan is in [`docs/PLAN.md`](docs/PLAN.md). To pick the work back up after a break, start at [`docs/RESUME.md`](docs/RESUME.md).

About 72,500 lines of Rust across 242 files, with 1,083 tests plus a 56,408-case parsing and ranking corpus.

## Layout

```
crates/
  um-models      shared types, serde derives, DB row structs
  um-db          sqlx pool, queries, writes, migrations
  um-auth        password policy, sessions, cookies, origin checks, rate limiting, the admin-network gate
  um-jobs        the shared job runner: schedules, run history, /health
  um-config      env/config loading
  um-clients     indexer, download client, TMDB and OpenSubtitles HTTP clients
  um-rank        release-name parsing and quality scoring
  um-grab        the grab pipeline: decision, search, season and arc packs, commit
services/
  um-indexer     indexer aggregation across 24 indexers
  um-automation  the eight background jobs
  um-media       transcode orchestration, HLS serving, subtitles
  um-api         the rest of the server side
tools/
  um-contract    checks an implementation against contracts/openapi.yaml
  um-seed        builds the services' own database from a snapshot
frontend/
  um-web         Leptos app (not started)
  um-native      Tauri 2 mobile shell (not started)
```

## Status

**Done**

- **`um-indexer`** covers the same 24 indexers as the TypeScript version, with one generic Torznab client plus twenty native adapters, per-indexer timeouts, circuit breaking and Prometheus metrics. Results are ranked by quality rather than seeder count, and `um-rank` passes all 56,408 captured cases.
- **`um-automation`** runs all eight background jobs (grab, import, upgrade scan, reaper, availability, import lists, collections and auto-delete). Registration depends on the environment, so a partial configuration runs what it can instead of failing every tick.
- **`um-media`** picks the transcode tier, runs ffmpeg with kill-on-drop sessions, serves HLS with path traversal designed out rather than blocked, and handles subtitles, including embedded extraction to WebVTT, OpenSubtitles, and the scan, download and recheck passes.

**Mostly done**

- **`um-api`** serves sign-in and sessions, the public browsing routes, the account pages, watch progress, the download proxy, watch parties, the full request and grab flow (all 21 operations), and the admin user, dashboard and settings pages. Each route group is checked against `contracts/openapi.yaml`, which describes all 141 operations of the TypeScript app.

**Still to do**

- The rest of `um-api`, including media scan, subtitles and the deep health check
- Web Push, which needs VAPID signing and the subscription table
- The Leptos web frontend, to replace the Next.js pages
- The Tauri 2 mobile apps, to replace the Capacitor Android app
- Cutting over from the TypeScript app and retiring it

The services run on **their own database**, built from a snapshot by `um-seed`, so everything runs against real data without touching the original. See [`docs/two-databases.md`](docs/two-databases.md). Building and running them is in [`docs/running.md`](docs/running.md).

## Dev

```
cargo build
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo test --workspace
cargo test -p um-clients --features golden-parity   # the 56k-case parse/rank corpus
```

Two captured corpora gate the risky ports, and both replay with no network. [`tests/fixtures/golden-parse-rank`](tests/fixtures/golden-parse-rank) covers release-name parsing and ranking, and [`tests/fixtures/indexer-adapters`](tests/fixtures/indexer-adapters) covers the native indexer adapters. When something in a parser looks arbitrary, capture first, then port.

## Author

Joseph Medeiros, [github.com/YourLocalDundee](https://github.com/YourLocalDundee)
