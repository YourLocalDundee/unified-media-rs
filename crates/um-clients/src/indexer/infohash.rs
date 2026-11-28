//! Infohash normalisation and recovery, ported from `adapters/_shared.ts` (`normalizeInfoHash`)
//! and the infohash-resolution block in `index.ts` (`parseXml`).
//!
//! This matters for dedup: a magnet URI may legally carry either 40-char hex or 32-char Base32 for
//! the same torrent, and some feeds emit uppercase hex. Without normalising, two encodings of one
//! release never collapse. Both gaps were found live on the old app (2026-07-13) — the comments in
//! `index.ts` record it.
//!
//! Nothing here looks at release titles. Hashes and URIs only.

const BASE32_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

fn is_hex(b: u8) -> bool {
    b.is_ascii_hexdigit()
}

fn is_base32(b: u8) -> bool {
    let up = b.to_ascii_uppercase();
    BASE32_ALPHABET.contains(&up)
}

/// Normalise a raw infohash to canonical lowercase hex.
///
/// 40-char hex is lowercased. 32-char Base32 is decoded to 40-char hex. Anything else is returned
/// trimmed and lowercased, exactly like the old app's version — callers treat "not a hash" as "no hash to
/// dedup on" rather than an error.
pub fn normalize_info_hash(raw: &str) -> String {
    let clean = raw.trim();

    if clean.len() == 40 && clean.bytes().all(is_hex) {
        return clean.to_ascii_lowercase();
    }

    if clean.len() == 32 && clean.bytes().all(is_base32) {
        let mut bits = String::with_capacity(160);
        for ch in clean.to_ascii_uppercase().bytes() {
            let Some(val) = BASE32_ALPHABET.iter().position(|&c| c == ch) else {
                return clean.to_ascii_lowercase();
            };
            bits.push_str(&format!("{val:05b}"));
        }
        let mut hex = String::with_capacity(40);
        for chunk in bits.as_bytes().as_chunks::<4>().0 {
            let nibble = chunk
                .iter()
                .fold(0u8, |acc, &b| (acc << 1) | u8::from(b == b'1'));
            hex.push(char::from_digit(u32::from(nibble), 16).unwrap_or('0'));
        }
        if hex.len() == 40 {
            return hex;
        }
        return clean.to_ascii_lowercase();
    }

    clean.to_ascii_lowercase()
}

/// Find a `urn:btih:` hash in a magnet URI or a GUID that happens to be one.
///
/// Mirrors `/urn:btih:([0-9a-fA-F]{40}|[2-7A-Z]{32})/i`: 40-char hex wins, otherwise 32-char
/// Base32. Returns the raw matched text, not yet normalised.
pub fn find_btih(s: &str) -> Option<&str> {
    const MARKER: &str = "urn:btih:";
    let lower = s.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(MARKER) {
        let start = from + rel + MARKER.len();
        let rest = &s[start..];
        if rest.len() >= 40 && rest.as_bytes()[..40].iter().copied().all(is_hex) {
            return Some(&rest[..40]);
        }
        if rest.len() >= 32 && rest.as_bytes()[..32].iter().copied().all(is_base32) {
            return Some(&rest[..32]);
        }
        from = start;
    }
    None
}

/// Find the first run of 40 hex characters anywhere in a string, mirroring
/// `/([0-9a-fA-F]{40})/i`. Used as the last resort when a GUID is a bare URL with the hash in its
/// path.
pub fn find_bare_hex40(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.len() < 40 {
        return None;
    }
    for start in 0..=(bytes.len() - 40) {
        if !s.is_char_boundary(start) {
            continue;
        }
        if bytes[start..start + 40].iter().copied().all(is_hex) {
            return Some(&s[start..start + 40]);
        }
    }
    None
}

/// Resolve an infohash the way `parseXml` does: explicit `infohash` attr, then the `magneturl`
/// attr, then the GUID (as a magnet URI first, then as a bare hex run). Returns an empty string
/// when nothing resolves — an absent hash is normal for download-URL-only trackers.
pub fn resolve_info_hash(attr: Option<&str>, magnet_url: &str, guid: &str) -> String {
    let mut hash = normalize_info_hash(attr.unwrap_or(""));
    if hash.is_empty() && !magnet_url.is_empty() {
        if let Some(found) = find_btih(magnet_url) {
            hash = normalize_info_hash(found);
        }
    }
    if hash.is_empty() {
        if let Some(found) = find_btih(guid).or_else(|| find_bare_hex40(guid)) {
            hash = normalize_info_hash(found);
        }
    }
    hash
}

