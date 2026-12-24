# Switching minime from the old app to this one

The old app (`unified-frontend`, built from `~/unified-media-legacy`) and this one use the same
database, media folders and settings file. **Only one of them may run**: both write the database
and both run the grab, import, upgrade and subtitle jobs, and two of each would grab everything
twice.

Nothing here deletes anything. The old container, its image and its code stay where they are
until the new one has been lived with; the way back is at the bottom.

## Rehearsal (done 2026-11-28)

The whole stack except `um-automation` was run from the release images on a copy of the live
database (`um-rehearsal-db`, taken with the old app's backup), on `http://10.10.10.10:3070`:

```bash
UM_ENV_FILE=~/unified-media-work/rehearsal.env UM_DB_VOLUME=um-rehearsal-db \
  docker compose -f deploy/docker-compose.yml -f ~/unified-media-work/rehearsal.override.yml -p umtest \
  up -d um-indexer um-media um-api um-web
```

Leave `um-automation` out of any rehearsal: on a copy it would still talk to the real torrent
client and grab for real. The rehearsal found, and this build fixes, three things a debug build
on test data had not shown: the migration step below, the release build needing a higher
recursion limit, and two pages (the dashboard and `/requests`) whose saved data was created
after the sign-in check and so could not be matched up by a release build in the browser.
To see such a mismatch explained, build the browser half with
`CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS="--cfg leptos_debuginfo"`.

## Before

```bash
cd ~/unified-media
deploy/build.sh                      # release binaries, the site, and the five um-*:live images
df -h /                              # the build needs room; see the disk note in RESUME.md
```

Nobody should be watching (the switch restarts playback for anyone who is):

```bash
docker top unified-frontend -eo comm | grep -c ffmpeg     # 0 = no transcode running
```

## The switch

```bash
# 1. A copy of the database, taken by the old app itself so it is consistent.
docker exec -w /app unified-frontend node -e '
  const D = require("better-sqlite3"); const d = new D("/data/unified.db");
  d.backup("/data/unified.db.bak-cutover-" + new Date().toISOString().replace(/[-:T]/g, "").slice(0, 14))
   .then(() => console.log("backed up"))'

# 2. Stop the old app. Its jobs stop with it.
docker stop unified-frontend

# 3. Bring the database up to this build's schema (once). It adds a `job_runs` table, a
#    `sessions.rotated_at` column, one index on `grab_history` and the quality-tier rows; nothing
#    is removed or rewritten. The services refuse to start until this has run.
docker run --rm --user 1001 -e DB_PATH=/data/unified.db -v unified-media_unified-db:/data \
  --entrypoint /usr/local/bin/um-api um-api:live --migrate

# 4. Start this one.
docker compose -f ~/unified-media/deploy/docker-compose.yml -p um up -d
docker ps --format '{{.Names}}|{{.Status}}' | grep '^um-'

# 5. Point Caddy at it: in ~/docker/caddy/Caddyfile, in BOTH site blocks (minijoe.dev and
#    media.lab.minijoe.dev), replace the four unified-frontend `handle` blocks with:
#
#        handle /api/* {
#                reverse_proxy um-api:8084        # includes /api/party/ws
#        }
#        # Old addresses, and browsers that remember the old permanent redirect from "/".
#        handle_path /unified* {
#                reverse_proxy um-web:3000
#        }
#        handle {
#                reverse_proxy um-web:3000
#        }
#
#    Keep every other block (the /rv ones, the @external guard) exactly as it is.
#    Do NOT turn /unified into a redirect to "/": browsers have the old "/" -> "/unified/"
#    redirect cached as permanent, and the two would loop.
docker exec caddy caddy reload --config /etc/caddy/Caddyfile
```

`NEXT_PUBLIC_APP_URL` (`https://minijoe.dev`) and `ADDITIONAL_ALLOWED_ORIGINS` in the settings file
already name the right origins. Sessions carry over: same cookie, same table.

## Check

* `https://minijoe.dev/` shows the home page signed in; `/unified/` shows the same.
* An episode plays, direct and through a quality that transcodes; the position saves.
* `docker logs um-automation` shows the jobs starting once, and nothing grabbing twice.
* Admin → Server shows the database, the media service and the torrent client.

## The way back

```bash
docker compose -f ~/unified-media/deploy/docker-compose.yml -p um down
cd ~/docker/caddy && git checkout Caddyfile 2>/dev/null || cp Caddyfile.bak-cutover Caddyfile
docker exec caddy caddy reload --config /etc/caddy/Caddyfile
docker start unified-frontend
```

Take `cp Caddyfile Caddyfile.bak-cutover` before editing it. The database needs nothing undone:
the old app ignores the table, column and index step 3 added and reads what this one wrote. If
something did go wrong in the data, the copy from step 1 is in the same volume.

## After it has been lived with

Only then: remove `unified-frontend` and its images, the old compose file's service, and
`~/unified-media-legacy` (push it first: its remote is the `unified-media` repository on GitHub, and
it has local commits and uncommitted edits). The Android Auto module in
`native/android/car` is ported to `frontend/um-native` but not yet tried in a car; keep the old one
until it has been.
