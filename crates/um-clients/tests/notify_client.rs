//! The notification sender against a mock server.
//!
//! The body shapes are unit-tested next to the code that builds them. What is left is the sending:
//! that a channel nobody configured is not called, that a failing channel is reported rather than
//! thrown, and — the one that matters to the pipeline — that a channel failing does not stop the
//! other one from being tried.

use um_clients::notify::{Channel, MediaAvailable, Notifier, NotifyChannels};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn payload() -> MediaAvailable {
    MediaAvailable {
        title: "Arrival".to_string(),
        year: Some(2016),
        media_type: "movie".to_string(),
        tmdb_id: 329865,
        poster_path: Some("/poster.jpg".to_string()),
        requested_by: Some("joe".to_string()),
        user_id: Some("u1".to_string()),
    }
}

fn notifier(channels: NotifyChannels) -> Notifier {
    Notifier::new(channels, reqwest::Client::new())
}

#[tokio::test]
async fn nothing_configured_sends_nothing_and_is_not_an_error() {
    let results = notifier(NotifyChannels::default()).send(&payload()).await;
    assert!(results.is_empty());
}

#[tokio::test]
async fn both_channels_get_the_event() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hooks/discord"))
        .and(body_string_contains("Now available: Arrival (2016)"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    // ntfy publishes to the server root with the topic in the body.
    Mock::given(method("POST"))
        .and(path("/"))
        .and(body_string_contains("\"topic\":\"media\""))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let results = notifier(NotifyChannels {
        discord_webhook: format!("{}/hooks/discord", server.uri()),
        ntfy_url: format!("{}/media", server.uri()),
    })
    .send(&payload())
    .await;

    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|result| result.ok), "{results:?}");
}

#[tokio::test]
async fn a_channel_that_rejects_the_post_is_reported_not_raised() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let results = notifier(NotifyChannels {
        discord_webhook: format!("{}/hooks/gone", server.uri()),
        ..NotifyChannels::default()
    })
    .send(&payload())
    .await;

    assert_eq!(results.len(), 1);
    assert!(!results[0].ok);
    assert_eq!(results[0].error.as_deref(), Some("HTTP 404"));
}

#[tokio::test]
async fn one_dead_channel_does_not_take_the_other_with_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hooks/gone"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let results = notifier(NotifyChannels {
        discord_webhook: format!("{}/hooks/gone", server.uri()),
        ntfy_url: format!("{}/media", server.uri()),
    })
    .send(&payload())
    .await;

    let discord = results
        .iter()
        .find(|result| result.channel == Channel::Discord)
        .expect("discord result");
    let ntfy = results
        .iter()
        .find(|result| result.channel == Channel::Ntfy)
        .expect("ntfy result");
    assert!(!discord.ok);
    assert!(ntfy.ok, "the working channel still delivered");
}

#[tokio::test]
async fn an_unparseable_ntfy_url_is_a_failed_channel_not_a_dropped_one() {
    // A user who pasted the topic without a host gets told, rather than silently getting nothing.
    let results = notifier(NotifyChannels {
        ntfy_url: "my-topic".to_string(),
        ..NotifyChannels::default()
    })
    .send(&payload())
    .await;

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].channel, Channel::Ntfy);
    assert!(!results[0].ok);
    assert_eq!(
        results[0].error.as_deref(),
        Some("invalid ntfy URL (expected https://host/topic)")
    );
}
