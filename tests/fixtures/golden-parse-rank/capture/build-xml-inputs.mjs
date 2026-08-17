import fs from 'node:fs'

const OUT = '/work/out'
const results = JSON.parse(fs.readFileSync(`${OUT}/torznab-results.json`, 'utf8'))

const esc = (s) =>
  String(s ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')

function item(r, opts = {}) {
  const attrs = []
  if (opts.withInfohash !== false && r.infoHash) attrs.push(`<torznab:attr name="infohash" value="${esc(r.infoHash)}" />`)
  if (opts.withMagnet !== false && r.magnetUrl) attrs.push(`<torznab:attr name="magneturl" value="${esc(r.magnetUrl)}" />`)
  attrs.push(`<torznab:attr name="seeders" value="${r.seeders}" />`)
  attrs.push(`<torznab:attr name="peers" value="${r.seeders + r.leechers}" />`)
  attrs.push(`<torznab:attr name="leechers" value="${r.leechers}" />`)
  for (const c of r.categories ?? []) attrs.push(`<torznab:attr name="category" value="${esc(c)}" />`)
  if (r.imdbId) attrs.push(`<torznab:attr name="imdbid" value="${esc(r.imdbId)}" />`)
  const guid = opts.guid ?? (r.magnetUrl || r.downloadUrl || r.infoHash)
  const guidEl =
    opts.guidPlain === true
      ? `<guid>${esc(guid)}</guid>`
      : `<guid isPermaLink="false">${esc(guid)}</guid>`
  return `    <item>
      <title>${esc(r.title)}</title>
      ${guidEl}
      <link>${esc(r.downloadUrl || r.magnetUrl)}</link>
      <pubDate>${esc(r.publishDate)}</pubDate>
      <size>${r.size}</size>
${attrs.map((a) => '      ' + a).join('\n')}
    </item>`
}

function doc(items) {
  return `<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <title>Fixture Indexer</title>
${items.join('\n')}
  </channel>
</rss>`
}

const withHash = results.filter((r) => r.infoHash)
const withoutHash = results.filter((r) => !r.infoHash)

const docs = []

docs.push({ id: 'captured-first-25-full', xml: doc(results.slice(0, 25).map((r) => item(r))) })
docs.push({ id: 'captured-25-60-full', xml: doc(results.slice(25, 60).map((r) => item(r))) })
docs.push({
  id: 'no-infohash-attr-magnet-only',
  xml: doc(withHash.slice(0, 8).map((r) => item(r, { withInfohash: false }))),
})
docs.push({
  id: 'no-infohash-no-magnet-hex-guid',
  xml: doc(withHash.slice(0, 8).map((r) => item(r, { withInfohash: false, withMagnet: false, guid: `https://example.invalid/torrent/${r.infoHash}` }))),
})
docs.push({
  id: 'no-infohash-no-magnet-magnet-guid',
  xml: doc(withHash.slice(0, 8).map((r) => item(r, { withInfohash: false, withMagnet: false, guid: r.magnetUrl }))),
})
docs.push({
  id: 'uppercase-hex-infohash',
  xml: doc(withHash.slice(0, 8).map((r) => item({ ...r, infoHash: r.infoHash.toUpperCase() }))),
})
docs.push({
  id: 'plain-string-guid',
  xml: doc(withHash.slice(0, 5).map((r) => item(r, { guidPlain: true }))),
})
docs.push({ id: 'no-hash-results', xml: doc(withoutHash.slice(0, 10).map((r) => item(r))) })

// Envelope / malformed cases
docs.push({ id: 'empty-channel', xml: doc([]) })
docs.push({ id: 'not-xml', xml: 'this is not xml at all' })
docs.push({ id: 'empty-string', xml: '' })
docs.push({ id: 'wrong-root', xml: '<?xml version="1.0"?><feed><entry><title>x</title></entry></feed>' })
docs.push({
  id: 'missing-fields',
  xml: doc([
    `    <item>
      <title>Bare.Item.No.Attrs.1080p.WEB-DL</title>
    </item>`,
    `    <item>
      <title>Bad.Size.Field.1080p.WEB-DL</title>
      <size>not-a-number</size>
      <torznab:attr name="seeders" value="oops" />
      <torznab:attr name="leechers" value="" />
    </item>`,
    `    <item>
      <size>12345</size>
      <torznab:attr name="seeders" value="3" />
    </item>`,
  ]),
})
docs.push({
  id: 'duplicate-attrs-multi-category',
  xml: doc([
    `    <item>
      <title>Dupe.Attrs.2160p.BluRay.REMUX-GRP</title>
      <guid isPermaLink="false">https://example.invalid/1</guid>
      <link>https://example.invalid/1.torrent</link>
      <size>44000000000</size>
      <torznab:attr name="seeders" value="11" />
      <torznab:attr name="seeders" value="99" />
      <torznab:attr name="category" value="2000" />
      <torznab:attr name="category" value="2045" />
      <torznab:attr name="category" value="2040" />
      <torznab:attr name="imdbid" value="tt0468569" />
    </item>`,
  ]),
})
docs.push({
  id: 'base32-magnet-guid',
  xml: doc([
    `    <item>
      <title>Base32.Hash.Release.1080p.WEB-DL-GRP</title>
      <guid isPermaLink="false">magnet:?xt=urn:btih:KLF7I45ZI5JYUDQIFFVMQ5IVWKGKFAFG&amp;dn=Base32</guid>
      <link></link>
      <size>2000000000</size>
      <torznab:attr name="seeders" value="4" />
    </item>`,
  ]),
})
docs.push({
  id: 'oversize-payload',
  // >5MB triggers the MAX_XML_BYTES early return. Stored as a generator directive rather than
  // 5MB of literal padding so the fixture file stays small; both the TS harness and the Rust
  // harness expand it the same way.
  generate: { kind: 'oversize', prefix: '<?xml version="1.0"?><rss><channel><!--', pad_char: 'x', pad_len: 5 * 1024 * 1024 + 10, suffix: '--></channel></rss>' },
})

fs.writeFileSync(`${OUT}/torznab-xml.json`, JSON.stringify(docs, null, 2))
console.log(`torznab xml docs: ${docs.length}`)

// ── caps ────────────────────────────────────────────────────────────────────
const caps = []
caps.push({
  id: 'typical-caps',
  xml: `<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <categories>
    <category id="2000" name="Movies">
      <subcat id="2040" name="Movies/HD" />
      <subcat id="2045" name="Movies/UHD" />
    </category>
    <category id="5000" name="TV">
      <subcat id="5040" name="TV/HD" />
      <subcat id="5070" name="TV/Anime" />
    </category>
  </categories>
</caps>`,
})
caps.push({
  id: 'flat-caps-no-subcats',
  xml: `<?xml version="1.0"?><caps><categories><category id="5070" name="TV/Anime" /></categories></caps>`,
})
caps.push({ id: 'no-categories-block', xml: `<?xml version="1.0"?><caps><server version="1.0"/></caps>` })
caps.push({ id: 'not-xml', xml: 'nope' })
caps.push({ id: 'empty-string', xml: '' })
fs.writeFileSync(`${OUT}/caps-xml.json`, JSON.stringify(caps, null, 2))
console.log(`caps xml docs: ${caps.length}`)
