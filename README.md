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

Phase 1 (indexer service) is landed up to the cutover. `um-indexer` serves `/search` and
`/indexers/status` over the Torznab client, with per-indexer circuit breaking and Prometheus
metrics. Release-name parsing and ranking (1.3) are in `um-rank` and pass all 56,408 captured TS
cases; `/search?rank=quality` orders on them (1.4). The service containerises and the shadow-mode
seam exists on both sides — see [`docs/um-indexer-cutover.md`](docs/um-indexer-cutover.md).

Phase 1.5 is blocked on the native indexer adapters. Only 1 of the 24 enabled indexers is
`search_type='torznab'`; the other 23 are native adapters that have not been ported, so a Rust scan
today covers one of them. The shadow diff runs and is useful, but "delete the TS indexer layer"
cannot happen until those land.

The TS app remains the system of record.

## Dev

```
cargo build
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo test --workspace
cargo test -p um-clients --features golden-parity   # the 56k-case parse/rank corpus
```