/// JS `parseInt(s, 10)` semantics for the numeric fields of a feed: leading whitespace is skipped,
/// leading digits are taken, trailing junk is ignored (`"2 GB"` → 2), and anything with no leading
/// digits is `None` (JS `NaN`, which the old app then folds to 0).
///
/// Divergence from TS, deliberate: a leading `-` yields `None` here rather than a negative number.
/// Sizes and peer counts are unsigned everywhere downstream and no real feed emits negatives.
pub fn js_parse_int(s: &str) -> Option<u64> {
    let t = s.trim_start();
    let t = t.strip_prefix('+').unwrap_or(t);
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    // Overflow (a feed emitting a 30-digit "size") saturates rather than failing the whole item.
    Some(digits.parse::<u64>().unwrap_or(u64::MAX))
}

/// `js_parse_int` folded to 0, matching `isNaN(size) ? 0 : size` and `parseInt(...) || 0`.
pub fn js_parse_int_or_zero(s: &str) -> u64 {
    js_parse_int(s).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowercases_uppercase_hex() {
        let up = "A".repeat(40);
        assert_eq!(normalize_info_hash(&up), "a".repeat(40));
    }

    #[test]
    fn trims_before_normalising() {
        let h = format!("  {}  ", "B".repeat(40));
        assert_eq!(normalize_info_hash(&h), "b".repeat(40));
    }

    #[test]
    fn decodes_base32_to_hex() {
        // 32 'A's is 160 zero bits.
        assert_eq!(normalize_info_hash(&"A".repeat(32)), "0".repeat(40));
        // Round-trip a known pair: Base32 "MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U" is hex
        // "616263646566676869 6a6b6c6d6e6f70717273747576777879" without spaces.
        assert_eq!(
            normalize_info_hash("MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U"),
            "6162636465666768696a6b6c6d6e6f7071727374"
        );
    }

    #[test]
    fn passes_through_anything_that_is_not_a_hash() {
        assert_eq!(normalize_info_hash("Not A Hash"), "not a hash");
        assert_eq!(normalize_info_hash(""), "");
    }

    #[test]
    fn finds_hex_hash_in_magnet() {
        let magnet = format!("magnet:?xt=urn:btih:{}&dn=Some.Release", "C".repeat(40));
        assert_eq!(find_btih(&magnet), Some("C".repeat(40).as_str()));
    }

    #[test]
    fn finds_base32_hash_in_magnet() {
        let magnet = "magnet:?xt=urn:btih:MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U&tr=udp://x";
        assert_eq!(find_btih(magnet), Some("MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U"));
    }

    #[test]
    fn finds_bare_hex_in_guid_url() {
        let guid = format!("https://tracker.example/torrent/{}/dl", "d".repeat(40));
        assert_eq!(find_bare_hex40(&guid), Some("d".repeat(40).as_str()));
        assert_eq!(find_bare_hex40("https://tracker.example/12345"), None);
    }

    #[test]
    fn resolution_order_prefers_the_explicit_attribute() {
        let attr = "E".repeat(40);
        let magnet = format!("magnet:?xt=urn:btih:{}", "f".repeat(40));
        assert_eq!(
            resolve_info_hash(Some(&attr), &magnet, ""),
            "e".repeat(40).as_str()
        );
    }

    #[test]
    fn resolution_falls_back_to_magnet_then_guid() {
        let magnet = format!("magnet:?xt=urn:btih:{}", "1".repeat(40));
        assert_eq!(resolve_info_hash(None, &magnet, ""), "1".repeat(40));

        let guid = format!("https://x/{}", "2".repeat(40));
        assert_eq!(resolve_info_hash(Some(""), "", &guid), "2".repeat(40));

        assert_eq!(resolve_info_hash(None, "", "https://x/nothing"), "");
    }

    #[test]
    fn js_parse_int_matches_javascript() {
        assert_eq!(js_parse_int("2147483648"), Some(2_147_483_648));
        assert_eq!(js_parse_int("2 GB"), Some(2));
        assert_eq!(js_parse_int("  42abc"), Some(42));
        assert_eq!(js_parse_int("abc"), None);
        assert_eq!(js_parse_int(""), None);
        assert_eq!(js_parse_int_or_zero("abc"), 0);
    }
}
