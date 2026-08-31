//! Where an admin session is allowed to come from.
//!
//! The app is reachable from the public internet, so a password is otherwise the only thing
//! between the internet and full control of the media stack. Admin access is additionally gated
//! on the source address: the tailnet, a private LAN, or the box itself. A stolen admin password
//! is useless from outside, because the attacker also has to be on a network they cannot reach.
//!
//! This is a perimeter, not an identity check — any device on the tailnet passes. Non-admin
//! accounts are unaffected and work from anywhere.
//!
//! The ranges are the standard private ones rather than this deployment's own subnet. A client
//! can only present a private source address if it is already inside the perimeter, so narrowing
//! them further buys nothing and would put the site's topology in the repo.

const DEFAULT_CIDRS: &[&str] = &[
    "100.64.0.0/10",  // Tailscale / CGNAT — the tailnet
    "10.0.0.0/8",     // private LAN
    "172.16.0.0/12",  // private, and the Docker bridge networks: a browser on the server itself
    "192.168.0.0/16", // private LAN
    "127.0.0.0/8",    // loopback
];

/// An IPv4 network. Parsed once at construction so a per-request check is arithmetic only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cidr {
    network: u32,
    mask: u32,
}

impl Cidr {
    fn parse(spec: &str) -> Option<Self> {
        let (addr, bits) = match spec.split_once('/') {
            Some((addr, bits)) => (addr, bits.parse::<u32>().ok()?),
            // A bare address is a single host.
            None => (spec, 32),
        };
        if bits > 32 {
            return None;
        }
        let network = to_u32(addr)?;
        // `u32 << 32` is undefined in Rust as well as in C, so /0 is spelled out rather than
        // computed. It is the documented way to disable the restriction entirely.
        let mask = if bits == 0 {
            0
        } else {
            u32::MAX << (32 - bits)
        };
        Some(Self {
            network: network & mask,
            mask,
        })
    }

    fn contains(&self, ip: u32) -> bool {
        ip & self.mask == self.network
    }
}

/// Dotted-quad to `u32`. `None` for anything that is not a plain IPv4 literal.
fn to_u32(ip: &str) -> Option<u32> {
    // Some proxies hand up IPv4-mapped IPv6 (`::ffff:10.0.0.1`); unwrap rather than reject.
    let unmapped = ip.strip_prefix("::ffff:").unwrap_or(ip);
    let mut octets = [0u8; 4];
    let mut seen = 0;
    for (slot, part) in octets.iter_mut().zip(unmapped.split('.')) {
        // Explicitly reject anything non-numeric: `parse` already would, but leading `+`,
        // whitespace and empty strings are the cases worth being deliberate about.
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
        seen += 1;
    }
    if seen != 4 || unmapped.split('.').count() != 4 {
        return None;
    }
    Some(u32::from_be_bytes(octets))
}

/// The allowlist, resolved once.
#[derive(Debug, Clone)]
pub struct AdminNetwork {
    cidrs: Vec<Cidr>,
}

impl Default for AdminNetwork {
    fn default() -> Self {
        Self::from_specs(DEFAULT_CIDRS.iter().copied())
    }
}

