//! Outbound notifications: "the thing you asked for is in the library now".
//!
//! Ported from `app/src/lib/notify/index.ts`. Two channels, both plain HTTP POSTs of JSON, both
//! configured from `app_settings` and read fresh on every send so a webhook can be changed without
//! a redeploy: a Discord webhook and an ntfy topic.
//!
//! **Every send is best-effort.** A channel that fails is logged and swallowed, because a webhook
//! nobody is listening to must never be able to stall or fail the automation pipeline that fired
//! it. [`Notifier::send`] returns per-channel results rather than an error for the same reason —
//! the admin "send test" page wants to know what worked, and the pipeline wants to carry on.
//!
//! **Web Push is not here.** The old app also pushes to the requesting user's browser, which needs
//! VAPID signing and the subscription table; that belongs with the phase that ports the web push
//! stack, and until then the two webhook channels are what this app sends.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;

/// Poster art base, sized as the Discord embed thumbnail expects.
const TMDB_IMG: &str = "https://image.tmdb.org/t/p/w200";
/// A webhook that has not answered in this long is not going to.
const SEND_TIMEOUT: Duration = Duration::from_secs(8);
/// The green the old app embed uses.
const EMBED_COLOUR: u32 = 0x22_c5_5e;

/// One "now available" event, in the shape both channels render from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaAvailable {
    pub title: String,
    pub year: Option<i64>,
    /// `movie` or `tv`.
    pub media_type: String,
    pub tmdb_id: i64,
    pub poster_path: Option<String>,
    /// Display name or username of whoever asked for it, best effort.
    pub requested_by: Option<String>,
    /// Who to push to, once there is a push channel to push on.
    pub user_id: Option<String>,
}

impl MediaAvailable {
    fn is_movie(&self) -> bool {
        self.media_type == "movie"
    }

    /// `Title (Year)`, or just the title when the year is unknown.
    fn title_line(&self) -> String {
        match self.year {
            Some(year) => format!("{} ({year})", self.title),
            None => self.title.clone(),
        }
    }

    fn body_line(&self) -> String {
        match &self.requested_by {
            Some(who) => format!("Requested by {who} — ready to watch."),
            None => "Ready to watch.".to_string(),
        }
    }
}

/// Which channel a result is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Discord,
    Ntfy,
}

impl Channel {
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Discord => "discord",
            Channel::Ntfy => "ntfy",
        }
    }
}

/// What one channel did with one payload.
///
/// Serialisable because `POST /api/admin/notify/test` answers with a list of these: an admin
/// checking their webhook config needs to see which channel failed and why, not just that
/// something did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelResult {
    pub channel: Channel,
    pub ok: bool,
    /// Present only on a failure, and short enough to log. Omitted from the JSON rather than
    /// serialised as null, matching the reference's optional field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Where notifications go. Empty strings mean "not configured", which is how the settings arrive
/// when nobody has filled them in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotifyChannels {
    pub discord_webhook: String,
    pub ntfy_url: String,
}

impl NotifyChannels {
    pub fn is_empty(&self) -> bool {
        self.discord_webhook.trim().is_empty() && self.ntfy_url.trim().is_empty()
    }
}

/// An ntfy URL split into what its publish API actually wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NtfyTarget {
    /// Server origin, with the trailing slash the POST goes to.
    pub base: String,
    pub topic: String,
}

/// Split a user-entered `https://ntfy.sh/my-topic` into server and topic.
///
/// The topic goes in the JSON body rather than in `Title`/`Tags` headers, because header values are
/// latin-1 and half the titles in this library are not — "Pokémon" alone breaks the header form.
///
/// `None` for anything that is not a URL with exactly one path segment, which is what a user pasting
/// a full API URL or a bare hostname produces.
pub fn parse_ntfy(raw: &str) -> Option<NtfyTarget> {
    let url = url::Url::parse(raw.trim()).ok()?;
    let topic = url.path().trim_matches('/');
    if topic.is_empty() || topic.contains('/') {
        return None;
    }
    Some(NtfyTarget {
        base: format!("{}/", url.origin().ascii_serialization()),
        topic: topic.to_string(),
    })
}

