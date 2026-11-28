# Continuation — the um-api area

Written to be picked up cold, with no memory of the session that produced it. Read
[`PLAN.md`](PLAN.md) for what this repo is and [`RESUME.md`](RESUME.md) for where the whole
rewrite stands; this file is only about the area in flight and how to work on it from here.

**Check this file against `git log` before believing it.** The previous version of it claimed
"Step 2 is not committed" for six days after that work landed as `20e8207` — the doc was written
at 18:19 and the commit came at 20:50 the same evening. Sessions here tend to end when they run
out of budget rather than at a tidy stopping point, so the doc gets written before the last
commits rather than after. `git log --oneline`, `git status`, and file mtimes are the truth.

State as of 2026-09-11: the requests lane closed that day — all 21 operations — and `main` is
some way ahead of `origin/main` with nothing pushed. `git log --oneline origin/main..HEAD` is the
count; a number written here is wrong the moment the commit carrying it lands, which is half of
why this file drifts.

This file and [`RESUME.md`](RESUME.md) were written *after* the work that session rather than
before it, for once. Check them against `git log` anyway.

---

## Where to work

The repo is **not on the machine Claude Code is running from**. It is on the host `mini`:

```bash
ssh joe@10.10.10.10                    # works, and the repo is joe's
ssh root@mini.tail43a03a.ts.net        # 100.123.56.86, over Tailscale
```

Two routes, and they are not equivalent. Over **Tailscale**, `root` is the only user the policy
permits — `joe` and `minijoe` are refused — so every command that writes has to go through
`runuser -u joe --`, or it leaves root-owned files in a user's tree and git starts reporting
dubious ownership. Over the **LAN address `10.10.10.10`, `joe` connects directly**, which avoids
the whole problem; prefer it when it is reachable.

```
/home/joe/unified-media     this repo
/home/joe/unified-media-legacy        the old app reference, v0.11.2, running in Docker
```

**The reference repo is read-only.** `PLAN.md` is explicit that a conversion into a separate repo
needs nothing from the original but source to read — earlier drafts added shadow seams and kill
switches to it and those were a mistake. Read it as much as you like; never write to it. Its route
source of truth is `app/src/app/api/**/route.ts`; everything under `app/.next/` is build output and
a stale duplicate of it.

Note also: the `unified-frontend-docs-v0.9.1` bundle in the Windows machine's `Downloads` is
**stale** (June, v0.9.1) and describes paths like `/home/minijoe/dev/unified-frontend` that do not
exist. Its `docs/stack-audit.md` also carries live API keys and passwords in plaintext. It is not
a source of truth for anything.

## Running things

There is no cargo, rustc, node or npm on the host — everything is in a container.

```bash
# Normal case.
/home/joe/unified-media-work/cargo.sh /home/joe/unified-media test --offline --workspace
/home/joe/unified-media-work/cargo.sh /home/joe/unified-media clippy --offline --all-targets --all-features -- -D warnings
/home/joe/unified-media-work/cargo.sh /home/joe/unified-media fmt --all
```

CI also runs rustdoc with warnings denied, and `cargo.sh` cannot pass `RUSTDOCFLAGS`, so that one
is by hand. **It is the gate that goes red unnoticed**: it sat at 20 errors from 2026-09-11 to
2026-09-23 because none of the three commands above touch it. `--keep-going` matters — without it
rustdoc stops at the first failing crate and looks like one error.

```bash
docker run --rm --user "$(id -u joe):$(id -g joe)" -e CARGO_HOME=/cargo -e RUSTDOCFLAGS="-D warnings" \
  -v /home/joe/unified-media-work/.cargo-home:/cargo -v /home/joe/unified-media:/w -w /w unified-media-build:1 \
  cargo doc --offline --workspace --no-deps --keep-going
```

What breaks it, both kinds seen: **a public module doc linking a private item** (write the name
as a plain code span — `admin_refusal`, not [`admin_refusal`]), and **a link left behind when code
moves to a crate** (`crate::paths` after `um-storage` took it). A lower crate cannot link upward
at all — `um-db` naming `um_grab::…` is a code span, not a link.

### When a sqlx query changes

`cargo.sh` cannot pass environment variables, and the sqlx macros need two. Mirror it by hand:

```bash
docker run --rm --user "$(id -u joe):$(id -g joe)" \
  -e CARGO_HOME=/cargo \
  -e DATABASE_URL=sqlite:///w/target/dev.db \
  -e SQLX_OFFLINE_DIR=/w/.sqlx \
  -v /home/joe/unified-media-work/.cargo-home:/cargo \
  -v /home/joe/unified-media:/w -w /w unified-media-build:1 \
  cargo test --offline --workspace
```

