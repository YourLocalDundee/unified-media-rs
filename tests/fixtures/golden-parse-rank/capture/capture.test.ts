/**
 * Golden-fixture capture harness (Rust conversion, Phase 0.2 / Phase 1.3).
 *
 * This file is NOT part of the unified-media test suite. It lives in a throwaway copy of
 * app/src and is executed by vitest purely to dump `input -> output` JSON for every pure
 * function the Rust port has to reproduce exactly. Every recorded output is the return value
 * of the real TS function, executed here — nothing is hand-written or predicted.
 *
 * Fixture encoding is NORMALISED: inputs are written once to inputs/*.json and every case in
 * golden/*.json refers to them by index or id. The naive "echo the input next to the output"
 * encoding produced 50 MB for the same coverage.
 *
 * Reads inputs from /fx-in, writes fixtures to /fx-out.
 */
import { describe, it, expect } from 'vitest'
import fs from 'node:fs'
import path from 'node:path'

import {
  parseReleaseName,
  extractTitle,
  parseLanguage,
  parseAudioMode,
  scoreRelease,
  scoreReleaseSoft,
  REQUIRED_MISS_PENALTY,
} from '@/lib/automation/parser'
import { scoreWithProfile } from '@/lib/automation/quality'
import { FLAG_PATTERNS, CUSTOM_FORMAT_FLAGS } from '@/lib/automation/flags'
import { evaluateGates, gateKey, getGateConfig, GATE_REASON_LABELS } from '@/lib/automation/gates'
import { detectSuspiciousUpscale } from '@/lib/automation/fake-upscale'
import { computeScopeKey } from '@/lib/automation/scope-key'
import {
  buildSearchParams,
  filterByScope,
  autoPickScore,
  findBestRelease,
  splitTiers,
  selectCoveringPacks,
} from '@/lib/automation/grabber'
import { normalizeInfoHash } from '@/lib/indexer/adapters/_shared'
import { parseXml, parseCapsXml } from '@/lib/indexer/index'
import {
  resolveCategoriesForIndexer,
  childCategoryIds,
  NEWZNAB_STANDARD_CATEGORIES,
} from '@/lib/indexer/categories'
import { getArcs } from '@/lib/media-server/tmdb'
import { getDb } from '@/lib/db/index'

import type { TorznabResult } from '@/lib/indexer/types'
import type { MonitoredItem, QualityCondition, QualityProfile } from '@/lib/automation/types'
import type { ScoredCandidate } from '@/lib/automation/grab-results'

const IN = '/fx-in'
const OUT = '/fx-out'
const OUT_IN = path.join(OUT, 'inputs')
const OUT_G = path.join(OUT, 'golden')
fs.mkdirSync(OUT_IN, { recursive: true })
fs.mkdirSync(OUT_G, { recursive: true })

const PROVENANCE = JSON.parse(fs.readFileSync(path.join(IN, 'provenance.json'), 'utf8'))

function writeJson(dir: string, name: string, body: unknown) {
  fs.writeFileSync(path.join(dir, `${name}.json`), JSON.stringify(body, null, 2) + '\n')
}

/**
 * A golden fixture: outputs only. `case_shape` documents how to read `cases`.
 *
 * The header is pretty-printed but each case is written as one compact line — with 2-space
 * indentation throughout, the larger fixtures cost 3-4x more bytes for no readability gain.
 */
function emit(name: string, fn: string, caseShape: string, notes: string, cases: unknown[]) {
  const header = {
    fixture: name,
    ts_function: fn,
    case_shape: caseShape,
    notes,
    provenance: PROVENANCE,
    case_count: cases.length,
  }
  const head = JSON.stringify(header, null, 2).slice(0, -2) // drop the closing "\n}"
  const body = cases.map((c) => '    ' + JSON.stringify(c)).join(',\n')
  fs.writeFileSync(path.join(OUT_G, `${name}.json`), `${head},\n  "cases": [\n${body}\n  ]\n}\n`)
}

// ═══════════════════════════════════════════════════════════════════════════
// INPUTS
// ═══════════════════════════════════════════════════════════════════════════

const capturedNames: string[] = JSON.parse(fs.readFileSync(path.join(IN, 'release-names.json'), 'utf8'))
const constructedNames: string[] = JSON.parse(
  fs.readFileSync(path.join(IN, 'release-names-constructed.json'), 'utf8'),
)
/** Index space for every `n` field in the golden files. */
const NAMES = [...capturedNames, ...constructedNames]

const torznab: TorznabResult[] = JSON.parse(fs.readFileSync(path.join(IN, 'torznab-results.json'), 'utf8'))

const CONDITION_SETS: Array<{ id: string; conditions: QualityCondition[] }> = [
  { id: 'any', conditions: [] },
  { id: 'req-1080p', conditions: [{ type: 'resolution', value: '1080p', required: true }] },
  { id: 'req-2160p', conditions: [{ type: 'resolution', value: '2160p', required: true }] },
  { id: 'pref-1080p', conditions: [{ type: 'resolution', value: '1080p', required: false }] },
  { id: 'req-x265', conditions: [{ type: 'codec', value: 'x265', required: true }] },
  { id: 'pref-webdl', conditions: [{ type: 'source', value: 'WEB-DL', required: false }] },
  { id: 'no-remux', conditions: [{ type: 'source', value: 'BluRay REMUX', required: true, negate: true }] },
  {
    id: 'multi-1080p-x264-bluray',
    conditions: [
      { type: 'resolution', value: '1080p', required: true },
      { type: 'codec', value: 'x264', required: false },
      { type: 'source', value: 'BluRay', required: false },
    ],
  },
]

