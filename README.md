# unified-media

The unified-media app, rewritten from the ground up. The earlier version
([github.com/YourLocalDundee/unified-media](https://github.com/YourLocalDundee/unified-media), on
the host at `/home/joe/unified-media-legacy`) keeps running as it is, and is the
reference for what the behaviour should be rather than something this is queued to replace. Nothing
here has to go live.

The plan is [`docs/PLAN.md`](docs/PLAN.md);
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

**The server side is complete: all 141 contract operations are served**, across um-indexer,
um-automation, um-media and um-api, with Web Push and the library scanner included. Next is the
Leptos frontend, then Tauri for the native apps. Details and how to check: [`docs/RESUME.md`](docs/RESUME.md).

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
