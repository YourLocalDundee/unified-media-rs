# Deploying um-automation and cutting over (Phase 2.6)

There is no shadow mode for this the way there is for the indexer. A shadowed search is a read —
run both sides and diff the answers, and the loser costs nothing. A grab is a write to the world:
it adds a torrent, spends disk, and writes a history row. The TypeScript and Rust automation now
run on separate databases (see [`docs/two-databases.md`](two-databases.md)), so each has its own
view of what is still `wanted`, and running both schedulers means both grab the same titles. The
claim that prevents a double grab — `wanted` to `grabbing` in one statement — is per database and
cannot see across. So this is a switch, not an overlap: the TypeScript scheduler stops and the
Rust one starts.

## Prerequisites

1. **um-indexer must already be deployed.** The grab loop and the upgrade scan search through it
   over `UM_INDEXER_URL` (default `http://um-indexer:8081`). It does not need to be flipped to
   `primary` for the TS app first — that cutover and this one are independent — but the container
   has to be running and reachable, or every grab tick fails its search.
2. **The TypeScript scheduler has an off switch.** Setting `UM_AUTOMATION_MODE=rust` on the *app*
   container stands its eight pipeline jobs down, so the flip and the rollback are both a compose
   edit rather than a code change. Any other value keeps them running, including a typo and the
   unset default.

   It stands down the pipeline and nothing else. The TS hourly tick was doing two unrelated jobs:
   auto-delete, which is ported, and pruning `login_attempts`, `audit_log`, `sessions`,
   `pending_registrations` and abandoned guest users, which is not and will not be until a much
   later phase. That prune keeps running hourly in both modes. Nothing in um-automation touches
   those tables, so if it ever stops, the only symptom is tables that grow.

## Build

```bash
docker build -f services/um-automation/Dockerfile -t um-automation:1 .
```

From the workspace root, same reason as um-indexer: cargo needs the root manifest, the lockfile
and every path dependency. No database is needed to build — the sqlx macros check queries against
the committed offline data in `.sqlx`.

## Compose

```yaml
  um-automation:
    image: um-automation:1
    container_name: um-automation
    restart: unless-stopped
    user: "1001"
    environment:
      - DB_PATH=/data/unified-rs.db
      - RUST_LOG=info
      - UM_INDEXER_URL=http://um-indexer:8081
      # Stage 1 — import-lists and collections only:
      - TMDB_ACCESS_TOKEN=${TMDB_ACCESS_TOKEN}
      # Stage 2 — adds grab, import, upgrade-scan, reaper, availability:
      # - UMT_URL=http://gluetun:8080
      # - UMT_USERNAME=${UMT_USERNAME}
      # - UMT_PASSWORD=${UMT_PASSWORD}
      # Stage 3 — adds placing, deduping, auto-delete:
      # - MEDIA_ROOTS=/srv/media/movies:/srv/media/tv
      # - DOWNLOADS_COMPLETE=/srv/media/downloads/complete
    volumes:
      - unified-rs-db:/data
      - /srv/media:/srv/media
      - /srv/media/downloads/complete:/srv/media/downloads/complete
    mem_limit: 256m
    networks:
      - default
      - gluetun_default
```

No `ports:` — nothing outside the compose network calls it.

## Not obvious

* **UMT lives inside gluetun's network namespace.** `UMT_URL` is `http://gluetun:8080`, not
  `qbittorrent:8080`, and um-automation has to join `gluetun_default` to resolve it — the same
  shape as the FlareSolverr gotcha, where that service also answers to `gluetun:8191` rather than
  its own name.
* **This service writes, unlike um-indexer.** uid 1001 has to own the Rust database directory, the
  library tree, and the completed-downloads tree. A mismatch does not fail at startup; it fails the
  first time a job places or removes a file.
* **`MEDIA_ROOTS` and `DOWNLOADS_COMPLETE` must be spelled exactly as the download client and the
  scanner see them.** Nothing checks that the three agree, and a mismatch does not error — the
  files land somewhere real but unwatched, and the item never leaves `grabbed`. The path contract
  is at the top of `services/um-automation/src/paths.rs`.