`target/dev.db` is the scratch database the macros check against. **There is no `sqlite3` binary
on the host**, so build it with `/home/joe/unified-media-work/mkdevdb.py`, which applies every migration in
order:

```bash
python3 /home/joe/unified-media-work/mkdevdb.py /home/joe/unified-media   # 5 migrations, 36 tables
```

Commit the `.sqlx/*.json` files that appear. Stale ones are not pruned, so delete `.sqlx/` first
if a query was removed — but **recreate the empty directory before building**. A
`SQLX_OFFLINE_DIR` that does not exist is a hard error, not a fall-back to live checking:
every macro in the crate fails with `sqlx offline path does not exist`, which reads like 172
unrelated query errors. `rm -rf .sqlx && mkdir .sqlx` is the whole fix.

A clean regeneration is worth doing whenever an existing query changes, because it also drops
entries nothing references any more — three went on 2026-09-11, and two of those had been orphaned
by work from some earlier session.

**`query_as!` checks a literal, so a query with a variable clause has to be written out per
branch.** `items_by_type` is two near-identical queries because `type = ?` and
`type IN ('movie','series')` cannot be one; the reference builds that string at runtime and
cannot. Expect the column list to be repeated — that is the existing convention in
`queries/media.rs`, not a shortcut.

### Working two areas at once

`git worktree` plus one branch per area. Two ran in parallel on 2026-09-07 and merged without a
conflict, because the split was by file ownership rather than by feature:

```bash
git worktree add -b lane/<area> /home/joe/unified-media-work/<name> main
python3 /home/joe/unified-media-work/mkdevdb.py /home/joe/unified-media-work/<name>    # each worktree needs its own
```

Each worktree gets its own `target/`, so a cold build costs ~50s per lane; the cargo registry
cache under `/home/joe/unified-media-work/.cargo-home` is shared. Give each lane the files it owns and say
plainly which files belong to someone else. `lane/account-watch` and `lane/qbit-party` are the two
that have been merged; their worktrees are still on disk at `/home/joe/unified-media-work/lane-a` and `lane-b`
and can be removed with `git worktree remove` whenever.

### Pointing the contract harness at the running old app

Two non-obvious things, both of which cost time to rediscover:

```bash
/home/joe/unified-media-work/cargo.sh /home/joe/unified-media build --offline -p um-contract --bin um-contract

docker run --rm --user "$(id -u joe):$(id -g joe)" \
  --network unified-media_default \
  -v /home/joe/unified-media:/w -w /w unified-media-build:1 \
  ./target/debug/um-contract run \
    --manifest tools/um-contract/manifests/unified-media.toml \
    --base-url http://unified-frontend:3001/unified
```

`--network` is required: Docker isolates user-defined bridge networks from each other, so the
cargo container cannot reach the app's, and the host's `127.0.0.1:3001` publish is not the cargo
container's loopback either. The `/unified` suffix is the app's `basePath`.

Without credentials the user and admin tiers skip rather than fail, so an anonymous run is a
useful smoke test on its own: **7 pass, 18 skip**. Set `UMC_USER_USERNAME` / `UMC_USER_PASSWORD`
and `UMC_ADMIN_USERNAME` / `UMC_ADMIN_PASSWORD` to run the rest.

### Measuring the reference directly

The app is running, and `curl` settles a question in seconds. Do that rather than reasoning about
what the old app probably does — it has now caught more wrong claims than any other technique,
including several this repo had written down as settled fact.

```bash
curl -s 'http://127.0.0.1:3001/unified/api/media/items?limit=2'
```

**Stay on refusal paths.** Every measurement taken so far writes nothing: a 400, a 403, a 404, a
307. Creating or joining a party, or posting progress, writes to the **live** database. Do not.

## What is committed

Steps 0 through 8. The whole workspace: **1083 tests, zero failures, 22 ignored**, clippy
`-D warnings` clean, fmt clean, every file owned by `joe`.

| Step | Area | Where |
| --- | --- | --- |
| 1 | Auth core | `crates/um-auth`, `routes/auth.rs` — `62e4961`, written up in [`auth-model.md`](auth-model.md) |
| 2 | Public read surface | `routes/{media,search,tmdb}.rs` — `20e8207` |
| 3 | Account surface | `routes/account.rs`, `um-db` `{queries,writes}/account.rs` — `b7984fb`..`e02ba5b` |
| 4 | Watch state | `routes/watch.rs`, `um-db` `{queries,writes}/watch.rs` — same range |
| 6 | Downloads (qbit proxy) | `routes/qbit.rs` — `94280e7`, `3b3414c` |
| 7 | Party play | `routes/party.rs` — `6a5cd99`..`fc073a4` |
| 8 | Requests lane, all 21 ops | `routes/{requests,profiles,grab,jobs,season}.rs` — `ee70a07`..`770fb82` |

