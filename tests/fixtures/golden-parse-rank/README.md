# Golden fixtures: release-name parsing, ranking, and the decision gate chain

Phase 1.3 of the conversion plan calls release-name parsing and ranking "the highest-risk logic
port", and requires golden-file tests generated from real captured TS output *before* any of the
Rust is written. This directory is that corpus.

**56,408 cases across 25 golden files, 3.0 MB.** Every expected value in `golden/` is the return
value of the real TypeScript function, executed by a capture harness. Nothing here was produced by
reading the TS and predicting what it returns.

The Rust harness that consumes this is `crates/um-clients/tests/golden_parse_rank.rs`.

## Provenance

| | |
| --- | --- |
| TS repo | `/home/joe/unified-media` |
| Commit | `30b293c1a19abd94f0fbf3184299b0c73f0b94ad` (2026-08-16) |
| Working tree | Dirty at capture time, but every captured module was clean at that commit: `automation/{parser,quality,flags,gates,fake-upscale,scope-key,grabber}.ts`, `indexer/*`, `media-server/tmdb.ts`. The dirty files were `importer/monitor/reaper/scheduler/upgrade` and a new `dedupe.ts`, none of which are captured here. |
| DB snapshot | `unified-snapshot.db`, a read-only copy of the live DB (2026-08-16). The live database was never opened. |

`provenance.json` is embedded in every fixture file, so a stray file can always be traced back.

## Layout

```
inputs/     shared input tables — golden cases reference these by index or id
golden/     one file per captured TS function; outputs only
capture/    the exact harness used, so the corpus is reproducible
manifest.json
```

Fixtures are **normalised**: a case refers to its input by index rather than repeating it. The
naive "echo the input beside the output" encoding was 50 MB for the identical coverage; this is
3.0 MB. Each golden file carries a `case_shape` field spelling out how to read its `cases` array.

## What was captured

### Executed against real TS (all of `golden/`)

| Fixture | TS function | Cases |
| --- | --- | ---: |
| `parse_release_name` | `parser.ts :: parseReleaseName` | 1,395 |
| `extract_title` | `parser.ts :: extractTitle` | 1,395 |
| `parse_language` | `parser.ts :: parseLanguage` | 1,395 |
| `parse_audio_mode` | `parser.ts :: parseAudioMode` | 1,395 |
| `flag_patterns` | `flags.ts :: FLAG_PATTERNS` (18 flags) | 1,395 |
| `score_release` | `parser.ts :: scoreRelease` | 11,160 |
| `score_release_soft` | `parser.ts :: scoreReleaseSoft` | 11,160 |
| `score_with_profile` | `quality.ts :: scoreWithProfile` | 13,950 |
| `auto_pick_score` | `grabber.ts :: autoPickScore` | 9,870 |
| `evaluate_gates` | `gates.ts :: evaluateGates` | 1,645 |
| `gate_key` | `gates.ts :: gateKey` | 329 |
| `find_best_release` | `grabber.ts :: findBestRelease` | 450 |
| `find_best_release_all_dead` | `grabber.ts :: findBestRelease` | 5 |
| `detect_suspicious_upscale` | `fake-upscale.ts :: detectSuspiciousUpscale` | 154 |
| `split_tiers` | `grabber.ts :: splitTiers` | 3 |
| `select_covering_packs` | `grabber.ts :: selectCoveringPacks` | 5 |
| `filter_by_scope` | `grabber.ts :: filterByScope` | 14 |
| `build_search_params` | `grabber.ts :: buildSearchParams` | 14 |
| `compute_scope_key` | `scope-key.ts :: computeScopeKey` | 15 |
| `normalize_info_hash` | `adapters/_shared.ts :: normalizeInfoHash` | 574 |
| `parse_xml` | `indexer/index.ts :: parseXml` | 16 |
| `parse_caps_xml` | `indexer/index.ts :: parseCapsXml` | 5 |
| `resolve_categories_for_indexer` | `categories.ts :: resolveCategoriesForIndexer` | 49 |
| `child_category_ids` | `categories.ts :: childCategoryIds` | 6 |
| `tmdb_get_arcs` | `media-server/tmdb.ts :: getArcs` | 9 |

### Inputs: captured vs constructed

Release names and Torznab results are **captured** wherever possible. Configuration and a small
set of tag families that the available data simply does not contain are **constructed**, and are
kept in separate files so the two are never confused.

Captured (1,351 release names):

* `grab_results.candidates` from the snapshot — 285 real `TorznabResult` objects (275 distinct
  titles) from one real multi-indexer search, complete with real sizes, seeders and infohashes.
  These are the whole of `inputs/torznab_results.json` up to `captured_count`.
* `media_items.file_path` — 1,063 real library filenames plus release-shaped parent directory
  names (1,054 rows).
* 13 release-shaped strings already present in the TS repo's own tests.

Constructed (44 release names, `capture/release-names-constructed.json`):

