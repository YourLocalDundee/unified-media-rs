# Capture corpus: the 20 native indexer adapters

Phase 1 cannot exit while 23 of the 24 enabled indexers exist only in TypeScript. Those 23 are
served by 20 adapter modules in `app/src/lib/indexer/adapters/`, and unlike everything else in
Phase 1 they had **nothing captured**: they scrape live HTML, XML and JSON, and no response was
ever stored anywhere in the TS app. A port had nothing to be checked against.

This is that corpus. Every byte here came out of a real tracker, and every expected result is what
the real TypeScript adapter parsed out of it.

**23 search types, 46 cases, 45 of them usable, 10 MB.** Two queries per adapter — one anime-shaped (`one piece`), one
film-shaped (`the matrix`, with `imdbid=tt0133093` for the adapters that need one).

## Provenance

| | |
| --- | --- |
| Captured | 2026-08-20, live, against the real trackers |
| TS repo | `/home/joe/unified-media` |
| Method | `globalThis.fetch` wrapped to record every exchange, then the real adapter run through `adapterRegistry` |

Deliberately small. These are other people's servers, and the harness sleeps between requests.

## Layout

```
http/<search_type>__<query>.json   every HTTP exchange the adapter made, verbatim
golden/<search_type>.json          what the TS adapter parsed out of them
capture/capture-adapters.test.ts   the harness, so the corpus is reproducible
manifest.json                      per-adapter status
summary.json                       one line per case: requests, statuses, counts, timing
```

An `http` file is a list of exchanges in the order the adapter made them, each with the request URL
and method and the verbatim response status, content type and body. That is everything a Rust port
needs to replay the parse offline: no adapter reads bytes, headers beyond content type, or cookies.

## What captured, and what did not

All 23 search types return usable data. Getting there took two fixes rather than one capture run,
and both were real breakage the capture is how we found:

| Adapter | What happened |
| --- | --- |
| `btetree` | Answered every request with **HTTP 403** and a Cloudflare "Just a moment" interstitial. bt.etree.org had put itself behind Cloudflare some time after the adapter was written, and because a 403 is just another failed indexer in the fan-out, the adapter had been returning nothing at all — silently. FlareSolverr clears the challenge, so both implementations now take the Tier C path, and it returns ~45 results again. |
| `solidtorrents` | **HTTP 500/520** on the first two passes, hours apart, then 200s. Their server is intermittently unwell; nothing to fix on our side. Captured on a good run. |

One case is still unusable: **`tokyotosho` / `the-matrix`** returns HTTP 500 repeatably, hours
apart, while the same adapter answers `one piece` fine. That is the site's own behaviour for that
query, not a transport problem, so it stays recorded as a failure.

Six cases return zero results with a clean HTTP 200, which is correct rather than broken: the
Chinese and Japanese anime trackers (`acgrip`, `bangumimoe`, `dmhy`, `shanaproject`, `subsplease`)
genuinely have nothing for "the matrix", and `eztv` is TV-only and is only queried when an `imdbid`
is present. Those cases are worth keeping precisely because "parses to an empty list" is a
behaviour a port has to reproduce.

## The FlareSolverr gotcha

`dmhy` and `uindex` are Cloudflare-gated and go through FlareSolverr. The first capture pass
recorded `fetch failed` for both, because FlareSolverr runs **inside gluetun's network namespace** —
so from the `gluetun_default` network it answers to `gluetun:8191`, not to `flaresolverr:8191`. Same
shape as the qBittorrent-behind-gluetun gotcha. Re-running with the right URL captured both.

## Regenerating

Runs in a container against a copy of the TS source; `node_modules` is mounted read-only and the
real repo is never written to.

```bash
S=/path/to/scratch; H=$S/harness
mkdir -p $H && cp -r /home/joe/unified-media/app/src $H/src
cp /home/joe/unified-media/app/{package.json,tsconfig.json,vitest.config.ts} $H/
cp capture/capture-adapters.test.ts $H/src/
# Any migrated database will do: the adapters read nothing from it, but the module graph opens one.
cp /path/to/scratch.db $H/capture.db

docker run --rm -u $(id -u):$(id -g) --network gluetun_default \
  -e DB_PATH=/app/capture.db -e FLARESOLVERR_URL=http://gluetun:8191 \
  -v $H:/app -v /home/joe/unified-media/app/node_modules:/app/node_modules:ro \
  -v $S/fixtures:/fx-out -w /app \
  node:24-slim node_modules/.bin/vitest run src/capture-adapters.test.ts
```

`CAPTURE_ONLY=dmhy,uindex` re-runs a subset without disturbing the rest of the corpus, which is
what you want when one tracker was down on the first pass.

## Using it

`crates/um-clients/tests/native_adapters.rs` is the harness. It replays each recorded body through
the ported adapter and compares the results to `golden/<search_type>.json` field for field, with no
network involved, and separately checks that the URL each adapter *builds* is the one that was
actually captured — a differently-encoded query string is a different search, and comparing only
the parse would miss it.

Two bugs it caught while the port was being written, both of which would have looked like working
code:

* A size parser that accepted a bare `B` read the `0b` at the start of a hex info hash as a
  zero-byte size and stopped, so releases came back sized 1 byte. The TS pattern is `[KMGT]i?B` and
  cannot match a lone `B`.
* Tokyo Toshokan really does emit malformed sizes like `..GB`. The TS regex takes the *first*
  number-and-unit match and yields 0 when it will not parse, so scanning on for a later, better
  formed size invents a size the TypeScript never reported.

Two things the corpus cannot tell you, and which no offline corpus could:

* **Whether a selector still matches tomorrow.** These sites change their markup without notice. The
  corpus pins the port against the TS implementation, not against the future.
* **Whether a site is up.** `solidtorrents` and Tokyo Toshokan both 500'd during capture and both
  work at other times. A case failing here is worth re-capturing before it is worth debugging.
