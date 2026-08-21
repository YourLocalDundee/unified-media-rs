# Where the conversion is, and what to do next

Written 2026-08-21. Start here after a break; everything below is current as of commit
`b6a7d43` in the TypeScript repo and `43657f0` here.

## State

**Phase 1 (indexer) is code-complete.** `um-indexer` serves `/search` and `/indexers/status` over
the Torznab client and all twenty native adapters, so it covers the same 24 indexers the TS does.
Release-name parsing and ranking are in `um-rank`; `/search?rank=quality` orders on them. The
service containerises and the shadow-mode seam exists on both sides.

**Phase 2 (automation) is code-complete.** All eight jobs the TypeScript scheduler runs are
registered and running: grab (every 5 minutes), import (every 2 minutes), upgrade-scan (every 6
hours on the hour), reaper (10 minutes), availability (30 minutes), import-lists (every 6 hours at
:20), collections (daily at 03:40), auto-delete (hourly). Registration is conditional — a job whose
dependency is not configured is simply not registered, with one warning logged at startup, so a
deployment that is missing a token still runs what it can: `UMT_URL` gates grab, import,
upgrade-scan, reaper and availability; `TMDB_ACCESS_TOKEN` gates import-lists and collections;
`MEDIA_ROOTS` gates auto-delete.

Grab and upgrade-scan search through um-indexer's `/search` via `IndexerService`, a small HTTP
client in `crates/um-clients/src/indexer/service.rs`. Searching stays in um-indexer rather than
being duplicated in um-automation, because um-indexer owns the fan-out across adapters, the
per-indexer timeouts, the circuit breaker and the rate limits. The client defaults to seeder order
and sends no `rank` parameter, so the Phase 1.5 shadow diff still compares like with like.
Upgrade-scan (`upgrade.rs`) reuses the grab loop's commit path, so there is one place a release is
handed to the download client. The duplicate-grab guard (`dedupe.rs`) runs at the top of the import
job, before anything is placed.

**The two sides run on separate databases now.** See [`two-databases.md`](two-databases.md). The TS
app keeps its own and never goes down; `um-seed` builds the Rust one from it.

## The two things that are actually blocked

Both need a deploy and real traffic, not more code:

1. **Phase 1.5 cutover** — deploy `um-indexer`, run a week of shadow mode, then flip and delete the
   TS indexer layer. Runbook: [`um-indexer-cutover.md`](um-indexer-cutover.md).
2. **Phase 2.6 cutover** — deploy `um-automation` and work through its three stages. Runbook:
   [`um-automation-cutover.md`](um-automation-cutover.md). Not the same shape as the indexer's,
   despite the phase number suggesting it: there is no shadow mode, because a grab is a write to
   the world and the two sides are on separate databases, so both schedulers running means both
   grab the same titles. The TS scheduler stops and the Rust one starts.

   Its one code prerequisite is done. `UM_AUTOMATION_MODE=rust` on the *app* container stands the
   TypeScript pipeline jobs down, so the flip and the rollback are compose edits. It spares the
   hourly maintenance tick — pruning `login_attempts`, `audit_log`, `sessions`,
   `pending_registrations` and abandoned guest users is the app's own housekeeping, is not ported,
   and would otherwise have stopped for good with nothing to notice but the tables growing.

The only piece of the TS automation layer still unported is Web Push. It needs VAPID signing and
the subscription table, and belongs with whichever phase takes the rest of the push stack. Discord
and ntfy notifications are already done.

After the two cutovers: Phase 3 (um-media), 4 (um-api), 5 (Leptos), 6 (Tauri), 7 (decommission).

## Phase 3 has started, on the half that needs nothing deployed

**3.1 is done.** `services/um-media/src/transcode.rs` picks the tier and builds the ffmpeg argument
vector; `codecs.rs` classifies what a browser can decode and picks the track it will actually play.
Both are pure, so all 28 tests are tables of codec combinations rather than fixtures on disk.

Two things to know before working on the rest of the phase:

* **There are four tiers, not the three the plan names.** `full_software` (libx264) was added
  after the plan was written, as the escape hatch for a missing render node or VAAPI artefacts.
  Tier C fails loudly rather than falling back on its own, because a silent fallback turns a
  misconfigured render node into a pegged CPU with nothing saying why.
* **The two browser-safe audio sets are different sets and must not be merged.** Direct play is
  the broader one; opus, flac and vorbis are in it and not in the HLS TS one. Merging them either
  forces HLS onto files that direct-play fine, or remuxes something the browser cannot decode. A
  test asserts on exactly those three codecs.

Next in the phase is 3.2, the ffmpeg process management: sessions owning their child handles, with
kill-on-drop so an orphaned transcode cannot outlive the session that started it.

