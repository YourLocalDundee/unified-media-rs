//! Read-only smoke test against the real OpenSubtitles API.
//!
//! Ignored by default and never run in CI: it needs real credentials and their servers. Run it by
//! hand when the client is touched — a mock cannot catch a renamed field or an endpoint that
//! started requiring a parameter.
//!
//! ```bash
//! set -a; . /home/joe/docker/unified-media/.env; set +a
//! cargo test -p um-clients --test opensubtitles_live -- --ignored --nocapture
//! ```
//!
//! **It never downloads.** A download spends daily quota that the running app needs, so this
//! searches (free) and reads the account's live allowance (free) and stops there. Counts are
//! printed, never titles.

use um_clients::opensubtitles::{pick_best, Config, OpenSubtitlesClient, SearchParams};

/// The Shawshank Redemption. Old, popular, and certain to have English subtitles.
const SHAWSHANK: &str = "tt0111161";

#[tokio::test]
#[ignore = "needs real OpenSubtitles credentials; run with --ignored"]
async fn it_talks_to_real_opensubtitles() {
    let config = Config::from_env();
    assert!(config.api_key.is_some(), "set OPENSUBTITLES_API_KEY");
    let client = OpenSubtitlesClient::new(reqwest::Client::new(), config);

    let results = client
        .search(&SearchParams::movie(SHAWSHANK, "en"))
        .await
        .expect("search");
    println!("search returned {} candidate(s)", results.len());
    assert!(
        !results.is_empty(),
        "a popular film with no English subtitles means something broke"
    );
    assert!(
        results.iter().all(|s| s.file_id().is_some()),
        "a result with no file_id cannot be downloaded and should have been dropped"
    );

    let best = pick_best(&results, false).expect("a pick from a non-empty list");
    println!(
        "picked: trusted={} hi={} downloads={}",
        best.attributes.from_trusted,
        best.attributes.hearing_impaired,
        best.attributes.download_count
    );

    // Logging in is what separates the account's quota from the anonymous bucket, so this is the
    // half of the auth model a mock cannot prove.
    if client.has_credentials() {
        let info = client
            .user_info()
            .await
            .expect("user info")
            .expect("credentials are set");
        println!(
            "quota: {} of {} remaining, vip={}",
            info.remaining_downloads, info.allowed_downloads, info.vip
        );
        assert!(info.allowed_downloads > 0);
    } else {
        println!("no OPENSUBTITLES_USERNAME/PASSWORD set — skipped the authenticated half");
    }
}