## Cutover: the staged rollout

Registration is conditional on which environment variables are set, and that falls out into a
natural order — least destructive first, each stage held long enough to read its logs before the
next one is added. This is the actual cutover procedure, not a warm-up for it.

### Stage 1 — additive only

Set `TMDB_ACCESS_TOKEN` and leave `UMT_URL` and `MEDIA_ROOTS` unset. Only import-lists and
collections register. They add monitored items and touch nothing else, so the worst case is an
item appearing that nobody asked for, and the ledgers stop it being added twice. Nothing grabs,
nothing is placed, nothing is deleted.

### Stage 2 — grabbing

Add `UMT_URL` and its credentials. grab, import, upgrade-scan, reaper and availability register.

**Set `UM_AUTOMATION_MODE=rust` on the app container and recreate it first.** Both sides grab the
same titles otherwise: they are on separate databases, so each has its own view of what is still
`wanted`, and the `wanted`-to-`grabbing` claim that prevents a double grab is per database and
cannot see across. Confirm the app logged `[automation] UM_AUTOMATION_MODE=rust` at startup
before adding `UMT_URL` here — the two changes are separate container recreations, and doing them
in one step leaves no moment to check.

The importer refuses to place anything while `MEDIA_ROOTS` is unset — it logs and leaves the item
at `grabbed` rather than inventing a path — so downloads accumulate in the client and are placed
once stage 3 begins. That is deliberate: it separates "is the Rust side picking the right
releases" from "is it putting them in the right place".

### Stage 3 — placing and reclaiming

Add `MEDIA_ROOTS` and `DOWNLOADS_COMPLETE`. The importer starts placing, the duplicate guard starts
resolving, and auto-delete starts reclaiming quick-request slots. Auto-delete is the only job that
removes a user's media, so this is the stage to watch closely for a full day before leaving it
alone.

## What to watch

`/health` returns the last run of every job — name, when it started, how long it took, the
outcome (`ok` / `failed` / `overlapped`) and the count. The same runs are appended to `job_runs`,
so the history survives a restart, which is usually what you want to inspect after something went
wrong overnight. An `overlapped` outcome means a tick arrived while the previous one was still
running.

The image carries no curl or wget — the same reason um-indexer's does not — so read it from a
throwaway container on the same network:

```bash
docker run --rm --network unified-media_default curlimages/curl \
  -s http://um-automation:8082/health | jq .
```

The container's own healthcheck is the binary probing itself, which answers "is it serving" and
nothing more:

```bash
docker exec um-automation /usr/local/bin/um-automation --health-check && echo serving
```

## Rolling back

Stopping um-automation and unsetting `UM_AUTOMATION_MODE` on the app restores the old behaviour,
but the two sides are on separate databases, so this is not symmetric. Grabs the Rust side made
are recorded only in the Rust database. After a rollback the TS app still believes those items are
`wanted` and will grab them again, while the torrents the Rust side added sit in the download
client with no TS-side record.

Before rolling back, check what the Rust side grabbed — `grab_history` in the Rust database — and
either let those downloads finish and import by hand, or remove them from the client. The longer
stage 2 has run, the more there is to reconcile, which is a reason to keep it short rather than to
skip it.

If a rollback ends in re-seeding the Rust database, note that `um-seed` refuses to refresh it once
the automation has run against it — `--force` overrides. That refusal is deliberate; see
[`docs/two-databases.md`](two-databases.md).

## Deleting the TypeScript layer

Once a week of quiet: remove `app/src/lib/automation/` and the scheduler call in
`src/instrumentation.ts`. That is the Phase 2 exit criterion.

Two things in that directory are not the pipeline and have to survive the deletion rather than go
with it: `runMaintenance` and the two prune functions it calls, which are the app's own
housekeeping, and `automationOwner`, which becomes dead once there is nothing left to switch off.
Move the maintenance tick somewhere it still runs hourly before deleting anything around it.

Web Push is the one piece of the TS automation layer that has not been ported. Whatever is doing
the pushing has to survive that deletion, or move with it, before the layer goes.
