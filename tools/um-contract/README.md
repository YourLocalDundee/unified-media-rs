# um-contract — the parity harness

A black-box contract suite that runs against a base URL. The same case list validates the
TypeScript app and each Rust service that reimplements a route group, and `compare` runs it against
two base URLs and diffs the responses, which is how the two implementations get held against each
other.

Cases are declarative. There are no hand-written test functions per route — a manifest describes
route, method, auth level, request body and expected shape, and the runner does the rest.

```
tools/um-contract/
  src/
    manifest.rs    case model, loading, validation
    target.rs      one base URL: HTTP, cookies, path rewrites
    auth.rs        login, session cookie, role verification
    runner.rs      selection, sessions, execution, compare orchestration
    assertions.rs  status / header / shape / subset / cookie checks
    compare.rs     two-target diff
    jsonpath.rs    the small path syntax tolerance rules use
    interp.rs      ${ENV_VAR} substitution
    stub.rs        TS-shaped mock target (see "The mock target")
  manifests/
    unified-media.toml
  tests/suite.rs   end-to-end tests of the runner itself
```

## Running it

```bash
cargo build -p um-contract --bins

# read-only, safe against a live deployment
export UMC_USER_USERNAME=... UMC_USER_PASSWORD=...
export UMC_ADMIN_USERNAME=... UMC_ADMIN_PASSWORD=...
./target/debug/um-contract run \
  --manifest tools/um-contract/manifests/unified-media.toml \
  --base-url http://localhost:3001
```

Subcommands:

| Command | What it does |
| --- | --- |
| `run` | Execute the selection against one base URL. |
| `compare` | Execute it against two and diff the responses. |
| `validate` | Parse and check the manifest. No network. |
| `list` | Print the cases a selection would run. |

Exit codes: `0` everything passed, `1` at least one case failed, `2` the run could not happen
(bad manifest, bad flag, login failure, refused target).

### Environment

Credentials are never in the manifest or on the command line.

| Variable | Meaning |
| --- | --- |
| `UMC_BASE_URL` | Default for `--base-url`. |
| `UMC_COMPARE_URL` | Default for `--compare-url`. |
| `UMC_USER_USERNAME` / `UMC_USER_PASSWORD` | Non-admin account. Must not be an admin — the runner checks and refuses. |
| `UMC_ADMIN_USERNAME` / `UMC_ADMIN_PASSWORD` | Admin account. Must actually hold the admin role. |
| `UMC_COMPARE_USER_*` / `UMC_COMPARE_ADMIN_*` | Override credentials for the second target only; falls back to the pair above. |
| `UMC_ORIGIN` / `UMC_COMPARE_ORIGIN` | `Origin` header override. Defaults to the base URL's origin. |
| `UMC_MUTATING_ALLOW_HOSTS` | Comma-separated hosts the mutating tier is ALLOWED to write to. Defaults to loopback only, so an unconfigured run can never reach a deployment. |
| `UMC_MANIFEST` | Default for `--manifest`. |

Any `${VAR}` in a manifest path, query value, header or body resolves from the same environment. A
case referencing an unset variable is **skipped with that reason**, never run with a blank.

### Flags

| Flag | Effect |
| --- | --- |
| `--tiers read,mutate` | Which tiers to run. Default `read`. |
| `--filter <substring>` | Only cases whose id contains it. |
| `--tag a,b` / `--exclude-tag a,b` | Select or drop by tag. |
| `--require-auth` | A missing credential becomes an error instead of a skip. |
| `--rewrite /from=/to` | Rewrite case paths for this target. Repeatable, longest prefix wins. |
| `--no-auth` | The target has no auth of its own: no login, no cookie. |
| `--insecure` | Accept invalid TLS certs. Test stacks only. |
| `--json <path>` | Write a machine-readable report. |
| `--verbose` | Print passing cases in full. |

`compare` takes `--compare-url`, plus `--compare-rewrite`, `--compare-no-auth`,
`--compare-origin`, `--base-name` and `--compare-name`.

## Safety

The suite is read-only by default and is meant to be safe to point at the live app.

- Every case is `read` unless it says `tier = "mutate"`. The read tier issues no request that
  changes server state. Two POSTs live in the read tier because the app rejects them before any
  write: a cross-origin login (`verifyOrigin` runs ahead of rate limiting) and a non-admin UMT
  write (`requireAdmin` runs ahead of the proxy call).
