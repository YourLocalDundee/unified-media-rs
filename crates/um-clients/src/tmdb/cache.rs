//! TMDB answers kept in memory, so opening the same page again does not ask TMDB again.
//!
//! The old app got this from Next's `fetch(…, { next: { revalidate } })`, with the same times. One
//! difference: Next hands out an expired answer once more while it fetches a new one, and here an
//! expired answer is simply gone.

use std::collections::HashMap;
use std::time::Duration;

use tokio::time::Instant;

/// How long most answers are kept: titles, seasons, genres, collections.
pub(super) const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// Trending and discover, which move through the day.
pub(super) const HOUR: Duration = Duration::from_secs(60 * 60);
/// Searches typed by a person.
pub(super) const FIVE_MINUTES: Duration = Duration::from_secs(5 * 60);

/// The most the kept answers may add up to, keys included. A title's page is a few hundred
/// kilobytes at the largest and a list page about fifteen.
const MAX_BYTES: usize = 32 * 1024 * 1024;
/// The most answers kept, for the many small ones that would take long to reach [`MAX_BYTES`].
const MAX_ENTRIES: usize = 4096;

struct Entry {
    body: String,
    stored: Instant,
    expires: Instant,
}

/// Response bodies by request path. The path carries no token: that travels in a header.
pub(super) struct ResponseCache {
    entries: HashMap<String, Entry>,
    bytes: usize,
    max_bytes: usize,
    max_entries: usize,
}

impl ResponseCache {
    pub(super) fn new() -> Self {
        Self::bounded(MAX_BYTES, MAX_ENTRIES)
    }

    fn bounded(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
            max_bytes,
            max_entries,
        }
    }

    pub(super) fn get(&self, path: &str, now: Instant) -> Option<&str> {
        self.entries
            .get(path)
            .filter(|entry| now < entry.expires)
            .map(|entry| entry.body.as_str())
    }

    /// Keep a body for `keep`, dropping expired answers and then the oldest to make room.
    pub(super) fn insert(&mut self, path: &str, body: String, keep: Duration, now: Instant) {
        self.remove(path);
        let size = path.len() + body.len();
        if size > self.max_bytes {
            return;
        }
        if !self.has_room(size) {
            let expired: Vec<String> = self
                .entries
                .iter()
                .filter(|(_, entry)| entry.expires <= now)
                .map(|(path, _)| path.clone())
                .collect();
            for path in expired {
                self.remove(&path);
            }
        }
        while !self.has_room(size) {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.stored)
                .map(|(path, _)| path.clone());
            let Some(oldest) = oldest else { break };
            self.remove(&oldest);
        }
        self.bytes += size;
        self.entries.insert(
            path.to_string(),
            Entry {
                body,
                stored: now,
                expires: now + keep,
            },
        );
    }

    fn has_room(&self, size: usize) -> bool {
        self.entries.len() < self.max_entries && self.bytes + size <= self.max_bytes
    }

    fn remove(&mut self, path: &str) {
        if let Some(entry) = self.entries.remove(path) {
            self.bytes -= path.len() + entry.body.len();
        }
    }

    #[cfg(test)]
    pub(super) fn kept_for(&self, path: &str) -> Option<Duration> {
        self.entries
            .get(path)
            .map(|entry| entry.expires - entry.stored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_gone_once_its_time_is_up() {
        let mut cache = ResponseCache::new();
        let start = Instant::now();
        cache.insert("/a", "body".into(), HOUR, start);
        let last = start + HOUR - Duration::from_secs(1);
        assert_eq!(cache.get("/a", last), Some("body"));
        assert_eq!(cache.get("/a", start + HOUR), None);
        assert_eq!(cache.get("/b", start), None);
    }

    #[test]
    fn the_oldest_answers_make_room_for_new_ones() {
        // Each entry below is two bytes of path and eight of body.
        let mut cache = ResponseCache::bounded(30, 100);
        let start = Instant::now();
        let at = |second| start + Duration::from_secs(second);
        for (second, path) in ["/a", "/b", "/c", "/d"].into_iter().enumerate() {
            cache.insert(path, "12345678".into(), DAY, at(second as u64));
        }
        assert_eq!(cache.get("/a", at(4)), None);
        assert!(["/b", "/c", "/d"]
            .iter()
            .all(|p| cache.get(p, at(4)).is_some()));
        assert_eq!(cache.bytes, 30);

        // Replacing one counts it once.
        cache.insert("/b", "1234".into(), DAY, at(5));
        assert_eq!((cache.entries.len(), cache.bytes), (3, 26));

        // One that could never fit is not worth emptying the cache for.
        cache.insert("/huge", "x".repeat(31), DAY, at(6));
        assert_eq!(cache.entries.len(), 3);
    }

    #[test]
    fn expired_answers_go_before_older_ones_still_good() {
        let mut cache = ResponseCache::bounded(1000, 2);
        let start = Instant::now();
        cache.insert("/title", "t".into(), DAY, start);
        cache.insert("/search", "s".into(), FIVE_MINUTES, start + HOUR);
        cache.insert("/new", "n".into(), DAY, start + HOUR + FIVE_MINUTES);
        let now = start + HOUR + FIVE_MINUTES;
        assert!(cache.get("/title", now).is_some());
        assert!(cache.get("/new", now).is_some());
        assert_eq!(cache.entries.len(), 2);
    }
}
