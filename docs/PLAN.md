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

### 4. Core API (`um-api`) — in progress

Everything else server-side: auth, library and metadata endpoints, watch state, the request and
grab-confirmation flow, availability badges, the Downloads page, WebSocket party play, deep-health.

The long mechanical stretch. `contracts/openapi.yaml` describes all 141 operations and the
`tools/um-contract` runner checks an implementation against it, which is the accept gate per route
group.

**Done so far:** the contract's auth matrix; the auth core in `crates/um-auth` with `login` /
`logout` / `me`; the public read surface (`media/items*`, `media/filters`,
`media/items/{id}/similar`, `search`, all of `tmdb/*`); the account surface (`profile/*`,
sessions, passwords, `auth/history`); watch state (`media/progress`, `media/resume`); the qbit
download proxy; party play; and the whole requests lane — `requests/*`, `grab/*`, `jobs/{id}`,
`automation/profiles` and `quality-profiles`, 21 operations. The workspace runs 1083 tests,
clippy `-D warnings` and fmt clean.

The **admin surface** is the group outside that lane, and all 26 of its operations are served:
all eight of `/api/admin/users` — the per-user detail page, the handover-credential flow that
replaced invite codes, and the three protections that keep an admin from locking themselves or the
deployment out — and the six dashboard reads: stats, the monitoring roster, the activity and audit
feeds, and the two CSV exports.

**The exports do not share an encoder, and that is the reference's shape rather than an
oversight.** The activity export quotes every cell with `JSON.stringify`, so an internal quote
comes out `\"` where CSV specifies `""`; the audit export quotes only cells that need it and
doubles the quote properly. Both neutralise formula injection first — a cell beginning `=`, `+`,
`-`, `@`, tab or CR is executed by Excel and Sheets, and a display name somebody chose is in that
file — and the neutralisation runs *before* the quoting, because quoting does not disarm a formula.

