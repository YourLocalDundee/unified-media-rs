# The database

This repo has its own database. `um-seed` builds one from a snapshot of the real one, so everything
here runs against real data — a library with 1,062 items, real indexer rows, real quality profiles
— without touching what the TypeScript app is using.

```bash
um-seed --source /var/lib/docker/volumes/unified-media_unified-db/_data/unified.db \
        --target /data/unified-rs.db
```

The target is created if missing, migrated, and then every table the TypeScript owns is copied from
the source. Point the services at it with `DB_PATH`.

Three rules it holds to:

* **The source is opened read-only** and never written, not even to set a pragma. A read-only
  `DbConfig` does not set `journal_mode`, because that is itself a write and it broke every
  read-only connection until it was found.
* **Only the TypeScript's tables are copied.** `job_runs`, `_sqlx_migrations` and `quality_tiers`
  belong to this side and survive a refresh untouched.
* **Columns are matched by name, not position**, so a column added on one side does not shift every
  value in a row along by one. Differences are reported rather than guessed at — a live seed
  reports `invite_codes` as absent from the source, which is correct: public registration was
  closed and the table dropped.

`quality_tiers` being owned by this side is the subtle one. It is reference data the TypeScript
writes at runtime rather than in a migration, so a source that has not written it yet would copy an
empty ladder over the seeded one — and migrations run once, so the copy would win permanently. A
database with no tiers scores every release against nothing.

Having its own database is also what unfroze the schema. While this side read the TypeScript's, any
migration would have altered a database a live app depends on, and three fixes were waiting on that:
the quality ladder gets seeded by a migration, job runs go to a real `job_runs` table instead of
memory that empties on the restart you are usually investigating, and the duplicate-grab index
applies on creation.

## Refreshing

A refresh **replaces** the TypeScript's tables: the source is the truth for what it owns, and
merging would keep rows it had deleted.

That is only free while this side is read-only. `um-automation` writes to several of those tables,
so a refresh has something real to lose — grabs in flight get re-grabbed, the reaper's blocklist
goes and lets the same dead release be picked again, and the collection and import-list ledgers go
and bring back titles somebody deliberately deleted.

So `um-seed` refuses. `has_rust_writes` checks `job_runs`, which every job tick appends to, and a
non-empty one means the automation has run against this database. `--force` overrides, because a
deliberate rebuild is a real thing to want. The guard lives in the CLI rather than in `seed` itself
for the same reason.

## Drift

The two copies diverge from the moment the seed finishes: a request made in the TypeScript app is
not here until the next refresh. That is fine — this is a development copy of real data, not a
replica, and re-seeding is one command.
