# The auth model um-api builds toward

`PLAN.md` §4 says auth comes first in the `um-api` area and points at the reference change of
2026-08-25. This is the worked-out version of that: what the model is, what the route matrix
actually says, and the two decisions taken before any handler was written.

## Reading is public; a short list is gated

The reference app used to gate everything. `src/proxy.ts` bounced any cookie-less request to
`/login` before a handler ran, and `requireAuth()` redirected again inside it. As of
unified-media `59a9c64` neither happens: browsing, search, metadata and streaming answer with no
session at all, there is no `/login` route left, and signing in is an inline header widget that
POSTs to `/api/auth/login`.

So the default for `um-api` is **optional-session**, and the gated set is the exception that has
to be asked for by name. Building it the other way round — gate by default, open up as needed —
reproduces the wall the reference deliberately removed, and it fails safe in the direction that
makes the app useless to anyone not signed in.

## The matrix

Recorded per-operation in `contracts/openapi.yaml` as `x-auth-level`. Across its 135
operations:

| Level | Count | Meaning |
| --- | --- | --- |
| `public` | 23 | No session consulted. `security: []`. |
| `public-optional-session` | 2 | Reads a session when present, degrades to un-personalized output when absent. Never 401. |
| `user` | 35 | `requireAuth()`, or a manual `getSession()` + 401. |
| `admin` | 75 | `requireAdmin()`: role **and** network. |

The 23 public operations are the browse/watch path — `media/items*`, `media/stream`, `media/hls`,
`media/filters`, `media/subtitles*`, `search`, all of `tmdb/*` — plus health and the
unauthenticated auth entry points. The 2 optional-session ones are `auth/logout` and
`media/series/{id}/next-episode`.

### Admin is gated on network, not just role

`requireAdmin()` also runs `isAdminNetwork()` against the client IP and redirects on failure,
indistinguishably from the role check — the two failures cannot be told apart from outside, which
is what stops route existence leaking. The default allowed ranges are the private ones
(`100.64.0.0/10` tailnet, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `127.0.0.0/8`),
overridable with `ADMIN_ALLOWED_CIDRS`. A correct admin password used from the public internet is
still refused.

This applies to all 75 admin operations and was previously recorded nowhere. `um-api` has to
implement it or it ships a materially weaker admin surface than the thing it clones.

## Two decisions

### Gated routes answer 401, not a redirect

The reference redirects `307 → /` rather than returning a status a client can branch on. A caller
doing `fetch()` and checking `res.ok` sees whatever `/` renders — typically a 200 with an HTML
body — and reads a refusal as a success. The contract's own preamble called this "almost
certainly not the contract this app wants to keep."

**`um-api` returns `401` (unauthenticated) and `403` (authenticated but not permitted) as JSON.**

This is a deliberate departure under the `PLAN.md` ground rule that departures are allowed and
written down. The cost is real and worth stating: `um-contract compare` will diff on every gated
route, so those cases need per-route tolerance or the old app-side expectation stays tagged `ts-gate`
and is excluded from shadow runs — which is what that tag already exists for.

The 403-vs-401 split is a second, smaller departure: the reference makes non-admin and
anonymous indistinguishable. Keeping that property matters more than the status code, so **403 is
returned for both a non-admin role and a failed network check**, with an identical body, and 401
only when there is no session at all.

### Session verification lives in a shared crate, not only in um-api

`um-media`, `um-indexer` and `um-automation` check nothing today. That is tolerable only while
they are unreachable from outside the compose network, and `um-api` implementing auth on its own
does not change it — it is a separate process on the same network.

**Auth goes in a crate (`um-auth`) that any service can depend on**, with `um-api` its first
consumer. The deployment posture — only `um-api` exposed, the rest compose-internal — stays as
defence in depth rather than as the only defence.

## How the matrix was derived

Not from prose. Every `route.ts` in the reference was parsed per exported handler and classified
by which of `requireAdmin` / `requireAuth` / `getSession` it calls, then that was diffed against
the contract. The result matched on 137 of 141 operations; the 4 disagreements were each read by
hand and the contract turned out to be right on all four:

- `POST /api/auth/login` — the `requireAuth` hits were in comments.
- `GET /api/auth/me` — `getSession()` + an explicit 401, which the contract legend defines as
  `user`, not as optional-session.
- `PATCH`/`DELETE /api/quality-profiles/{id}` — auth is in a module-scope helper above the
  handlers, so a per-handler scan does not see it. This is the only file in the reference that
  does that.

The derivation is worth re-running rather than trusting, and it is cheap. It also needs a second
pass for module-scope helpers, because a per-handler scan misses them by construction.

Anything the static read leaves ambiguous should be measured instead — the reference app is
running, and `curl` against it settles a question in seconds. That is how the public/gated split
above was confirmed, and how two claims in the contract were found to be wrong.

## What the pass changed

