# Where the rewrite is, and what to do next

Start here after a break. Current as of the frontend (2026-11-28).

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

**The whole server side is done: all 141 operations in `contracts/openapi.yaml` are served**
(as of 2026-11-28). Count it with the script below rather than trusting this line.

* **`um-indexer`** — `/search`, `/indexers/status`, `/compare`, and `/test` (one indexer's health
  check, recording nothing; um-api writes the result back).
* **`um-automation`** — the eight jobs, plus `library-scan` (every 15 minutes, standing in for the
  reference's file watcher) and `media-enrich` (04:00). Its notification sink now also sends Web
  Push to whoever asked.
* **`um-media`** — transcode tiers, HLS, probing, subtitle extraction and the three subtitle passes.
* **`um-api`** — everything else. The groups added on 2026-11-28: the library routes, subtitles
  admin, indexer settings, the automation admin pages, playback and health (direct play with byte
  ranges here; HLS and subtitle tracks passed through to um-media at `UM_MEDIA_URL`), manual torrent
  search and the Torznab fan-out, the player's subtitle search and grab, Web Push, and the media
  scan.
* **`crates/um-library`** (new) — the filename parser, scanner and TMDB enricher. Replayed against
  a dump of the running app's rows, it gives the same id, type, series, season and episode for all
  946 rows it would have created (`crates/um-library/tests/scan.rs`, ignored by default, needs
  `LIBRARY_DUMP`).
* **Web Push** (`um_clients::webpush`) — RFC 8291 encryption and RFC 8292 VAPID on `ring`; a test
  decrypts what is sent the way a browser would.

**Checked on real data, 2026-11-28:** um-api run against a seeded copy of the live database served
health, the library lists, filters, search, and a byte-range stream of a real episode; the contract
harness passed every anonymous case except the two deliberate 401-instead-of-307 departures.

Counting what is served (prints anything missing):

```bash
python3 tools/served.py
```

## The frontend (done, 2026-11-28)

**`frontend/um-web` serves every page of the reference's `app/src/app`**: browse and detail,
search, requests, downloads (live torrent list, detail panel, the full torrent settings), history,
the dashboard, account and settings, every `/admin` page (users, collections, subtitles, quality
profiles, indexers, automation and the request bridge), and the player at `/watch/{id}` and
`/play/{id}` with its tools panel and watch party. hls.js is served from
`frontend/um-web/public/vendor/hls.min.js` (1.6.16, the version the old app shipped, with its
licence beside it) and loaded the first time a stream needs it.

Server routes the frontend needed that are not in the contract, because the reference did these
inside its server-rendered pages rather than over HTTP:

* `GET /api/auth/profile`, `GET /api/admin/overview` (the settings profile page and admin home).
* `GET /api/media/items/{id}/playback` — what the player starts from: streams, quality ladder,
  subtitle tracks, resume position. um-api adds the viewer's position to um-media's
  `GET /playback/{id}` (`services/um-media/src/playback.rs`).
* `GET /api/party/ws` — the watch-party socket (`services/um-api/src/party_ws.rs`), the port of
  the reference's separate server on :3002. `tests/party_socket.rs` drives two members through it.

Fixed on the way, each written up where it lives:

* `um-media` had dropped the old app's `-hls_playlist_type event`, so hls.js treated every
  transcode as a live stream and started at its live edge (minutes into the episode).
* `um-media`'s image installed ffmpeg without the Intel VA-API driver, so the VAAPI tier failed on
  the first file that needed a re-encode.
* The player: the preferred-audio switch at start-up overrode the resume position; leaving before
  playing reported 0:00 over the saved position; a quality ceiling started on the lowest rung.

**Checking the frontend by hand** uses three smoke containers on minime, all running the debug
binaries from `target/debug` against `/home/joe/unified-media-work/smoke.db` (a copy, never the
live database): `um-web-smoke` (port 3070, `UM_WEB_PROXY_API=1`, which also passes WebSockets
through), `um-api-smoke` (needs `NEXT_PUBLIC_APP_URL=http://10.10.10.10:3070` or every write is a
403, `UM_MEDIA_URL=http://um-media-smoke:8083`, and the `gluetun_default` network for the torrent
client), and `um-media-smoke` (image `um-media-smoke:1` = the build image plus ffmpeg and
`intel-media-va-driver`, with `--device /dev/dri` and the render group).

**Watch the disk.** `target/` grows fast here: the frontend builds twice (server and wasm) and the
gates rebuild with other feature sets, and on 2026-11-28 it reached 149 GB and filled minime's root
filesystem (everything on the host shares it). `target/debug/build` and `target/debug/incremental`
were 145 GB of that and are only cache. The gates write them as root, so clear them from a
container: `docker run --rm -v /home/joe/unified-media/target:/t unified-media-build:1 sh -c "rm -rf /t/debug/incremental /t/debug/build"`.
Check `df -h /` before a long build.

## What is next

**It is the live app** since 2026-11-29 ([`CUTOVER.md`](CUTOVER.md) is what was done, and the way
back). The old app is stopped, not removed.

**The native app** (`frontend/um-native`): the Android phone/TV shell is built and emulator-tested;
see its README. It has not been installed on a real TV yet. The old Android Auto module
(`native/android/car`) is ported to `gen/android/car` in it and emulator-tested, but not yet tried
in a car; um-media does not serve the height-capped streams it asks for, so it plays full-size ones.
The Android SDK, NDK 30, the Rust Android targets and Java 21 are on the Windows PC (potHole uses
them); Tauri is not, and its crates and Gradle dependencies are a download to agree first.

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
