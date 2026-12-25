//! Download links that stay on the server.
//!
//! An indexer's download link often carries the account's API key, and search results go to every
//! signed-in user. So a link leaves this service as a reference (`release:` and a number nobody can
//! guess) and is put back when the pick comes in again: the page sends what it was given.
//!
//! Magnet links are the same: a private tracker puts the account's passkey in the tracker address
//! inside one. The references are kept in memory, for a day: after that,
//! or after a restart, the pick is refused and the user searches again.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::response::Response;
use rand::RngCore;
use serde_json::Value;

const PREFIX: &str = "release:";
const KEPT_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// A search is a few hundred links, so this is a great many searches.
const MOST: usize = 50_000;

/// The fields that hold a link.
const LINKS: [&str; 2] = ["magnetUrl", "downloadUrl"];
/// The columns that hold releases as JSON text.
const TEXTS: [&str; 2] = ["candidates", "preferred_release"];

/// The reference is not one this process gave out, or it is too old.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expired;

impl Expired {
    pub fn response(self) -> Response {
        crate::routes::error(
            StatusCode::GONE,
            "This search result is too old. Search again and pick it once more.",
        )
    }
}

struct Kept {
    url: String,
    at: Instant,
}

pub struct Links {
    /// Makes a link's reference the same each time and impossible to work out from the link.
    secret: [u8; 32],
    kept: Mutex<HashMap<String, Kept>>,
}

impl Default for Links {
    fn default() -> Self {
        let mut secret = [0; 32];
        rand::rng().fill_bytes(&mut secret);
        Self {
            secret,
            kept: Mutex::default(),
        }
    }
}

impl Links {
    fn reference(&self, url: &str) -> String {
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        digest.update(&self.secret);
        digest.update(url.as_bytes());
        let id: String = digest.finish().as_ref()[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let now = Instant::now();
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.len() >= MOST && !kept.contains_key(&id) {
            kept.retain(|_, link| link.at.elapsed() < KEPT_FOR);
            if kept.len() >= MOST {
                // Still full: the older half goes.
                let mut ages: Vec<Instant> = kept.values().map(|link| link.at).collect();
                ages.sort_unstable();
                let middle = ages[ages.len() / 2];
                kept.retain(|_, link| link.at > middle);
            }
        }
        let reference = format!("{PREFIX}{id}");
        kept.insert(
            id,
            Kept {
                url: url.to_owned(),
                at: now,
            },
        );
        reference
    }

    /// The link behind a reference. Anything else comes back as it is.
    pub fn open_url(&self, text: &str) -> Result<String, Expired> {
        let Some(id) = text.trim().strip_prefix(PREFIX) else {
            return Ok(text.to_owned());
        };
        self.kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .filter(|link| link.at.elapsed() < KEPT_FOR)
            .map(|link| link.url.clone())
            .ok_or(Expired)
    }

    /// Replace every link in an answer, however deep, by its reference.
    pub fn seal(&self, value: &mut Value) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(|item| self.seal(item)),
            Value::Object(fields) => {
                for (key, field) in fields.iter_mut() {
                    match field {
                        Value::String(text) if LINKS.contains(&key.as_str()) => {
                            if !text.is_empty() && !text.starts_with(PREFIX) {
                                *text = self.reference(text);
                            }
                        }
                        Value::String(text) if TEXTS.contains(&key.as_str()) => {
                            if let Ok(mut inner) = serde_json::from_str::<Value>(text) {
                                self.seal(&mut inner);
                                *text = inner.to_string();
                            }
                        }
                        other => self.seal(other),
                    }
                }
            }
            _ => {}
        }
    }

    /// `value` as it may be sent to a browser.
    pub fn sealed(&self, value: impl serde::Serialize) -> Value {
        let mut value = serde_json::to_value(value).unwrap_or(Value::Null);
        self.seal(&mut value);
        value
    }

    /// Put the links back into what a browser sent.
    pub fn open(&self, value: &mut Value) -> Result<(), Expired> {
        match value {
            Value::Array(items) => items.iter_mut().try_for_each(|item| self.open(item)),
            Value::Object(fields) => fields.iter_mut().try_for_each(|(key, field)| match field {
                Value::String(text) if LINKS.contains(&key.as_str()) => {
                    *text = self.open_url(text)?;
                    Ok(())
                }
                other => self.open(other),
            }),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_link_leaves_as_a_reference_and_comes_back() {
        let links = Links::default();
        let url = "https://indexer.test/dl?apikey=sekrit&id=1";
        let release = json!({ "title": "A", "magnetUrl": "", "downloadUrl": url });
        let mut sent = json!({
            "results": [release],
            "candidates": json!([{ "result": release }]).to_string(),
        });
        links.seal(&mut sent);
        assert!(!sent.to_string().contains("sekrit"), "{sent}");
        assert_eq!(sent["results"][0]["magnetUrl"], "");

        // The same link gets the same reference, and sealing twice changes nothing.
        let mut again = sent.clone();
        links.seal(&mut again);
        assert_eq!(again, sent);

        let mut back = sent["results"][0].clone();
        assert_eq!(links.open(&mut back), Ok(()));
        assert_eq!(back, release);
    }

    #[test]
    fn a_magnet_is_sealed_too_and_a_made_up_reference_is_refused() {
        let links = Links::default();
        let url = "magnet:?xt=urn:btih:abc&tr=https%3A%2F%2Ftracker.test%2Fsekrit%2Fannounce";
        let mut magnet = json!({ "magnetUrl": url });
        links.seal(&mut magnet);
        assert!(!magnet.to_string().contains("sekrit"), "{magnet}");
        assert_eq!(links.open(&mut magnet), Ok(()));
        assert_eq!(magnet["magnetUrl"], url);
        assert_eq!(links.open_url("release:0123"), Err(Expired));
        // Another process, or this one after a restart.
        let theirs = Links::default().reference("https://x.test/1");
        assert_eq!(links.open_url(&theirs), Err(Expired));
    }
}
