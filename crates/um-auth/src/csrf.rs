//! Origin checking for state-changing requests.
//!
//! The app answers on more than one origin — the canonical HTTPS name, and the direct host:port
//! for LAN access when DNS is the thing that is broken — so the allowlist is a list, not a single
//! value.
//!
//! Two failure modes are worth naming because both have happened. Matching with a prefix rather
//! than an exact compare is bypassable with a suffix domain: `https://app.example.evil.com`
//! passes a `starts_with("https://app.example")` test. And getting the allowlist wrong fails
//! closed in a way that looks like a login bug rather than a configuration one — every mutating
//! request comes back 403 before authentication runs at all.
//!
//! `localhost` is deliberately not built in. Once the app is publicly reachable, a page served by
//! any dev server on the victim's own machine can send `http://localhost:3000` as a genuine
//! `Origin` and pass. Add it through the environment in a dev config, never in a deployed one.

use axum::http::HeaderMap;

/// Origins permitted to make state-changing requests.
#[derive(Debug, Clone, Default)]
pub struct AllowedOrigins {
    origins: Vec<String>,
}

impl AllowedOrigins {
    pub fn new<I, S>(origins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            origins: origins
                .into_iter()
                .map(|o| o.as_ref().trim().to_string())
                .filter(|o| !o.is_empty())
                .collect(),
        }
    }

    /// `NEXT_PUBLIC_APP_URL` plus `ADDITIONAL_ALLOWED_ORIGINS` (comma-separated).
    ///
    /// The names come from the reference so one deployment's environment configures both apps.
    pub fn from_env() -> Self {
        let primary = std::env::var("NEXT_PUBLIC_APP_URL").unwrap_or_default();
        let additional = std::env::var("ADDITIONAL_ALLOWED_ORIGINS").unwrap_or_default();
        let all = std::iter::once(primary).chain(additional.split(',').map(str::to_string));
        let parsed = Self::new(all);
        if parsed.origins.is_empty() {
            tracing::warn!(
                "no allowed origins configured; every cross-origin state-changing request will \
                 be refused with 403"
            );
        }
        parsed
    }

    /// Whether a request carrying these headers may change state.
    ///
    /// A request with no `Origin` is allowed. Browsers always send one on a cross-origin
    /// request, so its absence means same-origin or server-to-server, and refusing those would
    /// break every non-browser caller without closing anything.
    pub fn permits(&self, headers: &HeaderMap) -> bool {
        let origin = match headers.get(axum::http::header::ORIGIN) {
            Some(value) => value,
            None => return true,
        };
        match origin.to_str() {
            // Exact match only — never a prefix.
            Ok(origin) => self.origins.iter().any(|allowed| allowed == origin),
            // A non-ASCII Origin is not something a browser sends.
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::ORIGIN;

    fn with_origin(value: &str) -> HeaderMap {
        let mut map = HeaderMap::new();
        map.insert(ORIGIN, value.parse().unwrap());
        map
    }

    fn allowed() -> AllowedOrigins {
        AllowedOrigins::new(["https://app.example.dev"])
    }

    #[test]
    fn an_exact_match_is_permitted() {
        assert!(allowed().permits(&with_origin("https://app.example.dev")));
    }

    #[test]
    fn a_suffix_domain_is_refused() {
        // The bypass an exact compare exists to close.
        assert!(!allowed().permits(&with_origin("https://app.example.dev.evil.com")));
    }

    #[test]
    fn a_different_scheme_or_port_is_a_different_origin() {
        assert!(!allowed().permits(&with_origin("http://app.example.dev")));
        assert!(!allowed().permits(&with_origin("https://app.example.dev:8443")));
    }

    #[test]
    fn a_missing_origin_is_permitted() {
        assert!(allowed().permits(&HeaderMap::new()));
    }

    #[test]
    fn an_empty_allowlist_refuses_every_stated_origin() {
        let none = AllowedOrigins::new(Vec::<String>::new());
        assert!(!none.permits(&with_origin("https://app.example.dev")));
        // ...but still lets a request with no Origin through, which is what keeps
        // server-to-server callers working on a misconfigured deployment.
        assert!(none.permits(&HeaderMap::new()));
    }

    #[test]
    fn blank_entries_are_dropped_so_they_cannot_match_anything() {
        let list = AllowedOrigins::new(["", "  ", "https://app.example.dev"]);
        assert!(!list.permits(&with_origin("")));
        assert!(list.permits(&with_origin("https://app.example.dev")));
    }

    #[test]
    fn several_origins_are_all_honoured() {
        let list = AllowedOrigins::new(["https://app.example.dev", "http://10.0.0.5:3001"]);
        assert!(list.permits(&with_origin("https://app.example.dev")));
        assert!(list.permits(&with_origin("http://10.0.0.5:3001")));
        assert!(!list.permits(&with_origin("http://10.0.0.6:3001")));
    }
}
