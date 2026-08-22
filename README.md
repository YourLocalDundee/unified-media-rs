# unified-media-rs

A Rust implementation of [unified-media](https://github.com/YourLocalDundee/unified-media) — a clone
of that app, rewritten. It stands on its own: the TypeScript app keeps running as it is, and is the
reference for what the behaviour should be rather than something this is queued to replace. Nothing
here has to go live.

The reason is that I wanted to write it in Rust. The plan is [`docs/PLAN.md`](docs/PLAN.md);
resuming after a break, start at [`docs/RESUME.md`](docs/RESUME.md).

## Layout

```
crates/
  um-models      shared types, serde derives, DB row structs
  um-db          sqlx pool, queries, migrations
  um-jobs        the shared job runner: schedules, run history, /health
  um-config      env/config loading
  um-clients     indexer, UMT download, TMDB and OpenSubtitles HTTP clients
  um-rank        release-name parsing, quality scoring, the grab decision chain
services/
  um-indexer     indexer aggregation across 24 indexers
  um-automation  grab pipeline, TV arcs, reaper, the eight background jobs
  um-media       transcode orchestration, HLS serving, subtitles
  um-api         everything else server-side (next)
frontend/
  um-web         Leptos app (placeholder)
  um-native      Tauri 2 mobile shell (placeholder)
```

## Status

**The indexer, the automation and the media service are all complete.** All three build,
containerise, and run against a seeded copy of the real database.

- **`um-indexer`** covers the same 24 indexers the TypeScript does — one generic Torznab client plus
  twenty native adapters — with per-indexer timeouts, circuit breaking and Prometheus metrics.
  Results are ranked by quality rather than seeder count, from `um-rank`, which passes all 56,408
  captured cases.
- **`um-automation`** runs all eight background jobs: grab, import, upgrade-scan, reaper,
  availability, import-lists, collections, auto-delete. Registration is conditional on the
  environment, so a partial configuration runs what it can instead of failing every tick.
- **`um-media`** picks the transcode tier, runs ffmpeg with kill-on-drop sessions, serves HLS with
  the path-traversal class designed out rather than blocked, and handles subtitles — embedded
  extraction to WebVTT, OpenSubtitles, and the scan/download/recheck passes.

Web Push is the one piece not ported; it needs VAPID signing and the subscription table.

Next is **`um-api`**: auth first, then the rest of the server-side surface against
`contracts/openapi.yaml`, which describes all 118 routes.

The services run on **their own database**, built from a snapshot by `um-seed` so everything runs
against real data without touching the original — see
[`docs/two-databases.md`](docs/two-databases.md). Building and running them is in
[`docs/running.md`](docs/running.md).

## Dev

```
cargo build
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo test --workspace
cargo test -p um-clients --features golden-parity   # the 56k-case parse/rank corpus
```

Two captured corpora gate the risky ports, both replayed with no network:
[`tests/fixtures/golden-parse-rank`](tests/fixtures/golden-parse-rank) for release-name parsing and
ranking, and [`tests/fixtures/indexer-adapters`](tests/fixtures/indexer-adapters) for the native
indexer adapters. When something in a parser looks arbitrary, capture first, then port.
