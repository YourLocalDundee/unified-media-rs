//! Where an address is, for the audit trail: country and city, looked up on this machine.
//!
//! Read from an MMDB file (`GEOIP_DB_PATH`, default `/geoip/dbip-city-lite.mmdb`), so no visitor's
//! address leaves the box. The file is DB-IP City Lite, which is CC-BY-4.0 with credit to
//! <https://db-ip.com>; GeoLite2-City is the same format and works in its place.
//!
//! A missing or unreadable file, or an address it does not know, is `Unknown`. Nothing here can
//! fail an audit write.
//!
//! The reader covers what a city lookup needs of the format
//! (<https://maxmind.github.io/MaxMind-DB/>): a binary tree over address bits whose leaves point
//! at records in a data section. It reads the file in place rather than loading it, because the
//! file is about 125 MB and the service has 512 MB.

use std::fs::File;
use std::net::IpAddr;
use std::os::unix::fs::FileExt;
use std::path::Path;

/// A place, as the audit trail stores it. Both are empty when no address was involved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    pub country: String,
    pub city: String,
}

impl Place {
    fn new(country: &str, city: &str) -> Self {
        Self {
            country: country.to_owned(),
            city: city.to_owned(),
        }
    }
}

const DEFAULT_PATH: &str = "/geoip/dbip-city-lite.mmdb";

/// Looks addresses up. Without a file every public address is `Unknown`.
#[derive(Debug, Default)]
pub struct GeoLookup {
    db: Option<Mmdb>,
}

impl GeoLookup {
    /// Open `GEOIP_DB_PATH`. A file that cannot be used is logged once, here.
    pub fn from_env() -> Self {
        let path = std::env::var("GEOIP_DB_PATH")
            .ok()
            .filter(|path| !path.is_empty())
            .unwrap_or_else(|| DEFAULT_PATH.to_owned());
        let db = Mmdb::open(Path::new(&path));
        if db.is_none() {
            tracing::warn!(path, "no usable MMDB file; audit locations will be Unknown");
        }
        Self { db }
    }

    /// The country and city of an address. `None`, no address at all, is an empty place.
    pub fn place(&self, ip: Option<&str>) -> Place {
        let Some(ip) = ip.map(str::trim).filter(|ip| !ip.is_empty()) else {
            return Place::default();
        };
        // `::ffff:10.0.0.1`, as some proxies pass an IPv4 address on.
        let unmapped = ip.strip_prefix("::ffff:").unwrap_or(ip);
        let Ok(address) = unmapped.parse::<IpAddr>() else {
            return Place::new("Unknown", "");
        };
        if is_ours(address) {
            return Place::new("Local", "");
        }
        self.db
            .as_ref()
            .and_then(|db| db.place(address))
            .unwrap_or_else(|| Place::new("Unknown", ""))
    }
}

/// Addresses of this network rather than of the internet: private, loopback, link-local, the
/// tailnet (`100.64.0.0/10`) and `0.0.0.0/8`.
fn is_ours(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || a == 0
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

const METADATA_MARKER: &[u8] = b"\xab\xcd\xefMaxMind.com";
/// The metadata is within this much of the end of the file.
const METADATA_REACH: u64 = 128 * 1024;
/// Records nest a few levels; anything deeper is a damaged file.
const MAX_DEPTH: u32 = 16;

#[derive(Debug)]
struct Mmdb {
    file: File,
    nodes: u64,
    /// Bits per record, two records to a node: 24, 28 or 32.
    record_bits: u64,
    v6: bool,
    /// Where the data section starts in the file.
    data: u64,
}

/// A decoded value, as much of it as a lookup looks at.
#[derive(Debug, Clone, PartialEq)]
enum Item {
    Map(Vec<(String, Item)>),
    Text(String),
    Number(u64),
    /// A type or place in the record nothing here reads.
    Other,
}

impl Item {
    fn get(&self, path: &[&str]) -> Option<&Item> {
        path.iter().try_fold(self, |item, key| match item {
            Item::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        })
    }

    fn text(&self, path: &[&str]) -> Option<&str> {
        match self.get(path)? {
            Item::Text(text) => Some(text),
            _ => None,
        }
    }

    fn number(&self, path: &[&str]) -> Option<u64> {
        match self.get(path)? {
            Item::Number(number) => Some(*number),
            _ => None,
        }
    }
}

/// Reads values whose pointers count from `base`.
struct Decoder<'a> {
    file: &'a File,
    base: u64,
}

