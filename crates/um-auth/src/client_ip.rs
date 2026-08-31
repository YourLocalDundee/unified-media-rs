//! Which address in `X-Forwarded-For` is actually the client's.
//!
//! The naive answer — the leftmost entry — is exactly the part a client controls. An attacker
//! sending a fresh `X-Forwarded-For: <random>` on every request gets a fresh rate-limit bucket
//! each time, which silently nullifies every limit keyed on IP.
//!
//! Each proxy in the chain *appends* the address of its immediate peer, so what arrives is
//!
//! ```text
//! <client-forged...>, <real-client>, <inner-proxy>
//! ```
//!
//! and the real client is the entry the outermost trusted proxy added: the Nth from the right,
//! where N is the number of trusted proxies. Everything to the left of that position is
//! client-supplied, and no amount of prepending can reach it.
//!
//! Setting N too low re-opens the spoof, because the position starts landing on entries the
//! client wrote. Too high collapses every client onto a single inter-proxy address and puts them
//! all in one bucket. It has to match the number of appending hops actually in front of the app.

use axum::http::HeaderMap;

/// What the reference deployment runs behind.
const DEFAULT_TRUSTED_PROXY_COUNT: usize = 2;

/// Loopback, used when no forwarding header is present at all — a direct connection in
/// development, typically.
const FALLBACK: &str = "127.0.0.1";

#[derive(Debug, Clone, Copy)]
pub struct ProxyConfig {
    /// Appending hops in front of the app. Never zero: at zero the "trusted" position is the
    /// rightmost entry, which is the inner proxy rather than the client.
    pub trusted_proxy_count: usize,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            trusted_proxy_count: DEFAULT_TRUSTED_PROXY_COUNT,
        }
    }
}

impl ProxyConfig {
    /// `TRUSTED_PROXY_COUNT`, falling back to the default when unset, unparseable, or below 1.
    pub fn from_env() -> Self {
        let count = std::env::var("TRUSTED_PROXY_COUNT")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .filter(|n| *n >= 1)
            .unwrap_or(DEFAULT_TRUSTED_PROXY_COUNT);
        Self {
            trusted_proxy_count: count,
        }
    }
}

/// The client address to attribute this request to.
pub fn client_ip(headers: &HeaderMap, config: &ProxyConfig) -> String {
    if let Some(chain) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        let parts: Vec<&str> = chain
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !parts.is_empty() {
            // Saturating rather than wrapping: a chain shorter than the configured hop count
            // means the edge is not what we think it is (or there is no edge, in development).
            // Falling back to the leftmost present entry is the same choice the reference makes
            // — it is untrusted, but it is the only thing there.
            let index = parts.len().saturating_sub(config.trusted_proxy_count);
            return parts[index].to_string();
        }
    }
    headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(FALLBACK)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (k, v) in pairs {
            map.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        map
    }

    fn two_proxies() -> ProxyConfig {
        ProxyConfig {
            trusted_proxy_count: 2,
        }
    }

    #[test]
    fn the_client_is_the_nth_entry_from_the_right() {
        let h = headers(&[("x-forwarded-for", "203.0.113.9, 198.51.100.4, 10.0.0.1")]);
        assert_eq!(client_ip(&h, &two_proxies()), "198.51.100.4");
    }

    #[test]
    fn prepended_entries_cannot_reach_the_trusted_position() {
        // However much an attacker prepends, the answer stays len-2.
        let h = headers(&[(
            "x-forwarded-for",
            "1.1.1.1, 2.2.2.2, 3.3.3.3, 203.0.113.9, 10.0.0.1",
        )]);
        assert_eq!(client_ip(&h, &two_proxies()), "203.0.113.9");
    }

    #[test]
    fn a_short_chain_falls_back_to_the_leftmost_entry() {
        let h = headers(&[("x-forwarded-for", "203.0.113.9")]);
        assert_eq!(client_ip(&h, &two_proxies()), "203.0.113.9");
    }

    #[test]
    fn whitespace_and_empty_entries_are_ignored() {
        let h = headers(&[(
            "x-forwarded-for",
            " 203.0.113.9 , , 198.51.100.4 , 10.0.0.1",
        )]);
        assert_eq!(client_ip(&h, &two_proxies()), "198.51.100.4");
    }

    #[test]
    fn x_real_ip_is_used_when_there_is_no_chain() {
        let h = headers(&[("x-real-ip", " 203.0.113.9 ")]);
        assert_eq!(client_ip(&h, &two_proxies()), "203.0.113.9");
    }

    #[test]
    fn an_empty_chain_header_does_not_win_over_x_real_ip() {
        let h = headers(&[("x-forwarded-for", " , "), ("x-real-ip", "203.0.113.9")]);
        assert_eq!(client_ip(&h, &two_proxies()), "203.0.113.9");
    }

    #[test]
    fn nothing_at_all_is_loopback() {
        assert_eq!(client_ip(&HeaderMap::new(), &two_proxies()), "127.0.0.1");
    }

    #[test]
    fn one_trusted_proxy_reads_the_rightmost_entry() {
        let h = headers(&[("x-forwarded-for", "203.0.113.9, 198.51.100.4")]);
        let config = ProxyConfig {
            trusted_proxy_count: 1,
        };
        assert_eq!(client_ip(&h, &config), "198.51.100.4");
    }
}