The snapshot contains exactly one grab search and one grab history row, so several tag families
this port must handle have **zero** captured coverage. Rather than ship a corpus with holes, these
44 names were written to scene naming conventions over titles that really are in the library. The
titles are real; the tag combinations are not from a live indexer. They are appended after the
captured names, so `release_names.captured_count` cleanly separates them.

They cover: `sample`/junk, director's cut, unrated, remastered, theatrical, IMAX, hardcoded subs
(HC/HCSUB/KORSUB/RUSUB/HardCoded), AKA titles, 480p/576p, CAM/TS/HDCAM, DivX, explicit dub tags,
and a few deliberate parser traps (`1480p`, a trailing bare hyphen, three years in one name).

Also constructed, and documented as such in the files themselves:

* **Custom formats** (35 formats, 2 profiles). `custom_formats` is *empty* in the live DB, so
  capturing against it as-is would have produced 13,950 identical zero scores and tested nothing.
  These were inserted into a copy of the snapshot before capture and cover every spec type
  (`title_regex`, `resolution`, `source`, `codec`, `language`, `release_group`, `size`, `flag`),
  `negate`, multi-spec AND, an invalid regex, and empty specs. Quality tiers and profiles 1/2/3
  are real snapshot rows.
* **Caps documents** for `resolveCategoriesForIndexer` — every row in the live `indexers` table
  has `caps_categories` NULL, which only exercises the pass-through branch.
* **Monitored items** for the scope fixtures — the snapshot has one row (a movie). The TV scope
  variants use titles that are really in the library.
* **Torznab XML** — real captured items re-wrapped in a Torznab RSS envelope, plus malformed and
  adversarial documents. No raw indexer XML was stored anywhere in the TS app.
* **TMDB episode-group payloads** — see below.

### Ugly cases the corpus covers

Season packs, arc/range packs (`422-458`), batch packs, absolute episode numbering (the One Piece
case), `NxNN` numbering, multi-audio, dual audio, HDR, HDR10+, Dolby Vision, Atmos, remux, hybrid,
proper/repack/internal/real, extended/director's cut/theatrical/unrated/remastered/IMAX editions,
hardcoded subs, AKA titles, anime group-tag prefixes with CRC tails, foreign-language tags,
samples, CAM/TS junk, and names with no quality anchors at all.

`the_corpus_covers_the_release_shapes_that_break_naive_parsers` in the Rust harness asserts these
categories are still present, so a future trim cannot silently drop one.

## Running the parity assertions

Phase 1.3 has landed. The Rust harness has three groups of tests:

1. **Fixture integrity** — runs on every `cargo test`. Checks the manifest, case counts, index
   ranges, and that every captured record still fits the parity types.
2. **Live parity** — runs on every `cargo test`. `normalize_info_hash`, `parse_xml`,
   `parse_caps_xml`, `child_category_ids` and `resolve_categories_for_indexer` in `um-clients`,
   asserted against captured TS output.
3. **Full parity** — 19 tests behind the `golden-parity` feature, covering everything the port
   landed: parsing, both scorers, flags, quality-profile scoring, the gate chain, fake-upscale
   detection, scope keys, scope filtering, auto-pick ranking, tier splitting, pack coverage, and
   the TMDB arc resolution.

```bash
cargo test -p um-clients --features golden-parity
```

CI runs that line on every push. The feature exists so a plain `cargo test` does not spend the
~56k assertions on every local run; it is not a switch anything is allowed to leave off.

The implementation is `crates/um-rank`, plus `um_clients::tmdb` for the arcs. `ParseRankPort` in
the harness is the adapter between the two: the trait is shaped like the *capture* (JSON values,
profile ids, indices into shared input tables) while `um-rank` takes borrowed candidates and
pre-loaded rows, because nothing in it touches the database. `UmRank::from_fixtures` loads what the
TS read from SQLite — quality tiers, custom formats per profile, resolved gate configs — out of
`inputs/scoring_config.json`, which is what the capture ran against.

Two things worth knowing if a case ever moves:

* **`detect_suspicious_upscale` takes the size as a float.** The size grid deliberately probes the
  2160p floors at exact equality, and the episode floor (0.6 GB) is not a whole number of bytes, so
  truncating the probe to an integer moves the boundary cases off the boundary and flips them.
* **`find_best_release` ran with an empty blocklist.** Its gate path calls `loadBlocklist()`, which
  reads `grab_blocklist` — and the capture's `seedDb` never wrote to that table.
  `scoring_config.blocked_hashes` is a constructed set for the `evaluate_gates` fixture only, and
  is not what this fixture saw.

## Regenerating

The harness runs the TS in a container against a copy of the snapshot. It never writes to the TS
repo (`src` is copied out, `node_modules` is mounted read-only) and never touches the live DB.