impl Decoder<'_> {
    /// `len` bytes at `at`, moving past them.
    fn take(&self, at: &mut u64, len: usize) -> Option<Vec<u8>> {
        let mut bytes = vec![0; len];
        self.file.read_exact_at(&mut bytes, *at).ok()?;
        *at += len as u64;
        Some(bytes)
    }

    fn number(&self, at: &mut u64, len: usize) -> Option<u64> {
        if len > 8 {
            return None;
        }
        Some(big_endian(&self.take(at, len)?))
    }

    fn item(&self, at: &mut u64, depth: u32) -> Option<Item> {
        if depth > MAX_DEPTH {
            return None;
        }
        let control = self.number(at, 1)? as u8;
        let mut kind = control >> 5;
        if kind == 1 {
            // A pointer to a value kept elsewhere: two size bits, then three high address bits.
            let size = usize::from(control >> 3 & 3);
            let low = self.number(at, size + 1)?;
            let high = u64::from(control & 7) << (8 * (size + 1));
            let target = match size {
                0 => high | low,
                1 => (high | low) + 2048,
                2 => (high | low) + 526_336,
                _ => low,
            };
            return self.item(&mut (self.base + target), depth + 1);
        }
        if kind == 0 {
            kind = (self.number(at, 1)? as u8).checked_add(7)?;
        }
        let size = match control & 31 {
            29 => 29 + self.number(at, 1)?,
            30 => 285 + self.number(at, 2)?,
            31 => 65_821 + self.number(at, 3)?,
            short => u64::from(short),
        } as usize;
        match kind {
            2 => String::from_utf8(self.take(at, size)?).ok().map(Item::Text),
            5 | 6 | 9 => self.number(at, size).map(Item::Number),
            7 => {
                let mut entries = Vec::new();
                for _ in 0..size {
                    let Item::Text(key) = self.item(at, depth + 1)? else {
                        return None;
                    };
                    entries.push((key, self.item(at, depth + 1)?));
                }
                Some(Item::Map(entries))
            }
            11 => {
                for _ in 0..size {
                    self.item(at, depth + 1)?;
                }
                Some(Item::Other)
            }
            // A boolean's size is its value; it has no bytes of its own.
            14 => Some(Item::Other),
            // Doubles, raw bytes, signed and 128-bit integers, floats.
            3 | 4 | 8 | 10 | 15 => {
                *at += size as u64;
                Some(Item::Other)
            }
            _ => None,
        }
    }
}

fn big_endian(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0, |number, byte| number << 8 | u64::from(*byte))
}

impl Mmdb {
    /// `None` when the file is missing or is not a database this can read.
    fn open(path: &Path) -> Option<Self> {
        let file = File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        let tail_at = len.saturating_sub(METADATA_REACH);
        let mut tail = vec![0; (len - tail_at) as usize];
        file.read_exact_at(&mut tail, tail_at).ok()?;
        let marker = tail
            .windows(METADATA_MARKER.len())
            .rposition(|window| window == METADATA_MARKER)?;
        let base = tail_at + (marker + METADATA_MARKER.len()) as u64;
        let about = Decoder { file: &file, base }.item(&mut base.clone(), 0)?;

        let nodes = about.number(&["node_count"])?;
        let record_bits = about.number(&["record_size"])?;
        if !matches!(record_bits, 24 | 28 | 32) {
            return None;
        }
        let tree = nodes.checked_mul(record_bits / 4)?;
        Some(Self {
            nodes,
            record_bits,
            v6: about.number(&["ip_version"])? == 6,
            // Sixteen zero bytes separate the tree from the data.
            data: tree + 16,
            file,
        })
    }

    fn place(&self, address: IpAddr) -> Option<Place> {
        let record = self.record(address)?;
        let country = record
            .text(&["country", "names", "en"])
            .or_else(|| record.text(&["registered_country", "names", "en"]))
            .unwrap_or("Unknown");
        let city = record.text(&["city", "names", "en"]).unwrap_or("");
        Some(Place::new(country, city))
    }