- 14 operations `user` → `public`, each also losing `security: [{ sessionCookie: [] }]` and a
  `3XX AuthRedirect` response that a public route can no longer produce.
- `media/series/{id}/next-episode` → `public-optional-session`.
- The `info.description` preamble, which still described the removed `/login` wall, rewritten —
  and the admin-network gate documented for the first time.
- `/api/admin/invites` (3 operations) removed: purged from the reference in `dbfdec4`, so the
  contract described a surface that answers 404. `POST /api/admin/users`, the flow that replaced
  it, added.
- `servers:` now records the reference's `basePath: '/unified'` without claiming it as the API
  root, which is where the services serve.
- The `/api/qbt` typo path: the contract carried this as an explicit to-verify item, since
  CLAUDE.md records it as a status-200 HTML body. Measured: it is **404** with an HTML body.
  Route registration does not depend on a session, so the authenticated case cannot differ. The
  useful half of the warning survives — the body is HTML, so a client parsing on `res.ok` alone
  still misreads it.

`um-contract`'s manifest and its mock target were updated in step with all of this: four cases
asserted `307 → /login?from=…` on routes that now answer 200 or redirect to `/`.

After the pass the contract and the reference agree exactly: 141 operations on each side, none
unmatched in either direction.

## What is built

`crates/um-auth` — everything below, and nothing that is specific to one service:

| Module | What it decides |
| --- | --- |
| `password` | The strength policy and bcrypt verification, at the reference's cost 12. |
| `session` | The three clocks, `resolve` / `create` / `destroy`. |
| `cookie` | Reading the session cookie, and writing it with the right attributes. |
| `client_ip` | Which `X-Forwarded-For` entry is the caller, given how many proxies are trusted. |
| `admin_network` | Whether an address may hold an admin session. |
| `csrf` | Whether an origin may make a state-changing request. |
| `rate_limit` | A sliding window, keyed by whatever the caller names, saved to the `rate_limits` table so a restart does not reset it. |
| `geo` | The country and city the audit trail records, from a local MMDB file (`GEOIP_DB_PATH`). |
| `device_name` | A human label for a session, for the sessions list. |
| `extract` | `MaybeSession`, `RequireUser`, `RequireAdmin`, and the refusals they return. |
| `middleware` | Resolves the session once per request and applies any cookie change. |

`services/um-api` serves `POST /api/auth/login`, `POST /api/auth/logout` and `GET /api/auth/me`.

### Two things worth knowing before extending this

**Resolution happens once, in middleware, not in the extractors.** It is a database read and
sometimes a write, so a handler taking two extractors would otherwise pay for it twice — and
rotation run concurrently would have the second call operating on an id the first already
replaced. The middleware puts the answer in request extensions and applies the cookie change on
the way out; the extractors only read it.

**An account that owes a password change is refused by both extractors and by the admin gate**, with
a 403 saying so. `GET /api/auth/me` still answers it (with `requiresPasswordChange`, which is what
sends the pages to `/change-password`), and `POST /api/auth/change-password` is the way out.

**A failure to resolve makes the caller anonymous rather than failing the request.** On a surface
where reading is public, a brief database problem should cost personalization, not the whole
site. Recording session activity is treated the same way: `last_seen` and the rolling expiry are
telemetry, and a service that opened the database read-only can still authenticate — it just
does not get to record the visit.

### What the sign-in path is careful about

Most of the rules exist to stop the endpoint answering a question it was not asked, and the order
is the substance:

1. **Origin first**, before the rate-limit bucket and before any credential is read — so a
   cross-origin attempt cannot burn another caller's allowance, and nothing is recorded. That is
   what makes the case safe to run against a live deployment.
2. **One 401 for both "no such account" and "wrong password"**, byte-identical, and bcrypt runs
   either way — against a real hash with no known preimage when the account does not exist — so
   the two cannot be separated by timing either.
3. **Suspension and the admin-network refusal are disclosed only after a correct password.**
   Otherwise a guesser with no password learns which accounts exist, which are suspended, and
   which are admins.
4. **A delay after repeated failures**, counted per username over five minutes and additive on
   top of bcrypt, rather than an immediate 429 that would show an attacker exactly where the
   threshold sits.
5. **A successful sign-in clears the bucket.** Without that, ten legitimate sign-ins in the
   window — several devices, or an app re-authenticating — trip the same lockout as ten wrong
   guesses.

bcrypt runs on `spawn_blocking`. At cost 12 it is roughly 250ms of CPU, and on the async runtime
that would block a worker thread; at the request rate a sign-in endpoint invites, it would starve
everything sharing it.

### The admin-network gate is checked per request, not at sign-in

`RequireAdmin` re-checks the source address on every request, not just when the session was
minted. A session created on the tailnet has to stop working the moment the cookie travels off
it, and checking only at sign-in would leave it valid anywhere for thirty days.