const CUSTOM_FORMATS: Array<{ id: number; name: string; specs: unknown[] }> = [
  { id: 901, name: 'Remux Tier', specs: [{ type: 'flag', value: 'remux', required: true, negate: false }] },
  { id: 902, name: 'HDR', specs: [{ type: 'flag', value: 'hdr', required: true, negate: false }] },
  { id: 903, name: 'HDR10+', specs: [{ type: 'flag', value: 'hdr10plus', required: true, negate: false }] },
  { id: 904, name: 'Dolby Vision', specs: [{ type: 'flag', value: 'dv', required: true, negate: false }] },
  { id: 905, name: 'Atmos', specs: [{ type: 'flag', value: 'atmos', required: true, negate: false }] },
  { id: 906, name: 'Proper', specs: [{ type: 'flag', value: 'proper', required: true, negate: false }] },
  { id: 907, name: 'Repack', specs: [{ type: 'flag', value: 'repack', required: true, negate: false }] },
  { id: 908, name: 'Internal', specs: [{ type: 'flag', value: 'internal', required: true, negate: false }] },
  { id: 909, name: 'Extended Edition', specs: [{ type: 'flag', value: 'extended', required: true, negate: false }] },
  { id: 910, name: 'Uncut', specs: [{ type: 'flag', value: 'uncut', required: true, negate: false }] },
  { id: 911, name: 'Hybrid', specs: [{ type: 'flag', value: 'hybrid', required: true, negate: false }] },
  { id: 912, name: 'IMAX', specs: [{ type: 'flag', value: 'imax', required: true, negate: false }] },
  { id: 913, name: "Director's Cut", specs: [{ type: 'flag', value: 'directors_cut', required: true, negate: false }] },
  { id: 914, name: 'Theatrical', specs: [{ type: 'flag', value: 'theatrical', required: true, negate: false }] },
  { id: 915, name: 'Remastered', specs: [{ type: 'flag', value: 'remastered', required: true, negate: false }] },
  { id: 916, name: 'Unrated', specs: [{ type: 'flag', value: 'unrated', required: true, negate: false }] },
  { id: 917, name: 'Real', specs: [{ type: 'flag', value: 'real', required: true, negate: false }] },
  { id: 918, name: 'Hardcoded Subs', specs: [{ type: 'flag', value: 'hc', required: true, negate: false }] },
  { id: 919, name: 'Unknown Flag Fallback', specs: [{ type: 'flag', value: 'DDP5.1', required: true, negate: false }] },
  { id: 920, name: 'Res 2160p', specs: [{ type: 'resolution', value: '2160p', required: true, negate: false }] },
  { id: 921, name: 'Res 1080p', specs: [{ type: 'resolution', value: '1080p', required: true, negate: false }] },
  { id: 922, name: 'Source contains web', specs: [{ type: 'source', value: 'web', required: true, negate: false }] },
  { id: 923, name: 'Codec x265', specs: [{ type: 'codec', value: 'x265', required: true, negate: false }] },
  { id: 924, name: 'Lang fr', specs: [{ type: 'language', value: 'fr', required: true, negate: false }] },
  { id: 925, name: 'Lang ja', specs: [{ type: 'language', value: 'ja', required: true, negate: false }] },
  { id: 926, name: 'Group NTb', specs: [{ type: 'release_group', value: 'NTb', required: true, negate: false }] },
  { id: 927, name: 'Size 2-8GB', specs: [{ type: 'size', value: '2-8', required: true, negate: false }] },
  { id: 928, name: 'Size under 25GB', specs: [{ type: 'size', value: '-25', required: true, negate: false }] },
  { id: 929, name: 'Size over 40GB', specs: [{ type: 'size', value: '40-', required: true, negate: false }] },
  { id: 930, name: 'Title regex anime group', specs: [{ type: 'title_regex', value: '^\\[[A-Za-z0-9 _-]+\\]', required: true, negate: false }] },
  { id: 931, name: 'Not Remux', specs: [{ type: 'flag', value: 'remux', required: true, negate: true }] },
  { id: 932, name: 'Not 720p', specs: [{ type: 'resolution', value: '720p', required: true, negate: true }] },
  { id: 933, name: 'Invalid regex (must not throw)', specs: [{ type: 'title_regex', value: '([unclosed', required: true, negate: false }] },
  {
    id: 934,
    name: 'AND: 2160p + remux + not hc',
    specs: [
      { type: 'resolution', value: '2160p', required: true, negate: false },
      { type: 'flag', value: 'remux', required: true, negate: false },
      { type: 'flag', value: 'hc', required: true, negate: true },
    ],
  },
  { id: 935, name: 'Empty specs (matches everything)', specs: [] },
]

const PROFILE_FORMAT_SCORES: Record<number, Array<[number, number]>> = {
  900: CUSTOM_FORMATS.map((f, i) => [f.id, (i + 1) * 3] as [number, number]),
  901: [
    [918, -500],
    [931, 25],
    [932, 10],
    [935, 1],
  ],
}

const CAPTURE_PROFILES: Array<{ id: number; name: string; conditions: QualityCondition[] }> = [
  { id: 900, name: '__capture_all_formats', conditions: [] },
  { id: 901, name: '__capture_negative_formats', conditions: [{ type: 'resolution', value: '1080p', required: true }] },
]

const SCORE_PROFILE_IDS = [1, 2, 3, 900, 901]
const SCORE_SIZES: Array<number | null> = [null, 0, 1.5 * 1024 ** 3, 5 * 1024 ** 3, 30 * 1024 ** 3, 60 * 1024 ** 3]

function seedDb() {
  const db = getDb()
  const insFmt = db.prepare('INSERT OR REPLACE INTO custom_formats (id, name, specs) VALUES (?, ?, ?)')
  for (const f of CUSTOM_FORMATS) insFmt.run(f.id, f.name, JSON.stringify(f.specs))
  const insProf = db.prepare(
    'INSERT OR REPLACE INTO quality_profiles (id, name, conditions, language, audio_mode, delay_minutes) VALUES (?, ?, ?, ?, ?, ?)',
  )
  for (const p of CAPTURE_PROFILES) insProf.run(p.id, p.name, JSON.stringify(p.conditions), 'any', 'any', 0)
  const insLink = db.prepare(
    'INSERT OR REPLACE INTO quality_profile_formats (profile_id, format_id, score) VALUES (?, ?, ?)',
  )
  for (const [pid, pairs] of Object.entries(PROFILE_FORMAT_SCORES)) {
    for (const [fid, score] of pairs) insLink.run(Number(pid), fid, score)
  }
}

