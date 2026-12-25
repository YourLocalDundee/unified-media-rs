//! FlareSolverr v3 wrapper. Port of `app/src/lib/indexer/flaresolverr.ts`.
//!
//! Ported rather than stubbed, because its one non-obvious property is worth having in place
//! before any caller exists: the container runs on 512 MB and half a CPU, which is one Chrome, and
//! two concurrent `solve()` calls were confirmed live to make **both** fail on their own timeouts
//! rather than merely run slower. So every call is serialised through one lock, independently of
//! the search fan-out's concurrency limit.
//!
//! The callers are the native adapters for the Cloudflare-gated sites, and any other adapter whose
//! site answers with a challenge. The Torznab client never uses it.

use std::time::Duration;

use serde::Deserialize;
use tokio::sync::Mutex;

use crate::indexer::error::{IndexerError, Result};

/// Same default as the old app; the compose stack resolves `flaresolverr` on the internal network.
pub const DEFAULT_FLARESOLVERR_URL: &str = "http://flaresolverr:8191";

/// Matches the old app default of 60 s for `maxTimeout`.
pub const DEFAULT_SOLVE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct SolvedPage {
    pub html: String,
    pub cookies: Vec<Cookie>,
    pub user_agent: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Cookie {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Deserialize)]
struct SolveResponse {
    status: String,
    solution: Option<Solution>,
}

#[derive(Debug, Deserialize)]
struct Solution {
    #[serde(default)]
    response: String,
    #[serde(default)]
    cookies: Vec<Cookie>,
    #[serde(rename = "userAgent", default)]
    user_agent: String,
}

/// One solve at a time, process-wide: a static, because every search builds its own client.
/// `tokio::sync::Mutex` is FIFO, so queued callers keep their arrival order like the old app promise
/// chain did.
static SOLVING: Mutex<()> = Mutex::const_new(());

pub struct FlareSolverrClient {
    base_url: String,
    http: reqwest::Client,
}

impl FlareSolverrClient {
    pub fn new(base_url: impl Into<String>, http: reqwest::Client) -> Self {
        Self {
            base_url: base_url.into(),
            http,
        }
    }

    /// Read the endpoint from `FLARESOLVERR_URL`, falling back to the compose service name.
    pub fn from_env(http: reqwest::Client) -> Self {
        let base = std::env::var("FLARESOLVERR_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_FLARESOLVERR_URL.to_string());
        Self::new(base, http)
    }

    /// Fetch a page through FlareSolverr and return the solved HTML.
    ///
    /// `timeout` becomes FlareSolverr's own `maxTimeout`; the HTTP request is given that plus a
    /// margin, so the solver's timeout is the one that fires rather than a race against ours.
    pub async fn solve(&self, url: &str, timeout: Duration) -> Result<SolvedPage> {
        let solving = SOLVING.lock().await;

        let body = serde_json::json!({
            "cmd": "request.get",
            "url": url,
            "maxTimeout": timeout.as_millis() as u64,
        });
        let request = self
            .http
            .post(format!("{}/v1", self.base_url.trim_end_matches('/')))
            .json(&body)
            .timeout(timeout + Duration::from_secs(10));
        // Spawned with the lock, so a caller that gives up does not let the next solve start while
        // the container is still working on this one.
        let sent = tokio::spawn(async move {
            let _solving = solving;
            let res = request.send().await?;
            let status = res.status();
            Ok::<_, reqwest::Error>((status, res.bytes().await?))
        })
        .await
        .map_err(|e| IndexerError::FlareSolverr(format!("the request did not finish: {e}")))?;
        let (status, body) = sent.map_err(|e| {
            if e.is_timeout() {
                IndexerError::Timeout {
                    label: "FlareSolverr".to_string(),
                    timeout_ms: timeout.as_millis() as u64,
                }
            } else {
                IndexerError::Transport(e)
            }
        })?;

        if !status.is_success() {
            return Err(IndexerError::FlareSolverr(format!(
                "returned HTTP {}",
                status.as_u16()
            )));
        }

        let parsed: SolveResponse = serde_json::from_slice(&body)
            .map_err(|e| IndexerError::FlareSolverr(format!("unreadable response: {e}")))?;

        if parsed.status != "ok" {
            return Err(IndexerError::FlareSolverr(format!(
                "error: {}",
                parsed.status
            )));
        }
        let Some(solution) = parsed.solution else {
            return Err(IndexerError::FlareSolverr("error: no solution".to_string()));
        };

        Ok(SolvedPage {
            html: solution.response,
            cookies: solution.cookies,
            user_agent: solution.user_agent,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[tokio::test]
    async fn returns_the_solved_html() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "ok",
                "solution": {
                    "status": 200,
                    "response": "<html>solved</html>",
                    "cookies": [{"name": "cf_clearance", "value": "x", "domain": "d", "path": "/"}],
                    "userAgent": "Mozilla/5.0",
                },
            })))
            .mount(&server)
            .await;

