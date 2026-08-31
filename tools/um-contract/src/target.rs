//! One base URL under test, plus the sessions held against it.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE, COOKIE, ORIGIN};
use reqwest::redirect::Policy;
use serde_json::Value;
use url::Url;

use crate::manifest::{AuthLevel, Body, Case};

/// Credentials for one auth level, always read from the environment.
#[derive(Debug, Clone)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

/// How a target authenticates.
///
/// The TS app and the future `um-api` use the SQLite cookie session. A single Rust service behind
/// the internal network (um-indexer today) has no auth of its own, and a two-target run has to be
/// able to say so instead of pretending a 307 is a payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthMode {
    #[default]
    Cookie,
    None,
}

#[derive(Debug, Clone, Default)]
pub struct Sessions {
    pub user: Option<String>,
    pub admin: Option<String>,
}

impl Sessions {
    pub fn cookie(&self, level: AuthLevel) -> Option<&str> {
        match level {
            AuthLevel::Anonymous => None,
            AuthLevel::User => self.user.as_deref(),
            AuthLevel::Admin => self.admin.as_deref(),
        }
    }
}

pub struct Target {
    /// Label used in output: `A`, `B`, `ts`, `rust`, …
    pub name: String,
    pub base_url: Url,
    pub origin: String,
    pub client: reqwest::Client,
    pub sessions: Sessions,
    pub user_creds: Option<Credentials>,
    pub admin_creds: Option<Credentials>,
    pub auth_mode: AuthMode,
    /// Prefix rewrites applied to every case path for this target, longest prefix first. The
    /// strangler fig moves routes without keeping their URLs: `/api/torznab/search` on the TS app
    /// is `/search` on um-indexer, and the same case has to reach both.
    pub path_rewrites: Vec<(String, String)>,
}

impl Target {
    pub fn new(
        name: impl Into<String>,
        base_url: &str,
        origin_override: Option<String>,
        insecure_tls: bool,
    ) -> Result<Target> {
        let base_url =
            Url::parse(base_url).with_context(|| format!("bad base url `{base_url}`"))?;
        let origin = origin_override.unwrap_or_else(|| origin_of(&base_url));
        // Redirects are never followed: the app answers unauthenticated API calls with a 307 to
        // /login (proxy.ts + requireAuth), and that redirect *is* the contract. Following it would
        // turn a documented 307 into an HTML 200.
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .danger_accept_invalid_certs(insecure_tls)
            .user_agent("um-contract/0.1")
            .build()
            .context("building HTTP client")?;
        Ok(Target {
            name: name.into(),
            base_url,
            origin,
            client,
            sessions: Sessions::default(),
            user_creds: None,
            admin_creds: None,
            auth_mode: AuthMode::Cookie,
            path_rewrites: Vec::new(),
        })
    }

    pub fn host(&self) -> &str {
        self.base_url.host_str().unwrap_or("")
    }

    /// Apply the longest matching prefix rewrite. `/api/torznab=` maps `/api/torznab/search` to
    /// `/search`; a rewrite that empties the path yields `/`.
    pub fn rewrite_path(&self, path: &str) -> String {
        let best = self
            .path_rewrites
            .iter()
            .filter(|(from, _)| path.starts_with(from.as_str()))
            .max_by_key(|(from, _)| from.len());
        match best {
            Some((from, to)) => {
                let out = format!("{to}{}", &path[from.len()..]);
                if out.is_empty() {
                    "/".to_string()
                } else {
                    out
                }
            }
            None => path.to_string(),
        }
    }

