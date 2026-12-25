# Running the services

How to build and run each service, and the things that fail quietly if you get them wrong. Nothing
here is a deployment procedure — this repo does not have to go anywhere. It is how to bring a
service up and point it at real data when you want to watch it work.

All three build from the workspace root, not from their own directory: cargo needs the root
manifest, the lockfile and every path dependency. No database is needed to build, because the sqlx
macros check queries against the committed offline data in `.sqlx`.

```bash
docker build -f services/um-indexer/Dockerfile   -t um-indexer:1   .
docker build -f services/um-automation/Dockerfile -t um-automation:1 .
docker build -f services/um-media/Dockerfile      -t um-media:1      .
```

Each image's healthcheck is the binary probing itself — the runtime images carry no curl or wget,
and the one binary certainly present is the service.

```bash
docker exec um-indexer /usr/local/bin/um-indexer --health-check && echo serving
```

## The uid, which applies to all three

**Run as uid 1001.** That is the app image's `nextjs` user, which owns the database volume. It is
not a preference: a WAL database is attached by reading *and updating* its `-shm` index, so even a
read-only connection needs write permission on the directory holding it. Any other uid fails at
startup with "attempt to write a readonly database".

## um-indexer

```yaml
  um-indexer:
    image: um-indexer:1
    user: "1001"
    environment:
      - DB_PATH=/data/unified.db
      - UM_INDEXER_CONCURRENCY=3
      - RUST_LOG=info
    volumes:
      - unified-db:/data
    mem_limit: 256m
```

Serves `/search` and `/indexers/status`. It talks to trackers directly, so it needs no tunnel
network.

* **It writes to `indexers`**: each search counts against the row's daily query limit and records
  whether the indexer answered. Everything else it only reads.
* **FlareSolverr answers to `gluetun:8191`, not `flaresolverr:8191`** — it runs inside gluetun's
  network namespace. This silently cost two adapters on the first corpus capture.
* **Two adapters are broken at source, not by the port.** `solidtorrents` 5xxs intermittently, and
  Tokyo Toshokan returns 500 for "the matrix" while answering "one piece" fine.

## um-automation

```yaml
  um-automation:
    image: um-automation:1
    user: "1001"
    environment:
      - DB_PATH=/data/unified-rs.db
      - UM_INDEXER_URL=http://um-indexer:8081
      - TMDB_ACCESS_TOKEN=${TMDB_ACCESS_TOKEN}
      - UMT_URL=http://gluetun:8080
      - UMT_USERNAME=${UMT_USERNAME}
      - UMT_PASSWORD=${UMT_PASSWORD}
      - MEDIA_ROOTS=/srv/media/movies:/srv/media/tv
      - DOWNLOADS_COMPLETE=/srv/media/downloads/complete
      - RUST_LOG=info
    volumes:
      - unified-rs-db:/data
      - /srv/media:/srv/media
    networks: [default, gluetun_default]
    mem_limit: 256m
```

**Registration is conditional**, which makes it easy to bring up a piece at a time: `UMT_URL` gates
grab, import, upgrade-scan, reaper, books and availability (selecting another `DOWNLOAD_CLIENT`
registers them too, except books); `TMDB_ACCESS_TOKEN` gates import-lists and
collections; `MEDIA_ROOTS` gates auto-delete. A job whose dependency is unset is skipped with one
warning at startup instead of failing every tick. Setting only `TMDB_ACCESS_TOKEN` gives you the
two additive jobs and nothing that grabs, places or deletes.

* **UMT lives inside gluetun's network namespace.** `UMT_URL` is `http://gluetun:8080`, not
  `qbittorrent:8080`, and the container has to join `gluetun_default` to resolve it.
* **`DOWNLOAD_CLIENT` selects the download client** here and in um-api: `umt` (the default),
  `transmission` or `deluge`. Transmission reads `TRANSMISSION_URL`, `TRANSMISSION_USERNAME` and
  `TRANSMISSION_PASSWORD`; Deluge reads `DELUGE_URL` (deluge-web, not the daemon) and
  `DELUGE_PASSWORD`. Each falls back to its `UMT_*` counterpart when unset, then to
  `http://transmission:9091` or `http://deluge:8112`.
* **With Transmission or Deluge, only adding, deleting and the library's own torrent lookups use
  it.** As in the old app, import, the reaper, the duplicate guard, availability, request progress,
  the server-status check and the whole `/downloads` page still talk to qBittorrent's API at
  `UMT_URL`. Without a UMT there, a grabbed download is not imported.
* **This one writes** (um-indexer does too, but only to `indexers`: the daily query count and the
  outcome of each search): uid 1001 has to own the database directory, the library
  tree and the completed-downloads tree.
* **`MEDIA_ROOTS` and `DOWNLOADS_COMPLETE` must be spelled exactly as the download client and the
  scanner see them.** Nothing checks that the three agree, and a mismatch does not error — files
  land somewhere real but unwatched and the item never leaves `grabbed`. The path contract is at
  the top of `services/um-automation/src/paths.rs`.
* **The duplicate guard and the importer depend on `MEDIA_ROOTS` in opposite directions.** The
  importer places files into it; the guard refuses to delete any torrent whose data is already
  inside it, because once placed, the torrent's data *is* the library file. With `MEDIA_ROOTS`
  unset the guard resolves nothing rather than risk deleting something it cannot verify.

## um-media

