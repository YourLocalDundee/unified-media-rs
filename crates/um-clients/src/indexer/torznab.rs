//! The generic Torznab/Newznab client.
//!
//! Port of `fetchTorznabResults`, `parseXml`, `parseCapsXml` and the Torznab half of
//! `testIndexer` from `app/src/lib/indexer/index.ts`. Every Torznab-shaped tracker uses this one
//! implementation; the only thing that differs between them is the `indexers` row it is
//! constructed from.
//!
//! Behaviours ported deliberately, including the odd ones:
//!
//! - `limit=100` is always sent. Without it an upstream picks its own page size; two rows for the
//!   same tracker returned 50 vs 100 results for an identical query (TS comment, 2026-07-13).
//! - A 200 response whose body is unparseable, oversized, or item-free yields zero results and
//!   counts as a *success*. Only a non-2xx, a transport error, or a timeout is a failure. The
//!   circuit breaker depends on that split.
//! - Only `torznab:attr` (that exact prefixed name) is read for attributes, matching what the
//!   xml2js-based TS parser keys on.
//! - `size` comes from the `<size>` element, not the `size` torznab attr, and is parsed with JS
//!   `parseInt` semantics.
//! - `requires_flaresolverr` is ignored on this path. It is only ever set on native-adapter rows
//!   (dmhy, uindex in the live DB); FlareSolverr is wired for those in
//!   [`crate::flaresolverr`], not here.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use quick_xml::events::Event;
use quick_xml::Reader;
use tracing::warn;
use url::Url;

use super::categories::resolve_categories_for_indexer;
use super::client::IndexerClient;
use super::error::{IndexerError, Result};
use super::infohash::{js_parse_int_or_zero, resolve_info_hash};
use super::types::{
    HealthStatus, IndexerCategory, IndexerHealth, SearchParams, SearchResult, SubCategory,
};
use um_models::Indexer;

/// 5 MB is generous for any real Torznab response. Larger payloads are dropped to bound the memory
/// and CPU cost of parsing malformed or adversarial XML (TS audit item A21-05).
///
/// The old app check is on `xml.length`, which counts UTF-16 code units; this one counts bytes. They
/// agree for ASCII XML and the cap is a safety bound, not a contract.
pub const MAX_XML_BYTES: usize = 5 * 1024 * 1024;

/// Default per-request timeout, matching `fetchTorznabResults`.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Timeout for the `t=caps` probe, matching `testIndexer`.
pub const CAPS_TIMEOUT: Duration = Duration::from_secs(5);

pub struct TorznabClient {
    config: Indexer,
    http: reqwest::Client,
    timeout: Duration,
}

impl TorznabClient {
    pub fn new(config: Indexer, http: reqwest::Client) -> Self {
        Self {
            config,
            http,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn config(&self) -> &Indexer {
        &self.config
    }

    /// Build the `t=search` URL for this indexer.
    ///
    /// Parameters are *set*, not appended, so a `torznab_url` that already carries e.g. `apikey`
    /// behaves the way `URL.searchParams.set` does on the old app.
    pub fn build_search_url(&self, params: &SearchParams) -> Result<Url> {
        let mut url = self.base_url()?;

        set_param(&mut url, "t", "search");
        set_param(&mut url, "limit", "100");
        if !self.config.api_key.is_empty() {
            set_param(&mut url, "apikey", &self.config.api_key);
        }
        if let Some(q) = params.q.as_deref() {
            set_param(&mut url, "q", q);
        }
        if let Some(cats) = params.cats.as_deref() {
            // Additive only: never sends fewer categories than requested.
            let resolved =
                resolve_categories_for_indexer(self.config.caps_categories.as_deref(), cats);
            set_param(&mut url, "cat", &resolved);
        }
        if let Some(imdbid) = params.imdbid.as_deref() {
            set_param(&mut url, "imdbid", imdbid);
        }
        if let Some(season) = params.season.as_deref() {
            set_param(&mut url, "season", season);
        }
        if let Some(ep) = params.ep.as_deref() {
            set_param(&mut url, "ep", ep);
        }

        Ok(url)
    }

    pub fn build_caps_url(&self) -> Result<Url> {
        let mut url = self.base_url()?;
        set_param(&mut url, "t", "caps");
        if !self.config.api_key.is_empty() {
            set_param(&mut url, "apikey", &self.config.api_key);
        }
        Ok(url)
    }

    fn base_url(&self) -> Result<Url> {
        if self.config.torznab_url.trim().is_empty() {
            return Err(IndexerError::MissingUrl(self.config.name.clone()));
        }
        Url::parse(&self.config.torznab_url).map_err(|source| IndexerError::InvalidUrl {
            url: self.config.torznab_url.clone(),
            source,
        })
    }

    async fn fetch_text(&self, url: Url, timeout: Duration) -> Result<String> {
        let res = self
            .http
            .get(url)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    IndexerError::Timeout {
                        label: self.config.name.clone(),
                        timeout_ms: timeout.as_millis() as u64,
                    }
                } else {
                    IndexerError::Transport(e)
                }
            })?;