- The mutating tier only runs when you pass `--tiers read,mutate`, and it is refused outright
  against any host not listed in `UMC_MUTATING_ALLOW_HOSTS` (loopback by default). That
  check happens before the first request.
- No case adds, deletes or pauses a real torrent, in either tier.
- Running any authenticated case creates a real session row, and the mutating tier writes to
  `login_attempts` and `media_requests`. That is unavoidable for an authenticated black-box suite;
  it is why the mutating tier is opt-in and host-guarded.

## Auth

Auth is a SQLite-backed cookie session. The runner POSTs credentials to the login route, keeps the
`unified-session` cookie and sends it on later requests. Two things it does that a naive client
would not:

- **Origin.** State-mutating routes run `verifyOrigin()`, so the runner sends an `Origin` matching
  the base URL on every non-GET. An origin that is not in the app's allowlist
  (`NEXT_PUBLIC_APP_URL` + `ADDITIONAL_ALLOWED_ORIGINS`) is rejected with 403 *before*
  authentication, which looks exactly like a login bug — hence the explicit error message and
  `UMC_ORIGIN`.
- **Role verification.** After logging in it calls the identity route and checks the role is what
  the tier claims. Without that, an admin-only case run with a plain user account would "pass" by
  getting the same redirect an anonymous caller gets.

Redirects are never followed. The app answers an unauthenticated API call with a **307 to
`/login?from=…`**, not a 401, and a non-admin on an admin route with a **307 to `/`**. Those
redirects are part of the contract and several cases assert them.

## Two-URL diff mode

```bash
./target/debug/um-contract compare \
  --manifest tools/um-contract/manifests/unified-media.toml \
  --base-url http://localhost:3001 \
  --compare-url http://localhost:8081 \
  --compare-rewrite /api/torznab= \
  --compare-no-auth \
  --tag indexer --exclude-tag ts-gate \
  --json compare-report.json
```

Each case is executed against both targets. Expectations are checked on both sides, then the two
responses are compared: status, redirect target, and the JSON body after tolerance rules are
applied. A case fails if either side breaks the contract or the two differ.

Three flags make a two-target run workable, because a route rarely keeps its URL or its auth in the
rewrite:

- `--compare-rewrite /api/torznab=` — the TS app serves `/api/torznab/search`; um-indexer serves
  `/search`.
- `--compare-no-auth` — um-indexer sits on the internal network and has no auth of its own, so the
  candidate side sends no cookie.
- `--exclude-tag ts-gate` — cases that assert the TS app's own gating cannot be true of a bare
  service, so a two-target run drops them.

### Tolerance

Fields that legitimately differ are declared, per case or in `[defaults.compare]`:

```toml
compare.ignore = ["$.timestamp", "$.items[*].id", "$.**.updated_at"]
compare.unordered = ["$.results"]     # sort before comparing; "$" is the whole body
compare.numeric_tolerance = 0.01
compare.ignore_body = true            # status only, for genuinely live payloads
compare.ignore_status = true
```

Path syntax: `$` (whole body), `a.b`, `items[*].id`, `items[0].id`, `*.key` (any one key), `**`
(any run of segments, so `$.**.updated_at` reaches that field at any depth). Ignored paths are
*removed* from both sides, so a field present on one side and absent on the other stops mattering
once it is ignored — which is the point, but it also means a broad ignore rule hides real drift.
Keep them narrow.

## Manifest

```toml
version = 1

[defaults]
timeout_ms = 15000

[defaults.compare]
ignore = ["$.timestamp"]

[auth]
login_path = "/api/auth/login"
identity_path = "/api/auth/me"
cookie_name = "unified-session"
role_pointer = "/role"

[[case]]
id = "library.items.recent"
description = "…"
method = "GET"
path = "/api/media/items"
query = { limit = "5" }
auth = "user"            # anonymous | user | admin
tier = "read"            # read | mutate
tags = ["smoke"]
headers = { }
body.json = { key = "value" }   # or body.form = { … } / body.text = "…"
origin = "https://…"     # override the Origin header, to assert the reject path
send_origin = false      # default: true for non-GET
timeout_ms = 30000
expect.status = 200
expect.body_shape = [{ id = "string", file_path = "string?" }]
compare.unordered = ["$"]
```

`expect` accepts `status`, `status_in`, `content_type` (substring), `location` (exact, reduced to
path+query), `location_starts_with`, `body_shape`, `body_subset`, `body_contains`, `shape_strict`,
`set_cookie` and `max_ms`.

