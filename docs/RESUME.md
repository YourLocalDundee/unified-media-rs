# Where the conversion is, and what to do next

Written 2026-08-21. Start here after a break; everything below is current as of commit
`b6cc4c2`.

## State

**Phase 1 (indexer) is code-complete.** `um-indexer` serves `/search` and `/indexers/status` over
the Torznab client and all twenty native adapters, so it covers the same 24 indexers the TS does.
Release-name parsing and ranking are in `um-rank`; `/search?rank=quality` orders on them. The
service containerises and the shadow-mode seam exists on both sides.

**Phase 2 (automation) is ported through 2.5.** UMT and TMDB clients in `um-clients`, the grab
decision chain in `um-automation::decide`, the job runner in `::jobs`, and a unique index closing
the duplicate-grab race.

**The two sides run on separate databases now.** See [`two-databases.md`](two-databases.md). The TS
app keeps its own and never goes down; `um-seed` builds the Rust one from it.

## The two things that are actually blocked

Both need a deploy and real traffic, not more code:

1. **Phase 1.5 cutover** — deploy `um-indexer`, run a week of shadow mode, then flip and delete the
   TS indexer layer. Runbook: [`um-indexer-cutover.md`](um-indexer-cutover.md).
2. **Phase 2.6 cutover** — same shape, for automation.

## What is buildable right now

The remaining Phase 2 job bodies, in rough order of value. Each is a TS module in
`app/src/lib/automation/` with the Rust dependencies already in place:

| Job | TS source | Needs |
| --- | --- | --- |
| reaper | `reaper.ts` | UMT client ✓, blocklist writes |
| importer | `importer.ts` | UMT client ✓, filesystem work |
| availability | `availability.ts` | media queries ✓ |
| upgrade scan | `upgrade.ts` | decision chain ✓ |
| collections | `collections.ts` | TMDB client ✓ |
| import lists | `import-lists.ts` | HTTP, Trakt/RSS |
| auto-delete | `auto-delete.ts` | filesystem work |

After those: Phase 3 (um-media), 4 (um-api), 5 (Leptos), 6 (Tauri), 7 (decommission).

## How to work in this repo

**There is no cargo, rustc, node or npm on this host.** Everything runs in a container.

```bash
# Rust. Always --offline; the cargo home is a mounted volume.
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs test --offline --workspace
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs clippy --offline --all-targets --all-features -- -D warnings
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs fmt --all

# The 56k-case parse/rank corpus, which CI always runs.
/home/joe/rs-wt/cargo.sh /home/joe/unified-media-rs test --offline -p um-clients --features golden-parity

# TypeScript, in the other repo.
docker run --rm -u $(id -u):$(id -g) -v /home/joe/unified-media/app:/app -w /app \
  node:24-slim node_modules/.bin/vitest run
```

**Adding a sqlx query needs a database to check it against.** sqlx-cli is not in the image; the
recipe is at the top of `crates/um-db/src/queries/mod.rs`. In short: migrate a scratch database,
then build with `DATABASE_URL` and `SQLX_OFFLINE_DIR` set, and commit the new `.sqlx/*.json` files
that appear.

**Two live tests are `#[ignore]`d** and need credentials from
`/home/joe/docker/unified-media/.env`: `um-clients/tests/umt_live.rs` (needs
`--network gluetun_default`) and `tmdb_live.rs`. Both are read-only and print counts, never titles.

## Things that will bite

* **FlareSolverr answers to `gluetun:8191`, not `flaresolverr:8191`** — it runs inside gluetun's
  network namespace. Same shape as the qBittorrent gotcha. This silently cost two adapters on the
  first capture run.
* **The um-indexer container must run as uid 1001.** It opens the database read-only, but attaching
  to a WAL database updates its `-shm`, so it needs write permission on the *directory*.
* **Never point tooling at the live database directly.** Snapshot it read-only first:
  `sqlite3 "file:/data/unified.db?mode=ro" ".backup /out/snap.db"` against the
  `unified-media_unified-db` volume.
* **Two adapters are broken at source, not by the port.** `solidtorrents` 5xxs intermittently, and
  Tokyo Toshokan returns 500 for "the matrix" while answering "one piece".
* **A refresh replaces TS-owned tables.** Safe while the Rust side only reads. Before automation
  grabs for real, narrow that or stop refreshing — see `two-databases.md`.

## Discipline that has paid off

Both risky ports are gated by corpora captured from the running TypeScript, replayed with no
network: `tests/fixtures/golden-parse-rank` (56,408 cases) and `tests/fixtures/indexer-adapters`
(23 search types). Between them they caught a size parser reading a hex hash as a size, a malformed
`..GB` that had to stay malformed, and a pragma call that was quietly reading the wrong schema.
When something looks arbitrary in a parser, it is usually load-bearing — capture first, then port.
