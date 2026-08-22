# Where the rewrite is, and what to do next

Start here after a break. Current as of commit `1e90528`.

This repo is a Rust clone of unified-media — see [`PLAN.md`](PLAN.md). **Nothing here has to go
live.** The TypeScript app keeps running as it is; it is the reference for behaviour, not something
this is queued to replace. There is no cutover to plan and nothing is blocked on a deployment.

## What is done

**The indexer, the automation and the media service are all complete**, and all three build,
containerise and run against a seeded copy of the real database.

* **`um-indexer`** serves `/search` and `/indexers/status` across the same 24 indexers the
  TypeScript covers — one generic Torznab client plus twenty native adapters — with per-indexer
  timeouts, a circuit breaker and rate limits. Release-name parsing and ranking are in `um-rank`.
* **`um-automation`** runs all eight background jobs: grab (5m), import (2m), upgrade-scan (6h),
  reaper (10m), availability (30m), import-lists (6h at :20), collections (03:40), auto-delete
  (hourly). Registration is conditional, so a job whose dependency is unset is skipped with one
  warning rather than failing every tick. It searches through um-indexer's `/search` over HTTP
  rather than duplicating the fan-out.
* **`um-media`** decides the transcode tier, runs ffmpeg, serves HLS, probes files, extracts
  embedded subtitles to WebVTT, and runs the three subtitle passes (recheck Sunday 02:30, scan
  03:00, download 03:30 — in that order on purpose).
* **`crates/um-jobs`** is the shared job runner both services schedule on.

**Unported:** Web Push, which needs VAPID signing and the subscription table.

## One thing to decide before moving on

`um-indexer` still imitates the TypeScript where it does not have to. `/search` orders by seeder
count by default and quality ranking is opt-in behind `?rank=quality`; title-collapsing is opt-in
too; the `{ results, count }` envelope and the 400 message are copies of the TS route's. All of it
was so a shadow diff would show identical bytes, and there is no shadow diff.

**Grabs are not affected** — `um-automation::decide` scores candidates through `um-rank` itself and
nothing truncates the list — so this is about `um-indexer`'s own API handing every other caller the
worse default. See the section in [`PLAN.md`](PLAN.md) for what changing it involves.

## What is next

**`um-api`** — everything else server-side. Auth, library and metadata endpoints, watch state, the
request and grab-confirmation flow, availability badges, the Downloads page, WebSocket party play,
deep-health. `contracts/openapi.yaml` describes all 118 routes and `tools/um-contract` checks an
implementation against it, which is the accept gate per route group.

**Do auth first in that area.** `um-media` serves without checking anything — no session, no
header, nothing — which is fine while it only listens on the compose network and is the reason it
should stay there until this is done.

After that: the Leptos frontend, then Tauri for the native apps.

## How to work in this repo

**There is no cargo, rustc, node or npm on this host.** Everything runs in a container.

```bash
# Rust. Always --offline; the cargo home is a mounted volume.
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs test --offline --workspace
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs clippy --offline --all-targets --all-features -- -D warnings
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs fmt --all

# The 56k-case parse/rank corpus, which CI always runs.
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs test --offline -p um-clients --features golden-parity

# TypeScript, in the other repo.
docker run --rm -u $(id -u):$(id -g) -v /home/joe/unified-media/app:/app -w /app \
  node:24-slim node_modules/.bin/vitest run
```

643 tests pass, plus the corpus. Building and running the services is in
[`running.md`](running.md); the database is in [`two-databases.md`](two-databases.md).

**Adding a sqlx query needs a database to check it against.** sqlx-cli is not in the image; the
recipe is at the top of `crates/um-db/src/queries/mod.rs`. In short: migrate a scratch database,
then build with `DATABASE_URL` and `SQLX_OFFLINE_DIR` set, and commit the new `.sqlx/*.json` files
that appear. Keep the scratch database around — this runs often now.

**Adding a crate means editing all three Dockerfiles.** Each enumerates every crate's `Cargo.toml`
for its dependency-cache layer, so a new one has to be added to each or the layer breaks.

**Two live tests are `#[ignore]`d** and need credentials from
`/home/joe/docker/unified-media/.env`: `um-clients/tests/{umt_live,tmdb_live,opensubtitles_live}.rs`.
UMT needs `--network gluetun_default`. All three are read-only, print counts rather than titles, and
the OpenSubtitles one never downloads, because that would spend quota the running app needs.

## Discipline that has paid off

Both risky ports are gated by corpora captured from the running TypeScript and replayed with no
network: `tests/fixtures/golden-parse-rank` (56,408 cases) and `tests/fixtures/indexer-adapters`
(23 search types). Between them they caught a size parser reading a hex hash as a size, a malformed
`..GB` that had to stay malformed, and a pragma call quietly reading the wrong schema. When
something looks arbitrary in a parser, capture first, then port.

The same split carried through every job and every playback decision: a pure function plus a thin
I/O wrapper — `reap::plan`, `upgrade::plan`, `dedupe::pick_winner`, `plan_eviction`, `choose_tier`,
`plan_episode_search`, `classify_download`. It is what let the conservative rules survive without a
database or a client to check them against: never reap a torrent still making progress, never delete
an old file before its replacement exists, never touch library the user already had.

Keep `tests/fixtures/indexer-adapters/capture/`. It is the only remaining description of what some
of the old implementation did, and re-capturing gets harder the further the two drift.
