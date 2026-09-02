# Continuation — the um-api area

Written to be picked up cold, with no memory of the session that produced it. Read
[`PLAN.md`](PLAN.md) for what this repo is and [`RESUME.md`](RESUME.md) for where the whole
rewrite stands; this file is only about the area in flight and how to work on it from here.

**Steps 0 and 1 are committed. Step 2 is not.** `git status` shows the public read surface as
working-tree changes on `main`, which is now three commits ahead of `origin/main`. Whether that
lands is the first decision on picking this up.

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
/home/joe/unified-media-rs     this repo
/home/joe/unified-media        the TypeScript reference, v0.11.2, running in Docker
```

**The reference repo is read-only.** `PLAN.md` is explicit that a conversion into a separate repo
needs nothing from the original but source to read — earlier drafts added shadow seams and kill
switches to it and those were a mistake. Read it as much as you like; never write to it.

Note also: the `unified-frontend-docs-v0.9.1` bundle in the Windows machine's `Downloads` is
**stale** (June, v0.9.1) and describes paths like `/home/minijoe/dev/unified-frontend` that do not
exist. Its `docs/stack-audit.md` also carries live API keys and passwords in plaintext. It is not
a source of truth for anything.

## Running things

There is no cargo, rustc, node or npm on the host — everything is in a container.

```bash
# Normal case.
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs test --offline --workspace
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs clippy --offline --all-targets --all-features -- -D warnings
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs fmt --all
```

### When a sqlx query changes

`cargo.sh` cannot pass environment variables, and the sqlx macros need two. Mirror it by hand:

```bash
docker run --rm --user "$(id -u joe):$(id -g joe)" \
  -e CARGO_HOME=/cargo \
  -e DATABASE_URL=sqlite:///w/target/dev.db \
  -e SQLX_OFFLINE_DIR=/w/.sqlx \
  -v /home/joe/rs-wt/.cargo-home:/cargo \
  -v /home/joe/unified-media-rs:/w -w /w um-rust:1 \
  cargo test --offline --workspace
```

`target/dev.db` is the scratch database the macros check against. **There is no `sqlite3` binary
on the host**, so build it with Python:

```python
import glob, os, sqlite3
R = "/home/joe/unified-media-rs"
db = f"{R}/target/dev.db"
if os.path.exists(db): os.remove(db)
con = sqlite3.connect(db)
for path in sorted(glob.glob(f"{R}/migrations/*.sql")):
    con.executescript(open(path, encoding="utf-8").read())
