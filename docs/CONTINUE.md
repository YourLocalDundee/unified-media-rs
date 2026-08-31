# Continuation — the um-api area

Written to be picked up cold, with no memory of the session that produced it. Read
[`PLAN.md`](PLAN.md) for what this repo is and [`RESUME.md`](RESUME.md) for where the whole
rewrite stands; this file is only about the area in flight and how to work on it from here.

**Everything described below is uncommitted.** Nothing has been committed and nothing pushed.
That is deliberate — the work was never asked to land — but it is the first decision to make on
picking this up.

---

## Where to work

The repo is **not on the machine Claude Code is running from**. It is on the host `mini`, reached
over Tailscale:

```bash
ssh root@mini.tail43a03a.ts.net        # 100.123.56.86
```

`root` is the only user the tailnet policy permits — `minijoe`, `joe` and everything else are
refused. But the repo belongs to `joe`, so **every command that writes must go through
`runuser -u joe --`**, or it leaves root-owned files in a user's tree and git starts reporting
dubious ownership. Reading as root is fine.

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
what the TypeScript probably does — it has already caught two claims in this repo's own docs that
were wrong.

```bash
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:3001/unified/api/media/items?limit=2
```

## What is done, and uncommitted

Baseline before this work: 643 tests. **Now 748, zero failures**, clippy `-D warnings` clean, fmt
clean, all files owned by `joe`.

`git status` is 17 tracked files modified, plus untracked: `crates/um-auth/` (12 source files),
`crates/um-db/src/writes/{auth,sessions}.rs`, `docs/auth-model.md`,
`migrations/20260830000000_session_absolute_ttl.sql`, `services/um-api/src/{lib,state}.rs`,
`services/um-api/src/routes/`, `services/um-api/tests/`, and **11 new `.sqlx/*.json`**.

`docs/android-auto.md` and the `docs/PLAN.md` android-auto edit were already uncommitted before
this work started and are not part of it. The branch is `main`, one commit ahead of `origin/main`.

### Step 0 — the contract auth matrix

`contracts/openapi.yaml` now records what the reference actually does. It previously encoded the
pre-2026-08-25 forced-login model.

* 14 operations moved `user` → `public`, each also losing `security: [{ sessionCookie: [] }]` and
  a `3XX AuthRedirect` response a public route cannot produce. One moved to
  `public-optional-session`. Distribution is now **24 public / 2 optional / 40 user / 75 admin**.
* The `info.description` preamble was rewritten — it still described the removed `/login` wall —
  and now documents the **admin-network gate**, which had been recorded nowhere despite applying
  to all 75 admin operations.
* `/api/admin/invites` (3 operations) removed: purged from the reference in `dbfdec4`, so the
  contract described a surface that 404s. `POST /api/admin/users`, which replaced it, added.
* `servers:` records the reference's `basePath: '/unified'` without claiming it as the API root.
* `um-contract`'s `target.rs` was **fixed**, not documented around: `Url::join` follows RFC 3986,
  where an absolute path replaces the base's path, so `--base-url http://host/unified` silently
  sent every case one level too high and they all failed as transport errors — which reads like a
  dead host rather than a mis-aimed harness.
* The manifest and the mock target moved with it. Four cases asserted `307 → /login?from=…` on
  routes that now answer 200 or redirect to `/`.

The contract and the reference now agree operation-for-operation: **141 on each side, nothing
unmatched in either direction.**

### Step 1 — the auth core

`crates/um-auth` holds all of it, so the other services can reach the same answer:
`password`, `session`, `cookie`, `client_ip`, `admin_network`, `csrf`, `rate_limit`,
`device_name`, `extract` (`MaybeSession` / `RequireUser` / `RequireAdmin`), `middleware`.

`services/um-api` serves `POST /api/auth/login`, `POST /api/auth/logout`, `GET /api/auth/me`.

Full write-up in [`auth-model.md`](auth-model.md), including what the sign-in path is careful
about and why the order of its checks is the substance.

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

2. **The public read surface** — `media/items*`, `media/filters`, `media/items/{id}/similar`,
   `search`, all of `tmdb/*`. No auth dependency, so it can start immediately, and it is the
   browse path the 2026-08-25 change made load-bearing. Note `um-media` already serves the
   streaming and subtitle routes under its own shorter paths.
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
  leaked into a Rust source file. Write the script locally, `cat` it through `ssh ... tee`.
* **A successful sign-in clears the rate-limit bucket**, so a rate-limit test driven with correct
  credentials can never trip. Use distinct unknown usernames — which also keeps it fast, because
  the repeated-failure delay is counted per username, not per address.

## Open threads worth a look

* **Nothing is committed.** Steps 0 and 1 are one coherent change each and would commit cleanly
  as two. Do not add AI attribution to the commits.
* `um-media`, `um-indexer` and `um-automation` still check nothing. The crate they would use now
  exists; wiring them up is not scheduled anywhere in the plan and probably should be.
* `contracts/openapi.yaml` describes the *reference's* auth model. As `um-api` implements each
  group, the 401/403 departure means the contract's `AuthRedirect` responses stop describing the
  Rust side. Decide per group whether to record both or to tag and exclude.
