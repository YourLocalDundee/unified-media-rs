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
  um-rank        release-name parsing, quality scoring, the grab decision chain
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

Phase 0 (groundwork) complete: sqlx baseline of the real schema, the OpenAPI spec of all 118
routes, and the `um-contract` parity runner.

Phase 1 (indexer service) is partly landed. `um-indexer` serves `/search` and `/indexers/status`
over the Torznab client, with per-indexer circuit breaking and Prometheus metrics. Phase 1.3 —
release-name parsing and ranking, the highest-risk logic port — is in `um-rank` and passes all
56,408 captured TS cases. Nothing calls `um-rank` from a service yet; that is 1.4/1.5, along with
the shadow-mode cutover.

The TS app remains the system of record.

## Dev

```
cargo build
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo test --workspace
cargo test -p um-clients --features golden-parity   # the 56k-case parse/rank corpus
```