Settings (GET and PUT, against the reference's `KNOWN_SETTING_KEYS` allowlist) and
`sessions/revoke-all` are served too, which is the end of what this group can do from the database
alone. The settings allowlist has one behaviour worth knowing before touching it: an **unknown key
fails the whole request** and names itself, while a **known key carrying a non-string value is
skipped and the request still succeeds** — the reference's `typeof` guard drops it after the
allowlist has already passed it, so `{"auto_approve": true}` is a 200 that changed nothing. Both
are reproduced and both are pinned.

**Monitored collections** are served too, and their sync moved to a crate on the way:
`um-collections`, for the reason `um-grab` exists. Two callers run a collection sync — the 03:40
job and an admin who will not wait for tonight — a service cannot depend on another service, and a
second copy of the ledger rules would drift from the first. `sync_one` answers a `SyncOutcome`
rather than a count, because the job logs a TMDB failure and moves on while the route answers 502
with it.

**Unfollowing a collection leaves the films it added in the library.** The ledger cascades with
the row and the monitored items do not, which is one migration away from being untrue, so there is
a test holding that line.

**The notification test and the status page** are served too. The test deliberately ignores the
`notify_on_available` master toggle — that toggle being off is exactly when someone is setting the
channels up — and its three answers mean different things: 400 is nothing configured, 502 is a
channel that refused, 200 is every channel taking it. The status page fails soft in every section,
because showing which dependency is down is the whole job.

**The purge** — `DELETE /api/admin/media/{id}` — is served, and is the only operation in this
port with no undo. Three things hold it in place, all of them tested:

* **File deletion is scoped to the explicit `media_items` id** and, for a series, its children —
  never a `tmdb_id + type` match. That scoping is an audit finding the reference records.
* **Directories are only tidied inside a media root.** `um-storage` is a crate for that guard
  alone: `MediaRoots::is_prunable` is what stops a bad `file_path` aiming `rmdir` outside the
  library, the auto-delete job already had it, and sharing it beat writing a second one. Third
  extraction on the `um-grab` argument, after `um-collections`.
* **Everything short of the database fails partially.** An unreachable download client or a file
  already gone is named in the summary's `errors` and the purge finishes; leaving the rows behind
  would make the library describe things that are not there.

Its refusal order is **deliberately not the reference's**. That handler runs `requireAdmin()`
before `verifyOrigin()`, which under the 401/403-as-JSON departure above would tell a cross-origin
probe whether the browser it came from holds a session. The reference redirects both, so the leak
would be this port's to introduce. `tests/refusal_ordering.rs` carries the route and the reason.

**The indexer comparison** — `POST /api/admin/indexers/compare`, one search against two named
indexers, diffed — closed the group, and was the one that needed a cross-service decision rather
than a port. The reference does it in-process because it owns the adapters; here `um-indexer` owns
them, so it grew a `POST /compare` endpoint and `um-api` validates the request and passes it on,
the same shape as `/api/search`. A parameter on the fan-out `/search` was the alternative and was
rejected, because the comparison has to **bypass the circuit breaker and the rate limiter**: a probe
that spent tokens or recorded a failure would corrupt the signals it exists to read, and repeating
it would trip the breaker it was inspecting. `FanOut::probe` is that bypass, and a test runs eight
failing probes and asserts the breaker recorded none of them. The two sides run concurrently so
neither's response time includes waiting for the other, and `hashOverlapCount` is `null` rather
than `0` when either side has no infohashes — "unmeasurable", not "shares nothing".

Then media scan, subtitles, the indexer and subtitle CRUD groups, push and deep-health.

**87 of the contract's 141 operations are served** as of the indexer comparison. Do not trust that
number: it is wrong the moment the next group lands. It is measured by diffing the `paths` of
`contracts/openapi.yaml` against the `.route(` calls in `services/um-api/src/routes/*.rs`,
normalising `/api` and `{param}` away — a dozen lines of Python, and worth rewriting rather than
believing what is written here.
[`CONTINUE.md`](CONTINUE.md) has how each group actually got here and the traps.

The grab pipeline moved to `crates/um-grab` so `um-api` and `um-automation` share one
implementation of what would be grabbed. That move also closed a real gap: the reference sends a
TV grab down one of three search shapes and this port had only implemented the general one, so
season- and arc-scoped requests were being searched as plain titles.

**Auth comes first in this area, not last.** `um-media` serves without checking anything, which is
fine while nothing outside the compose network reaches it, and is the thing to fix before it ever
does.

**Reference behavior changed 2026-08-25 — build toward this, not the old forced-login model.**
The TypeScript app used to gate every route on a session and bounce a cookie-less request to a
`/login` page. As of `unified-media` commit `59a9c64` it doesn't: browsing and streaming
(library, search, watch, play, and their backing routes) are public with no session at all, and
sign-in moved from a page to an inline widget in the header corner — there's no `/login` route to
port. Only a specific, short list of routes stays session-gated (settings, admin, requests,
watch-progress writes, party hosting, push, torrent/subtitle search+grab). When this area defines
auth for `um-api`, the default should be optional-session (personalization absent, not a 401) and
the gated list should be the explicit exception, not the rule. Full detail and the exact route
split: `unified-media/docs/complete/public-browsing-corner-login-session-2026-08-25.md`.
The worked-out version for this repo — the route matrix as it now stands, the admin-network gate the contract had never recorded, and the two decisions taken before any handler was written — is [`auth-model.md`](auth-model.md).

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

## Where it deliberately differs from the TypeScript

This is a rewrite, so faithfully reproducing a bad decision is a choice rather than an obligation.
The departures so far, each with its reason:

* **A refused request says so.** The TypeScript redirects `307` to `/` for both "not signed
  in" and "not allowed here", so a caller doing `fetch()` and checking `res.ok` reads a refusal
  as a success — it gets whatever `/` renders, usually a 200 with an HTML body. `um-api` answers
  `401` and `403` as JSON. The property worth keeping from the original is kept: a non-admin and
  an admin on the wrong network get the identical `403`, so route existence still does not leak.
* **The 90-day session ceiling actually fires.** The TypeScript measures it from `created_at` and
  then rewrites `created_at` every time it rotates an id, which is every 24 hours of use — so on
  any session in continuous use the ceiling is never more than a day away from now, and the
  branch is unreachable. Its own comments assert both that the ceiling holds "regardless of
  continuous activity" and that rotation "restarts" the clock; the second is what the code does
  and it is what makes the first false. Here `created_at` is immutable and rotation records
  `rotated_at` (an additive migration), so the ceiling is measured from the real beginning.
* **`/search` ranks by quality, not seeder count.** Seeder order answers "what will download
  fastest", which is not the question a search is asking — a heavily-seeded 480p CAM outranking a
  lightly-seeded 2160p remux is the TypeScript's actual behaviour. `rank=seeders` is still there
  for a caller that wants it. `collapse=title` stays opt-in for its own reason: it *drops* results,
  deciding two rows are the same release by comparing parsed names rather than proving it from an
  infohash.
* **The search envelope says what the search did** — which ranking was applied, how many indexers
  answered, how many failed, how long it took. The TypeScript returned results and a count and
  threw the rest away, so a search of 24 indexers where 20 were in backoff looked exactly like one
  where all 24 answered.
* **A transcode cannot outlive the session that started it.** The TypeScript registers the ffmpeg
  process and never kills it, so one started for a player that closed a second later keeps encoding
  to the end of the file. The cost is a half-built segment cache where the runaway left a complete
  one.
* **A request for an audio track a file does not have redirects** to the canonical `aN` URL, rather
  than serving a manifest transcoded under one index while segment requests use another — which
  meant a playlist followed by a permanent 503 on every segment in it.
* **A malformed pagination parameter does not produce a 500.** The TypeScript clamps
  `/api/media/items?limit=` into range but never rounds, so `?limit=1.5` reaches SQLite as a float
  and better-sqlite3 throws — a 500 on precisely the input the clamp was added to prevent, since
  its own comment says the clamp exists so bad parameters "can't reach LIMIT and 500". Here the
  clamped value is truncated and the request succeeds. `/api/search?page=abc` is the same shape
  from the other end: `Math.max(1, Number('abc'))` is `NaN`, which is stringified into the TMDB
  query as `page=NaN` and comes back a 500; here a non-numeric page falls back to 1. Both are
  measured against the running app, not inferred. `/api/admin/users?page=abc` is the third of the
  shape — `Math.max(1, parseInt('abc'))` is `NaN`, which reaches `LIMIT ? OFFSET ?` as a float —
  and takes the same fallback. That one is read off the reference rather than measured, because
  reaching it needs admin credentials and the measurement rule here is refusal paths only.
  `/api/admin/audit/export?from=yesterday` is the fourth: an unparseable date is `NaN` through
  `new Date(...).getTime()`, which better-sqlite3 refuses to bind. Here an unreadable date opens
  that end of the range instead, so the export succeeds over everything rather than failing.
* **`server-status` reports what is actually running.** `app.nodeVersion` keeps its name, because
  the admin page reads it by that name, but there is no Node in this port and it carries the
  service's own version instead. Reporting a plausible Node version would be a lie a reader might
  act on, and dropping the field would break the page that renders it.
* **The admin user roster does not serve password hashes.** `GET /api/admin/users` selects `u.*`
  in the TypeScript, so every account's bcrypt hash is in the JSON behind the admin user list.
  Nothing renders it, `contracts/openapi.yaml` does not name it among `AdminUserSummary`'s
  properties, and an admin page is still a page — it reaches devtools, proxy logs, screenshots and
  anything that caches a response. The projection here names its columns and leaves that one out.
  `GET /api/admin/users/{id}/monitoring` needed no change: the reference already names its columns
  there.
* **Claiming a transcode is one locked operation**, and **subtitle extraction dedupes per track
  rather than per concurrency slot.** Both are races the TypeScript has, and both are the normal
  case rather than a rare one: a player asks for the manifest and the first segment together, and
  attaches every subtitle track at once.

Found while porting the account, watch, party and downloads groups:

* **Wrong-typed fields in the three party POST bodies.** Those routes deserialize into typed
  structs, and serde refuses what JavaScript carries forward. All three are refusals on both
  sides and none of them writes a row, so the typed structs were kept:

  | body | reference | `um-api` |
  | --- | --- | --- |
  | `/api/party` `{"mediaId": 5}` | 400 Media item not found | 400 mediaId is required |
  | `/api/party/join` `{"joinCode": 5}` | 404 Party not found | 400 joinCode or partyId is required |
  | `/api/party/guest-session` `{"joinCode": 5}` | **500** | 400 joinCode is required |

  That 500 is a real TypeError — the route reaches `.toUpperCase()` on a number. Answering 400
  instead is the same resolution `watch.rs` records for a non-numeric `positionTicks`.
* **A configured `NEXT_PUBLIC_APP_URL` has its trailing slash trimmed** before an invite link is
  built. The reference yields `https://host//play/…`.
* **Lengths are counted in characters rather than UTF-16 code units**, for display names, guest
  names and the demographics fields. JavaScript counts UTF-16 units; characters is the closer of
  the two answers available.

Three reference bugs are **reproduced rather than fixed**, and are recorded here so the next
reader does not mistake them for gaps. The third was found in party play:

* **Join codes are case-folded on one route and not the other.**
  `/api/party/guest-session` upper-cases the code before looking it up and `/api/party/join` does
  not, so a lowercase code that works from an invite link fails from the join box.

* **`/api/media/filters` always answers `genres: []`.** `getAvailableFilters` runs a
  `SELECT DISTINCT genres`, parses every row into a set, and then returns a hard-coded empty list,
  discarding it. Nothing reads the field — `/library` uses only `years` — so populating it would
  be the single difference between the two implementations of the route, for a value no caller
  looks at. The wasted query is not run here; the empty answer is.
* **`/api/tmdb/tv/{id}/season/{n}` cannot report a failure.** A TMDB outage, a malformed response
  and an unset token all answer `200 {"episodes": []}`, indistinguishable from a season with no
  episodes. Reproduced because the season accordion treats any non-2xx as a hard error and would
  render a broken page where it currently renders an empty one.

None of this weakens parity testing. The corpora compare parsed and scored output, and
`um-contract` compares the parts of a response that are the contract — not the fields the Rust
service adds.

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
