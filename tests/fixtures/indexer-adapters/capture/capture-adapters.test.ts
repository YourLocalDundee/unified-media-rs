/**
 * Capture harness for the 20 native indexer adapters (Phase 1.1 backfill).
 *
 * The adapters scrape live HTML/JSON and nothing was ever stored, so a Rust port has nothing to be
 * checked against. This runs the real TypeScript adapters against the real trackers once, records
 * every HTTP exchange they make, and records what each one parsed out. That gives the port the same
 * shape of corpus Phase 1.3 had: real inputs, real outputs, nothing predicted by reading the source.
 *
 * It is deliberately small — two queries per adapter — because it talks to third-party trackers.
 */

import { describe, it, expect } from 'vitest'
import { writeFileSync, mkdirSync } from 'node:fs'
import { adapterRegistry } from './lib/indexer/index'
import type { TorznabResult, TorznabSearchParams } from './lib/indexer/types'

const OUT = '/fx-out'

/** One recorded HTTP exchange, enough to replay the adapter's parse step offline. */
interface Exchange {
  seq: number
  url: string
  method: string
  status: number
  contentType: string
  /** Response body as text. Every adapter parses text (JSON, HTML or XML); none read bytes. */
  body: string
  /** Set when the request itself failed, in which case there is no body. */
  error?: string
}

/** The two queries every adapter is asked. One anime-shaped, one film-shaped. */
const QUERIES: Array<{ id: string; params: TorznabSearchParams }> = [
  { id: 'one-piece', params: { q: 'one piece' } },
  { id: 'the-matrix', params: { q: 'the matrix', imdbid: 'tt0133093' } },
]

const PROVENANCE = {
  captured_at: new Date().toISOString(),
  ts_repo: '/home/joe/unified-media',
  note: 'Live capture against real trackers. Bodies are verbatim responses.',
}

function installRecorder(): { exchanges: Exchange[]; restore: () => void } {
  const exchanges: Exchange[] = []
  const real = globalThis.fetch
  let seq = 0

  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url
    const method = init?.method ?? 'GET'
    const mine = ++seq
    try {
      const res = await real(input as RequestInfo, init)
      // The body can only be read once, so read it here and hand the adapter a fresh Response.
      const body = await res.clone().text()
      exchanges.push({
        seq: mine,
        url,
        method,
        status: res.status,
        contentType: res.headers.get('content-type') ?? '',
        body,
      })
      return res
    } catch (err) {
      exchanges.push({
        seq: mine,
        url,
        method,
        status: 0,
        contentType: '',
        body: '',
        error: err instanceof Error ? err.message : String(err),
      })
      throw err
    }
  }) as typeof fetch

  return { exchanges, restore: () => { globalThis.fetch = real } }
}

describe('native indexer adapters', () => {
  it('captures every adapter against real trackers', async () => {
    mkdirSync(`${OUT}/http`, { recursive: true })
    mkdirSync(`${OUT}/golden`, { recursive: true })

    // CAPTURE_ONLY re-runs a subset without disturbing the rest of the corpus — used when a
    // tracker was down or misconfigured on the first pass.
    const only = process.env.CAPTURE_ONLY?.split(',').map(s => s.trim()).filter(Boolean) ?? []
    const searchTypes = Object.keys(adapterRegistry)
      .filter(t => only.length === 0 || only.includes(t))
      .sort()
    const summary: Array<Record<string, unknown>> = []

    for (const searchType of searchTypes) {
      const adapter = adapterRegistry[searchType]
      const cases: Array<Record<string, unknown>> = []

      for (const query of QUERIES) {
        const recorder = installRecorder()
        let results: TorznabResult[] = []
        let error: string | null = null
        const started = Date.now()
        try {
          // The adapters read nothing off the row, so a placeholder is honest here rather than a
          // stand-in for something real.
          results = await adapter({ search_type: searchType } as never, query.params)
        } catch (err) {
          error = err instanceof Error ? err.message : String(err)
        }
        const ms = Date.now() - started
        recorder.restore()

        writeFileSync(
          `${OUT}/http/${searchType}__${query.id}.json`,
          JSON.stringify({ provenance: PROVENANCE, searchType, query, exchanges: recorder.exchanges }, null, 1),
        )
        cases.push({
          query: query.id,
          error,
          ms,
          requests: recorder.exchanges.length,
          result_count: results.length,
          results,
        })
        summary.push({
          searchType,
          query: query.id,
          requests: recorder.exchanges.length,
          statuses: recorder.exchanges.map(e => e.status),
          results: results.length,
          error,
          ms,
        })
        // Courtesy gap between trackers; this is someone else's server.
        await new Promise(r => setTimeout(r, 500))
      }

      writeFileSync(
        `${OUT}/golden/${searchType}.json`,
        JSON.stringify({ provenance: PROVENANCE, fixture: searchType, cases }, null, 1),
      )
    }

    writeFileSync(`${OUT}/summary${only.length ? '-' + only.join('-') : ''}.json`, JSON.stringify({ provenance: PROVENANCE, summary }, null, 1))
    // eslint-disable-next-line no-console
    console.log(JSON.stringify(summary, null, 1))
    expect(searchTypes.length).toBeGreaterThan(0)
  }, 900_000)
})