        let status = res.status();
        if !status.is_success() {
            return Err(IndexerError::Http(status.as_u16()));
        }

        res.text().await.map_err(IndexerError::Transport)
    }
}

#[async_trait]
impl IndexerClient for TorznabClient {
    fn id(&self) -> i64 {
        self.config.id
    }

    fn name(&self) -> &str {
        &self.config.name
    }

    fn search_type(&self) -> &str {
        &self.config.search_type
    }

    fn timeout(&self) -> Duration {
        self.timeout
    }

    async fn search(&self, params: &SearchParams) -> Result<Vec<SearchResult>> {
        let url = self.build_search_url(params)?;
        let xml = self.fetch_text(url, self.timeout).await?;

        // A 200 with a body we cannot parse is a healthy indexer sending us junk, not a failed
        // request — same call the old app's parser makes, and the backoff logic is built on it.
        match parse_xml(&xml, &self.config.name, self.config.id) {
            Ok(results) => Ok(results),
            Err(err) => {
                warn!(indexer = %self.config.name, error = %err, "torznab response unusable");
                Ok(Vec::new())
            }
        }
    }

    async fn caps(&self) -> Result<Vec<IndexerCategory>> {
        let url = self.build_caps_url()?;
        let xml = self.fetch_text(url, CAPS_TIMEOUT).await?;
        Ok(parse_caps_xml(&xml).unwrap_or_default())
    }

    async fn health(&self) -> IndexerHealth {
        let start = Instant::now();
        match self.caps().await {
            Ok(categories) => IndexerHealth {
                status: HealthStatus::Ok,
                response_time_ms: start.elapsed().as_millis() as u64,
                result_count: None,
                error_message: None,
                categories: Some(categories),
            },
            Err(err) => {
                let message = if err.is_timeout() {
                    "Request timed out after 5 s".to_string()
                } else {
                    err.to_string()
                };
                IndexerHealth {
                    status: HealthStatus::Error,
                    response_time_ms: start.elapsed().as_millis() as u64,
                    result_count: None,
                    error_message: Some(message),
                    categories: None,
                }
            }
        }
    }
}

/// `URLSearchParams.set` semantics: replace the first occurrence of `key`, drop any others, append
/// if it was absent.
fn set_param(url: &mut Url, key: &str, value: &str) {
    let existing: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    let mut out: Vec<(String, String)> = Vec::with_capacity(existing.len() + 1);
    let mut replaced = false;
    for (k, v) in existing {
        if k == key {
            if !replaced {
                out.push((k, value.to_string()));
                replaced = true;
            }
        } else {
            out.push((k, v));
        }
    }
    if !replaced {
        out.push((key.to_string(), value.to_string()));
    }

    let mut serializer = url.query_pairs_mut();
    serializer.clear();
    for (k, v) in &out {
        serializer.append_pair(k, v);
    }
    drop(serializer);
}

