# Where the rewrite is, and what to do next

Start here after a break. Current as of the um-api public read surface.

**The tree is clean and everything below is committed.** The host is reachable two ways that are
not equivalent — `ssh joe@10.10.10.10` writes as the repo's owner, the Tailscale route only admits
`root`. [`CONTINUE.md`](CONTINUE.md) has both routes and the traps that have already cost time.
Read that first if you are picking this up cold.

Check `git log` and `git status` before believing any of this anyway. A session here tends to end
when it is cut off, so these notes have historically been written before the last commits rather
than after.

This repo is the rewritten unified-media — see [`PLAN.md`](PLAN.md). **Nothing here has to go
live.** The old app keeps running as it is; it is the reference for behaviour, not something
this is queued to replace. There is no cutover to plan and nothing is blocked on a deployment.

## What is done

**The indexer, the automation and the media service are all complete**, and all three build,
containerise and run against a seeded copy of the real database. Where any of them deliberately
behaves differently from the old app, [`PLAN.md`](PLAN.md) lists it and says why.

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
* **The requests lane — done.** All 21 operations: `requests/*`, `grab/*`, `jobs/{id}`,
  `automation/profiles` and `quality-profiles`. Five things in it are worth knowing before
  touching any of them.

  **The approval gate.** Retention and method are independent, and only quick + auto-pick skips
  the admin queue. An interactive pick is queued at either retention, because the shortcut that
  used to grab it immediately also skipped the slot accounting.

  **Only a pending request can be approved.** Re-approving an `available` quick request resets
  its status, which frees it from the auto-delete sweep, and the user's 48-hour slot never comes
  back. Re-grabbing something already approved is `POST /api/requests/{id}/grab`, which is open
  to any status on purpose.

  **`quality-profiles/{id}` checks the row before the caller.** Origin, then a 404 for an unknown
  id *before any auth check*, then admin for a shared profile or the owner for an owned one. The
  contract describes this fully; `x-auth-level` on it is the floor, not the rule.

  **`grab/confirm` is the only route here a non-admin can reach the download client through.**
  Four guards, in order: origin-then-session, 20/hour, ownership of a request for the title, and
  one-release-per-item. The release is re-scored against a fresh search rather than trusted from
  the body.

  **A TV grab's search depends on its scope** — see below.

* **The pack searches were missing, and are not any more.** The reference dispatches a TV grab to
  three search shapes, and this port implemented one until 2026-09-11. An arc (`scope_label` plus
  `scope_episodes`) runs two queries and keeps releases naming an overlapping range; a
  single-season scope runs one and keeps releases naming the season but not one episode;
  everything else takes the general path. The tell was `scope_label`: stored, read, carried
  through six files, and branched on nowhere.

  The narrowing lives in `um-rank` beside `filter_by_scope`, under the same JavaScript-regex
  parity rules — three of its assertions need `captures_asserted`, and the bare-number fallback's
  `(?![0-9a-fA-F])` is load-bearing, because release names carry a CRC32 tail. The pack paths
  gate less than the general one, which is the reference's shape and is reproduced rather than
  tightened.

* **`um-grab` is where the pipeline lives now.** The decision, the search, the pack dispatch and
  the commit, so the grab job and the API's confirmation routes cannot drift. `um-automation`
  keeps only what is job-shaped: the claim, the retry, the per-item error handling.

**Next: the Leptos frontend** — step 5, and the first thing in the plan that is not server-side.
`um-api` still has route groups outside this lane (the admin surface, media scan, subtitles,
deep-health among them); `contracts/openapi.yaml` is the list, and `tools/um-contract` is the
accept gate per group.

After that: the Leptos frontend, then Tauri for the native apps.

## How to work in this repo

**There is no cargo, rustc, node or npm on this host.** Everything runs in a container.

```bash
# Build and test. Always --offline; the cargo home is a mounted volume.
/home/joe/unified-media-work/cargo.sh /home/joe/unified-media test --offline --workspace
/home/joe/unified-media-work/cargo.sh /home/joe/unified-media clippy --offline --all-targets --all-features -- -D warnings
/home/joe/unified-media-work/cargo.sh /home/joe/unified-media fmt --all

# The 56k-case parse/rank corpus, which CI always runs.
/home/joe/unified-media-work/cargo.sh /home/joe/unified-media test --offline -p um-clients --features golden-parity

# TypeScript, in the other repo.
docker run --rm -u $(id -u):$(id -g) -v /home/joe/unified-media-legacy/app:/app -w /app \
  node:24-slim node_modules/.bin/vitest run
```

**Pointing the contract harness at the running old app** takes two things that are not
obvious and cost an afternoon to rediscover:

```bash
/home/joe/unified-media-work/cargo.sh /home/joe/unified-media build --offline -p um-contract --bin um-contract

docker run --rm --user "$(id -u):$(id -g)" \
  --network unified-media_default \
  -v /home/joe/unified-media:/w -w /w unified-media-build:1 \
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

1083 tests pass, plus the corpus. Building and running the services is in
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