/// The Discord webhook body for an event.
pub fn discord_body(payload: &MediaAvailable) -> serde_json::Value {
    let label = if payload.is_movie() {
        "Movie"
    } else {
        "TV Show"
    };
    let footer = if payload.tmdb_id > 0 {
        format!("{label} • TMDB {}", payload.tmdb_id)
    } else {
        label.to_string()
    };

    let mut embed = json!({
        "title": format!("🎬 Now available: {}", payload.title_line()),
        "description": payload.body_line(),
        "color": EMBED_COLOUR,
        "footer": { "text": footer },
    });
    if let Some(poster) = &payload.poster_path {
        embed["thumbnail"] = json!({ "url": format!("{TMDB_IMG}{poster}") });
    }
    json!({ "embeds": [embed] })
}

/// The ntfy publish body for an event.
pub fn ntfy_body(target: &NtfyTarget, payload: &MediaAvailable) -> serde_json::Value {
    json!({
        "topic": target.topic,
        "title": format!("Now available: {}", payload.title_line()),
        "message": payload.body_line(),
        "tags": [if payload.is_movie() { "movie_camera" } else { "tv" }],
    })
}

/// Sends availability notifications to whichever channels are configured.
pub struct Notifier {
    http: reqwest::Client,
    channels: NotifyChannels,
}

impl Notifier {
    pub fn new(channels: NotifyChannels, http: reqwest::Client) -> Self {
        Self { http, channels }
    }

    /// Send one payload to every configured channel, in parallel.
    ///
    /// Never fails. An empty result means nothing is configured, which is the normal state of a
    /// fresh install and not something to report as an error.
    pub async fn send(&self, payload: &MediaAvailable) -> Vec<ChannelResult> {
        let mut results = Vec::new();
        let discord = self.channels.discord_webhook.trim();
        let ntfy = self.channels.ntfy_url.trim();

        let discord_task = async {
            if discord.is_empty() {
                return None;
            }
            Some(result(
                Channel::Discord,
                self.post(discord, &discord_body(payload)).await,
            ))
        };

        let ntfy_task = async {
            if ntfy.is_empty() {
                return None;
            }
            let Some(target) = parse_ntfy(ntfy) else {
                return Some(ChannelResult {
                    channel: Channel::Ntfy,
                    ok: false,
                    error: Some("invalid ntfy URL (expected https://host/topic)".to_string()),
                });
            };
            Some(result(
                Channel::Ntfy,
                self.post(&target.base, &ntfy_body(&target, payload)).await,
            ))
        };

        let (discord, ntfy) = futures::future::join(discord_task, ntfy_task).await;
        results.extend(discord);
        results.extend(ntfy);
        results
    }

    /// Send several payloads, logging every channel failure. What the pipeline calls.
    pub async fn send_all(&self, payloads: &[MediaAvailable]) {
        if payloads.is_empty() || self.channels.is_empty() {
            return;
        }
        for payload in payloads {
            for outcome in self.send(payload).await {
                if !outcome.ok {
                    warn!(
                        channel = outcome.channel.as_str(),
                        title = %payload.title,
                        error = outcome.error.as_deref().unwrap_or("unknown"),
                        "notification channel failed"
                    );
                }
            }
        }
    }

    async fn post(&self, url: &str, body: &serde_json::Value) -> Result<(), String> {
        let response = self
            .http
            .post(url)
            .timeout(SEND_TIMEOUT)
            .json(body)
            .send()
            .await
            .map_err(|err| {
                if err.is_timeout() {
                    "timed out".to_string()
                } else {
                    err.to_string()
                }
            })?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", response.status().as_u16()))
        }
    }
}

