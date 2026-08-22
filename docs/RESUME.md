# Where the conversion is, and what to do next

Written 2026-08-21. Start here after a break; everything below is current as of commit
`b6a7d43` in the TypeScript repo and `c8f344e` here.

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

## Phase 3 is under way: 3.1, 3.2 and 3.3 are done

`um-media` builds, containerises and serves. It has been smoke-tested end to end against a snapshot
of the real database, but it has never seen real media or a real render node — everything below is
gated on tests and a fixture, not on a file anybody has watched.

* **3.1 — the tier decision.** `transcode.rs` picks the tier and builds the ffmpeg argument vector;
  `codecs.rs` classifies what a browser can decode and picks the track it will play. Both pure, so
  the tests are tables of codec combinations rather than fixtures on disk.
* **3.2 — running them.** `session.rs`: one child per (media, audio track), the concurrency cap,
  and cache eviction. Tests run against a shell script standing in for ffmpeg, handed the real
  argument vector, so none of it needs ffmpeg present.
* **3.3 — serving.** `segments.rs` is the URL space, `probe.rs` the ffprobe wrapper, `routes.rs` the
  endpoints. `services/um-media/Dockerfile` builds a 760 MB image; ffmpeg is most of it.

Things to know before working on the rest of the phase:

* **There are four tiers, not the three the plan names.** `full_software` (libx264) was added after
  the plan was written, as the escape hatch for a missing render node or VAAPI artefacts. Tier C
  fails loudly rather than falling back on its own, because a silent fallback turns a misconfigured
  render node into a pegged CPU with nothing saying why.
* **The two browser-safe audio sets are different sets and must not be merged.** Direct play is the
  broader one; opus, flac and vorbis are in it and not in the HLS TS one. Merging them either
  forces HLS onto files that direct-play fine, or remuxes something the browser cannot decode.
* **`resolve()` in `segments.rs` takes no strings, and that is the security property.** Every path
  component is a type that can only be made by parsing. Anything added to the URL space has to
  arrive the same way, or the traversal class reopens.
* **The container needs three things the other two do not:** ffmpeg in the image, a real volume for
  `TRANSCODE_CACHE`, and `/dev/dri/renderD128` with the `render` gid in `group_add`. None of the
  three fails at startup — a missing render node first shows up when somebody plays an HEVC file.

**Two behaviour differences from the TypeScript, both deliberate**, and both worth knowing before
comparing the two sides during a cutover:

1. A child can no longer outlive its session. The TypeScript never kills a transcode, so an ffmpeg
   started for a player that closed a second later encodes to the end of the file. The cost of the
   change is a half-built cache where the runaway left a complete one.
2. A request for an audio track the file does not have now redirects to the canonical `aN` URL. The
   TypeScript served a manifest transcoded under a different index than its own segment requests
   used, which meant a playlist followed by a permanent 503 on every segment in it.

**Next is 3.4** — OpenSubtitles integration, plus extracting embedded text subtitles to WebVTT.
The extraction half sits directly on what 3.2 already does with ffmpeg. After that, 3.5 is the
per-client cutover, which needs a deploy like the other two.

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