    pub fn url_for(&self, path: &str, query: &BTreeMap<String, String>) -> Result<Url> {
        let path = self.rewrite_path(path);
        // Carry the base URL's own path through explicitly. `Url::join` follows RFC 3986,
        // where an absolute path replaces the base's path rather than extending it, so a
        // base of `http://host/unified` would drop `/unified` and send every case one level
        // too high. The reference app runs under exactly that prefix (`basePath` in
        // next.config.ts), where the failure looks like a dead host rather than a mis-aimed
        // harness.
        let prefix = self.base_url.path().trim_end_matches('/');
        let path = format!("{prefix}{path}");
        let mut url = self
            .base_url
            .join(&path)
            .with_context(|| format!("joining path `{path}` onto base"))?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }
        Ok(url)
    }

    /// Execute one case. Returns the captured response; transport errors are `Err`.
    pub async fn execute(
        &self,
        case: &Case,
        extra_headers: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> Result<Captured> {
        let url = self.url_for(&case.path, &case.query)?;
        let method = reqwest::Method::from_bytes(case.method.to_ascii_uppercase().as_bytes())
            .with_context(|| format!("bad method `{}`", case.method))?;
        let mut req = self.client.request(method, url).timeout(timeout);

        let mut headers = HeaderMap::new();
        for (k, v) in extra_headers.iter().chain(case.headers.iter()) {
            let name = HeaderName::from_bytes(k.as_bytes())
                .with_context(|| format!("bad header name `{k}`"))?;
            let value =
                HeaderValue::from_str(v).with_context(|| format!("bad header value for `{k}`"))?;
            headers.insert(name, value);
        }
        if case.sends_origin() {
            let origin = case.origin.clone().unwrap_or_else(|| self.origin.clone());
            headers.insert(ORIGIN, HeaderValue::from_str(&origin)?);
        }
        if self.auth_mode == AuthMode::Cookie {
            if let Some(cookie) = self.sessions.cookie(case.auth) {
                headers.insert(COOKIE, HeaderValue::from_str(cookie)?);
            }
        }

        match &case.body {
            Some(Body::Json(value)) => {
                headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                req = req.body(serde_json::to_vec(value)?);
            }
            Some(Body::Form(map)) => {
                headers.insert(
                    CONTENT_TYPE,
                    HeaderValue::from_static("application/x-www-form-urlencoded"),
                );
                let encoded = serde_urlencode(map);
                req = req.body(encoded);
            }
            Some(Body::Text(text)) => {
                headers
                    .entry(CONTENT_TYPE)
                    .or_insert(HeaderValue::from_static("text/plain"));
                req = req.body(text.clone());
            }
            None => {}
        }

        let started = Instant::now();
        let res = req.headers(headers).send().await?;
        let status = res.status().as_u16();
        let content_type = res
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let location = res
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let set_cookie: Vec<String> = res
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .map(|s| s.to_string())
            .collect();
        let text = res.text().await.unwrap_or_default();
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let json = serde_json::from_str::<Value>(&text).ok();

        Ok(Captured {
            status,
            content_type,
            location,
            set_cookie,
            text,
            json,
            elapsed_ms,
        })
    }
}

/// A response, decoded once and reused by every assertion and by the differ.
#[derive(Debug, Clone)]
pub struct Captured {
    pub status: u16,
    pub content_type: String,
    pub location: Option<String>,
    pub set_cookie: Vec<String>,
    pub text: String,
    pub json: Option<Value>,
    pub elapsed_ms: u64,
}

impl Captured {
    /// `Location` reduced to path + query, so an absolute and a relative redirect to the same
    /// place compare equal.
    pub fn location_path(&self) -> Option<String> {
        let raw = self.location.as_ref()?;
        if let Ok(url) = Url::parse(raw) {
            let mut out = url.path().to_string();
            if let Some(q) = url.query() {
                out.push('?');
                out.push_str(q);
            }
            Some(out)
        } else {
            Some(raw.clone())
        }
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.set_cookie
            .iter()
            .find(|c| c.split('=').next().map(str::trim) == Some(name))
            .map(|s| s.as_str())
    }
}

pub fn origin_of(url: &Url) -> String {
    let mut origin = format!("{}://{}", url.scheme(), url.host_str().unwrap_or(""));
    if let Some(port) = url.port() {
        origin.push_str(&format!(":{port}"));
    }
    origin
}

