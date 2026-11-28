//! The cheerio idioms the HTML-scraping adapters use, on top of `scraper`.
//!
//! The old app reaches for a small, repeated vocabulary — `find(sel).text()`, `find(sel).attr()`,
//! `find('td').eq(n)`, `.first()`, `.last()` — and the differences from `scraper`'s API are exactly
//! the kind that silently change a scrape. In particular cheerio's `.text()` concatenates **every**
//! match's text, not the first one's, which matters wherever a row has more than one of something.

use scraper::{ElementRef, Html, Selector};

/// Parse a selector that is a program constant. A failure is a bug here, not bad input.
pub fn selector(css: &str) -> Selector {
    Selector::parse(css).unwrap_or_else(|e| panic!("invalid selector {css:?}: {e:?}"))
}

/// All descendant text of one element, concatenated — cheerio's `.text()` on a single node.
pub fn text(element: ElementRef<'_>) -> String {
    element.text().collect::<String>()
}

/// Every match of `css` within `element`.
pub fn find<'a>(element: ElementRef<'a>, css: &Selector) -> Vec<ElementRef<'a>> {
    element.select(css).collect()
}

/// `element.find(css).text()` — the concatenated text of *all* matches, as cheerio does it.
pub fn find_text(element: ElementRef<'_>, css: &Selector) -> String {
    element.select(css).map(text).collect()
}

/// `element.find(css).attr(name)` — the attribute of the first match.
pub fn find_attr(element: ElementRef<'_>, css: &Selector, name: &str) -> Option<String> {
    element
        .select(css)
        .next()
        .and_then(|found| found.value().attr(name))
        .map(str::to_string)
}

/// Top-level matches of `css` in a whole document.
pub fn select_all<'a>(document: &'a Html, css: &Selector) -> Vec<ElementRef<'a>> {
    document.select(css).collect()
}

/// Digits out of a count cell: `parseInt(text.replace(/,/g, ''), 10) || 0`.
pub fn parse_count(raw: &str) -> u32 {
    let cleaned: String = raw.chars().filter(|c| *c != ',').collect();
    crate::indexer::infohash::js_parse_int_or_zero(cleaned.trim()) as u32
}

/// `text.match(/([\d.]+)\s*([KMGT]i?B)/i)` with binary multipliers throughout — the shape the
/// HTML scrapers share. Note that these treat `KB` as 1024, unlike the JSON adapters that
/// distinguish decimal from binary units.
pub fn parse_size_binary(raw: &str) -> u64 {
    let bytes = raw.as_bytes();
    for start in 0..bytes.len() {
        if !(bytes[start].is_ascii_digit() || bytes[start] == b'.') {
            continue;
        }
        // A number must not start mid-number.
        if start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
            continue;
        }
        let mut end = start;
        while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
            end += 1;
        }
        let number = &raw[start..end];
        let mut unit_start = end;
        while unit_start < bytes.len() && bytes[unit_start].is_ascii_whitespace() {
            unit_start += 1;
        }
        let rest = &raw[unit_start..];
        // No bare "B": the old app's pattern is `[KMGT]i?B`, which cannot match one. Accepting it here
        // made the `b` of a hex info hash in a description look like a zero-byte size, and the
        // real size later in the same text was never reached.
        let unit = ["KiB", "MiB", "GiB", "TiB", "KB", "MB", "GB", "TB"]
            .into_iter()
            .find(|candidate| {
                // `get` rather than a slice: the text is full of CJK, and a unit-length slice can
                // land inside a multi-byte character.
                rest.get(..candidate.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(candidate))
            });
        // No unit here means the pattern did not match at this position, so keep looking.
        let Some(unit) = unit else { continue };
        // A unit *did* follow, so this is the first match — and the first match is the only one the
        // TS regex considers. A number it cannot parse becomes NaN there and the function returns
        // 0, so scanning on for a later, better-formed size would invent a size the old app never
        // reported. Tokyo Toshokan really does emit runs like "..GB".
        let Ok(value) = number.parse::<f64>() else {
            return 0;
        };
        let multiplier = match unit.to_ascii_uppercase().as_str() {
            "KB" | "KIB" => 1024.0,
            "MB" | "MIB" => 1024f64.powi(2),
            "GB" | "GIB" => 1024f64.powi(3),
            "TB" | "TIB" => 1024f64.powi(4),
            _ => 1.0,
        };
        return (value * multiplier).round() as u64;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    // Table markup has to be well-formed in these tests: html5ever foster-parents anything that is
    // not valid inside a table straight out of it, which is a good way to write a test that proves
    // nothing.
    #[test]
    fn text_concatenates_every_match_like_cheerio() {
        let document =
            Html::parse_document("<table><tbody><tr><td>a</td><td>b</td></tr></tbody></table>");
        let row = document.select(&selector("tr")).next().expect("row");
        assert_eq!(find_text(row, &selector("td")), "ab");
        assert_eq!(find(row, &selector("td")).len(), 2);
    }

    #[test]
    fn sizes_parse_with_binary_multipliers() {
        assert_eq!(parse_size_binary("1.5 GB"), 1_610_612_736);
        assert_eq!(parse_size_binary("512 MiB"), 536_870_912);
        assert_eq!(parse_size_binary("Size: 2 GB total"), 2_147_483_648);
        assert_eq!(parse_size_binary("no size here"), 0);
        // A hex hash must not read as a size: `0b…` is not `0 B`.
        assert_eq!(
            parse_size_binary("show-0bcd4a04774125fdc6d738a56bd95387cc924768.html | 497MB |"),
            521_142_272
        );
        // A malformed number in the first match is 0, not a reason to look for a later one.
        assert_eq!(parse_size_binary("Size: ..GB | 1.09GB"), 0);
    }

    #[test]
    fn counts_drop_thousands_separators() {
        assert_eq!(parse_count("1,234"), 1234);
        assert_eq!(parse_count(" 7 "), 7);
        assert_eq!(parse_count("—"), 0);
    }

    #[test]
    fn the_has_pseudo_class_is_supported() {
        // torrentdownload's row selector depends on it, so a scraper version that dropped `:has`
        // must fail here rather than silently scraping nothing.
        let document = Html::parse_document(
            "<table><tbody><tr><td><span class='s'>x</span></td></tr><tr><td></td></tr></tbody></table>",
        );
        assert_eq!(select_all(&document, &selector("tr:has(span.s)")).len(), 1);
    }
}