Test files under `services/um-api/tests/`: `auth` 12, `media` 18, `tmdb` 15, `account` 43,
`watch` 20, `party` 29, `qbit` 24, `requests` 28, `profiles` 18, `grab` 14, `approval` 19,
`season` 11, plus `refusal_ordering.rs` at 3.

`tests/common/mod.rs` holds what was identical across every suite: the app under test, the user
and session fixtures, and the request and response plumbing. Fixtures that genuinely differ stay
in the suite that needs them — watch sets a device name, party returns a cookie, auth takes a
role — and a local definition shadows the glob `use common::*`, so a suite can keep its own
`send` or `get` beside the shared ones.

### How steps 3, 4, 6 and 7 actually got here

They were written in one 20-minute burst on 2026-09-01 that ran out of budget before verifying
anything, and sat uncommitted for six days. `8ec6c18` checked them in unverified, on purpose and
labelled as such, so that two lanes could branch from a fixed base and test them. **Everything
after `8ec6c18` is that verification**, and it changed real behaviour rather than only adding
cases. Read the diffs `8ec6c18..HEAD` on `routes/{watch,party,qbit}.rs` before trusting anything
about how those routes came to look the way they do.

## The refusal-ordering bug, which is a class and not an incident

Found at six call sites across three files, by two lanes working independently, after the code had
already passed clippy and fmt.

The reference's handlers run `verifyOrigin()` **first**, then `requireAuth()` or `requireAdmin()`,
then read the body. Taking `RequireUser` or `RequireAdmin` as an **axum extractor** inverts the
first two, because an extractor rejection runs before the handler body executes. The visible
effect is that an anonymous cross-origin request gets 401 where the reference gives 403 — which
tells a cross-origin probe whether the browser it came from is signed in, before refusing it.

Measured on the reference:

```
POST /unified/api/party/join, Origin: https://evil.example, no cookie  -> 403 {"error":"Forbidden"}
POST /unified/api/party/join, no Origin, no cookie                     -> 307
```

Fixed in `watch.rs` (`progress`), `party.rs` (`create`, `join`, `end`, `leave`) and `qbit.rs`
(`proxy_post`) by taking `MaybeSession` and calling `routes::account::mutating_session`, which
runs the checks in the reference's order. **Two of the six sites carried a comment claiming the
inversion was an accepted deviation.** It was not; nobody had measured it.

Two exceptions, both deliberate:

* **`GET /api/party/{partyId}`** has no `verifyOrigin()` in the reference, so it keeps
  `RequireUser` and checks only the password-change half by hand. Adding an origin check would
  refuse a cross-origin read the reference serves.
* **`proxy_get`** in `qbit.rs` is unchanged for the same reason.

While fixing the party routes: **`party.rs` had no `force_pw_change` check at all**, so an account
owing a password change could open, join, end and leave parties and read member lists.
`requireAuth()` refuses all five. `mutating_session` closes it.

**The lesson worth carrying.** All six sites passed `clippy -D warnings` and `fmt --check` with the
bug in place. The gates cannot see this class. Only tests written against measured reference
behaviour found it.

**It is checked now.** `services/um-api/tests/refusal_ordering.rs` puts every gated route through
a cross-origin request and asserts the origin refuses it before the session is considered.
Inverting the order inside `handover_session` fails two of its three cases, which is how it was
confirmed to catch the bug rather than merely pass alongside it. **A new gated route belongs in
that table**; nothing else covers it, and the table is the only place the property is stated.

## Departures from the reference, all recorded in PLAN.md

Settled. Reopen deliberately if at all.

1. **Gated routes answer 401/403 as JSON**, where the reference redirects `307` to `/`. A
   non-admin and an off-network admin still get an identical 403, so route existence does not
   leak. `um-contract compare` diffs on every gated route; the `ts-gate` tag exists to exclude it.
2. **Auth lives in a shared crate**, not only in `um-api`.
3. **`?limit=1.5` on `/api/media/items` truncates** and **`?page=abc` on `/api/search` falls back
   to page 1**, where the reference answers 500 to both.
