# Two databases

The Rust services do not share the TypeScript app's database. The TS app keeps its own and never
stops writing to it; the Rust services get their own, built from it by `um-seed`.

The original plan had one database with per-table ownership. Two copies is a deliberate change from
that, and it buys the thing that matters most during a long conversion: **the running app is never
down, never migrated underneath, and never reading a schema someone else is changing.** The cost is
that the Rust copy is a snapshot rather than a replica, and has to be refreshed.

## What it unblocked

While the Rust side read the TS's database, its schema was frozen — any migration would have
altered a database a live app depends on. Three fixes were waiting on that and landed the day the
split happened:

* **The quality ladder is seeded.** The baseline creates `quality_tiers` but never fills it; the 19
  live rows exist because the TS app writes them at runtime. A database built from the schema alone
  scored every release against no tier at all.
* **Job runs are recorded to a table**, not kept in memory, where the history was emptiest exactly
  after the restart you are usually investigating.
* **The duplicate-grab index applies on creation** instead of sitting in the repository waiting for
  a phase boundary.

## Seeding

```bash
um-seed --source /var/lib/docker/volumes/unified-media_unified-db/_data/unified.db \
        --target /data/unified-rs.db
```

The target is created if missing, migrated, then every TS-owned table is replaced from the source.
Point the Rust services at the target with `DB_PATH`.

Three rules it holds to:

* **The source is opened read-only** and never written, not even to set a pragma.
* **Only TS-owned tables are copied.** `job_runs`, `_sqlx_migrations` and `quality_tiers` are
  Rust-owned and survive a refresh untouched.
* **Columns are matched by name**, not position, so a column added on one side does not shift every
  value in a row along by one. Differences are reported rather than guessed at — a live seed
  reports `invite_codes` as absent from the source, which is correct: public registration was
  closed and the table dropped.

`quality_tiers` being Rust-owned is the subtle one. It is reference data the TS writes at runtime,
so a source that has not written it yet would copy an empty ladder over the seeded one — and
migrations run once, so the copy would win permanently.

## Refreshing, and what it costs

A refresh **replaces** the TS-owned tables: the source is the truth for what it owns, and merging
would keep rows it had deleted. That is safe while the Rust side only reads, which is the whole of
shadow mode.

It stops being safe the moment the Rust side writes to a TS-owned table — a grab it recorded in
`grab_history` would be discarded by the next refresh. Before automation starts grabbing for real,
either stop refreshing or narrow what a refresh replaces. Nothing enforces that yet; it is the
thing to get right at the Phase 2 cutover.

## What is not solved

Divergence. The two databases drift from the moment the seed finishes: a request made in the TS app
is not in the Rust copy until the next refresh. That is fine for shadow-mode comparison and for
anything read-mostly, and it is not a replication strategy. Deciding whether the cutover is a final
re-seed with the TS stopped, or something continuous, is Phase 2.6's problem.
