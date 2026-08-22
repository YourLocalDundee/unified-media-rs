# unified-media-rs

A Rust implementation of unified-media. It is a clone of that app, rewritten — a separate repo that
stands on its own, not a migration of the running one.

**Nothing here has to go live.** The TypeScript app keeps running as it is, untouched. It is the
reference for what the behaviour should be, not something this is queued to replace. There is no
cutover, no shadow mode, no flip, no deleting the other side. If this repo reaches parity and never
serves a single request, it has done what it was for.

The reason is that the author wanted to write it in Rust. That is a sufficient reason and the plan
does not pretend otherwise. What follows is an order of work, not a migration schedule.

## Target stack

- **Backend:** Axum 0.8 + Tokio, reqwest, serde, sqlx, tracing
- **Frontend:** Leptos (SSR + WASM hydration, the closest analogue to the Next.js model)
- **Native Android/TV:** Tauri 2 mobile wrapping the same Leptos frontend
- **Workspace:** one cargo workspace, shared crates

## Ground rules

- **Behaviour is copied from the TypeScript, and where it is subtle it is captured first.** Two
  corpora were recorded by running the real thing — 56,408 release-name parse/rank cases and 23
  live indexer search types — and they replay offline. When something in a parser looks arbitrary,
  capture before porting. It has already caught a size parser reading a hex hash as a size and a
  malformed `..GB` that had to stay malformed.
- **Departures from the TypeScript are allowed and are written down.** This is a rewrite, so a bug
  faithfully reproduced is a choice, not an obligation. Several are deliberate — see the "differs
  on purpose" list in each area's notes.
- **Its own database.** `um-seed` builds one from a snapshot of the real database, so development
  runs against real data without touching it. See [`two-databases.md`](two-databases.md).
- **Pure decision, thin I/O wrapper.** Every risky piece so far splits this way: `decide`, `reap`,
  `upgrade`, `plan_eviction`, `choose_tier`, `plan_episode_search`. It is what lets the conservative
  rules be tested without a database, a download client or an ffmpeg.
- **Clippy with warnings denied, rustfmt, and `cargo doc` with warnings denied, all in CI**, plus
  the 56k corpus on every run.
- Every service ships with tracing and a `/health` endpoint from the start.

## Where it is

Areas, in the order they were taken. Each is done when its behaviour matches the TypeScript's and
the tests say so.

### 1. Indexer (`um-indexer`) — done

The aggregation layer across 24 indexers. `IndexerClient` as a trait, one generic Torznab client
plus twenty native adapters, concurrent fan-out with per-indexer timeouts and a circuit breaker,
release-name parsing and ranking in `um-rank` behind the 56k corpus.

### 2. Automation (`um-automation`) — done

The grab pipeline and the eight background jobs around it: grab, import, upgrade-scan, reaper,
availability, import-lists, collections, auto-delete. UMT and TMDB clients, the grab decision chain
as a pure function, the duplicate-grab guard, Discord and ntfy notifications.

*Unported:* Web Push, which needs VAPID signing and the subscription table.

### 3. Media (`um-media`) — done

Playback. The four-tier transcode decision and its ffmpeg command line, session management with
kill-on-drop, HLS serving with the path-traversal class designed out rather than blocked, ffprobe
with a cache, and subtitles — embedded extraction to WebVTT, the OpenSubtitles client, and the
scan/download/recheck passes.

### 4. Core API (`um-api`) — next

Everything else server-side: auth, library and metadata endpoints, watch state, the request and
grab-confirmation flow, availability badges, the Downloads page, WebSocket party play, deep-health.

The long mechanical stretch. `contracts/openapi.yaml` describes all 118 routes and the
`tools/um-contract` runner checks an implementation against it, which is the accept gate per route
group.

**Auth comes first in this area, not last.** `um-media` serves without checking anything, which is
fine while nothing outside the compose network reaches it, and is the thing to fix before it ever
does.

### 5. Frontend (`um-web`, Leptos)

Leptos SSR + hydration, Tailwind through the standard pipeline so the existing class names carry
over. Order by risk: settings and downloads first, then library browse and detail, then search and
the request flow, player last — and the player keeps hls.js through `wasm-bindgen` rather than
reimplementing HLS playback in WASM.

### 6. Native (`um-native`, Tauri 2)

Android phone first. **Android TV is the least-proven corner of the whole thing** — leanback
launcher integration, D-pad focus in a webview, remote input — and is worth validating in the first
week of the area rather than the last. If it does not hold up, a thin Capacitor shell pointed at the
Leptos app for TV only is a contained compromise.

### 7. Finish

A full parity pass, a docs pass, and the numbers: per-container idle RSS, image sizes, indexer scan
wall time. Worth capturing because they are interesting, not because anything depends on them.

## What is likely to eat time

Two places, both already flagged by the work so far:

- **Ranking parity** was the first, and the corpus is why it is behind us rather than ahead.
- **Android TV**, for the reasons above.

## What is still shaped like an imitation

Removing the cutover framing from the documents left the code that framing produced. One piece is
still there, in `um-indexer`:

* **`/search` orders by seeder count by default.** Quality ranking — the whole point of `um-rank`,
  and the thing 56,408 captured cases exist to prove correct — is opt-in behind `?rank=quality`.
  Collapsing near-identical titles is opt-in behind `?collapse=title` for the same reason.
* **The `{ results, count }` envelope and the 400 message are copies** of the TypeScript route's,
  down to the wording.

The stated reason, in the comments, is that an unparameterised search has to stay byte-identical to
the TypeScript so a comparison means something. That was true when a shadow diff was planned. It is
not a reason now: parity is proved by the corpus and by `um-contract`, neither of which needs the
service to refuse to use its own ranking. As it stands the Rust indexer imitates the thing it
replaces, and its better behaviour is a flag somebody has to know to pass.

**This does not affect grabs.** `um-automation::decide` scores every candidate through `um-rank`
itself and nothing truncates the result list, so the pipeline already picks on quality whatever
order the indexer returned. What is affected is `um-indexer`'s own API: any other caller, and any
human hitting it, gets the worse default.

Fixing it means making quality ordering the default, deciding whether title-collapsing should be
too, and letting the response be the shape the API should have rather than the shape that made a
diff line up. The corpus keeps testing what it tests — the parser and the ranker — because it
compares parsed output, not the wire envelope.

## What this is not

It is not a strangler-fig migration, and earlier drafts of this document said it was. Everything
that framing produced — cutover runbooks, shadow-mode seams, per-phase flips, "delete the TS layer"
exit criteria — was scaffolding for a deployment that is not happening. What survived it is the
part that was always worth having: captured corpora, a contract spec that describes the real API,
and services that build and run.

**It also produced edits to the TypeScript repo, and those were a mistake.** A `UM_INDEXER_MODE`
shadow seam and a `UM_AUTOMATION_MODE` kill switch were added to the running app so it could hand
work over to these services. Both are gone, along with this repo's plan document that was living
over there. **A conversion into a separate repo needs nothing from the original but source to
read** — no seams, no flags, no shims, on either side. That repo is the reference for behaviour and
is not edited for anything here.