## What the service reads

The environment decides where things are: `DB_PATH`, `UMT_URL` / `UMT_USERNAME` / `UMT_PASSWORD`,
`TMDB_ACCESS_TOKEN`, `MEDIA_ROOTS`, `DOWNLOADS_COMPLETE`, `UM_AUTOMATION_ADDR`, `UM_INDEXER_URL`
(defaults to `http://um-indexer:8081`). Two things come from elsewhere on purpose: the Trakt client
id is read from the `trakt_client_id` row in `app_settings`,
not the environment, because it is set from the admin page rather than a redeploy; and the
notification channels (`notify_discord_webhook`, `notify_ntfy_url`, `notify_on_available`) are read
fresh on every send, so flipping one in the admin page takes effect without restarting the
container.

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

# Containers, built from the workspace root (each Dockerfile explains why).
docker build -f services/um-indexer/Dockerfile -t um-indexer:1 .
docker build -f services/um-automation/Dockerfile -t um-automation:1 .
```

**Adding a sqlx query needs a database to check it against.** sqlx-cli is not in the image; the
recipe is at the top of `crates/um-db/src/queries/mod.rs`. In short: migrate a scratch database,
then build with `DATABASE_URL` and `SQLX_OFFLINE_DIR` set, and commit the new `.sqlx/*.json` files
that appear. Porting the rest of Phase 2 added enough new queries that this recipe now runs often —
worth keeping the scratch database around rather than rebuilding it each time.

**Two live tests are `#[ignore]`d** and need credentials from
`/home/joe/docker/unified-media/.env`: `um-clients/tests/umt_live.rs` (needs
`--network gluetun_default`) and `tmdb_live.rs`. Both are read-only and print counts, never titles.

## Things that will bite

* **FlareSolverr answers to `gluetun:8191`, not `flaresolverr:8191`** — it runs inside gluetun's
  network namespace. Same shape as the qBittorrent gotcha. This silently cost two adapters on the
  first capture run.
* **The um-indexer container must run as uid 1001.** It opens the database read-only, but attaching
  to a WAL database updates its `-shm`, so it needs write permission on the *directory*.
* **Never point tooling at the live database directly.** Snapshot it read-only first:
  `sqlite3 "file:/data/unified.db?mode=ro" ".backup /out/snap.db"` against the
  `unified-media_unified-db` volume.
* **Two adapters are broken at source, not by the port.** `solidtorrents` 5xxs intermittently, and
  Tokyo Toshokan returns 500 for "the matrix" while answering "one piece".
* **A refresh replaces TS-owned tables.** The automation now writes to several of them, so
  `um-seed` refuses to refresh a database it has already run against — `--force` overrides. See
  `two-databases.md`.
* **`MEDIA_ROOTS` and `DOWNLOADS_COMPLETE` have to be spelled exactly as the download client and the
  scanner see them.** Nothing checks that the three agree, so a mismatch does not error — the files
  land somewhere real but unwatched, and the item never leaves `grabbed`. The path contract is
  documented at the top of `services/um-automation/src/paths.rs`.
* **The duplicate guard and the importer both depend on `MEDIA_ROOTS`, in opposite directions.** The
  importer places files into it; the guard refuses to delete any torrent whose data is already
  inside it, because the importer's primary path moves the torrent into the library, so once placed
  the torrent's data *is* the library file. With `MEDIA_ROOTS` unset the guard resolves nothing at
  all rather than risk deleting something it cannot verify.
* **um-automation writes, unlike um-indexer.** The importer and auto-delete place and remove files
  in the library, on top of writing their own database, so uid 1001 has to own both the database
  directory and the library tree. A mismatch there does not fail at startup either — it fails the
  first time a job tries to place or remove a file.

## Discipline that has paid off

Both risky ports are gated by corpora captured from the running TypeScript, replayed with no
network: `tests/fixtures/golden-parse-rank` (56,408 cases) and `tests/fixtures/indexer-adapters`
(23 search types). Between them they caught a size parser reading a hex hash as a size, a malformed
`..GB` that had to stay malformed, and a pragma call that was quietly reading the wrong schema.
When something looks arbitrary in a parser, capture first, then port.

The same split carried through every Phase 2 job: a pure decision function plus a thin IO wrapper
around it — `reap::plan`, `upgrade::plan`, the matching inside `import::run`, `auto_delete`'s
`MediaRoots::is_prunable`, `dedupe::pick_winner` (its ranking is pure and unit-tested, including the
tie-break that makes the same input always resolve the same way). It is what let the conservative
rules survive the port without a database or a client to check them against: never reap a torrent
that is still making progress, never delete an old file before its replacement exists, never touch
library the user already had.
