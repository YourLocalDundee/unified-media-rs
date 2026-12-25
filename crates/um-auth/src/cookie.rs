//! Reading the session cookie off a request and writing it back.
//!
//! Hand-rolled rather than pulled from a cookie crate: what is needed here is one name, one
//! value, and a fixed set of attributes. The parsing side is the part worth being careful about,
//! because a request can carry several cookies and a lax split would happily read a value out of
//! the wrong one.

use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue};

/// The reference's cookie name. Shared so a session minted by either app is read by the other.
pub const SESSION_COOKIE: &str = "unified-session";

/// Read a named cookie's value from request headers.
///
/// Returns the first match. A request carrying the same cookie name twice is already ambiguous —
/// it happens when one was set on `/` and another on a sub-path — and the browser sends the more
/// specific one first, which is the one to prefer.
pub fn read(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.trim().to_string())
}

/// How the session cookie is written.
#[derive(Debug, Clone, Copy)]
pub struct CookieOptions {
    /// `Secure`. Off in development, where the app is served over plain HTTP and the browser
    /// would otherwise drop the cookie entirely.
    pub secure: bool,
    /// `Max-Age`, in seconds.
    pub max_age_secs: i64,
}

/// Build a `Set-Cookie` value carrying `value`.
///
/// `SameSite=Lax` rather than `Strict`: the session has to survive a user following a link into
/// the app from elsewhere — a password-reset mail, say — and `Strict` withholds the cookie on
/// exactly those navigations, which presents as being silently logged out.
pub fn set(name: &str, value: &str, options: CookieOptions) -> HeaderValue {
    let mut out = format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        options.max_age_secs
    );
    if options.secure {
        out.push_str("; Secure");
    }
    // The value is a generated id from a 62-character alphabet, so this cannot fail in practice;
    // an invalid header is still better dropped than panicked on.
    HeaderValue::from_str(&out).expect("session cookie is header-safe")
}

/// Build a `Set-Cookie` value that clears the cookie.
///
/// `Max-Age=0` with an empty value. The attributes have to match the ones it was set with or the
/// browser treats it as a different cookie and leaves the original in place.
pub fn clear(name: &str, options: CookieOptions) -> HeaderValue {
    set(
        name,
        "",
        CookieOptions {
            max_age_secs: 0,
            ..options
        },
    )
}

/// Whether a response already sets or clears the named cookie.
pub fn is_set(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.split_once('='))
        .any(|(key, _)| key.trim() == name)
}

/// Append a `Set-Cookie` to a response's headers, keeping any already there.
pub fn append(headers: &mut HeaderMap, cookie: HeaderValue) {
    headers.append(SET_COOKIE, cookie);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_cookie(raw: &str) -> HeaderMap {
        let mut map = HeaderMap::new();
        map.insert(COOKIE, raw.parse().unwrap());
        map
    }

    #[test]
    fn a_lone_cookie_is_read() {
        let h = with_cookie("unified-session=abc123");
        assert_eq!(read(&h, SESSION_COOKIE).as_deref(), Some("abc123"));
    }

    #[test]
    fn the_right_cookie_is_picked_out_of_several() {
        let h = with_cookie("theme=dark; unified-session=abc123; other=x");
        assert_eq!(read(&h, SESSION_COOKIE).as_deref(), Some("abc123"));
    }

    #[test]
    fn a_name_that_merely_ends_with_the_target_does_not_match() {
        // `not-unified-session` must not satisfy a request for `unified-session`.
        let h = with_cookie("not-unified-session=nope");
        assert_eq!(read(&h, SESSION_COOKIE), None);
    }

    #[test]
    fn a_missing_cookie_is_none() {
        assert_eq!(read(&HeaderMap::new(), SESSION_COOKIE), None);
        let h = with_cookie("theme=dark");
        assert_eq!(read(&h, SESSION_COOKIE), None);
    }

    #[test]
    fn a_value_containing_equals_is_kept_whole() {
        let h = with_cookie("unified-session=a=b=c");
        assert_eq!(read(&h, SESSION_COOKIE).as_deref(), Some("a=b=c"));
    }

    #[test]
    fn several_cookie_headers_are_all_searched() {
        let mut h = HeaderMap::new();
        h.append(COOKIE, "theme=dark".parse().unwrap());
        h.append(COOKIE, "unified-session=abc123".parse().unwrap());
        assert_eq!(read(&h, SESSION_COOKIE).as_deref(), Some("abc123"));
    }

    #[test]
    fn a_set_cookie_carries_the_attributes_that_matter() {
        let opts = CookieOptions {
            secure: true,
            max_age_secs: 2_592_000,
        };
        let v = set(SESSION_COOKIE, "abc123", opts);
        let s = v.to_str().unwrap();
        assert!(s.starts_with("unified-session=abc123;"), "{s}");
        for attr in [
            "Path=/",
            "HttpOnly",
            "SameSite=Lax",
            "Max-Age=2592000",
            "Secure",
        ] {
            assert!(s.contains(attr), "missing {attr} in {s}");
        }
    }

    #[test]
    fn secure_is_omitted_when_off_so_a_plain_http_dev_server_still_works() {
        let v = set(
            SESSION_COOKIE,
            "abc",
            CookieOptions {
                secure: false,
                max_age_secs: 60,
            },
        );
        assert!(!v.to_str().unwrap().contains("Secure"));
    }

    #[test]
    fn clearing_expires_immediately_and_keeps_the_other_attributes() {
        let opts = CookieOptions {
            secure: true,
            max_age_secs: 2_592_000,
        };
        let s = clear(SESSION_COOKIE, opts);
        let s = s.to_str().unwrap();
        assert!(s.contains("Max-Age=0"), "{s}");
        assert!(s.contains("Path=/") && s.contains("Secure"), "{s}");
    }
}