fn result(channel: Channel, outcome: Result<(), String>) -> ChannelResult {
    ChannelResult {
        channel,
        ok: outcome.is_ok(),
        error: outcome.err(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> MediaAvailable {
        MediaAvailable {
            title: "Pokémon".to_string(),
            year: Some(1997),
            media_type: "tv".to_string(),
            tmdb_id: 60572,
            poster_path: Some("/abc.jpg".to_string()),
            requested_by: Some("joe".to_string()),
            user_id: Some("u1".to_string()),
        }
    }

    #[test]
    fn an_ntfy_url_splits_into_a_server_and_a_topic() {
        let target = parse_ntfy("https://ntfy.sh/my-topic").expect("target");
        assert_eq!(target.base, "https://ntfy.sh/");
        assert_eq!(target.topic, "my-topic");
        // A trailing slash is what a browser's address bar leaves behind.
        assert_eq!(parse_ntfy("https://ntfy.sh/my-topic/"), Some(target));
    }

    #[test]
    fn an_ntfy_url_with_no_topic_or_too_many_is_rejected() {
        assert_eq!(parse_ntfy("https://ntfy.sh"), None);
        assert_eq!(parse_ntfy("https://ntfy.sh/"), None);
        assert_eq!(parse_ntfy("https://ntfy.sh/a/b"), None);
        assert_eq!(parse_ntfy("not a url"), None);
        assert_eq!(parse_ntfy(""), None);
    }

    #[test]
    fn a_self_hosted_ntfy_keeps_its_port() {
        let target = parse_ntfy("http://nas.local:8080/media").expect("target");
        assert_eq!(target.base, "http://nas.local:8080/");
        assert_eq!(target.topic, "media");
    }

    #[test]
    fn the_ntfy_body_carries_the_title_rather_than_a_header() {
        // The whole reason for the JSON publish form: a latin-1 header cannot hold this title.
        let target = parse_ntfy("https://ntfy.sh/media").expect("target");
        let body = ntfy_body(&target, &payload());
        assert_eq!(body["topic"], "media");
        assert_eq!(body["title"], "Now available: Pokémon (1997)");
        assert_eq!(body["message"], "Requested by joe — ready to watch.");
        assert_eq!(body["tags"][0], "tv");
    }

    #[test]
    fn the_discord_embed_matches_the_one_the_app_sends() {
        let body = discord_body(&payload());
        let embed = &body["embeds"][0];
        assert_eq!(embed["title"], "🎬 Now available: Pokémon (1997)");
        assert_eq!(embed["description"], "Requested by joe — ready to watch.");
        assert_eq!(embed["color"], 0x22c55e);
        assert_eq!(embed["footer"]["text"], "TV Show • TMDB 60572");
        assert_eq!(
            embed["thumbnail"]["url"],
            "https://image.tmdb.org/t/p/w200/abc.jpg"
        );
    }

    #[test]
    fn an_unknown_year_and_an_unknown_requester_read_as_plain_sentences() {
        let bare = MediaAvailable {
            year: None,
            requested_by: None,
            poster_path: None,
            media_type: "movie".to_string(),
            ..payload()
        };
        let embed = &discord_body(&bare)["embeds"][0];
        assert_eq!(embed["title"], "🎬 Now available: Pokémon");
        assert_eq!(embed["description"], "Ready to watch.");
        assert_eq!(embed["footer"]["text"], "Movie • TMDB 60572");
        // No poster, no thumbnail key at all — an empty one renders as a broken image.
        assert!(embed.get("thumbnail").is_none());
    }

    #[test]
    fn a_test_notification_with_no_tmdb_id_does_not_claim_one() {
        let sample = MediaAvailable {
            tmdb_id: 0,
            media_type: "movie".to_string(),
            ..payload()
        };
        assert_eq!(
            discord_body(&sample)["embeds"][0]["footer"]["text"],
            "Movie"
        );
    }
}
