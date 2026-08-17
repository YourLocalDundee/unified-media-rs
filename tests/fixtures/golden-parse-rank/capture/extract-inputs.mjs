// Build the release-name / TorznabResult input corpus from real data only.
// Sources:
//   1. grab_results.candidates from the DB snapshot (real captured indexer responses)
//   2. media_items.file_path basenames + release-shaped parent directory names (real library files)
//   3. release titles hard-coded in the TS repo's own existing tests
import fs from 'node:fs'

const OUT = '/work/out'

const candidatesRaw = JSON.parse(fs.readFileSync('/work/candidates-raw.json', 'utf8'))
const paths = JSON.parse(fs.readFileSync('/work/media-paths.json', 'utf8'))
const tsTestNames = JSON.parse(fs.readFileSync('/work/ts-test-names.json', 'utf8'))

// ── 1. real TorznabResult objects ───────────────────────────────────────────
const torznab = candidatesRaw.map((c) => c.result)

// ── 2. library filenames ────────────────────────────────────────────────────
const fileNames = new Set()
for (const p of paths) {
  const parts = p.split('/')
  const base = parts[parts.length - 1]
  if (base) fileNames.add(base.replace(/\.(mkv|mp4|avi|m4v|ts|webm)$/i, ''))
  // Parent dirs that look like release names (contain a resolution/source/season tag)
  for (const dir of parts.slice(0, -1)) {
    if (/\b(1080p|2160p|720p|480p|BluRay|WEB-?DL|WEBRip|HDTV|S\d{2}|REMUX|x26[45]|HEVC|AV1)\b/i.test(dir)) {
      fileNames.add(dir)
    }
  }
}

// ── merge into one deduplicated release-name list ───────────────────────────
const names = new Set()
for (const r of torznab) if (r.title) names.add(r.title)
for (const n of fileNames) names.add(n)
for (const n of tsTestNames) names.add(n)

const sorted = [...names].sort()

fs.writeFileSync(`${OUT}/release-names.json`, JSON.stringify(sorted, null, 2))
fs.writeFileSync(`${OUT}/torznab-results.json`, JSON.stringify(torznab, null, 2))

console.log(`release names: ${sorted.length}`)
console.log(`torznab results: ${torznab.length}`)
console.log(`  from grab_results: ${new Set(torznab.map((r) => r.title)).size}`)
console.log(`  from library files: ${fileNames.size}`)
console.log(`  from TS tests: ${tsTestNames.length}`)
