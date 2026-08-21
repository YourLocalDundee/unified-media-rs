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
  um-clients     indexer, UMT download, TMDB and OpenSubtitles HTTP clients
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

Resuming after a break: [`docs/RESUME.md`](docs/RESUME.md).

## Status

Phase 0 (groundwork) complete: sqlx baseline of the real schema, the OpenAPI spec of all 118
routes, and the `um-contract` parity runner.

Phase 1 (indexer service) is code-complete and waiting on its cutover. `um-indexer` serves
`/search` and `/indexers/status` with per-indexer circuit breaking and Prometheus metrics, over
both the generic Torznab client and all twenty native adapters, so it covers the same 24 indexers
the TypeScript does. Release-name parsing and ranking (1.3) are in `um-rank` and pass all 56,408
captured TS cases; `/search?rank=quality` orders on them (1.4). The service containerises and the
shadow-mode seam exists on both sides — see
[`docs/um-indexer-cutover.md`](docs/um-indexer-cutover.md).

What is left in Phase 1.5 is the part that cannot be written: deploying the container and watching
a week of real shadow traffic before flipping and deleting the TypeScript indexer layer.

Phase 2 (automation) is code-complete. All eight jobs the TypeScript scheduler runs — grab,
import, upgrade-scan, reaper, availability, import-lists, collections, auto-delete — are ported,
registered and running in `um-automation`. Registration is conditional on the environment, so a
partial deployment runs what it can rather than failing every tick on what it is missing. grab and
upgrade-scan search through um-indexer over HTTP rather than duplicating its fan-out. The service
containerises and exposes a `/health` endpoint reporting what each job last did; Web Push is the
one piece of the TS automation layer not yet ported. What is left is the cutover itself — see
[`docs/um-automation-cutover.md`](docs/um-automation-cutover.md).

The Rust services run on **their own database**, built from the TS app's by `um-seed` — the TS app
keeps its own and never goes down. See [`docs/two-databases.md`](docs/two-databases.md) for what
that unblocked and what it costs.

The TS app remains the system of record.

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
indexer adapters.