function item(over: Partial<MonitoredItem>): MonitoredItem {
  return {
    id: 1,
    tmdb_id: null,
    tvdb_id: null,
    type: 'tv',
    title: 'One Piece',
    year: null,
    quality_profile_id: 2,
    root_path: '',
    monitored: 1,
    status: 'wanted',
    created_at: 0,
    updated_at: 0,
    scope_type: 'full',
    scope_seasons: null,
    scope_episodes: null,
    scope_key: 'full',
    scope_label: null,
    monitor_future: 0,
    language: 'any',
    audio_mode: 'any',
    alternative_titles: null,
    ...over,
  }
}

const ITEMS: Array<{ id: string; item: MonitoredItem }> = [
  {
    id: 'snapshot-movie-harry-potter-cos',
    item: item({
      id: 1,
      tmdb_id: 672,
      type: 'movie',
      title: 'Harry Potter and the Chamber of Secrets',
      year: 2002,
      quality_profile_id: 1,
      status: 'imported',
      scope_type: 'movie',
      scope_key: 'movie',
    }),
  },
  { id: 'tv-full-no-year', item: item({ title: 'One Piece', scope_type: 'full' }) },
  { id: 'tv-full-year-1999', item: item({ title: 'One Piece', year: 1999, scope_type: 'full' }) },
  { id: 'tv-full-year-2023', item: item({ title: 'One Piece', year: 2023, scope_type: 'full' }) },
  {
    id: 'tv-seasons-single',
    item: item({ title: 'The Legend of Korra', scope_type: 'seasons', scope_seasons: '[2]', scope_key: 's:2' }),
  },
  {
    id: 'tv-seasons-multi',
    item: item({ title: 'Avatar The Last Airbender', scope_type: 'seasons', scope_seasons: '[1,2,3]', scope_key: 's:1,2,3' }),
  },
  { id: 'tv-seasons-empty', item: item({ title: 'InuYasha', scope_type: 'seasons', scope_seasons: '[]', scope_key: 's:' }) },
  {
    id: 'tv-seasons-malformed',
    item: item({ title: 'InuYasha', scope_type: 'seasons', scope_seasons: 'not-json', scope_key: 's:' }),
  },
  {
    id: 'tv-episodes-standard',
    item: item({ title: 'Naruto Shippuden', scope_type: 'episodes', scope_episodes: '[{"s":1,"e":22}]', scope_key: 'e:1x22' }),
  },
  {
    id: 'tv-episodes-absolute',
    item: item({ title: 'One Piece', scope_type: 'episodes', scope_episodes: '[{"s":13,"e":422}]', scope_key: 'e:13x422' }),
  },
  {
    id: 'tv-episodes-multi-absolute',
    item: item({
      title: 'One Piece',
      scope_type: 'episodes',
      scope_episodes: '[{"s":13,"e":422},{"s":13,"e":423},{"s":13,"e":424}]',
      scope_key: 'e:13x422,13x423,13x424',
      scope_label: 'Impel Down',
    }),
  },
  { id: 'tv-episodes-empty', item: item({ title: 'One Piece', scope_type: 'episodes', scope_episodes: '[]', scope_key: 'e:' }) },
  { id: 'tv-episodes-malformed', item: item({ title: 'One Piece', scope_type: 'episodes', scope_episodes: '{bad', scope_key: 'e:' }) },
  { id: 'tv-null-scope-type', item: item({ title: 'Hunter x Hunter (2011)', scope_type: null }) },
]

const SCOPE_POOL_TITLES = [
  'One Piece - 422-458 [1080p][Impel Down Arc][Multi-Audio]',
  '[Anime Time] One Piece (001-1071) [Batch] [1080p][HEVC 10bit x265][AAC][Eng Sub]',
  'One.Piece.2023.S01E01.Romance.Dawn.2160p.NF.WEB-DL.DDP5.1.Atmos.DV.HDR.H.265-SMURF',
  '[Erai-raws] One Piece - 1071 [1080p][Multiple Subtitle][ENG][POR-BR][SPA-LA][FRE][GER][ITA][RUS]',
  'The.Legend.of.Korra.S02E05.Peacekeepers.1080p.BluRay.DDP.5.1.H.265.-EDGE2020',
  'The.Legend.of.Korra.S02.1080p.BluRay.DDP.5.1.x265-EDGE2020',
  'Naruto Shippuden - S01E022 - Chiyos Secret Skills',
  'Inuyasha.S01.English.DualAudio.OPUS.1080p.BluRay.AV1-REPACK-sagiriz',
  '[Fullmetal] Inuyasha - 54 [1080p][HEVC 10bits]',
  'Harry.Potter.And.The.Chamber.Of.Secrets.2002.PROPER.EXTENDED.1080p.BluRay.x265-YAWNTiC',
  'Harry Potter And The Chamber Of Secrets (2002) [2160p] [4K] [BluRay] [5.1] [YTS.MX]',
]

/** Real captured result if we have one for this title, else a deterministic synthetic envelope. */
function poolFor(titles: string[]): TorznabResult[] {
  return titles.map((t, i) => {
    const real = torznab.find((r) => r.title === t)
    if (real) return real
    return {
      title: t,
      infoHash: '',
      magnetUrl: '',
      downloadUrl: '',
      size: (i + 1) * 1024 ** 3,
      seeders: (i * 7) % 23,
      leechers: i,
      indexerName: 'fixture',
      publishDate: '',
      categories: ['5000'],
    } as TorznabResult
  })
}