impl AdminNetwork {
    /// Build from CIDR strings, dropping any that do not parse.
    pub fn from_specs<'a>(specs: impl IntoIterator<Item = &'a str>) -> Self {
        let cidrs = specs
            .into_iter()
            .filter_map(|spec| {
                let parsed = Cidr::parse(spec.trim());
                if parsed.is_none() {
                    tracing::warn!(spec, "ignoring unparseable admin CIDR");
                }
                parsed
            })
            .collect();
        Self { cidrs }
    }

    /// `ADMIN_ALLOWED_CIDRS` (comma-separated), falling back to the private defaults.
    ///
    /// An override that parses to nothing usable falls back rather than locking every admin out,
    /// which matches the reference and fails in the direction that leaves the box reachable.
    pub fn from_env() -> Self {
        let raw = match std::env::var("ADMIN_ALLOWED_CIDRS") {
            Ok(raw) => raw,
            Err(_) => return Self::default(),
        };
        let parsed = Self::from_specs(raw.split(',').filter(|s| !s.trim().is_empty()));
        if parsed.cidrs.is_empty() {
            tracing::warn!("ADMIN_ALLOWED_CIDRS named no usable range; using the defaults");
            return Self::default();
        }
        parsed
    }

    /// Whether `ip` may hold an admin session.
    ///
    /// IPv6 loopback passes; any other IPv6 address is refused, because the allowlist is
    /// expressed in IPv4 and silently admitting what cannot be evaluated would defeat the point.
    pub fn allows(&self, ip: &str) -> bool {
        let trimmed = ip.trim();
        if trimmed == "::1" {
            return true;
        }
        match to_u32(trimmed) {
            Some(addr) => self.cidrs.iter().any(|cidr| cidr.contains(addr)),
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_ranges_admit_tailnet_lan_and_loopback() {
        let net = AdminNetwork::default();
        for ip in [
            "100.123.56.86",
            "10.10.10.10",
            "172.20.0.4",
            "192.168.0.50",
            "127.0.0.1",
        ] {
            assert!(net.allows(ip), "{ip} should be allowed");
        }
    }

    #[test]
    fn a_public_address_is_refused() {
        let net = AdminNetwork::default();
        for ip in ["203.0.113.9", "8.8.8.8", "172.32.0.1", "100.128.0.1"] {
            assert!(!net.allows(ip), "{ip} should be refused");
        }
    }

    #[test]
    fn the_cgnat_range_stops_where_it_should() {
        // 100.64.0.0/10 covers 100.64.x through 100.127.x and no further.
        let net = AdminNetwork::default();
        assert!(net.allows("100.64.0.0"));
        assert!(net.allows("100.127.255.255"));
        assert!(!net.allows("100.63.255.255"));
        assert!(!net.allows("100.128.0.0"));
    }

    #[test]
    fn ipv6_loopback_passes_and_other_ipv6_does_not() {
        let net = AdminNetwork::default();
        assert!(net.allows("::1"));
        assert!(!net.allows("2001:db8::1"));
        assert!(!net.allows("fe80::1"));
    }

    #[test]
    fn ipv4_mapped_ipv6_is_unwrapped() {
        let net = AdminNetwork::default();
        assert!(net.allows("::ffff:10.0.0.1"));
        assert!(!net.allows("::ffff:8.8.8.8"));
    }

    #[test]
    fn a_zero_length_prefix_admits_everything() {
        let net = AdminNetwork::from_specs(["0.0.0.0/0"]);
        assert!(net.allows("8.8.8.8"));
        assert!(net.allows("203.0.113.9"));
    }

    #[test]
    fn malformed_input_is_refused_rather_than_admitted() {
        let net = AdminNetwork::default();
        for ip in [
            "",
            "  ",
            "10.0.0",
            "10.0.0.1.2",
            "10.0.0.256",
            "ten.0.0.1",
            "10.0.0.+1",
        ] {
            assert!(!net.allows(ip), "{ip:?} should be refused");
        }
    }

    #[test]
    fn unparseable_ranges_are_dropped_not_treated_as_wildcards() {
        let net = AdminNetwork::from_specs(["not-a-cidr", "10.0.0.0/8", "10.0.0.0/33"]);
        assert!(net.allows("10.1.2.3"));
        assert!(!net.allows("8.8.8.8"));
    }

    #[test]
    fn a_bare_address_is_a_single_host() {
        let net = AdminNetwork::from_specs(["10.0.0.5"]);
        assert!(net.allows("10.0.0.5"));
        assert!(!net.allows("10.0.0.6"));
    }

    #[test]
    fn a_range_with_host_bits_set_still_matches_its_network() {
        // 10.1.2.3/8 describes 10.0.0.0/8; the host bits are noise.
        let net = AdminNetwork::from_specs(["10.1.2.3/8"]);
        assert!(net.allows("10.9.9.9"));
    }
}