```bash
S=/path/to/scratch        # working dir
H=$S/harness

# 1. Copy the TS app source out (read-only on the real repo)
mkdir -p $H && cp -r /home/joe/unified-media/app/src $H/src
cp /home/joe/unified-media/app/{package.json,tsconfig.json,vitest.config.ts} $H/
cp capture/capture.test.ts $H/src/capture.test.ts
mkdir -p $H/nm-vite $H/nm-vite-temp

# 2. Rebuild the input corpus (needs candidates-raw.json + media-paths.json from the snapshot;
#    see capture/extract-inputs.mjs for the two queries)
docker run --rm -v $S:/work -w /work node:24-slim node capture/extract-inputs.mjs
docker run --rm -v $S:/work -w /work node:24-slim node capture/build-xml-inputs.mjs

# 3. Capture, against a COPY of the snapshot
cp unified-snapshot.db $H/capture.db && chmod u+w $H/capture.db
docker run --rm -u $(id -u):$(id -g) -e DB_PATH=/app/capture.db \
  -v $H:/app -v /home/joe/unified-media/app/node_modules:/app/node_modules:ro \
  -v $H/nm-vite-temp:/app/node_modules/.vite-temp -v $H/nm-vite:/app/node_modules/.vite \
  -v $S/out:/fx-in:ro -v $S/fixtures:/fx-out \
  -w /app node:24-slim node_modules/.bin/vitest run src/capture.test.ts
```

The two SQL queries that seed the input corpus, run against the snapshot:

```sql
SELECT candidates FROM grab_results WHERE id = 1;              -- candidates-raw.json
SELECT file_path FROM media_items WHERE file_path IS NOT NULL; -- media-paths.json
```

## Deliberately not covered

* **Anything requiring network or app context.** `searchAllIndexers`, `searchIndexer`,
  `fetchTorznabResults`, `compareIndexers`, `findSeasonPackCandidates`, `findArcPackCandidates`,
  `findCoveringPacks`, `searchAndScoreItem` and `grabItem` all fan out to live indexers or the
  download client. Their pure cores (`selectCoveringPacks`, `filterByScope`, `autoPickScore`,
  `findBestRelease`, `splitTiers`) are captured; the I/O wrappers are not.
* **Live TMDB.** No call was made with the user's credentials. `getArcs` was captured by stubbing
  `globalThis.fetch` and feeding it constructed payloads — the *transformation* is real executed TS
  and the type-5 selection precedence, season-0 filtering, empty-arc dropping and `order` sorting
  are all exercised, but the payloads are not captured TMDB responses. If real ones are ever
  captured, drop them into `inputs/tmdb_episode_groups.json` and re-run; the harness needs no
  change. The TS repo contained no stored TMDB responses to use.
* **DB-backed helpers around the pure logic.** `loadBlocklist`, `getProfileFull`, `getAllProfiles`,
  `addToBlocklist`, the `release_seen_timestamps` delay gate and the daily grab-cap filter are
  query wrappers, not logic to port at parity. `getGateConfig`'s resolved output *is* captured
  (in `scoring_config.gate_configs`), so the defaults are pinned even though the lookup is not.
* **Custom formats as they exist in production.** There are none. The format corpus is
  constructed; when real formats are configured, re-capture to pin their actual behaviour.
* **Adapters.** The 21 native indexer adapters in `indexer/adapters/` scrape live HTML/JSON and
  have no captured responses. Only their shared helper `normalizeInfoHash` is covered.
* **`scoreRelease` at profile level.** `scoreRelease` (the hard scorer) is captured, but the app
  now uses `scoreReleaseSoft` on the auto-pick path. Both are here; the hard one is legacy.

## Known TS quirks pinned by this corpus

These are captured behaviours, not bugs to fix during the port. The plan's ground rule is to port
the oddity and note it.

* `parseReleaseName` takes the **last** year match, while `extractTitle` cuts the title at the
  **first** — so `Movie.Title.2019.2020.2021.1080p` parses as year 2021 with title `Movie Title`.
* `computeScopeKey` sorts the seasons key **numerically** but the episodes key **lexically**
  (a bare `Array#sort` over `SxE` strings), so `1x10` sorts before `1x2`.
* `findBestRelease` compares with strict `>`, so ties keep the **first** candidate — iteration
  order is part of the contract.
* `extractTitle` cuts at the earliest anchor without regard to bracket structure, so
  `One Piece - 422-458 [1080p][...]` yields the title `One Piece - 422-458 [`.
* A `KORSUB` release parses to language `null`, not Korean — `parseLanguage` looks for `KOR`
  as a whole word.
* `parseAudioMode` checks dub before sub, so a `Multi-Audio` or `Dual Audio` release reports
  `dub` even when it also carries subtitle tags.
* The release-group regex anchors on the last hyphen, so a name ending in a source tag rather than
  a group picks up junk: `1480p.Not.A.Resolution.2019.WEB-DL` parses with group `DL`.
* Inputs are truncated to 512 characters before parsing (a regex-cost bound, `A21-04`).
* The Rust `parse_xml`/`parse_caps_xml` return `Err` where the TS returns `[]` (oversize or
  malformed payloads). The client folds that `Err` into an empty result set, so the harness
  compares against `unwrap_or_default()` and the observable behaviour matches.
