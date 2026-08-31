//! User-Agent to a short human label, e.g. "Chrome on Windows".
//!
//! Stored on `sessions.device_name` so the session list can tell two sessions apart. It is
//! cosmetic and never feeds a security decision, which is why an unrecognised agent degrading to
//! "Unknown device" is an acceptable answer and a UA-parsing dependency is not worth its weight.
//!
//! Order matters in both checks and is the whole difficulty: Edge and Opera both put "Chrome" in
//! their agent, Chrome puts "Safari" in its own, and every mobile agent carries its browser token
//! as well. The most specific test has to run first.

/// Substring tests rather than word-boundary regexes. Every token here is matched with its
/// trailing `/` or as a bracketed platform token, both of which already do the work a boundary
/// would, and it keeps a regex engine out of the dependency list for a cosmetic label.
fn browser_from(ua: &str) -> &'static str {
    if ua.contains("Edg/") || ua.contains("EdgA/") {
        "Edge"
    } else if ua.contains("OPR/") || ua.contains("Opera/") {
        "Opera"
    } else if ua.contains("SamsungBrowser/") {
        "Samsung Internet"
    } else if ua.contains("Firefox/") || ua.contains("FxiOS/") {
        "Firefox"
    } else if ua.contains("CriOS/") || ua.contains("Chrome/") {
        "Chrome"
    } else if ua.contains("Safari/") {
        "Safari"
    } else {
        ""
    }
}

fn platform_from(ua: &str) -> &'static str {
    // iPadOS 13+ reports a desktop Mac agent, so an iPad is only identifiable by its own token
    // and has to be tested before the Mac check.
    if ua.contains("iPhone") {
        "iPhone"
    } else if ua.contains("iPad") {
        "iPad"
    } else if ua.contains("Android") {
        "Android"
    } else if ua.contains("Windows NT") {
        "Windows"
    } else if ua.contains("Mac OS X") || ua.contains("Macintosh") {
        "Mac"
    } else if ua.contains("CrOS") {
        "ChromeOS"
    } else if ua.contains("Linux") {
        "Linux"
    } else {
        ""
    }
}

/// The label for a session created by this user agent.
pub fn from_user_agent(user_agent: Option<&str>) -> String {
    let ua = match user_agent {
        Some(ua) if !ua.trim().is_empty() => ua,
        _ => return "Unknown device".to_string(),
    };

    // The mobile wrapper is an Android WebView pointed at the live site. From the user's side it
    // is the app, not a browser, so it is labelled that way. "; wv" is how the WebView marks
    // itself; the bare token would match far too much.
    if ua.contains("; wv") && ua.contains("Android") {
        return "Android app".to_string();
    }

    match (browser_from(ua), platform_from(ua)) {
        ("", "") => "Unknown device".to_string(),
        (browser, "") => browser.to_string(),
        ("", platform) => platform.to_string(),
        (browser, platform) => format!("{browser} on {platform}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_on_windows() {
        let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like \
                  Gecko) Chrome/140.0.0.0 Safari/537.36";
        assert_eq!(from_user_agent(Some(ua)), "Chrome on Windows");
    }

    #[test]
    fn edge_is_not_reported_as_chrome() {
        let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like \
                  Gecko) Chrome/140.0.0.0 Safari/537.36 Edg/140.0.0.0";
        assert_eq!(from_user_agent(Some(ua)), "Edge on Windows");
    }

    #[test]
    fn opera_is_not_reported_as_chrome() {
        let ua = "Mozilla/5.0 (Windows NT 10.0) AppleWebKit/537.36 Chrome/140.0.0.0 \
                  Safari/537.36 OPR/126.0.0.0";
        assert_eq!(from_user_agent(Some(ua)), "Opera on Windows");
    }

    #[test]
    fn safari_on_iphone_is_not_reported_as_chrome() {
        let ua = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 \
                  (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
        assert_eq!(from_user_agent(Some(ua)), "Safari on iPhone");
    }

    #[test]
    fn chrome_on_ios_is_still_chrome() {
        let ua = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 \
                  CriOS/140.0.0.0 Mobile/15E148 Safari/604.1";
        assert_eq!(from_user_agent(Some(ua)), "Chrome on iPhone");
    }

    #[test]
    fn an_ipad_is_not_collapsed_into_mac() {
        let ua = "Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X) AppleWebKit/605.1.15 \
                  Version/18.0 Safari/604.1";
        assert_eq!(from_user_agent(Some(ua)), "Safari on iPad");
    }

    #[test]
    fn the_android_wrapper_is_labelled_as_the_app() {
        let ua = "Mozilla/5.0 (Linux; Android 14; Pixel 8 Build/AP1A; wv) AppleWebKit/537.36 \
                  (KHTML, like Gecko) Version/4.0 Chrome/140.0.0.0 Mobile Safari/537.36";
        assert_eq!(from_user_agent(Some(ua)), "Android app");
    }

    #[test]
    fn a_normal_android_browser_is_not_the_app() {
        let ua = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like \
                  Gecko) Chrome/140.0.0.0 Mobile Safari/537.36";
        assert_eq!(from_user_agent(Some(ua)), "Chrome on Android");
    }

    #[test]
    fn samsung_internet_beats_the_chrome_token_it_carries() {
        let ua = "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 SamsungBrowser/25.0 \
                  Chrome/140.0.0.0 Mobile Safari/537.36";
        assert_eq!(from_user_agent(Some(ua)), "Samsung Internet on Android");
    }

    #[test]
    fn a_platform_with_no_recognised_browser_still_says_something() {
        assert_eq!(
            from_user_agent(Some("curl/8.0 (Windows NT 10.0)")),
            "Windows"
        );
    }

    #[test]
    fn nothing_recognisable_degrades_rather_than_guessing() {
        assert_eq!(from_user_agent(None), "Unknown device");
        assert_eq!(from_user_agent(Some("")), "Unknown device");
        assert_eq!(from_user_agent(Some("   ")), "Unknown device");
        assert_eq!(from_user_agent(Some("curl/8.0")), "Unknown device");
    }
}