4. **Wrong-typed body fields on the three party POSTs.** The party routes deserialize into typed
   structs, and serde rejects what JavaScript carries forward. All three are refusals on both
   sides and none writes a row:

   | body | reference | new |
   | --- | --- | --- |
   | `/api/party` `{"mediaId": 5}` | 400 Media item not found | 400 mediaId is required |
   | `/api/party/join` `{"joinCode": 5}` | 404 Party not found | 400 joinCode or partyId is required |
   | `/api/party/guest-session` `{"joinCode": 5}` | **500** | 400 joinCode is required |

   The 500 is a real TypeError — the route reaches `.toUpperCase()` on a number.
5. **Trailing-slash trim on `NEXT_PUBLIC_APP_URL`**; the reference yields `https://host//play/…`.
6. **UTF-8 character counts** where JavaScript counts UTF-16 units, for display names, guest names
   and the demographics fields. Characters is the closer of the two available answers.

### Reference bugs reproduced rather than fixed

* `/api/media/filters` always answers `genres: []` — the reference builds the set and discards it.
* `/api/tmdb/tv/{id}/season/{n}` answers `200 {"episodes": []}` for every failure including an
  unset token, so a caller cannot tell an outage from an empty season.
* **Join codes are case-folded on one route and not the other.** `/api/party/guest-session`
  upper-cases before lookup; `/api/party/join` does not, so a lowercase code that works from an
  invite link fails from the join box.

## What is next

7. ~~Party play~~ — done.
8. ~~Requests and grab confirmation~~ — done, all 21 operations, `ee70a07`..`770fb82`. What it
   is and the five rules inside it are in [`RESUME.md`](RESUME.md); the pipeline it runs on is
   `crates/um-grab`.
9. **Admin** — 75 operations, the long mechanical stretch, all behind the network gate.
10. **Deep-health and Web Push.** Push is the known-unported piece: it needs VAPID signing and a
    subscription table.

## Gotchas that have already bitten

* **Derive the auth matrix, do not read it off prose.** Parse each `route.ts` per exported
  handler for `requireAdmin` / `requireAuth` / `getSession`, then check every disagreement by
  hand. Two classes of false answer showed up: auth calls mentioned in **comments**, and one file
  (`/api/quality-profiles/[id]`) that does auth in a **module-scope helper** above its handlers,
  which a per-handler scan cannot see. It is the only such file, but the sweep for it is cheap.
* **A comment claiming something was measured is not a measurement.** Two of the six
  refusal-ordering sites were annotated as deliberate. Re-measure claims of the form "the
  reference does X" before building on them.
* **`[^;]` matches newlines.** A regex meant to strip single-line `import` statements swallowed
  whole files and reported zero results, which looked like a clean answer. Use `[^;\n]`.
* **Anchor scripted edits on structure, not on a named successor.** Bounding a YAML block by "the
  next path I happen to know about" swallowed an unrelated route that sat in between; bounding
  `servers:` by `paths:` swallowed the whole `tags:` list. Assert on every anchor and let it fail
  loudly.
* **Do not nest heredocs through `ssh`.** Escaping fights apostrophes and backslashes, and `\&`
  leaked into a Rust source file. Write the script locally, `cat` it through `ssh ... tee`.
* **A successful sign-in clears the rate-limit bucket**, so a rate-limit test driven with correct
  credentials can never trip. Use distinct unknown usernames — which also keeps it fast, because
  the repeated-failure delay is counted per username, not per address.
* **`forgot-password` answers 200 even when rate-limited**, alone among the limited routes. A
  status that changed on breach would confirm that an address is being targeted.
* **`clippy::result_large_err` rejects `Result<T, Response>`.** An axum `Response` is 128 bytes and
  a helper returning one as its error fails `-D warnings`. Return `Option` and use `let … else` at
  the call site; it reads better anyway.
* **`Option<Json<T>>` does not match `await req.json().catch(() => null)`.** The reference consults
  no `Content-Type` and folds every parse failure into the route's own missing-field message. The
  extractor answers 415 for a JSON body sent as `text/plain` and a plain-text 400 for malformed
  JSON, and a non-JSON refusal body is not in the contract. Measured, three ways, on
  `guest-session`. Use `account::json_body` or a local equivalent.
* **A "recommendation" that reads like an algorithm may not be one.** `getSimilarItems` filters
  candidates to those sharing at least one genre and pads the rest from the same type, with no
  scoring at all. It was ported as-is; do not "fix" it into a ranker without deciding to.
* **`um-media`'s `the_concurrency_cap_bounds_encoding_not_spawning` is flaky.** Timing sensitive,
  fails occasionally under the full parallel suite, passes when run alone. It predates all of this
  work. Worth fixing or marking; do not let it eat a debugging session.