const SCOPE_POOL = poolFor(SCOPE_POOL_TITLES)
/** Ranking pool: every captured result plus the constructed edge-case titles. */
const RANK_POOL: TorznabResult[] = [...torznab, ...poolFor(constructedNames)]

const GATE_CONFIGS = [
  { id: 'movie-default', config: getGateConfig('movie') },
  { id: 'tv-default', config: getGateConfig('tv') },
  { id: 'min-seed-5', config: { minSeeders: 5, maxSizeBytes: 100 * 1024 ** 3 } },
  { id: 'no-size-cap', config: { minSeeders: 1, maxSizeBytes: 0 } },
  { id: 'tiny-cap-1gb', config: { minSeeders: 0, maxSizeBytes: 1024 ** 3 } },
]
const BLOCKED_HASHES = torznab
  .map((r) => r.infoHash)
  .filter(Boolean)
  .slice(0, 10)
  .map((h) => h.toLowerCase())

const RANK_PROFILES: QualityProfile[] = [
  { id: 1, name: 'Any', conditions: '[]', delay_minutes: 0 },
  { id: 2, name: '1080p', conditions: '[{"type":"resolution","value":"1080p","required":true}]', delay_minutes: 0 },
  { id: 3, name: '4K', conditions: '[{"type":"resolution","value":"2160p","required":true}]', delay_minutes: 0 },
  { id: 900, name: '__capture_all_formats', conditions: '[]', delay_minutes: 0 },
  { id: 901, name: '__capture_negative_formats', conditions: '[{"type":"resolution","value":"1080p","required":true}]', delay_minutes: 0 },
]
/** Exercises the `catch { conditions = [] }` branch in findBestRelease. */
const MALFORMED_PROFILE: QualityProfile = { id: 2, name: 'malformed-conditions', conditions: 'not json', delay_minutes: 0 }

const PREF_COMBOS: Array<{ id: string; language: string; audioMode: string; mediaType: 'movie' | 'tv' | null }> = [
  { id: 'any/any/-', language: 'any', audioMode: 'any', mediaType: null },
  { id: 'any/any/movie', language: 'any', audioMode: 'any', mediaType: 'movie' },
  { id: 'any/any/tv', language: 'any', audioMode: 'any', mediaType: 'tv' },
  { id: 'en/any/tv', language: 'en', audioMode: 'any', mediaType: 'tv' },
  { id: 'ja/sub/tv', language: 'ja', audioMode: 'sub', mediaType: 'tv' },
  { id: 'fr/dub/movie', language: 'fr', audioMode: 'dub', mediaType: 'movie' },
]

const UPSCALE_SIZES = [0, 0.2 * 1024 ** 3, 0.6 * 1024 ** 3, 2.4 * 1024 ** 3, 2.5 * 1024 ** 3, 12 * 1024 ** 3, 60 * 1024 ** 3]

const PACK_CANDIDATE_TITLES = [
  'One Piece - 422-458 [1080p][Impel Down Arc][Multi-Audio]',
  '[Anime Time] One Piece (001-1071) [Batch] [1080p][HEVC 10bit x265][AAC][Eng Sub]',
  '[Fullmetal] Inuyasha - 54 [1080p][HEVC 10bits]',
  'Breaking.Bad.S01-S05.COMPLETE.SERIES.1080p.BluRay.x265-GRP',
  'Game.of.Thrones.S01.E01-E10.COMPLETE.SEASON.PACK.1080p.BluRay.x264-GRP',
  'Show 01-24 2160p Batch',
]
const PACK_CANDIDATES = PACK_CANDIDATE_TITLES.map((t, i) => ({
  title: t,
  seeders: i === 2 ? 0 : 10 + i,
  score: 100 - i * 5,
  release: t,
}))
const PACK_REQUEST_SETS = [
  { id: 'arc-422-430', nums: [422, 423, 424, 425, 426, 427, 428, 429, 430] },
  { id: 'ep-1-24', nums: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 24] },
  { id: 'single', nums: [422] },
  { id: 'empty', nums: [] as number[] },
  { id: 'dupes-and-zero', nums: [422, 422, 0, -3, 423] },
]

const SCOPE_KEY_INPUTS: Array<[('movie' | 'tv'), string | null, unknown, unknown]> = [
  ['movie', null, null, null],
  ['movie', 'seasons', '[1,2]', null],
  ['tv', null, null, null],
  ['tv', 'full', null, null],
  ['tv', 'movie', null, null],
  ['tv', 'seasons', '[3,1,2]', null],
  ['tv', 'seasons', [3, 1, 2], null],
  ['tv', 'seasons', '[]', null],
  ['tv', 'seasons', 'not-json', null],
  ['tv', 'seasons', '["2","10","1"]', null],
  ['tv', 'episodes', null, '[{"s":1,"e":2},{"s":1,"e":10}]'],
  ['tv', 'episodes', null, [{ s: 13, e: 422 }, { s: 13, e: 423 }]],
  ['tv', 'episodes', null, '[]'],
  ['tv', 'episodes', null, 'garbage'],
  ['tv', 'unknown-scope', null, null],
]

const HASH_INPUTS = [
  ...new Set([
    ...torznab.map((r) => r.infoHash).filter(Boolean),
    ...torznab
      .map((r) => r.infoHash)
      .filter(Boolean)
      .map((h) => h.toUpperCase()),
    '',
    '  52cbf4739c47538a0e08296ac87512b28ca280a6  ',
    'KLF7I45ZI5JYUDQIFFVMQ5IVWKGKFAFG',
    'klf7i45zi5jyudqiffvmq5ivwkgkfafg',
    'not-a-hash',
    '52cbf4739c47538a0e08296ac87512b28ca280',
    '11111111111111111111111111111111',
    '88888888888888888888888888888888',
  ]),
]