fn clamp_u32(n: u64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemField {
    Title,
    Guid,
    PubDate,
    Link,
    Size,
}

fn item_field(name: &[u8]) -> Option<ItemField> {
    match name {
        b"title" => Some(ItemField::Title),
        b"guid" => Some(ItemField::Guid),
        b"pubDate" => Some(ItemField::PubDate),
        b"link" => Some(ItemField::Link),
        b"size" => Some(ItemField::Size),
        _ => None,
    }
}

#[derive(Default)]
struct RawItem {
    title: String,
    guid: String,
    pub_date: String,
    link: String,
    size: String,
    /// First value wins per attribute name, except `category`, which accumulates — an item can
    /// legitimately be in several categories (2000 and 2030, say).
    attrs: Vec<(String, String)>,
    categories: Vec<String>,
}

impl RawItem {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn into_result(self, indexer_name: &str, indexer_id: i64) -> SearchResult {
        let magnet_url = self.attr("magneturl").unwrap_or("").to_string();
        let info_hash = resolve_info_hash(self.attr("infohash"), &magnet_url, &self.guid);
        let seeders = clamp_u32(js_parse_int_or_zero(self.attr("seeders").unwrap_or("0")));
        let leechers = clamp_u32(js_parse_int_or_zero(self.attr("leechers").unwrap_or("0")));
        let size = js_parse_int_or_zero(&self.size);
        let imdb_id = self.attr("imdbid").map(str::to_string);

        SearchResult {
            title: self.title,
            info_hash,
            magnet_url,
            download_url: self.link,
            size,
            seeders,
            leechers,
            indexer_name: indexer_name.to_string(),
            publish_date: self.pub_date,
            categories: self.categories,
            imdb_id,
            guid: self.guid,
            indexer_id,
        }
    }
}

/// Parse a Torznab RSS response into typed results.
///
/// Pure and synchronous, so it is directly testable against captured feeds. Returns `Err` for an
/// oversized or malformed payload; the client turns that into an empty result set (see
/// [`TorznabClient::search`]).
pub fn parse_xml(xml: &str, indexer_name: &str, indexer_id: i64) -> Result<Vec<SearchResult>> {
    if xml.len() > MAX_XML_BYTES {
        return Err(IndexerError::ResponseTooLarge(xml.len()));
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().check_end_names = false;

    let mut results = Vec::new();
    let mut depth_in_item = 0usize;
    let mut current: Option<RawItem> = None;
    let mut field: Option<ItemField> = None;
    let mut buf = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.name().as_ref().to_vec();
                if name == b"item" {
                    current = Some(RawItem::default());
                    depth_in_item = 0;
                    continue;
                }
                if let Some(item) = current.as_mut() {
                    if name == b"torznab:attr" {
                        read_attr_element(&e, item)?;
                        continue;
                    }
                    depth_in_item += 1;
                    if depth_in_item == 1 {
                        field = item_field(&name);
                        buf.clear();
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                if let Some(item) = current.as_mut() {
                    if e.name().as_ref() == b"torznab:attr" {
                        read_attr_element(&e, item)?;
                    }
                }
            }
            Ok(Event::Text(e)) => {
                if field.is_some() {
                    let text = e
                        .unescape()
                        .map_err(|err| IndexerError::Xml(err.to_string()))?;
                    buf.push_str(&text);
                }
            }
            Ok(Event::CData(e)) => {
                if field.is_some() {
                    buf.push_str(&String::from_utf8_lossy(&e.into_inner()));
                }
            }
            Ok(Event::End(e)) => {
                let name = e.name().as_ref().to_vec();
                if name == b"item" {
                    if let Some(item) = current.take() {
                        results.push(item.into_result(indexer_name, indexer_id));
                    }
                    field = None;
                    depth_in_item = 0;
                    continue;
                }
                if let Some(item) = current.as_mut() {
                    if name == b"torznab:attr" {
                        continue;
                    }
                    if depth_in_item == 1 {
                        match field.take() {
                            Some(ItemField::Title) => item.title = buf.clone(),
                            Some(ItemField::Guid) => item.guid = buf.clone(),
                            Some(ItemField::PubDate) => item.pub_date = buf.clone(),
                            Some(ItemField::Link) => item.link = buf.clone(),
                            Some(ItemField::Size) => item.size = buf.clone(),
                            None => {}
                        }
                        buf.clear();
                    }
                    depth_in_item = depth_in_item.saturating_sub(1);
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(IndexerError::Xml(err.to_string())),
            _ => {}
        }
    }

    Ok(results)
}

fn read_attr_element(e: &quick_xml::events::BytesStart<'_>, item: &mut RawItem) -> Result<()> {
    let mut name: Option<String> = None;
    let mut value: Option<String> = None;
    for attr in e.attributes() {
        let attr = attr.map_err(|err| IndexerError::Xml(err.to_string()))?;
        let decoded = attr
            .unescape_value()
            .map_err(|err| IndexerError::Xml(err.to_string()))?
            .into_owned();
        match attr.key.as_ref() {
            b"name" => name = Some(decoded),
            b"value" => value = Some(decoded),
            _ => {}
        }
    }

    let (Some(name), Some(value)) = (name, value) else {
        return Ok(());
    };

    if name == "category" {
        item.categories.push(value);
    } else if !item.attrs.iter().any(|(k, _)| *k == name) {
        item.attrs.push((name, value));
    }
    Ok(())
}

/// Parse a Torznab `t=caps` response into the categories it advertises.
///
/// Entries missing an `id` or a `name` are skipped, same as the old app's parser.
pub fn parse_caps_xml(xml: &str) -> Result<Vec<IndexerCategory>> {
    if xml.len() > MAX_XML_BYTES {
        return Err(IndexerError::ResponseTooLarge(xml.len()));
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().check_end_names = false;

    let mut categories: Vec<IndexerCategory> = Vec::new();
    let mut in_categories = false;
    let mut current: Option<IndexerCategory> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.name().as_ref() {
                b"categories" => in_categories = true,
                b"category" if in_categories => {
                    if let Some(done) = current.take() {
                        categories.push(done);
                    }
                    let (id, name) = id_and_name(&e)?;
                    current = match (id, name) {
                        (Some(id), Some(name)) => Some(IndexerCategory {
                            id,
                            name,
                            subcats: Vec::new(),
                        }),
                        _ => None,
                    };
                }
                b"subcat" => {
                    if let Some(cat) = current.as_mut() {
                        if let (Some(id), Some(name)) = id_and_name(&e)? {
                            cat.subcats.push(SubCategory { id, name });
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::End(e)) => match e.name().as_ref() {
                b"category" => {
                    if let Some(done) = current.take() {
                        categories.push(done);
                    }
                }
                b"categories" => {
                    if let Some(done) = current.take() {
                        categories.push(done);
                    }
                    in_categories = false;
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(err) => return Err(IndexerError::Xml(err.to_string())),
            _ => {}
        }
    }

    if let Some(done) = current.take() {
        categories.push(done);
    }

    Ok(categories)
}

fn id_and_name(e: &quick_xml::events::BytesStart<'_>) -> Result<(Option<String>, Option<String>)> {
    let mut id = None;
    let mut name = None;
    for attr in e.attributes() {
        let attr = attr.map_err(|err| IndexerError::Xml(err.to_string()))?;
        let decoded = attr
            .unescape_value()
            .map_err(|err| IndexerError::Xml(err.to_string()))?
            .into_owned();
        match attr.key.as_ref() {
            b"id" => id = Some(decoded),
            b"name" => name = Some(decoded),
            _ => {}
        }
    }
    Ok((id, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::types::blank_indexer;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <title>Test Tracker</title>
    <item>
      <title><![CDATA[Some.Release.2024.1080p.WEB-DL]]></title>
      <guid isPermaLink="false">https://tracker.test/details/1</guid>
      <link>https://tracker.test/download/1.torrent</link>
      <pubDate>Mon, 14 Jul 2026 09:00:00 +0000</pubDate>
      <size>2147483648</size>
      <torznab:attr name="seeders" value="42"/>
      <torznab:attr name="leechers" value="7"/>
      <torznab:attr name="infohash" value="AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"/>
      <torznab:attr name="imdbid" value="tt0111161"/>
      <torznab:attr name="category" value="2000"/>
      <torznab:attr name="category" value="2040"/>
      <torznab:attr name="seeders" value="999"/>
    </item>
    <item>
      <title>Another Release</title>
      <guid>magnet:?xt=urn:btih:MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U&amp;dn=x</guid>
      <link>https://tracker.test/download/2.torrent</link>
      <pubDate>Tue, 15 Jul 2026 09:00:00 +0000</pubDate>
      <size>not a number</size>
      <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"/>
    </item>
  </channel>
</rss>"#;

    const CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <server version="1.1" title="Test Tracker"/>
  <categories>
    <category id="2000" name="Movies">
      <subcat id="2010" name="Movies/Foreign"/>
      <subcat id="2030" name="Movies/SD"/>
    </category>
    <category id="5000" name="TV"/>
  </categories>
</caps>"#;

    fn row(url: &str) -> Indexer {
        Indexer {
            id: 8,
            name: "nekoBT".to_string(),
            torznab_url: url.to_string(),
            ..blank_indexer()
        }
    }

    #[test]
    fn parses_a_feed_into_typed_results() {
        let results = parse_xml(FEED, "nekoBT", 8).expect("parses");
        assert_eq!(results.len(), 2);

        let first = &results[0];
        assert_eq!(first.title, "Some.Release.2024.1080p.WEB-DL");
        assert_eq!(
            first.download_url,
            "https://tracker.test/download/1.torrent"
        );
        assert_eq!(first.guid, "https://tracker.test/details/1");
        assert_eq!(first.size, 2_147_483_648);
        // First value wins for a repeated non-category attribute.
        assert_eq!(first.seeders, 42);
        assert_eq!(first.leechers, 7);
        assert_eq!(first.info_hash, "a".repeat(40));
        assert_eq!(first.imdb_id.as_deref(), Some("tt0111161"));
        // Categories accumulate rather than first-wins.
        assert_eq!(first.categories, ["2000", "2040"]);
        assert_eq!(first.indexer_name, "nekoBT");
        assert_eq!(first.indexer_id, 8);
        assert_eq!(first.publish_date, "Mon, 14 Jul 2026 09:00:00 +0000");
    }

    #[test]
    fn recovers_the_hash_from_the_magnet_attr_and_survives_a_junk_size() {
        let results = parse_xml(FEED, "nekoBT", 8).expect("parses");
        let second = &results[1];
        assert_eq!(second.info_hash, "b".repeat(40));
        assert_eq!(second.size, 0);
        assert_eq!(second.seeders, 0);
        assert!(second.imdb_id.is_none());
        assert!(second.categories.is_empty());
    }

    #[test]
    fn recovers_a_base32_hash_from_the_guid_when_no_magnet_attr_exists() {
        let xml = r#"<rss><channel><item>
            <title>x</title>
            <guid>magnet:?xt=urn:btih:MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U</guid>
        </item></channel></rss>"#;
        let results = parse_xml(xml, "t", 1).expect("parses");
        assert_eq!(
            results[0].info_hash,
            "6162636465666768696a6b6c6d6e6f7071727374"
        );
    }

    #[test]
    fn an_empty_channel_yields_no_results() {
        let results = parse_xml("<rss><channel></channel></rss>", "t", 1).expect("parses");
        assert!(results.is_empty());
    }

    #[test]
    fn malformed_xml_is_an_error_the_client_swallows() {
        assert!(parse_xml("not xml at all <<<", "t", 1).is_err());
    }

    #[test]
    fn oversized_payloads_are_rejected_before_parsing() {
        let huge = "x".repeat(MAX_XML_BYTES + 1);
        let err = parse_xml(&huge, "t", 1).expect_err("too large");
        assert_eq!(err.kind(), "too_large");
    }

    #[test]
    fn parses_caps_categories_with_subcats() {
        let categories = parse_caps_xml(CAPS).expect("parses");
        assert_eq!(
            categories,
            vec![
                IndexerCategory {
                    id: "2000".to_string(),
                    name: "Movies".to_string(),
                    subcats: vec![
                        SubCategory {
                            id: "2010".to_string(),
                            name: "Movies/Foreign".to_string()
                        },
                        SubCategory {
                            id: "2030".to_string(),
                            name: "Movies/SD".to_string()
                        },
                    ],
                },
                IndexerCategory {
                    id: "5000".to_string(),
                    name: "TV".to_string(),
                    subcats: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn caps_without_a_categories_block_is_empty() {
        let categories = parse_caps_xml(r#"<caps><server version="1.1"/></caps>"#).expect("parses");
        assert!(categories.is_empty());
    }

    #[test]
    fn builds_the_search_url_the_way_the_ts_side_does() {
        let client = TorznabClient::new(
            Indexer {
                api_key: "secret".to_string(),
                caps_categories: Some(r#"[{"id":"5040","name":"TV/HD"}]"#.to_string()),
                ..row("https://tracker.test/api?extra=1")
            },
            reqwest::Client::new(),
        );
        let params = SearchParams {
            q: Some("the matrix".to_string()),
            cats: Some("5000".to_string()),
            imdbid: Some("tt0133093".to_string()),
            season: Some("1".to_string()),
            ep: Some("2".to_string()),
        };
        let url = client.build_search_url(&params).expect("url");
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();

        assert!(pairs.contains(&("extra".to_string(), "1".to_string())));
        assert!(pairs.contains(&("t".to_string(), "search".to_string())));
        assert!(pairs.contains(&("limit".to_string(), "100".to_string())));
        assert!(pairs.contains(&("apikey".to_string(), "secret".to_string())));
        assert!(pairs.contains(&("q".to_string(), "the matrix".to_string())));
        // Category widening is applied per indexer: 5000 is absent from caps, 5040 is present.
        assert!(pairs.contains(&("cat".to_string(), "5000,5040".to_string())));
        assert!(pairs.contains(&("imdbid".to_string(), "tt0133093".to_string())));
        assert!(pairs.contains(&("season".to_string(), "1".to_string())));
        assert!(pairs.contains(&("ep".to_string(), "2".to_string())));
    }

    #[test]
    fn setting_a_param_replaces_rather_than_appends() {
        let client = TorznabClient::new(
            Indexer {
                api_key: "new".to_string(),
                ..row("https://tracker.test/api?apikey=old&t=caps")
            },
            reqwest::Client::new(),
        );
        let url = client
            .build_search_url(&SearchParams::default())
            .expect("url");
        let apikeys: Vec<String> = url
            .query_pairs()
            .filter(|(k, _)| k == "apikey")
            .map(|(_, v)| v.into_owned())
            .collect();
        assert_eq!(apikeys, ["new"]);
        let ts: Vec<String> = url
            .query_pairs()
            .filter(|(k, _)| k == "t")
            .map(|(_, v)| v.into_owned())
            .collect();
        assert_eq!(ts, ["search"]);
    }

    #[test]
    fn a_row_with_no_torznab_url_fails_before_any_request() {
        let client = TorznabClient::new(row(""), reqwest::Client::new());
        let err = client
            .build_search_url(&SearchParams::default())
            .expect_err("no url");
        assert_eq!(err.kind(), "missing_url");
    }

    #[tokio::test]
    async fn searches_a_mock_torznab_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .and(query_param("limit", "100"))
            .and(query_param("q", "matrix"))
            .respond_with(ResponseTemplate::new(200).set_body_string(FEED))
            .mount(&server)
            .await;

        let client = TorznabClient::new(
            row(&format!("{}/api", server.uri())),
            reqwest::Client::new(),
        );
        let results = client
            .search(&SearchParams {
                q: Some("matrix".to_string()),
                ..SearchParams::default()
            })
            .await
            .expect("search");
        assert_eq!(results.len(), 2);
    }

    #[tokio::test]
    async fn a_non_2xx_response_is_a_failure() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;

        let client = TorznabClient::new(
            row(&format!("{}/api", server.uri())),
            reqwest::Client::new(),
        );
        let err = client
            .search(&SearchParams::default())
            .await
            .expect_err("503");
        assert_eq!(err.kind(), "http");
        assert_eq!(err.to_string(), "HTTP 503");
    }

    #[tokio::test]
    async fn a_200_with_an_unparseable_body_is_a_success_with_no_results() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not xml at all <<<"))
            .mount(&server)
            .await;

        let client = TorznabClient::new(
            row(&format!("{}/api", server.uri())),
            reqwest::Client::new(),
        );
        let results = client
            .search(&SearchParams::default())
            .await
            .expect("garbage is not a failure");
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn a_slow_indexer_times_out() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(500))
                    .set_body_string(FEED),
            )
            .mount(&server)
            .await;

        let client = TorznabClient::new(
            row(&format!("{}/api", server.uri())),
            reqwest::Client::new(),
        )
        .with_timeout(Duration::from_millis(80));
        let err = client
            .search(&SearchParams::default())
            .await
            .expect_err("should time out");
        assert!(err.is_timeout(), "{err}");
    }

    #[tokio::test]
    async fn health_reports_caps_categories() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("t", "caps"))
            .respond_with(ResponseTemplate::new(200).set_body_string(CAPS))
            .mount(&server)
            .await;

        let client = TorznabClient::new(
            row(&format!("{}/api", server.uri())),
            reqwest::Client::new(),
        );
        let health = client.health().await;
        assert_eq!(health.status, HealthStatus::Ok);
        assert_eq!(health.categories.expect("categories").len(), 2);
    }

    #[tokio::test]
    async fn health_reports_an_error_without_categories() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;

        let client = TorznabClient::new(
            row(&format!("{}/api", server.uri())),
            reqwest::Client::new(),
        );
        let health = client.health().await;
        assert_eq!(health.status, HealthStatus::Error);
        assert!(health.categories.is_none());
        assert_eq!(health.error_message.as_deref(), Some("HTTP 503"));
    }

    #[test]
    fn results_serialise_to_the_ts_wire_shape() {
        let results = parse_xml(FEED, "nekoBT", 8).expect("parses");
        let json = serde_json::to_value(&results[0]).expect("json");
        let obj = json.as_object().expect("object");
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "categories",
                "downloadUrl",
                "imdbId",
                "indexerName",
                "infoHash",
                "leechers",
                "magnetUrl",
                "publishDate",
                "seeders",
                "size",
                "title",
            ]
        );

        // imdbId is omitted rather than null when the feed has none, matching the old app spread.
        let json = serde_json::to_value(&results[1]).expect("json");
        assert!(json.get("imdbId").is_none());
    }
}