```yaml
  um-media:
    image: um-media:1
    user: "1001"
    group_add: ["990"]             # render, for /dev/dri
    devices:
      - /dev/dri/renderD128:/dev/dri/renderD128
    environment:
      - DB_PATH=/data/unified-rs.db
      - TRANSCODE_CACHE=/cache/transcode
      - RUST_LOG=info
      # Subtitles. The API key is what registers the three jobs.
      # - OPENSUBTITLES_API_KEY=${OPENSUBTITLES_API_KEY}
      # - OPENSUBTITLES_USERNAME=${OPENSUBTITLES_USERNAME}
      # - OPENSUBTITLES_PASSWORD=${OPENSUBTITLES_PASSWORD}
      # - SUBTITLE_LANGUAGES=en
      # - SUBTITLE_MEDIA_ROOT=/srv/media
    volumes:
      - unified-rs-db:/data
      - transcode-cache:/cache
      - /srv/media:/srv/media
    mem_limit: 512m
```

The image is around 760 MB against the other two's 136, because it carries ffmpeg — which brings
both binaries it needs, ffmpeg to transcode and ffprobe to read streams, plus the VAAPI drivers.

* **It has no authentication.** Nothing checks a session, so anyone who can reach it can stream
  anything in the library. Keep it on the compose network. Auth is the first piece of the `um-api`
  area for exactly this reason.
* **The render node needs the `render` gid in `group_add`, not just the device.** Without it ffmpeg
  exits non-zero the first time a file needs a full re-encode, which is not at startup — so the
  service comes up healthy and fails on the first HEVC file somebody plays. A per-request
  `?hw=software` plays without the device at all.
* **The transcode cache needs a real volume.** In the container's writable layer it is lost on every
  recreate, and the whole library gets re-transcoded.
* **The database is opened for writing.** Serving playback only reads; the jobs write. `intro-scan`
  looks at new episodes at 45 minutes past every hour and keeps where each opening is in
  `media_intros`; the subtitle jobs, which need `OPENSUBTITLES_API_KEY`, create `subtitle_wants`
  rows. Both append to `job_runs`.
* **Without OpenSubtitles credentials, downloads draw on an anonymous bucket** of roughly 100 a day
  rather than the account's 1000 — so it looks like it works and starts failing in the evening.
* **`SUBTITLE_MEDIA_ROOT` is an on/off switch, not a path.** Its value is never used; the subtitle
  is written beside the media file from the want's own `media_path`.

### Exercising it without a client

Take an id from `media_items` and ask for a manifest. A 200 with `#EXTM3U` means the probe, the
tier choice, the ffmpeg spawn and the manifest wait all worked against a real file:

```bash
docker run --rm --network unified-media_default curlimages/curl -s -o /dev/null -w '%{http_code}\n' \
  "http://um-media:8083/hls/<media_id>/a0/master.m3u8"
```

## Reading what the jobs did

um-automation and um-media both report the last run of every job on `/health`, in the same shape
from the same renderer — name, when it started, how long it took, the outcome (`ok` / `failed` /
`overlapped`) and a count. The same runs go to `job_runs`, so the history survives the restart that
is usually what you are investigating. `overlapped` means a tick arrived while the previous one was
still running.

```bash
docker run --rm --network unified-media_default curlimages/curl \
  -s http://um-automation:8082/health | jq .
```

## Where things differ from the old app on purpose

Worth knowing when comparing behaviour, because these are choices rather than drift:

* **A transcode cannot outlive the session that started it.** The old app registers the ffmpeg
  process and never kills it, so one started for a player that closed a second later keeps encoding
  to the end of the file. The cost of the change is a half-built segment cache where the runaway
  left a complete one.
* **A transcode nobody is watching gives up its slot when another viewer needs it.** That is one
  whose viewer has asked for no segment for two and a half minutes: gone, or paused with a full
  buffer. While no one else is waiting it runs on. A viewer who comes back plays what was already
  made while the film is transcoded again.
* **Mail is never sent unencrypted**, except to a mail server on this machine (`localhost`,
  `127.0.0.1`, `::1`). `SMTP_PORT` 465 is TLS from the start; on any other port the server has to
  offer STARTTLS, and when it does not, nothing is sent and um-api logs `could not send mail` with
  the reason.
* **An indexer's download or magnet link stays in um-api**, because it can hold the account's API
  key or passkey. The
  browser gets `release:` and a number in its place, which um-api turns back into the link when the
  release is picked. They last a day and not past a restart; an older one answers 410 and the
  search has to be made again.
* **A request for an audio track the file does not have redirects** to the canonical `aN` URL. The
  TypeScript served a manifest transcoded under a different index than its own segment requests
  used, which meant a playlist followed by a permanent 503 on every segment in it.
* **Claiming a transcode is one locked operation**, where the old app checks two collections and
  then awaits before inserting into either — so two requests for the same track arriving together
  can both spawn. That is the normal case, not a rare one: a player asks for the manifest and the
  first segment at once.
* **Subtitle extraction dedupes per track, not per concurrency slot.** Re-checking the cache inside
  a slot only helps a caller that waited for one; two callers holding the two slots both miss and
  both run ffmpeg. The old app has the same shape and the same hole.
* **`btetree` goes through FlareSolverr.** It had gone silently dead behind a Cloudflare
  interstitial, where a 403 is just another failed indexer in the fan-out. Fixed in both repos.