    /// Walk the tree by the address's bits, then read the record it ends at.
    fn record(&self, address: IpAddr) -> Option<Item> {
        // An IPv4 address sits under 96 zero bits in a tree built for IPv6.
        let (bits, count) = match address {
            IpAddr::V4(v4) if self.v6 => (u128::from(v4.to_bits()), 128),
            IpAddr::V4(v4) => (u128::from(v4.to_bits()), 32),
            IpAddr::V6(v6) if self.v6 => (v6.to_bits(), 128),
            IpAddr::V6(_) => return None,
        };
        let mut node = 0;
        for bit in (0..count).rev() {
            node = self.child(node, bits >> bit & 1 == 1)?;
            if node == self.nodes {
                return None;
            }
            if node > self.nodes {
                let decoder = Decoder {
                    file: &self.file,
                    base: self.data,
                };
                // Counted from the start of the separator, sixteen bytes before the data.
                let mut at = self.data - 16 + (node - self.nodes);
                return decoder.item(&mut at, 0);
            }
        }
        None
    }

    /// The left or right half of a node.
    fn child(&self, node: u64, right: bool) -> Option<u64> {
        let width = (self.record_bits / 4) as usize;
        let mut bytes = [0; 8];
        self.file
            .read_exact_at(&mut bytes[..width], node * width as u64)
            .ok()?;
        Some(match (self.record_bits, right) {
            (24, false) => big_endian(&bytes[..3]),
            (24, true) => big_endian(&bytes[3..6]),
            // The middle byte carries the top four bits of each half.
            (28, false) => u64::from(bytes[3] >> 4) << 24 | big_endian(&bytes[..3]),
            (28, true) => u64::from(bytes[3] & 15) << 24 | big_endian(&bytes[4..7]),
            (_, false) => big_endian(&bytes[..4]),
            (_, true) => big_endian(&bytes[4..8]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Vec<u8> {
        assert!(value.len() < 29);
        let mut out = vec![2 << 5 | value.len() as u8];
        out.extend(value.as_bytes());
        out
    }

    fn map(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut out = vec![7 << 5 | entries.len() as u8];
        for (key, value) in entries {
            out.extend(text(key));
            out.extend(value);
        }
        out
    }

    fn number(value: u32) -> Vec<u8> {
        let mut out = vec![6 << 5 | 4];
        out.extend(value.to_be_bytes());
        out
    }

    fn names(name: &str) -> Vec<u8> {
        map(&[("names", map(&[("de", text("nein")), ("en", text(name))]))])
    }

    /// A database for IPv4 inside IPv6 whose tree leads `8.8.8.8/32` to the first record,
    /// `9.9.9.9/32` to the second, and everything else nowhere.
    fn database(record_bits: u32) -> Vec<u8> {
        // The first record says where it is through a pointer, as real files do for the names
        // they repeat; `location` puts types in the way that have to be stepped over.
        let shared = names("United States");
        let mut data = shared.clone();
        let mut double = vec![3 << 5 | 8];
        double.extend(37.4f64.to_be_bytes());
        // An array of one boolean, both extended types.
        let array = vec![1, 4, 1, 7];
        let first = data.len() as u32;
        data.extend(map(&[
            ("location", map(&[("lat", double), ("flags", array)])),
            ("city", names("Mountain View")),
            ("country", vec![1 << 5, 0]),
        ]));
        let second = data.len() as u32;
        data.extend(map(&[("registered_country", names("Switzerland"))]));

        let mut tree: Vec<[Option<u32>; 2]> = vec![[None; 2]];
        let mut leaves = Vec::new();
        for (address, at) in [([8, 8, 8, 8], first), ([9, 9, 9, 9], second)] {
            let bits = u128::from(u32::from_be_bytes(address));
            let mut node = 0;
            for bit in (0..128).rev() {
                let side = (bits >> bit & 1) as usize;
                if bit == 0 {
                    leaves.push((node, side, at));
                } else if let Some(next) = tree[node][side] {
                    node = next as usize;
                } else {
                    tree.push([None; 2]);
                    let next = tree.len() - 1;
                    tree[node][side] = Some(next as u32);
                    node = next;
                }
            }
        }
        let nodes = tree.len() as u32;
        for (node, side, at) in leaves {
            tree[node][side] = Some(nodes + 16 + at);
        }

        let mut out = Vec::new();
        for halves in &tree {
            let [left, right] = halves.map(|half| half.unwrap_or(nodes).to_be_bytes());
            match record_bits {
                24 => {
                    out.extend(&left[1..]);
                    out.extend(&right[1..]);
                }
                28 => {
                    out.extend(&left[1..]);
                    out.push(left[0] << 4 | right[0]);
                    out.extend(&right[1..]);
                }
                _ => {
                    out.extend(left);
                    out.extend(right);
                }
            }
        }
        out.extend([0; 16]);
        out.extend(data);
        out.extend(METADATA_MARKER);
        out.extend(map(&[
            ("node_count", number(nodes)),
            ("record_size", number(record_bits)),
            ("ip_version", number(6)),
        ]));
        out
    }

    fn lookup(name: &str, bytes: &[u8]) -> GeoLookup {
        let path = std::env::temp_dir().join(format!("um-geo-{}-{name}.mmdb", std::process::id()));
        std::fs::write(&path, bytes).expect("write the database");
        let db = Mmdb::open(&path);
        std::fs::remove_file(&path).expect("remove the database");
        GeoLookup { db }
    }

    #[test]
    fn an_address_is_found_in_each_tree_layout() {
        for record_bits in [24, 28, 32] {
            let geo = lookup(&record_bits.to_string(), &database(record_bits));
            assert!(geo.db.is_some(), "{record_bits}");
            assert_eq!(
                geo.place(Some("8.8.8.8")),
                Place::new("United States", "Mountain View")
            );
            assert_eq!(
                geo.place(Some("::ffff:8.8.8.8")),
                Place::new("United States", "Mountain View")
            );
            // No country of its own, so the registered one stands in, and no city is no city.
            assert_eq!(geo.place(Some("9.9.9.9")), Place::new("Switzerland", ""));
            assert_eq!(geo.place(Some("8.8.4.4")), Place::new("Unknown", ""));
            assert_eq!(geo.place(Some("2001:db8::1")), Place::new("Unknown", ""));
        }
    }

    #[test]
    fn our_own_addresses_are_local_with_or_without_a_database() {
        let geo = GeoLookup::default();
        for ip in [
            "10.0.0.5",
            "172.18.0.1",
            "192.168.1.9",
            "127.0.0.1",
            "169.254.3.3",
            "100.64.0.1",
            "100.127.255.255",
            "0.0.0.0",
            "::1",
            "::ffff:10.0.0.5",
        ] {
            assert_eq!(geo.place(Some(ip)), Place::new("Local", ""), "{ip}");
        }
        for ip in ["100.128.0.1", "172.32.0.1", "8.8.8.8", "not an address"] {
            assert_eq!(geo.place(Some(ip)), Place::new("Unknown", ""), "{ip}");
        }
        assert_eq!(geo.place(None), Place::default());
    }

    #[test]
    fn a_damaged_file_is_unknown_rather_than_a_panic() {
        assert!(lookup("empty", b"").db.is_none());
        assert!(lookup("junk", b"not a database at all").db.is_none());
        let whole = database(24);
        for cut in (0..whole.len()).step_by(97) {
            // The front torn off: the metadata still reads, the tree and records do not line up.
            lookup("torn", &whole[cut..]).place(Some("8.8.8.8"));
        }
    }

    /// Against a real file: `GEOIP_DB_PATH=... cargo test -p um-auth -- --ignored real_file`.
    #[test]
    #[ignore = "needs a real MMDB file in GEOIP_DB_PATH"]
    fn a_real_file_places_well_known_addresses() {
        // What DB-IP City Lite says of them; other files may word a name differently.
        let geo = GeoLookup::from_env();
        for (ip, country, city) in [
            ("8.8.8.8", "United States", "Mountain View"),
            ("1.1.1.1", "Australia", "Sydney"),
            ("128.101.101.101", "United States", "Minneapolis"),
            ("2001:4860:4860::8888", "Canada", "Montreal"),
        ] {
            assert_eq!(geo.place(Some(ip)), Place::new(country, city), "{ip}");
        }
    }
}
