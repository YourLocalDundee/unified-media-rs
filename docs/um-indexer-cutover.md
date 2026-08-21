# Deploying um-indexer and cutting over (Phase 1.5)

The Rust indexer runs beside the TypeScript one, both get asked the same real questions, and only
once the diff between their answers is boring does traffic flip. Nothing here changes behaviour
until an environment variable says so.

## Build

```bash
docker build -f services/um-indexer/Dockerfile -t um-indexer:1 .
```

From the workspace root, not from the service directory — cargo needs the root manifest, the
lockfile and every path dependency. No database is needed: the sqlx macros check queries against
the committed offline data in `.sqlx`.

Two things about the image that are not obvious:

* **It runs as uid 1001.** That is the app image's `nextjs` user, which owns the `unified-db`
  volume. The service opens the database read-only, but attaching to a WAL database means reading
  and updating its `-shm` index, so the process needs write permission on the *directory*. Any
  other uid fails at startup with "attempt to write a readonly database".
* **The healthcheck is the binary probing itself** (`um-indexer --health-check`). The runtime image
  has no curl or wget, and adding either to carry one HTTP GET is not worth the attack surface.

## Compose

Add beside the existing app service. It joins the same database volume and the same network; it
does not need the tunnel network, because it talks to trackers directly like the TS app does.

```yaml
  um-indexer:
    image: um-indexer:1
    container_name: um-indexer
    restart: unless-stopped
    user: "1001"
    environment:
      - DB_PATH=/data/unified.db
      - RUST_LOG=info
      - UM_INDEXER_CONCURRENCY=3
    volumes:
      - unified-db:/data
    mem_limit: 256m
    networks:
      - default
```

No `ports:` on purpose. Only the app container calls it, over the compose network, so publishing
it to the LAN would only widen what can reach an unauthenticated service. `/metrics` is scraped
over the same network.

## Cutover

Three modes, set on the **app** container, not on um-indexer:

| `UM_INDEXER_MODE` | Who answers | Rust failure means |
| --- | --- | --- |
| unset / `off` | TypeScript | nothing, it is never called |
| `shadow` | TypeScript | a logged line, nothing else |
| `primary` | Rust, falling back to TypeScript | a logged line and a transparent fallback |

`UM_INDEXER_URL` (e.g. `http://um-indexer:8081`) must be set for anything but `off`; without it the
mode is forced back to `off` rather than failing every search.

### 1. Shadow

```yaml
      - UM_INDEXER_URL=http://um-indexer:8081
      - UM_INDEXER_MODE=shadow
```

Every search now runs twice. The caller still gets the TypeScript answer, and gets it just as
fast — the Rust call is started alongside but never awaited on the response path, so a slow or
broken um-indexer cannot delay or fail a grab.

Each shadowed search writes one JSON line to stderr:

```
[indexer-shadow] {"q":"...","identical":true,"tsCount":41,"rustCount":41,"onlyTs":[],"onlyRust":[],"topMatch":true,"topTenAgreement":10,"tsMs":3820,"rustMs":1210}
```

To read a week of them:

```bash
docker logs um-indexer 2>&1 | grep -c indexer-shadow          # nothing: the app logs these
docker logs unified-frontend 2>&1 | grep '\[indexer-shadow\]' | sed 's/^\[indexer-shadow\] //' \
  | jq -s '{searches: length,
            identical: map(select(.identical)) | length,
            top_match: map(select(.topMatch)) | length,
            worst_top_ten: (map(.topTenAgreement) | min),
            only_ts_total: (map(.onlyTs | length) | add),
            only_rust_total: (map(.onlyRust | length) | add)}'
```

`identical` is set membership *and* count. `topMatch` is the one that decides grabs: automation
takes the first result, so two runs that return the same set in a different order still grab
different torrents. Judge the cutover on `topMatch` and `topTenAgreement`, not on `identical`.

Differences that are expected and not a reason to stop:

* **Only the Rust side dedupes on GUID and download URL.** The TS dedupes on infohash alone, so
  trackers that expose no hash (BT.etree, Shana Project) produce duplicate rows there and one row
  here. Expect `onlyTs` to carry the extra copies.
* **Sites that are simply down.** `solidtorrents` and Tokyo Toshokan both return 5xx
  intermittently. Both sides see the same failure, so it costs nothing in the diff, but it does
  move result totals around between runs.
* **Live markup drift.** Nine adapters scrape HTML. The corpus proves the Rust parses the captured
  bytes exactly as the TypeScript did; it cannot prove a site has not changed its markup since. A
  scraper that suddenly returns zero rows on *both* sides is the site changing, not the port.

All twenty adapters are ported, so both sides search the same 24 indexers and the result totals are
comparable. That was the real gate on finishing Phase 1 and it is now cleared.

One adapter is *better* than it was: `btetree` had gone silently dead behind a Cloudflare
interstitial and now goes through FlareSolverr on both sides, so expect it to start contributing
rows again. A direct-fetch adapter that meets a challenge also retries through the solver
automatically now, so the next site to add Cloudflare should not go dark the same way.

### 2. Flip

```yaml
      - UM_INDEXER_MODE=primary
```

Rust answers; a failure falls back to TypeScript and logs it. Watch for `"stage":"primary"` lines —
each one is a search that fell back, and a steady trickle means the flip is not done.

### 3. Delete

Once a week of `primary` is quiet: remove the TS indexer layer (`app/src/lib/indexer/`), its
routes, and this seam. That is the Phase 1 exit criterion.

Keep `tests/fixtures/indexer-adapters/capture/` when the TypeScript goes. It is the only remaining
description of what the old implementation did, and re-capturing after the source is deleted is no
longer possible.

## Rolling back

Set `UM_INDEXER_MODE=off` and recreate the app container. Nothing else in the app knows the Rust
service exists, and no data has moved: um-indexer never writes.
