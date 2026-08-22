# Deploying um-media and cutting over (Phase 3.5)

Read the blocker first. The rest of this is only useful once it is resolved.

## The blocker: um-media has no authentication

Every media route in the TypeScript app is gated by `requireAuth()`, which checks the Next.js
session cookie inside the route handler. **um-media checks nothing.** Anyone who can reach it can
stream anything in the library, and can do it by guessing nothing — the ids are in any page the
player renders.

That makes the obvious two ways to flip traffic both wrong:

* **Handing the browser a base URL that points at um-media** puts an unauthenticated service in
  front of the public internet. The app is on `minijoe.dev/unified`, so "the browser can reach it"
  means everyone can.
* **Routing `/api/media/hls/*` to um-media at Caddy** looks safer because it stays same-origin, but
  it bypasses the same check: the session cookie is validated by the Next.js handler, and routing
  around that handler routes around the auth with it.

So the flip needs um-media to authenticate, and that is **Phase 4** work — 4.1 covers auth
integration, Authentik forward-auth headers plus session handling. The conversion plan puts this
cutover in Phase 3 and the auth in Phase 4, which is the wrong way round; whoever picks this up
should either pull the session check forward into um-media or defer 3.5 until after 4.1.

Nothing else in Phase 3 is waiting on this. um-media is code-complete and containerised, and can be
deployed and exercised on the compose network — see below — for as long as nothing outside it can
reach it.

## Build

```bash
docker build -f services/um-media/Dockerfile -t um-media:1 .
```

From the workspace root, same reason as the other two. The image is around 760 MB against their
136: it carries ffmpeg, which brings both binaries this needs — ffmpeg to transcode and ffprobe to
read streams — plus the VAAPI drivers. That is the same package the app image installs, so both
sides run the same encoder during a comparison.

## Compose

```yaml
  um-media:
    image: um-media:1
    container_name: um-media
    restart: unless-stopped
    user: "1001"
    group_add:
      - "990"                      # render, for /dev/dri
    devices:
      - /dev/dri/renderD128:/dev/dri/renderD128
    environment:
      - DB_PATH=/data/unified.db
      - TRANSCODE_CACHE=/cache/transcode
      - RUST_LOG=info
      # Subtitles. Setting the API key is what registers the three jobs — and what makes this
      # service open the database for writing.
      # - OPENSUBTITLES_API_KEY=${OPENSUBTITLES_API_KEY}
      # - OPENSUBTITLES_USERNAME=${OPENSUBTITLES_USERNAME}
      # - OPENSUBTITLES_PASSWORD=${OPENSUBTITLES_PASSWORD}
      # - SUBTITLE_LANGUAGES=en
      # - SUBTITLE_MEDIA_ROOT=/srv/media
    volumes:
      - unified-db:/data
      - transcode-cache:/cache
      - /srv/media:/srv/media
    mem_limit: 512m
    networks:
      - default
```

No `ports:`, and that is not a preference here — see the blocker.

## Not obvious

* **The transcode cache needs a real volume.** Without one it lands in the container's writable
  layer and every recreate re-transcodes the library from scratch.
* **The render node needs the `render` gid in `group_add`, not just the device.** Without it ffmpeg
  exits non-zero the first time a file needs a full re-encode — which is not at startup, so the
  service comes up healthy and fails on the first HEVC file somebody plays. A per-request
  `?hw=software` is the way to play something without the device at all.
* **Whether the database is opened read-only depends on the subtitle jobs.** Serving playback only
  reads. Setting `OPENSUBTITLES_API_KEY` registers the three subtitle passes, which create
  `subtitle_wants` rows and append to `job_runs`, so the pool is opened for writing. The startup
  log says which it did. Either way uid 1001 needs write permission on the *directory*, because
  attaching to a WAL database updates its `-shm` index.
* **Without OpenSubtitles credentials, downloads draw on an anonymous bucket** of roughly 100 a
  day rather than the account's 1000. A deployment that looks like it works will start failing in
  the evening.
* **`SUBTITLE_MEDIA_ROOT` is an on/off switch, not a path.** Its value is never used; the subtitle
  is written beside the media file, from the want's own `media_path`. It is kept as a switch
  because a deployment with it unset is one that has decided not to write into the library yet.

## Two behaviour differences to know about before comparing the two sides

Both are deliberate, and both change what a like-for-like comparison would show:

1. **A transcode cannot outlive the session that started it.** The TypeScript registers the ffmpeg
   process and never kills it, so one started for a player that closed a second later keeps
   encoding to the end of the file, holding one of two encode slots for as long as that takes.
   um-media kills it. The cost is a half-built segment cache where the runaway left a complete one.
2. **A request for an audio track the file does not have redirects.** The TypeScript answered with
   a manifest transcoded under a different index than its own segment requests used, so the client
   got a playlist and then a permanent 503 on every segment in it. um-media sends a 307 to the
   canonical `aN` URL and hls.js re-resolves its segment URIs under the track that exists.

## What to watch

`/health` reports the last run of every subtitle job in the same shape um-automation uses — name,
when it started, how long it took, the outcome and the count — backed by `job_runs` so the history
survives a restart. With no subtitle jobs registered it answers `{"status":"ok","jobs":[]}`.

The image has a shell, unlike the other two, but the probe stays the same shape:

```bash
docker exec um-media /usr/local/bin/um-media --health-check && echo serving
```

## Exercising it before the flip

Because nothing outside the compose network may reach it yet, drive it from a throwaway container
on that network. Take an id from `media_items`:

```bash
docker run --rm --network unified-media_default curlimages/curl -s -o /dev/null -w '%{http_code}\n' \
  "http://um-media:8083/hls/<media_id>/a0/master.m3u8"
```

A 200 with `#EXTM3U` means the probe, the tier choice, the spawn and the manifest wait all worked
against a real file. That is most of what the deploy is there to prove, and it needs no client.

## Cutover, once the blocker is gone

Per client, web player first. The player builds its URLs in
`app/src/lib/media-server/playback.ts`, which hardcodes `/api/media/hls/…` and
`/api/media/subtitles` — there is no base-URL seam yet, and adding one is part of whatever resolves
the authentication question, because where the browser is pointed and what checks its session are
the same decision.

Keep the TypeScript media routes alive as a fallback for two weeks after the flip. Playback
regressions are the ones somebody notices mid-episode.
