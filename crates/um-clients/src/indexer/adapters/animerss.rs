//! The plain-RSS anime trackers: Tokyo Toshokan, ACG.RIP, ACGNX and Kisssub.
//!
//! Unlike Nyaa these feeds carry no namespaced swarm or hash extensions, so the info hash has to be
//! dug out of whichever field the site happens to expose it in: an `<enclosure>` magnet, a magnet
//! inside the description's CDATA, or a 40-hex run in the item URL. None of them report seeders, so
//! rows carry 1/1 ("known listed") the way the Internet Archive and Mikan adapters do — the real
//! swarm shows up when the download client adds the magnet.

use super::html::parse_size_binary;
use super::js::encode_uri_component;
use super::knaben::contains_word;
use super::rss::items;
use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};
use crate::indexer::infohash::{js_parse_int_or_zero, normalize_info_hash};

/// Adult material is out of scope for this catalogue, and these feeds mix it into ordinary results
/// — Tokyo Toshokan in particular carries explicit categories — so every row is checked against
/// both its title and its category text.
fn is_adult(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "hentai", "xxx", "porn", "adult", "ecchi", "18+", "r-18", "r18",
    ]
    .iter()
    .any(|word| contains_word(&lower, word))
}

/// A 40-hex run that is a whole word — the `\b([0-9a-fA-F]{40})\b` the old app uses.
///
/// Because hex digits are word characters, both boundaries can only fall at the edges of a run of
/// word characters, so this looks for a word run that is exactly 40 characters and all hex.
fn hex40(text: &str) -> Option<&str> {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut start = None;
    for (index, ch) in text
        .char_indices()
        .chain(std::iter::once((text.len(), ' ')))
    {
        match (is_word(ch), start) {
            (true, None) => start = Some(index),
            (false, Some(from)) => {
                let run = &text[from..index];
                if run.len() == 40 && run.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Some(run);
                }
                start = None;
            }
            _ => {}
        }
    }
    None
}

/// The first magnet URI in a block of text.
///
/// The old app pattern stops at a quote, whitespace or `<`, and treats `&` as a continuation, so in
/// practice the match runs to the first quote, space or tag start. It also requires at least one
/// character after `btih:`.
fn find_magnet(text: &str) -> Option<String> {
    const PREFIX: &str = "magnet:?xt=urn:btih:";
    let start = text.find(PREFIX)?;
    let rest = &text[start + PREFIX.len()..];
    let end = rest
        .find(|c: char| c == '"' || c == '\'' || c == '<' || c.is_whitespace())
        .unwrap_or(rest.len());
    let tail = &rest[..end];
    // `[^"'\s&<]+` has to match at least one character before any `&`.
    if tail.is_empty() || tail.starts_with('&') {
        return None;
    }
    Some(format!("{PREFIX}{tail}").replace("&amp;", "&"))
}

/// The BTIH out of a magnet — `urn:btih:([^&]+)`.
fn hash_from_magnet(magnet: &str) -> &str {
    let Some(start) = magnet.find("urn:btih:") else {
        return "";
    };
    let rest = &magnet[start + "urn:btih:".len()..];
    rest.split('&').next().unwrap_or_default()
}

/// One RSS-shaped anime feed. The URL carries a `{q}` placeholder because each site names its query
/// parameter differently.
pub struct AnimeRss {
    search_type: &'static str,
    indexer_name: &'static str,
    feed_url: &'static str,
}

impl NativeAdapter for AnimeRss {
    fn search_type(&self) -> &'static str {
        self.search_type
    }

    fn indexer_name(&self) -> &'static str {
        self.indexer_name
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Rss
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(self.feed_url.replace("{q}", &encode_uri_component(q)))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let mut results = Vec::new();
        for item in items(body) {
            let title = item.field("title").trim().to_string();
            if title.is_empty() {
                continue;
            }
            if is_adult(&title) || is_adult(item.field("category")) {
                continue;
            }

            let description = item.field("description");
            let enclosure_url = item.attr("enclosure", "url");

            // Magnet: the enclosure first (ACGNX puts it there), then the description body (Tokyo
            // Toshokan).
            let mut magnet_url = if enclosure_url.starts_with("magnet:") {
                enclosure_url.to_string()
            } else {
                String::new()
            };
            if magnet_url.is_empty() {
                magnet_url = find_magnet(description).unwrap_or_default();
            }

            // Hash: from the magnet, else a 40-hex run in any of the URLs, since Kisssub and ACGNX
            // slugs are the hash itself. A Base32 magnet normalises to hex.
            let mut info_hash = normalize_info_hash(hash_from_magnet(&magnet_url));
            if info_hash.is_empty() {
                let found = hex40(enclosure_url)
                    .or_else(|| hex40(item.field("link")))
                    .or_else(|| hex40(item.field("guid")))
                    .unwrap_or_default();
                info_hash = normalize_info_hash(found);
            }
            if magnet_url.is_empty() && !info_hash.is_empty() {
                magnet_url = format!(
                    "magnet:?xt=urn:btih:{info_hash}&dn={}",
                    encode_uri_component(&title)
                );
            }

            // A row with neither a magnet nor a .torrent URL is unusable downstream, so it is
            // dropped rather than handed to the grabber to fail on.
            let download_url = if enclosure_url.starts_with("magnet:") {
                String::new()
            } else {
                enclosure_url.to_string()
            };
            if magnet_url.is_empty() && download_url.is_empty() {
                continue;
            }

            // The largest candidate wins, not the first: several of these feeds emit a placeholder
            // enclosure length of 0 or 1 while carrying the real size in the description, and
            // first-wins would report a one-byte torrent.
            let size = [
                js_parse_int_or_zero(item.field("torrent:contentLength")),
                js_parse_int_or_zero(item.attr("media:content", "fileSize")),
                js_parse_int_or_zero(item.attr("enclosure", "length")),
                parse_size_binary(description),
            ]
            .into_iter()
            .max()
            .unwrap_or(0);

            results.push(SearchResult {
                title,
                info_hash,
                magnet_url,
                download_url,
                size,
                seeders: 1,
                leechers: 1,
                indexer_name: self.indexer_name.to_string(),
                publish_date: item.field("pubDate").to_string(),
                categories: vec!["5070".to_string()],
                ..SearchResult::default()
            });
        }
        results
    }
}

/// Tokyo Toshokan returns a large unpaginated feed and has measured around 7 s through the tunnel,
/// which is why the registry gives it a longer outer timeout than the other three.
pub const TOKYO_TOSHO: AnimeRss = AnimeRss {
    search_type: "tokyotosho",
    indexer_name: "Tokyo Toshokan",
    feed_url: "https://www.tokyotosho.info/rss.php?terms={q}&type=1",
};

pub const ACG_RIP: AnimeRss = AnimeRss {
    search_type: "acgrip",
    indexer_name: "ACG.RIP",
    feed_url: "https://acg.rip/.xml?term={q}",
};

pub const ACGNX: AnimeRss = AnimeRss {
    search_type: "acgnx",
    indexer_name: "ACGNX",
    feed_url: "https://share.acgnx.se/rss.xml?keyword={q}",
};

pub const KISSSUB: AnimeRss = AnimeRss {
    search_type: "kisssub",
    indexer_name: "Kisssub",
    feed_url: "https://www.kisssub.org/rss.xml?keyword={q}",
};