con.commit(); con.close()
```

Commit the `.sqlx/*.json` files that appear. Stale ones are not pruned, so delete `.sqlx/` first
if a query was removed.

**`query_as!` checks a literal, so a query with a variable clause has to be written out per
branch.** `items_by_type` is two near-identical queries because `type = ?` and
`type IN ('movie','series')` cannot be one; the reference builds that string at runtime and
cannot. Expect the column list to be repeated — that is the existing convention in
`queries/media.rs`, not a shortcut.

### Pointing the contract harness at the running TypeScript app

Two non-obvious things, both of which cost time to rediscover:

```bash
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs build --offline -p um-contract --bin um-contract

docker run --rm --user "$(id -u joe):$(id -g joe)" \
  --network unified-media_default \
  -v /home/joe/unified-media-rs:/w -w /w um-rust:1 \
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
what the TypeScript probably does — it has now caught four claims that were wrong, two of them in
this repo's own contract.

```bash
curl -s 'http://127.0.0.1:3001/unified/api/media/items?limit=2'
```

## What is committed

* `753f78a` — the contract's auth matrix re-recorded against the reference.
* `62e4961` — the auth core in `crates/um-auth`, with `login` / `logout` / `me` on `um-api`.

Full write-up of both in [`auth-model.md`](auth-model.md), including what the sign-in path is
careful about and why the order of its checks is the substance.

## What is uncommitted: the public read surface

Ten operations, all `x-auth-level: public`, all measured against the running app rather than read
off the TypeScript: `media/items` (three queries behind one route), `media/items/{id}`,
`media/items/{id}/similar`, `media/filters`, `search`, and all five of `tmdb/*`.

**788 tests, zero failures**, clippy `-D warnings` clean, fmt clean, all files owned by `joe`.
Baseline before this work was 748.

New files: `crates/um-clients/src/tmdb/{browse,detail}.rs`,
`services/um-api/src/routes/{media,search,tmdb}.rs`,
`services/um-api/tests/{media_routes,tmdb_routes}.rs`, and **9 new `.sqlx/*.json`**.
Modified: `crates/um-db/src/queries/media.rs`, `crates/um-clients/src/tmdb/mod.rs`,
`services/um-api/src/{lib,main,state}.rs`, `services/um-api/src/routes/{mod,auth}.rs`,
`services/um-api/Cargo.toml`, `contracts/openapi.yaml`, `docs/PLAN.md`.

### Where the shape came from

* **`/api/media/items` is three different queries behind one route**, dispatching on which
  parameters are set: `q` wins and ignores `type` and `offset`; then `type`, paginated; then
  recently-added, which ignores `offset`. It is not a consistent three-mode endpoint and porting
  it as one would change results.
* **Query-parameter coercion is copied per route, not unified.** `/api/media/items` clamps `limit`
  with `Number()` and `/api/media/items/{id}/similar` clamps its `limit` with `parseInt()`. They
  disagree: `Number('')` is `0` and `parseInt('')` is `NaN`; `Number('12abc')` is `NaN` and
  `parseInt('12abc')` is `12`. `routes/mod.rs::params` implements both and says which is which.
* **The genre matching is in `um-api`, not `um-db`.** `similar_items` needs to parse the `genres`
  JSON text column, and `um-db` hands JSON columns up as strings without decoding them anywhere else.
  The crate exposes `similar_subject` / `genred_by_year` / `same_type_by_year` and the service
  composes them.
* **`um-clients::tmdb` grew two submodules.** `browse` for the feeds the UI pages through, `detail`
  for the curated projections its detail pages render. Deliberately not folded into the existing
  `Movie` / `TvShow` types, which model what the *enricher* reads; the reference draws the same
  line with its own `tmdbFetch` per route file.

### Things confirmed against the running app, not assumed

* `MediaItem.genres` is serialised as **JSON text**, not an array — the route does `SELECT *` and
  passes the column through. The contract said `array` and now says `string`.
* `popularity`, `vote_average` and `vote_count` come back on every item and the contract listed
  none of them. Added.
* `externalIds.tvdb_id` on `/api/tmdb/tv/{id}` is a **number** (`121361` for Game of Thrones). The
  contract said `string`. Fixed.
* `/api/media/filters?type=` returns the **whole library's** years, not none: the reference picks
  its query with a truthiness test, so an empty string takes the unscoped branch.
* `/api/media/items/{id}/similar` on an unknown id is `200 []`, not `404`.

### Two departures, both recorded in PLAN.md

Neither is a judgement call left open — both are in the "differs on purpose" list with their
reasons, and both exist because the reference answers **500** to a malformed query parameter:
`?limit=1.5` on `/api/media/items` (the clamp never rounds, so the float reaches SQLite) and
`?page=abc` on `/api/search` (`Math.max(1, NaN)` is `NaN`, sent to TMDB as `page=NaN`). Here the
first truncates and the second falls back to page 1.

### Two reference bugs reproduced rather than fixed

Also in PLAN.md, and deliberate: `/api/media/filters` always answers `genres: []` (the reference
builds the set and discards it, and nothing reads the field), and
`/api/tmdb/tv/{id}/season/{n}` answers `200 {"episodes": []}` for every failure including an unset
token, so a caller cannot tell an outage from an empty season.

### One thing fixed in passing

`contracts/openapi.yaml` **did not parse.** A plain multi-line YAML scalar may not contain `': '`,
and the `qbit` tag description did — so the file had never loaded in a strict parser. Nothing had
noticed because `um-contract` reads its TOML manifest instead, and `manifest.rs` says that manifest
is meant to be generated from this file later, at which point it would have. The description is now
a block scalar and the file parses: 141 operations.

## Decisions already taken

Both are in [`auth-model.md`](auth-model.md) with their costs, and both are in `PLAN.md`'s
"differs on purpose" list. They are settled, not open — reopen them deliberately if at all.

1. **Gated routes answer 401/403 as JSON**, where the reference redirects `307` to `/`. The
   property worth keeping is kept: a non-admin and an off-network admin get an identical 403, so
   route existence still does not leak. The cost is that `um-contract compare` will diff on every
   gated route; that is what the `ts-gate` tag exists to exclude.
2. **Auth lives in a shared crate**, not only in `um-api`. `um-media`, `um-indexer` and
   `um-automation` check nothing, and `um-api` growing its own auth would not change that. The
   compose-internal posture stays as defence in depth rather than as the only defence.

## What is next

The plan, in order. Steps 3 onward are unstarted.

3. **Account surface** — `profile/*`, sessions list and revoke, change/forgot/reset password,
   `auth/history`.
4. **Watch state** — `media/progress`, `media/resume`. First user-gated writes.
5. **Requests and grab confirmation** — `requests/*`, `grab/*`, `jobs/{id}`,
   `automation/profiles`, `quality-profiles` (which has an admin-vs-user split inside one file).
6. **Downloads** — the qbit proxy surface.
7. **Party play** — WebSocket; the only realtime piece and the least like the rest.
8. **Admin** — 75 operations, the long mechanical stretch, all behind the network gate.
9. **Deep-health and Web Push.** Push is the known-unported piece: it needs VAPID signing and a
   subscription table.

## Gotchas that have already bitten

* **Derive the auth matrix, do not read it off prose.** Parse each `route.ts` per exported
  handler for `requireAdmin` / `requireAuth` / `getSession`, then check every disagreement by
  hand. Two classes of false answer showed up: auth calls mentioned in **comments**, and one file
  (`/api/quality-profiles/[id]`) that does auth in a **module-scope helper** above its handlers,
  which a per-handler scan cannot see. It is the only such file, but the sweep for it is cheap.
* **`[^;]` matches newlines.** A regex meant to strip single-line `import` statements swallowed
  whole files and reported zero results, which looked like a clean answer. Use `[^;\n]`.
* **Anchor scripted edits on structure, not on a named successor.** Bounding a YAML block by "the
  next path I happen to know about" swallowed an unrelated route that sat in between; bounding
  `servers:` by `paths:` swallowed the whole `tags:` list. Assert on every anchor and let it fail
  loudly.
* **Do not nest heredocs through `ssh`.** Escaping fights apostrophes and backslashes, and `\&`
  leaked into a Rust source file. Write the script locally, `cat` it through `ssh ... tee`. This
  bites again the moment a patch script contains triple-quoted Rust with its own apostrophes.
* **A successful sign-in clears the rate-limit bucket**, so a rate-limit test driven with correct
  credentials can never trip. Use distinct unknown usernames — which also keeps it fast, because
  the repeated-failure delay is counted per username, not per address.
* **`clippy::result_large_err` rejects `Result<T, Response>`.** An axum `Response` is 128 bytes and
  a helper returning one as its error fails `-D warnings`. Return `Option` and use `let … else` at
  the call site; it reads better anyway.
* **A "recommendation" that reads like an algorithm may not be one.** `getSimilarItems` filters
  candidates to those sharing at least one genre and pads the rest from the same type, with no
  scoring at all — an item sharing five genres does not outrank one sharing a single genre. It was
  ported as-is; do not "fix" it into a ranker without deciding to.

## Open threads worth a look

* **Step 2 is not committed.** It is one coherent change and would commit cleanly as one. Do not
  add AI attribution to the commits.
* `um-media`, `um-indexer` and `um-automation` still check nothing. The crate they would use now
  exists; wiring them up is not scheduled anywhere in the plan and probably should be.
* `contracts/openapi.yaml` describes the *reference's* auth model. As `um-api` implements each
  group, the 401/403 departure means the contract's `AuthRedirect` responses stop describing the
  Rust side. Decide per group whether to record both or to tag and exclude.
* **Nothing machine-reads `contracts/openapi.yaml` yet.** `um-contract` runs off a hand-written
  TOML manifest and `manifest.rs` says the manifest is to be generated from the YAML later. Until
  that happens the contract can drift from the manifest silently — the YAML not parsing at all
  went unnoticed for exactly that reason.
* The read surface has no `um-contract` cases of its own. The ten operations are covered by unit
  and route tests here, but the harness compares a *live* implementation against the contract, and
  pointing it at `um-api` needs the service running with a seeded database.