fn serde_urlencode(map: &BTreeMap<String, String>) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in map {
        serializer.append_pair(k, v);
    }
    serializer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_includes_non_default_port() {
        let url = Url::parse("http://localhost:3001/").unwrap();
        assert_eq!(origin_of(&url), "http://localhost:3001");
        let url = Url::parse("https://media.example.dev/").unwrap();
        assert_eq!(origin_of(&url), "https://media.example.dev");
    }

    #[test]
    fn location_reduces_to_path_and_query() {
        let mut cap = Captured {
            status: 307,
            content_type: String::new(),
            location: Some("http://localhost:3001/login?from=%2Fapi%2Frequests".into()),
            set_cookie: vec![],
            text: String::new(),
            json: None,
            elapsed_ms: 0,
        };
        assert_eq!(
            cap.location_path().as_deref(),
            Some("/login?from=%2Fapi%2Frequests")
        );
        cap.location = Some("/login?from=%2Fapi%2Frequests".into());
        assert_eq!(
            cap.location_path().as_deref(),
            Some("/login?from=%2Fapi%2Frequests")
        );
    }

    #[test]
    fn a_base_url_path_prefixes_every_case_path() {
        // `basePath: '/unified'` in the reference deployment.
        let target = Target::new("A", "http://localhost:3001/unified", None, false).unwrap();
        let url = target
            .url_for("/api/media/items", &BTreeMap::new())
            .unwrap();
        assert_eq!(
            url.as_str(),
            "http://localhost:3001/unified/api/media/items"
        );
    }

    #[test]
    fn a_base_url_without_a_path_is_unchanged() {
        for base in ["http://localhost:3001", "http://localhost:3001/"] {
            let target = Target::new("A", base, None, false).unwrap();
            let url = target.url_for("/api/health", &BTreeMap::new()).unwrap();
            assert_eq!(
                url.as_str(),
                "http://localhost:3001/api/health",
                "base {base}"
            );
        }
    }

    #[test]
    fn query_is_appended_to_path() {
        let target = Target::new("A", "http://localhost:3001", None, false).unwrap();
        let mut q = BTreeMap::new();
        q.insert("q".to_string(), "the matrix".to_string());
        let url = target.url_for("/api/search", &q).unwrap();
        assert_eq!(
            url.as_str(),
            "http://localhost:3001/api/search?q=the+matrix"
        );
    }

    #[test]
    fn longest_prefix_rewrite_wins() {
        let mut target = Target::new("rust", "http://localhost:8081", None, false).unwrap();
        target.path_rewrites = vec![
            ("/api".to_string(), "".to_string()),
            ("/api/torznab".to_string(), "".to_string()),
        ];
        assert_eq!(target.rewrite_path("/api/torznab/search"), "/search");
        assert_eq!(target.rewrite_path("/api/health"), "/health");
        assert_eq!(target.rewrite_path("/health"), "/health");
        assert_eq!(target.rewrite_path("/api"), "/");
    }

    #[test]
    fn rewrite_reaches_the_url() {
        let mut target = Target::new("rust", "http://localhost:8081", None, false).unwrap();
        target.path_rewrites = vec![("/api/torznab".to_string(), "".to_string())];
        let url = target
            .url_for("/api/torznab/search", &BTreeMap::new())
            .unwrap();
        assert_eq!(url.as_str(), "http://localhost:8081/search");
    }

    #[test]
    fn cookie_lookup_matches_on_name() {
        let cap = Captured {
            status: 200,
            content_type: String::new(),
            location: None,
            set_cookie: vec!["unified-session=abc; Path=/; HttpOnly; SameSite=Lax".into()],
            text: String::new(),
            json: None,
            elapsed_ms: 0,
        };
        assert!(cap.cookie("unified-session").is_some());
        assert!(cap.cookie("other").is_none());
    }
}