The shape DSL describes types, not values, because value equality between two implementations is
compare mode's job:

- string leaves name a type: `string`, `number`, `integer`, `bool`, `null`, `array`, `object`,
  `any`; suffix `?` allows null
- object keys suffixed `?` are optional; extra keys are allowed unless `shape_strict = true`
- a one-element array applies that shape to every element; `[]` means "an array"

`validate` rejects duplicate ids, unknown methods, relative paths, malformed compare paths, cases
that assert nothing, and any non-GET case in the read tier that is not tagged `safe-post`.

## Generating the manifest from `contracts/openapi.yaml`

The manifest is hand-written today. It is meant to be generated from the OpenAPI 3.1 spec of all
118 routes once that exists (Phase 0.1). The mapping the generator should implement:

| Manifest field | OpenAPI source |
| --- | --- |
| `id` | `operationId`; fall back to `method_path` slugified |
| `description` | `summary`, else `description` |
| `method`, `path` | the path item and operation key |
| `query` | `parameters` with `in: query` — `example`, else `schema.example`, else `schema.default` |
| `headers` | `parameters` with `in: header`, same value rules |
| `auth` | no `security` → `anonymous`; the cookie scheme → `user`; plus `x-um-role: admin` → `admin` |
| `tier` | GET/HEAD/OPTIONS → `read`; everything else → `mutate` |
| `body.json` | `requestBody.content["application/json"].example` |
| `body.form` | `requestBody.content["application/x-www-form-urlencoded"].example` |
| `expect.status` | the single documented 2xx/3xx response; several → `expect.status_in` |
| `expect.content_type` | the response content key |
| `expect.body_shape` | the response schema reduced to the shape DSL (see below) |
| `expect.location` | `headers.Location.example` on a 3xx response |

Schema → shape reduction: `type: string` → `"string"`, `integer` → `"integer"`, `number` →
`"number"`, `boolean` → `"bool"`, `nullable: true` or `type: [x, "null"]` → append `?`, `object` →
an object of its `properties` with non-`required` keys suffixed `?`, `array` → a one-element array
of the reduced `items`, anything polymorphic (`oneOf`/`anyOf`/`$ref` cycles) → `"any"`.

OpenAPI cannot express the rest, so the generator should read a vendor extension on the operation
and copy it through verbatim:

```yaml
x-um-contract:
  tags: [smoke, gotcha]
  tier: read              # override, e.g. a POST that is rejected before it writes
  safe_post: true         # required for a non-GET in the read tier
  origin: https://not-an-allowed-origin.example
  body_subset: { error: Forbidden }
  set_cookie: { name: unified-session, present: false }
  compare:
    ignore: ["$.results"]
    unordered: ["$"]
    ignore_body: false
  rewrite:                # where this route lives in the Rust service, for two-target runs
    um-indexer: /search
```

Two rules for whoever writes the generator. Generated cases and hand-written ones must be able to
coexist — emit to a separate file (`manifests/generated.toml`) and let `run` take several
`--manifest` flags rather than overwriting this one. And a generated case with no `x-um-contract`
block should be assertion-thin on purpose (status and shape only); the interesting cases are the
quirks, and those are hand-annotated.

## The mock target

`um-contract-stub` answers exactly the cases in `manifests/unified-media.toml`, reproducing the
app's quirks rather than the sensible behaviour. It exists because CI has no docker-compose stack
with the real Next.js app yet, and because compare mode needs something with known drift to prove
it works:

```bash
./target/debug/um-contract-stub --addr 127.0.0.1:38801          # conforming
./target/debug/um-contract-stub --addr 127.0.0.1:38802 --drift  # deliberately drifted
```

It reads the same `UMC_*_USERNAME` / `UMC_*_PASSWORD` variables the runner does, with
`stub-user` / `stub-admin` and `stub-pass` as fallbacks, so no credential is written into any file
here. It is not a reimplementation of the app and must not become one.

## What this does not do yet

- No docker-compose test stack, so the authenticated cases have only ever run against the mock.
  Their expectations come from reading the TS route handlers; the first authenticated run against
  the real app is a calibration pass.
- Cases run sequentially. Fine for 28, wants revisiting at 118.
- Golden-file tests for release parsing, ranking and TMDB episode groups (the other half of Phase
  0.2) are not here.
