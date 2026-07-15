# unified-media-rs

Rust replacement for the [unified-media](https://github.com/YourLocalDundee/unified-media) (unified-frontend)
TypeScript stack, migrated as a strangler-fig — see
[`RUST_CONVERSION_PLAN.md`](https://github.com/YourLocalDundee/unified-media/blob/main/docs/incomplete/RUST_CONVERSION_PLAN.md)
in the TS repo for the full phase-by-phase plan. The TS app stays the system of record and keeps
running in production until each phase's Rust replacement passes parity, at which point the TS
code for that slice is deleted.

## Layout

```
crates/
  um-models      shared types, serde derives, DB row structs
  um-db          sqlx pool, queries, migrations
  um-config      env/config loading
  um-clients     qBittorrent, TMDB, OpenSubtitles, indexer HTTP clients
services/
  um-indexer     Phase 1 — indexer aggregation
  um-automation  Phase 2 — grab pipeline, TV arcs, reaper
  um-media       Phase 3 — transcode orchestration, playback, subtitles
  um-api         Phase 4 — everything else server-side
frontend/
  um-web         Phase 5 — Leptos app (placeholder until then)
  um-native      Phase 6 — Tauri 2 mobile shell (placeholder until then)
```

## Status

Phase 0 (groundwork) in progress. Workspace compiles, clippy is clean at `-D warnings`, rustfmt
checked. No service does anything real yet — `/health` and a stub `/metrics` only.

## Dev

```
cargo build
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo test --workspace
```