        let client = FlareSolverrClient::new(server.uri(), reqwest::Client::new());
        let page = client
            .solve("https://example.test/", Duration::from_secs(5))
            .await
            .expect("solve");

        assert_eq!(page.html, "<html>solved</html>");
        assert_eq!(page.user_agent, "Mozilla/5.0");
        assert_eq!(page.cookies.len(), 1);
    }

    #[tokio::test]
    async fn reports_a_non_ok_status() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "error: Cloudflare challenge not solved",
                "solution": null,
            })))
            .mount(&server)
            .await;

        let client = FlareSolverrClient::new(server.uri(), reqwest::Client::new());
        let err = client
            .solve("https://example.test/", Duration::from_secs(5))
            .await
            .expect_err("should fail");
        assert_eq!(err.kind(), "flaresolverr");
    }

    #[tokio::test]
    async fn reports_a_non_2xx_response() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let client = FlareSolverrClient::new(server.uri(), reqwest::Client::new());
        let err = client
            .solve("https://example.test/", Duration::from_secs(5))
            .await
            .expect_err("should fail");
        assert!(err.to_string().contains("HTTP 500"), "{err}");
    }

    #[tokio::test]
    async fn solves_are_serialised_one_at_a_time() {
        let server = MockServer::start().await;
        // Every response is delayed, so overlapping calls would be visible as a concurrency count
        // above 1 on the server side.
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(120))
                    .set_body_json(serde_json::json!({
                        "status": "ok",
                        "solution": {"status": 200, "response": "ok", "cookies": [], "userAgent": "ua"},
                    })),
            )
            .mount(&server)
            .await;

        let client = Arc::new(FlareSolverrClient::new(
            server.uri(),
            reqwest::Client::new(),
        ));
        let completed = Arc::new(AtomicUsize::new(0));

        let started = std::time::Instant::now();
        let mut handles = Vec::new();
        for _ in 0..4 {
            let client = client.clone();
            let completed = completed.clone();
            handles.push(tokio::spawn(async move {
                let out = client
                    .solve("https://example.test/", Duration::from_secs(5))
                    .await;
                completed.fetch_add(1, Ordering::SeqCst);
                out
            }));
        }
        for handle in handles {
            handle.await.expect("join").expect("solve");
        }
        let elapsed = started.elapsed();

        assert_eq!(completed.load(Ordering::SeqCst), 4);
        // Four serialised 120 ms solves cannot finish in less than ~480 ms; run concurrently they
        // would land near 120 ms. The bound is loose to stay stable on a busy CI box.
        assert!(
            elapsed >= Duration::from_millis(360),
            "solves overlapped: 4 x 120ms finished in {elapsed:?}"
        );
    }

    /// Every search builds its own client, so the lock cannot belong to one of them. And a caller
    /// that gives up leaves the container busy, so the next solve still waits.
    #[tokio::test]
    async fn separate_clients_share_the_one_solver_even_after_a_caller_gives_up() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(300))
                    .set_body_json(serde_json::json!({
                        "status": "ok",
                        "solution": {"status": 200, "response": "ok", "cookies": [], "userAgent": "ua"},
                    })),
            )
            .mount(&server)
            .await;
        let client = || FlareSolverrClient::new(server.uri(), reqwest::Client::new());

        let (abandoned, second) = (client(), client());
        let given_up = tokio::time::timeout(
            Duration::from_millis(50),
            abandoned.solve("https://example.test/a", Duration::from_secs(5)),
        )
        .await;
        assert!(given_up.is_err());

        let started = std::time::Instant::now();
        second
            .solve("https://example.test/b", Duration::from_secs(5))
            .await
            .expect("solve");
        assert!(
            started.elapsed() >= Duration::from_millis(450),
            "started while the first was still being solved: {:?}",
            started.elapsed()
        );
    }
}
