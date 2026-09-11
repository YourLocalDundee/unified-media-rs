# Where the rewrite is, and what to do next

Start here after a break. Current as of the um-api public read surface.

**The tree is clean and everything below is committed.** The host is reachable two ways that are
not equivalent — `ssh joe@10.10.10.10` writes as the repo's owner, the Tailscale route only admits
`root`. [`CONTINUE.md`](CONTINUE.md) has both routes and the traps that have already cost time.
Read that first if you are picking this up cold.

Check `git log` and `git status` before believing any of this anyway. A session here tends to end
when it is cut off, so these notes have historically been written before the last commits rather
than after.

This repo is a Rust clone of unified-media — see [`PLAN.md`](PLAN.md). **Nothing here has to go
live.** The TypeScript app keeps running as it is; it is the reference for behaviour, not something
this is queued to replace. There is no cutover to plan and nothing is blocked on a deployment.

## What is done

**The indexer, the automation and the media service are all complete**, and all three build,
containerise and run against a seeded copy of the real database. Where any of them deliberately
behaves differently from the TypeScript, [`PLAN.md`](PLAN.md) lists it and says why.

* **`um-indexer`** serves `/search` and `/indexers/status` across the same 24 indexers the
  TypeScript covers — one generic Torznab client plus twenty native adapters — with per-indexer
  timeouts, a circuit breaker and rate limits. Results come back **ranked by quality**, from
  `um-rank`, rather than by seeder count.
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

## What is next

**`um-api`** — everything else server-side. Auth, library and metadata endpoints, watch state, the
request and grab-confirmation flow, availability badges, the Downloads page, WebSocket party play,
deep-health. `contracts/openapi.yaml` describes all 141 operations and `tools/um-contract` checks
an implementation against it, which is the accept gate per route group.

**Do auth first in that area.** `um-media` serves without checking anything — no session, no
header, nothing — which is fine while it only listens on the compose network and is the reason it
should stay there until this is done.

The model to build toward, the full route matrix, and the two decisions already taken (gated
routes answer 401/403 rather than redirecting; auth lives in a shared crate rather than only in
`um-api`) are in [`auth-model.md`](auth-model.md). **Read that before writing a handler** — the
default is optional-session, and building gate-by-default reproduces the wall the reference
deliberately removed.

Where that area stands:

* **Contract auth matrix — done.** `contracts/openapi.yaml` now records what the reference
  actually does: 24 public, 2 optional-session, 40 user, 75 admin, and the admin-network gate
  that was documented nowhere. The contract and the reference agree operation-for-operation,
  141 on each side.
* **Auth core — done.** `crates/um-auth` holds the whole of it: the password policy, the session
  lifecycle, the cookie, client-IP attribution, the admin-network gate, origin checking, the rate
  limiter, and the three extractors. `services/um-api` serves `login`, `logout` and `me` on it.
* **Public read surface — done** (`20e8207`). Ten operations, all public:
  `media/items` (three queries behind one route), `media/items/{id}`, `media/items/{id}/similar`,
  `media/filters`, `search`, and all five of `tmdb/*`. `um-clients::tmdb` grew `browse` (the
  paginated feeds) and `detail` (the projections the detail pages render). Four claims in the
  contract turned out to be wrong when measured against the running app and are now corrected —
  including `MediaItem.genres`, which is JSON text rather than an array.
* **Account surface — done.** `profile/*`, sessions list and revoke, change/forgot/reset
  password, `auth/history`. The first group that needed a session on a write.
* **Watch state — done.** `media/progress` and `media/resume`.
* **Downloads and party play — done.** The qbit proxy, and the durable half of watch parties —
  who is in a party and what happens when one of them leaves. The realtime socket the reference
  runs on :3002 is not part of this service.
* **Requests — done** (`ee70a07`). `/api/requests` and `/api/requests/{id}`: list, read, create,
  delete. The first group whose behaviour turns on the caller's *role* rather than only on having
  one. The approval gate is the part worth re-reading before touching it — retention and method
  are independent, and only quick + auto-pick skips the admin queue. Delete cascades by value to
  `monitored_items` (there is no foreign key — they share only a `tmdb_id` and a type), guarded so
  the shared rows go only when it was the last request for the title.

  Two supporting changes came with it. `writes::monitored_items::create` now carries the scope,
  language and audio fields, without which an approved request queues an item that searches the
  whole series in any language. And `AppState` has an optional download client, on the same terms
  as TMDB.

* **Next: grab confirmation** — `grab/*`, `jobs/{id}`, `automation/profiles`, `quality-profiles`.
  Thirteen route files and 17 operations, all of the lane except the four requests routes. The
  request approve/decline/grab/progress routes belong with them rather than with the CRUD above,
  because they are what actually drives a grab.

  Two things to know before starting. `/api/quality-profiles/[id]` does its auth in a
  **module-scope helper** above its handlers — the only file in the reference that does — so a
  per-handler scan reports it as ungated. `contracts/openapi.yaml` already describes that route
  correctly, including the row-dependent rule (a shared profile needs admin, a user-owned one
  needs its owner) and the 404 that lands *before* any auth check; `x-auth-level: user` on the
  PATCH and DELETE is the floor, not the whole rule, so read the description rather than the tag.
  And every new gated route belongs in `services/um-api/tests/refusal_ordering.rs`; that table is
  what stops the origin-before-session ordering from being got wrong a seventh time.

  `tryAutoApprove`'s fire-and-forget TMDB alt-title prefetch is deliberately unported — it is
  enrichment for a later search, and it belongs with the grab routes that consume it.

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

**Pointing the contract harness at the running TypeScript app** takes two things that are not
obvious and cost an afternoon to rediscover:

```bash
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs build --offline -p um-contract --bin um-contract

docker run --rm --user "$(id -u):$(id -g)" \
  --network unified-media_default \
  -v /home/joe/unified-media-rs:/w -w /w um-rust:1 \
  ./target/debug/um-contract run \
    --manifest tools/um-contract/manifests/unified-media.toml \
    --base-url http://unified-frontend:3001/unified
```

`--network` is required because Docker isolates user-defined bridge networks from each other, so
the cargo container cannot reach the app's — and the host's `127.0.0.1:3001` publish is not the
cargo container's loopback either. The `/unified` suffix is the app's `basePath`; `um-contract`
now carries a base URL's path through to every case, so this no longer needs a `--rewrite`.

Without credentials the user and admin tiers skip rather than fail, so an anonymous run is a
useful smoke test on its own: 7 pass, 18 skip. Set `UMC_USER_USERNAME` / `UMC_USER_PASSWORD` and
`UMC_ADMIN_USERNAME` / `UMC_ADMIN_PASSWORD` to run the rest.

984 tests pass, plus the corpus. Building and running the services is in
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