const CAPS_DOCS: Array<string | null> = [
  null,
  'not json',
  '[]',
  JSON.stringify([{ id: '5040' }, { id: '5070' }]),
  JSON.stringify([{ id: '5000', subcats: [{ id: '5040' }, { id: '5045' }] }]),
  JSON.stringify([{ id: '2000' }, { id: '5000' }]),
  JSON.stringify([{ id: '2040' }, { id: '2045' }, { id: '5045' }]),
]
const CAPS_REQUESTED = ['2000', '5000', '5000,2000', '5040', '', '5000, 2000 ,', '9999']

type XmlGen = { kind: string; prefix: string; pad_char: string; pad_len: number; suffix: string }
type XmlDoc = { id: string; xml?: string; generate?: XmlGen }
const expandXml = (d: XmlDoc): string =>
  d.generate ? d.generate.prefix + d.generate.pad_char.repeat(d.generate.pad_len) + d.generate.suffix : (d.xml as string)

// ═══════════════════════════════════════════════════════════════════════════

describe('golden fixture capture', () => {
  it('writes the shared input tables', () => {
    seedDb()
    writeJson(OUT_IN, 'release_names', {
      provenance: PROVENANCE,
      notes:
        'Index space for the `n` field in every golden file. `captured_count` names came from the DB snapshot and the TS repo tests; the rest are constructed, see README.',
      captured_count: capturedNames.length,
      constructed_count: constructedNames.length,
      names: NAMES,
    })
    writeJson(OUT_IN, 'torznab_results', {
      provenance: PROVENANCE,
      notes:
        'Index space for the `r` field. The first `captured_count` entries are verbatim TorznabResult objects from grab_results.candidates in the DB snapshot; the rest wrap the constructed titles in a deterministic synthetic envelope.',
      captured_count: torznab.length,
      results: RANK_POOL,
    })
    writeJson(OUT_IN, 'scoring_config', {
      provenance: PROVENANCE,
      notes:
        'Everything the scorers read besides the release title. custom_formats/profiles 900+901 are constructed (the live DB has zero custom_formats rows); profiles 1/2/3 and quality_tiers are real snapshot rows.',
      condition_sets: CONDITION_SETS,
      score_profile_ids: SCORE_PROFILE_IDS,
      score_sizes: SCORE_SIZES,
      custom_formats: CUSTOM_FORMATS,
      capture_profiles: CAPTURE_PROFILES,
      profile_format_scores: PROFILE_FORMAT_SCORES,
      quality_tiers: getDb().prepare('SELECT id, name, label, weight FROM quality_tiers ORDER BY id').all(),
      gate_configs: GATE_CONFIGS,
      gate_reason_labels: GATE_REASON_LABELS,
      blocked_hashes: BLOCKED_HASHES,
      rank_profiles: RANK_PROFILES,
      malformed_profile: MALFORMED_PROFILE,
      pref_combos: PREF_COMBOS,
      upscale_sizes: UPSCALE_SIZES,
      required_miss_penalty: REQUIRED_MISS_PENALTY,
      seed_dead_penalty: -1000,
      seed_cap: 100,
      lang_miss_penalty: -100,
      audio_miss_penalty: -100,
      suspicious_upscale_penalty: -150,
      flag_order: CUSTOM_FORMAT_FLAGS,
      flag_patterns: Object.fromEntries(
        CUSTOM_FORMAT_FLAGS.map((k) => [k, { source: FLAG_PATTERNS[k].source, flags: FLAG_PATTERNS[k].flags }]),
      ),
      standard_categories: NEWZNAB_STANDARD_CATEGORIES,
    })
    writeJson(OUT_IN, 'scope_inputs', {
      provenance: PROVENANCE,
      notes:
        'Monitored items and the fixed release pool used by the scope/pack fixtures. Only the first item is a real snapshot row; the TV scope variants are constructed over titles that really are in the library.',
      items: ITEMS,
      scope_pool: SCOPE_POOL,
      pack_candidates: PACK_CANDIDATES,
      pack_request_sets: PACK_REQUEST_SETS,
      scope_key_inputs: SCOPE_KEY_INPUTS.map(([type, st, ss, se]) => ({
        type,
        scope_type: st,
        scope_seasons: ss,
        scope_episodes: se,
      })),
      hash_inputs: HASH_INPUTS,
      caps_documents: CAPS_DOCS,
      caps_requested: CAPS_REQUESTED,
    })
    // Pass the XML / TMDB input corpora straight through so the Rust harness reads one tree.
    for (const f of ['torznab-xml', 'caps-xml', 'tmdb-episode-groups']) {
      fs.copyFileSync(path.join(IN, `${f}.json`), path.join(OUT_IN, `${f.replace(/-/g, '_')}.json`))
    }
    expect(NAMES.length).toBeGreaterThan(1000)
  })

  // ── parser.ts ─────────────────────────────────────────────────────────────
  it('parseReleaseName / extractTitle / parseLanguage / parseAudioMode', () => {
    emit(
      'parse_release_name',
      'src/lib/automation/parser.ts :: parseReleaseName',
      'cases[n] = ReleaseMeta for release_names.names[n]. Positional, not keyed.',
      'Full structured parse. Note: `year` takes the LAST year match while extractTitle cuts at the FIRST.',
      NAMES.map((name) => parseReleaseName(name)),
    )
    emit(
      'extract_title',
      'src/lib/automation/parser.ts :: extractTitle',
      'cases[n] = string | null for release_names.names[n]. Positional.',
      'Title slice at the earliest quality anchor; dots/underscores become spaces. null = no anchor found.',
      NAMES.map((name) => extractTitle(name)),
    )
    emit(
      'parse_language',
      'src/lib/automation/parser.ts :: parseLanguage',
      'cases[n] = ISO 639-1 string | null for release_names.names[n]. Positional.',
      'First-match-wins over LANGUAGE_PATTERNS; order matters (NL before NOR). null = untagged, NOT English.',
      NAMES.map((name) => parseLanguage(name)),
    )
    emit(
      'parse_audio_mode',
      'src/lib/automation/parser.ts :: parseAudioMode',
      'cases[n] = "dub" | "sub" | null for release_names.names[n]. Positional.',
      'dub is checked before sub, so a Dual Audio pack carrying a sub track reports dub.',
      NAMES.map((name) => parseAudioMode(name)),
    )
  })

  it('scoreRelease / scoreReleaseSoft', () => {
    const hard: unknown[] = []
    const soft: unknown[] = []
    NAMES.forEach((name, n) => {
      const meta = parseReleaseName(name)
      CONDITION_SETS.forEach((cs) => {
        hard.push([n, cs.id, scoreRelease(meta, cs.conditions)])
        soft.push([n, cs.id, scoreReleaseSoft(meta, cs.conditions)])
      })
    })
    emit(
      'score_release',
      'src/lib/automation/parser.ts :: scoreRelease',
      'cases = [name_index, condition_set_id, score | null].',
      'Hard scorer. null = failed a required condition and must be treated as skip, never as a low score.',
      hard,
    )
    emit(
      'score_release_soft',
      'src/lib/automation/parser.ts :: scoreReleaseSoft',
      'cases = [name_index, condition_set_id, score].',
      `Soft scorer used by auto-pick. Never null; a missed required condition adds REQUIRED_MISS_PENALTY (${REQUIRED_MISS_PENALTY}).`,
      soft,
    )
  })

  it('FLAG_PATTERNS', () => {
    emit(
      'flag_patterns',
      'src/lib/automation/flags.ts :: FLAG_PATTERNS',
      'cases[n] = array of flag keys that matched release_names.names[n], in scoring_config.flag_order order.',
      'The literal regex source for each flag is in inputs/scoring_config.json so the port can be checked against the pattern, not only the outcome.',
      NAMES.map((name) => CUSTOM_FORMAT_FLAGS.filter((k) => FLAG_PATTERNS[k].test(name))),
    )
  })

  // ── quality.ts ────────────────────────────────────────────────────────────
  it('scoreWithProfile', () => {
    seedDb()
    const byName = new Map(CUSTOM_FORMATS.map((f) => [f.name, f.id]))
    const cases: unknown[] = []
    NAMES.forEach((name, n) => {
      for (const profileId of SCORE_PROFILE_IDS) {
        // Only profile 900 carries size-typed custom formats, so only it needs the size grid.
        // For every other profile the result is size-independent and one probe is enough.
        const sizes = profileId === 900 ? SCORE_SIZES : [SCORE_SIZES[0]]
        for (const size of sizes) {
          const out = scoreWithProfile(name, profileId, size ?? undefined)
          cases.push([
            n,
            profileId,
            size,
            out.qualityTierId,
            out.qualityTierWeight,
            out.totalScore,
            out.matchedFormats.map((f) => byName.get(f.name) ?? f.name),
          ])
        }
      }
    })
    emit(
      'score_with_profile',
      'src/lib/automation/quality.ts :: scoreWithProfile',
      'cases = [name_index, profile_id, size_bytes | null, quality_tier_id | null, quality_tier_weight, total_score, matched_format_ids[]].',
      'Quality-tier resolution plus custom-format matching (AND across specs within a format). Profiles 1/2/3 are real snapshot rows with no formats attached, so their total_score is always 0 and only the tier fields carry information. Only profile 900 has size-typed formats, so only profile 900 is swept across scoring_config.score_sizes; the others are recorded once at size null because their result cannot depend on size.',
      cases,
    )
  })

  // ── gates.ts ──────────────────────────────────────────────────────────────
  it('evaluateGates / gateKey', () => {
    const cases: unknown[] = []
    const blocked = new Set(BLOCKED_HASHES)
    RANK_POOL.forEach((r, i) => {
      for (const c of GATE_CONFIGS) {
        cases.push([i, c.id, evaluateGates(r, c.config, blocked)])
      }
    })
    emit(
      'evaluate_gates',
      'src/lib/automation/gates.ts :: evaluateGates',
      'cases = [result_index, gate_config_id, reasons[]].',
      'Reason order in the output IS the evaluation order: blocklisted, dead, sample, oversize. An empty array means the release passes every hard gate.',
      cases,
    )
    emit(
      'gate_key',
      'src/lib/automation/gates.ts :: gateKey',
      'cases[i] = gate key for torznab_results.results[i]. Positional.',
      'infoHash when present, else the raw title.',
      RANK_POOL.map((r) => gateKey(r)),
    )
  })

  // ── fake-upscale.ts ───────────────────────────────────────────────────────
  it('detectSuspiciousUpscale', () => {
    const cases: unknown[] = []
    NAMES.forEach((name, n) => {
      const res = parseReleaseName(name).resolution
      for (const mt of ['movie', 'tv'] as const) {
        for (const size of UPSCALE_SIZES) {
          const out = detectSuspiciousUpscale(res, mt, size, name)
          if (out.suspicious) cases.push([n, mt, size])
        }
      }
    })
    emit(
      'detect_suspicious_upscale',
      'src/lib/automation/fake-upscale.ts :: detectSuspiciousUpscale',
      'cases = [name_index, media_type, size_bytes] for every combination that returned suspicious=true. Every other combination of (name_index x {movie,tv} x scoring_config.upscale_sizes) returned suspicious=false with reason null.',
      'Only a parsed 2160p resolution can ever be suspicious. The TV floor is 0.6 GB scaled by the episode count implied by a numeric range in the title; movies use a flat 2.5 GB. The reason string is a single constant, so only the boolean is recorded.',
      cases,
    )
  })

  // ── scope-key.ts ──────────────────────────────────────────────────────────
  it('computeScopeKey', () => {
    emit(
      'compute_scope_key',
      'src/lib/automation/scope-key.ts :: computeScopeKey',
      'cases[i] = key string for scope_inputs.scope_key_inputs[i]. Positional.',
      'Quirk to port as-is: the seasons key sorts NUMERICALLY but the episodes key sorts LEXICALLY (default Array#sort over "SxE" strings), so 1x10 sorts before 1x2.',
      SCOPE_KEY_INPUTS.map(([type, st, ss, se]) => computeScopeKey(type, st, ss as never, se as never)),
    )
  })

  // ── grabber.ts ────────────────────────────────────────────────────────────
  it('buildSearchParams / filterByScope', () => {
    emit(
      'build_search_params',
      'src/lib/automation/grabber.ts :: buildSearchParams',
      'cases[i] = {q, cats} for scope_inputs.items[i]. Positional.',
      'ep.e > 99 switches to a bare absolute-number query for anime indexers.',
      ITEMS.map((e) => buildSearchParams(e.item)),
    )
    emit(
      'filter_by_scope',
      'src/lib/automation/grabber.ts :: filterByScope',
      'cases[i] = array of scope_pool indices kept, or null, for scope_inputs.items[i]. Positional.',
      'Year pin runs before every scope branch. null is the not_found sentinel and is distinct from an empty list.',
      ITEMS.map((e) => {
        const out = filterByScope(SCOPE_POOL, e.item)
        return out === null ? null : out.map((r) => SCOPE_POOL.indexOf(r))
      }),
    )
  })

  it('autoPickScore', () => {
    seedDb()
    const cases: unknown[] = []
    RANK_POOL.forEach((r, i) => {
      for (const p of RANK_PROFILES) {
        const conds: QualityCondition[] = JSON.parse(p.conditions)
        for (const c of PREF_COMBOS) {
          cases.push([i, p.id, c.id, autoPickScore(r, conds, p.id, c.language, c.audioMode, c.mediaType ?? undefined)])
        }
      }
    })
    emit(
      'auto_pick_score',
      'src/lib/automation/grabber.ts :: autoPickScore',
      'cases = [result_index, profile_id, pref_combo_id, score].',
      'scoreReleaseSoft + scoreWithProfile.totalScore + seedScore + language penalty + audio penalty + fake-upscale penalty. All constants are in inputs/scoring_config.json.',
      cases,
    )
  })

  it('findBestRelease', () => {
    seedDb()
    const slices = [
      { id: 'captured-first-40', idx: torznab.slice(0, 40).map((_, i) => i) },
      { id: 'captured-40-120', idx: torznab.slice(40, 120).map((_, i) => i + 40) },
      { id: 'constructed', idx: constructedNames.map((_, i) => torznab.length + i) },
      { id: 'all', idx: RANK_POOL.map((_, i) => i) },
      { id: 'empty', idx: [] as number[] },
    ]
    const cases: unknown[] = []
    for (const s of slices) {
      const pool = s.idx.map((i) => RANK_POOL[i])
      for (const p of [...RANK_PROFILES, MALFORMED_PROFILE]) {
        for (const gate of [null, 'movie', 'tv'] as const) {
          for (const c of PREF_COMBOS.slice(0, 5)) {
            const best = findBestRelease(pool, p, c.language, gate ? { type: gate } : undefined, c.audioMode, gate ?? undefined)
            cases.push([s.id, p.name, gate, c.id, best === null ? null : RANK_POOL.indexOf(best)])
          }
        }
      }
    }
    emit(
      'find_best_release',
      'src/lib/automation/grabber.ts :: findBestRelease',
      'cases = [slice_id, profile_name, gate_type | null, pref_combo_id, winning result_index | null]. Slices are defined in the fixture notes.',
      'Slices over torznab_results.results: captured-first-40 = [0,40), captured-40-120 = [40,120), constructed = [captured_count,end), all = everything, empty = []. Returns null when the pool is empty or the winner is dead (seeders <= 0). Ties keep the FIRST entry because the comparison is strict >, so iteration order is part of the contract.',
      cases,
    )
    // Also record the all-dead behaviour, which cannot be expressed as an index slice.
    const dead = torznab.slice(0, 20).map((r) => ({ ...r, seeders: 0 }))
    emit(
      'find_best_release_all_dead',
      'src/lib/automation/grabber.ts :: findBestRelease',
      'cases = [profile_name, result | null]; pool is torznab_results.results[0..20) with seeders forced to 0.',
      'Every candidate dead means auto-pick must return null regardless of quality.',
      RANK_PROFILES.map((p) => [p.name, findBestRelease(dead, p, 'any', undefined, 'any', 'tv')]),
    )
  })

  it('splitTiers', () => {
    const mk = (rs: TorznabResult[], withGates: boolean): ScoredCandidate[] =>
      rs.map((r, i) => ({
        result: r,
        score: (i * 37) % 211,
        selected: false,
        gates: withGates && i % 3 === 0 ? ['sample'] : [],
      }))
    const sets = [
      { id: 'no-gates', scored: mk(torznab.slice(0, 25), false) },
      { id: 'some-gated', scored: mk(torznab.slice(0, 25), true) },
      { id: 'empty', scored: [] as ScoredCandidate[] },
    ]
    emit(
      'split_tiers',
      'src/lib/automation/grabber.ts :: splitTiers',
      'cases = [set_id, input_candidates[{r: result_index, score, gates}], {tier1: [{r, score}], tier2: [{r, score}]}].',
      'Tier 1 = ungated AND live (seeders > 0); everything else is tier 2. Both tiers are sorted by score descending.',
      sets.map((s) => {
        const t = splitTiers(s.scored)
        return [
          s.id,
          s.scored.map((c) => ({ r: torznab.indexOf(c.result), score: c.score, gates: c.gates })),
          {
            tier1: t.tier1.map((c) => ({ r: torznab.indexOf(c.result), score: c.score })),
            tier2: t.tier2.map((c) => ({ r: torznab.indexOf(c.result), score: c.score })),
          },
        ]
      }),
    )
  })

  it('selectCoveringPacks', () => {
    emit(
      'select_covering_packs',
      'src/lib/automation/grabber.ts :: selectCoveringPacks',
      'cases = [request_set_id, {chosen: [{release_title, covers[]}], covered: number[]}]. Candidates are scope_inputs.pack_candidates.',
      'Widest coverage first, ties by score descending. Dead packs are skipped and a pack must cover at least 2 requested numbers to qualify.',
      PACK_REQUEST_SETS.map((s) => {
        const out = selectCoveringPacks(s.nums, PACK_CANDIDATES)
        return [
          s.id,
          {
            chosen: out.chosen.map((c) => ({ release_title: c.release, covers: c.covers })),
            covered: [...out.covered].sort((a, b) => a - b),
          },
        ]
      }),
    )
  })

  // ── indexer ───────────────────────────────────────────────────────────────
  it('normalizeInfoHash', () => {
    emit(
      'normalize_info_hash',
      'src/lib/indexer/adapters/_shared.ts :: normalizeInfoHash',
      'cases[i] = normalized hash for scope_inputs.hash_inputs[i]. Positional.',
      '40-char hex is lowercased; 32-char Base32 BTIH is decoded to hex; anything else is trimmed and lowercased unchanged.',
      HASH_INPUTS.map((i) => normalizeInfoHash(i)),
    )
  })

  it('parseXml', async () => {
    const docs: XmlDoc[] = JSON.parse(fs.readFileSync(path.join(IN, 'torznab-xml.json'), 'utf8'))
    const cases: unknown[] = []
    for (const d of docs) cases.push([d.id, await parseXml(expandXml(d), 'fixture-indexer')])
    emit(
      'parse_xml',
      'src/lib/indexer/index.ts :: parseXml',
      'cases = [document_id, TorznabResult[]]. Documents are in inputs/torznab_xml.json.',
      'Payloads are real captured items re-wrapped in a Torznab RSS envelope, plus malformed and adversarial documents. The oversize document is stored as a generator directive and must be expanded before parsing.',
      cases,
    )
  })

  it('parseCapsXml', async () => {
    const docs: Array<{ id: string; xml: string }> = JSON.parse(fs.readFileSync(path.join(IN, 'caps-xml.json'), 'utf8'))
    const cases: unknown[] = []
    for (const d of docs) cases.push([d.id, await parseCapsXml(d.xml)])
    emit(
      'parse_caps_xml',
      'src/lib/indexer/index.ts :: parseCapsXml',
      'cases = [document_id, IndexerCategory[]]. Documents are in inputs/caps_xml.json.',
      'Never throws; returns [] on any parse failure or missing <categories> block.',
      cases,
    )
  })

  it('resolveCategoriesForIndexer / childCategoryIds', () => {
    const cases: unknown[] = []
    CAPS_DOCS.forEach((caps, ci) => {
      CAPS_REQUESTED.forEach((req, ri) => {
        cases.push([ci, ri, resolveCategoriesForIndexer(caps, req)])
      })
    })
    emit(
      'resolve_categories_for_indexer',
      'src/lib/indexer/categories.ts :: resolveCategoriesForIndexer',
      'cases = [caps_document_index, requested_index, result string]. Both index into scope_inputs.',
      'Additive only, never narrows. Every row in the live indexers table has caps_categories NULL, so these caps documents are constructed.',
      cases,
    )
    emit(
      'child_category_ids',
      'src/lib/indexer/categories.ts :: childCategoryIds',
      'cases = [parent_id, child_ids[]].',
      'Derived from the fixed NEWZNAB_STANDARD_CATEGORIES table in inputs/scoring_config.json.',
      ['2000', '5000', '3000', '7000', '5040', '9999'].map((p) => [p, childCategoryIds(p)]),
    )
  })

  // ── TMDB episode groups (Phase 2.2) ───────────────────────────────────────
  it('getArcs', async () => {
    const scenarios: Array<{ id: string; tmdb_id: number; episode_groups: unknown; group_detail: Record<string, unknown> }> =
      JSON.parse(fs.readFileSync(path.join(IN, 'tmdb-episode-groups.json'), 'utf8'))

    process.env.TMDB_ACCESS_TOKEN = 'fixture-token-not-a-real-credential'
    const realFetch = globalThis.fetch
    const cases: unknown[] = []
    try {
      for (const s of scenarios) {
        globalThis.fetch = (async (url: string) => {
          const u = String(url)
          if (u.includes('/episode_groups')) return { ok: true, json: async () => s.episode_groups } as unknown as Response
          const id = u.split('/episode_group/')[1]
          const body = s.group_detail[id]
          if (body === undefined) return { ok: false, status: 404, json: async () => ({}) } as unknown as Response
          return { ok: true, json: async () => body } as unknown as Response
        }) as typeof fetch
        cases.push([s.id, await getArcs(s.tmdb_id)])
      }
    } finally {
      globalThis.fetch = realFetch
    }
    emit(
      'tmdb_get_arcs',
      'src/lib/media-server/tmdb.ts :: getArcs',
      'cases = [scenario_id, SeriesArc[]]. Scenarios are in inputs/tmdb_episode_groups.json.',
      'Type-5 episode-group resolution. Selection precedence: a name matching /arcs?\\s*\\(official\\)/i, then /\\barc\\b/i, then any type 5, then none. Season-0 episodes and episode_number <= 0 are dropped, arcs left with no episodes are dropped, and the rest are sorted by `order`. The HTTP boundary is stubbed; no live TMDB call was made and the payloads are constructed.',
      cases,
    )
  })

  it('writes a manifest', () => {
    const inputs = fs.readdirSync(OUT_IN).filter((f) => f.endsWith('.json')).sort()
    const golden = fs.readdirSync(OUT_G).filter((f) => f.endsWith('.json')).sort()
    writeJson(OUT, 'manifest', { provenance: PROVENANCE, inputs, golden })
    expect(golden.length).toBeGreaterThan(15)
  })
})