### Gotchas found while porting the requests lane

* **A crate must be listed twice in all three Dockerfiles**, not once: in the `COPY` block *and*
  in the loop that writes a stub `src/lib.rs`. `crates/um-auth` was in the first and not the
  second from the day it was created, so every service image had been failing to build since —
  `failed to load manifest for workspace member /build/crates/um-auth`, at the dependency-cache
  layer. Fixed in `1fd1033` and verified by building all three images to completion. **Build one
  image after adding a crate**; nothing else catches this.
* **`(?i-u:…)` cannot hold an unescaped `.`.** The `regex` crate rejects the pattern outright
  rather than compiling it, because with Unicode mode off a `.` can match invalid UTF-8.
  `crates/um-rank/src/js.rs` says so at the top and it still cost three failing tests. Use
  `(?i:…)` when the pattern needs a `.` and its literals are all ASCII — folding is identical
  there, and the divergence that module warns about needs a non-ASCII literal or an ASCII-class
  escape.
* **`clippy::result_large_err` rejects an `axum::Response` in an error position.** `Refusal` is a
  one-byte enum for exactly this reason. Where there is no small enum to return — a refusal
  carrying a computed `Retry-After`, say — box it: `Result<T, Box<Response>>`.
* **An `#[allow(...)]` inserted by line number lands inside the doc comment** and compiles
  anyway, because doc comments are attributes too. It reads as a broken comment. Put it directly
  above the `fn`.
* **A dropped `MockServer` is not a dead port.** wiremock pools its servers, so dropping one to
  get "nothing listening here" hands the port to the next test's mock, and both tests fail in ways
  that point at the route rather than the fixture — one gets a stray 500, the other a request it
  asserted would never arrive. Use `http://127.0.0.1:1` for a refused connection.
* **A test that asserts a row's status after a fire-and-forget grab is racing it.** The background
  task releases the claim when it fails, which under the test router it always does, so the row
  goes back to `wanted` at an unpredictable moment. Assert the response's `pickGrabbed` instead —
  it is set only when the synchronous claim succeeded, which is the property worth pinning.

## Open threads worth a look

* **`routes::admin_refusal` still duplicates `RequireAdmin`.** It moved out of `routes/qbit.rs`
  into `routes/mod.rs` when the profile routes needed it too, which is one module closer to the
  right home and not the right home: that is beside `RequireAdmin` in `um-auth`, so that it and
  `account::mutating_session` differ only in which gate they run.
* **`party::parse_body` and `account::json_body` are not the same function.** `json_body` returns
  untyped `Value` and lets each route apply its own `typeof` guards, which is what makes account
  and watch match the reference on wrong-typed fields; `parse_body` deserializes into a typed
  struct, which is where departure 4 above comes from. Switching party to `json_body` plus
  per-field accessors would close that gap — at the cost of reproducing a 500. Left as is.
* `um-media`, `um-indexer` and `um-automation` still check nothing. The crate they would use now
  exists; wiring them up is not scheduled anywhere in the plan and probably should be.
* `contracts/openapi.yaml` describes the *reference's* auth model. As `um-api` implements each
  group, the 401/403 departure means the contract's `AuthRedirect` responses stop describing the
  new services. Decide per group whether to record both or to tag and exclude.
* **Nothing machine-reads `contracts/openapi.yaml` yet.** `um-contract` runs off a hand-written
  TOML manifest and `manifest.rs` says the manifest is to be generated from the YAML later. Until
  that happens the contract can drift from the manifest silently — the YAML not parsing at all
  went unnoticed for exactly that reason.
* **No `um-contract` cases exist for anything built so far.** All seven route groups are covered by
  unit and route tests, but the harness compares a *live* implementation against the contract, and
  pointing it at `um-api` needs the service running with a seeded database. That is the gap
  between "our tests pass" and "it answers what the contract says".
* **`um-media`'s `session::tests::the_concurrency_cap_bounds_encoding_not_spawning` is flaky under
  load.** It failed twice during full-workspace runs on 2026-09-11 and passed every time in
  isolation and on a clean re-run. It is timing-dependent rather than broken, it predates the
  requests lane, and it will redden CI at random until someone makes it wait on a condition
  instead of a duration.
* **Nothing machine-checks `um-api` against the contract yet**, and the requests lane did not
  change that. Every group has unit and route tests; none has `um-contract` cases, because the
  harness compares a *live* service against the YAML and pointing it at `um-api` needs the service
  up with a seeded database. That gap is now 21 operations wider than it was.
* **Nothing is pushed.** `main` is 11 commits ahead of `origin/main`.
