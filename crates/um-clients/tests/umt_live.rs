//! Read-only smoke test against a real UMT/qBittorrent instance.
//!
//! Ignored by default and never run in CI: it needs a live client and real credentials. Run it by
//! hand when the client is touched, because a mock cannot catch the things that actually break
//! here — a cookie name that changed between versions, a field that moved, an endpoint that was
//! renamed.
//!
//! ```bash
//! UMT_URL=http://host:8080 UMT_USERNAME=… UMT_PASSWORD=… \
//!   cargo test -p um-clients --test umt_live -- --ignored --nocapture
//! ```
//!
//! Strictly read-only. Nothing here adds, deletes, pauses or resumes anything, and nothing prints
//! a torrent name — the point is that the client works, not what is in it.

use um_clients::download::{DownloadClient, TorrentFilter, UmtClient};

fn client_from_env() -> Option<UmtClient> {
    let url = std::env::var("UMT_URL").ok()?;
    Some(UmtClient::new(
        url,
        std::env::var("UMT_USERNAME").ok(),
        std::env::var("UMT_PASSWORD").ok(),
        reqwest::Client::new(),
    ))
}

#[tokio::test]
#[ignore = "needs a live download client; run with --ignored"]
async fn it_talks_to_a_real_client() {
    let client = client_from_env().expect("set UMT_URL, UMT_USERNAME and UMT_PASSWORD");

    let transfer = client.transfer_info().await.expect("transfer info");
    println!(
        "transfer: dl {} B/s, up {} B/s, free {} bytes",
        transfer.dl_speed, transfer.up_speed, transfer.free_space
    );

    let torrents = client
        .torrents(&TorrentFilter::default())
        .await
        .expect("torrent listing");
    println!("torrents: {}", torrents.len());

    // Counts by state, not names: enough to show the mapping produced something sane.
    let mut states: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for torrent in &torrents {
        *states.entry(format!("{:?}", torrent.state)).or_default() += 1;
        assert!(!torrent.hash.is_empty(), "every torrent must have a hash");
    }
    println!("states: {states:?}");

    let full = client.poll_maindata(0).await.expect("maindata");
    assert!(full.is_full_update, "rid=0 must return a full update");
    println!(
        "maindata: rid {}, {} torrents, full_update {}",
        full.rid,
        full.torrents.len(),
        full.is_full_update
    );

    // A second poll with the returned rid is the incremental path.
    let delta = client.poll_maindata(full.rid).await.expect("delta");
    println!(
        "delta: rid {}, {} changed, {} removed",
        delta.rid,
        delta.torrents.len(),
        delta.removed.len()
    );
}
