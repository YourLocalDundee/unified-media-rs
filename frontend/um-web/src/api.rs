//! Talking to um-api.
//!
//! The same `/api/...` routes the reference's pages used, reached two ways:
//!
//! * **On the server**, while rendering the first page: over HTTP to `UM_API_URL`, carrying the
//!   viewer's cookie and address so um-api answers for that viewer, exactly as it would have
//!   answered the browser.
//! * **In the browser**, after hydration: a same-origin `fetch` of `/api/...`, which the reverse
//!   proxy sends to um-api. The browser adds the cookie and the `Origin` the write routes check.
//!
//! Every call comes back as `Result<T, ApiError>`, so a page renders a refusal or an outage instead
//! of panicking on it. The futures are `Send` on both sides (wrapped on the browser, where fetch is
//! single-threaded) because Leptos resources and actions require it.

use std::future::Future;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Why a call did not produce what was asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    /// The HTTP status, or 0 when the request never got an answer.
    pub status: u16,
    /// um-api's `{ error }` message when it sent one.
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.message.is_empty() {
            write!(f, "Request failed ({})", self.status)
        } else {
            f.write_str(&self.message)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Patch,
    Put,
    Delete,
}

/// GET a JSON route.
pub fn get<T: DeserializeOwned + Send + 'static>(
    path: impl Into<String>,
) -> impl Future<Output = Result<T, ApiError>> + Send + 'static {
    request(Method::Get, path.into(), None)
}

/// Send a write (or any method) with an optional JSON body.
pub fn write<T: DeserializeOwned + Send + 'static>(
    method: Method,
    path: impl Into<String>,
    body: Option<serde_json::Value>,
) -> impl Future<Output = Result<T, ApiError>> + Send + 'static {
    request(method, path.into(), body)
}

/// POST a JSON body, the common write.
pub fn post<T: DeserializeOwned + Send + 'static>(
    path: impl Into<String>,
    body: serde_json::Value,
) -> impl Future<Output = Result<T, ApiError>> + Send + 'static {
    request(Method::Post, path.into(), Some(body))
}

fn decode<T: DeserializeOwned>(status: u16, text: &str) -> Result<T, ApiError> {
    if !(200..300).contains(&status) {
        let message = serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .and_then(|v| {
                // `{ error }`, or a list of reasons `{ errors: [...] }`, one per line.
                v.get("error")
                    .and_then(|e| e.as_str())
                    .map(str::to_owned)
                    .or_else(|| {
                        v.get("errors").and_then(|e| e.as_array()).map(|l| {
                            l.iter()
                                .filter_map(|x| x.as_str())
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                    })
            })
            .unwrap_or_default();
        return Err(ApiError { status, message });
    }
    serde_json::from_str(if text.is_empty() { "null" } else { text }).map_err(|err| ApiError {
        status,
        message: format!("Unreadable answer: {err}"),
    })
}

#[cfg(feature = "ssr")]
fn request<T: DeserializeOwned + Send + 'static>(
    method: Method,
    path: String,
    body: Option<serde_json::Value>,
) -> impl Future<Output = Result<T, ApiError>> + Send + 'static {
    // Read the viewer's request now, while the render's context is in scope.
    let forwarded: Vec<(&'static str, Vec<u8>)> =
        leptos::prelude::use_context::<axum::http::request::Parts>()
            .map(|parts| {
                ["cookie", "x-forwarded-for", "x-real-ip", "user-agent"]
                    .into_iter()
                    .filter_map(|name| {
                        parts
                            .headers
                            .get(name)
                            .map(|v| (name, v.as_bytes().to_vec()))
                    })
                    .collect()
            })
            .unwrap_or_default();
    // Where to pass um-api's cookie changes (a rotated session id) on to the browser. Without it
    // a rotation that happened during a server render was thrown away.
    let response_options = leptos::prelude::use_context::<leptos_axum::ResponseOptions>();
    async move {
        let base = std::env::var("UM_API_URL").unwrap_or_else(|_| "http://um-api:8084".to_owned());
        let url = format!("{}{path}", base.trim_end_matches('/'));
        let client = reqwest::Client::new();
        let mut builder = match method {
            Method::Get => client.get(&url),
            Method::Post => client.post(&url),
            Method::Patch => client.patch(&url),
            Method::Put => client.put(&url),
            Method::Delete => client.delete(&url),
        };
        for (name, value) in forwarded {
            builder = builder.header(name, value);
        }
        if let Some(body) = body {
            builder = builder.json(&body);
        }
        let response = builder.send().await.map_err(|err| ApiError {
            status: 0,
            message: err.to_string(),
        })?;
        let status = response.status().as_u16();
        if let Some(options) = &response_options {
            for value in response.headers().get_all(axum::http::header::SET_COOKIE) {
                options.append_header(axum::http::header::SET_COOKIE, value.clone());
            }
        }
        let text = response.text().await.unwrap_or_default();
        decode(status, &text)
    }
}

#[cfg(not(feature = "ssr"))]
fn request<T: DeserializeOwned + Send + 'static>(
    method: Method,
    path: String,
    body: Option<serde_json::Value>,
) -> impl Future<Output = Result<T, ApiError>> + Send + 'static {
    send_wrapper::SendWrapper::new(async move { browser_request(method, path, body).await })
}

#[cfg(all(not(feature = "ssr"), feature = "hydrate"))]
async fn browser_request<T: DeserializeOwned>(
    method: Method,
    path: String,
    body: Option<serde_json::Value>,
) -> Result<T, ApiError> {
    use gloo_net::http::{Request, RequestBuilder};
    let builder: RequestBuilder = match method {
        Method::Get => Request::get(&path),
        Method::Post => Request::post(&path),
        Method::Patch => Request::patch(&path),
        Method::Put => Request::put(&path),
        Method::Delete => Request::delete(&path),
    };
    let failed = |err: gloo_net::Error| ApiError {
        status: 0,
        message: err.to_string(),
    };
    let response = match body {
        Some(body) => builder.json(&body).map_err(failed)?.send().await,
        None => builder.send().await,
    }
    .map_err(failed)?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    decode(status, &text)
}

/// A build with neither half (a plain `cargo check` of the workspace) has nothing to call with.
#[cfg(all(not(feature = "ssr"), not(feature = "hydrate")))]
async fn browser_request<T: DeserializeOwned>(
    _method: Method,
    _path: String,
    _body: Option<serde_json::Value>,
) -> Result<T, ApiError> {
    Err(ApiError {
        status: 0,
        message: "No transport in this build".to_owned(),
    })
}

/// POST a form (`application/x-www-form-urlencoded`), as the download client's routes take their
/// writes. The answer is returned as text, since those routes answer `Ok.` rather than JSON.
pub fn post_form(
    path: impl Into<String>,
    pairs: Vec<(&'static str, String)>,
) -> impl Future<Output = Result<String, ApiError>> + Send + 'static {
    let body = pairs
        .iter()
        .map(|(k, v)| format!("{k}={}", crate::ui::enc(v)))
        .collect::<Vec<_>>()
        .join("&");
    form_request(path.into(), body)
}

#[cfg(feature = "ssr")]
async fn form_request(path: String, body: String) -> Result<String, ApiError> {
    {
        let base = std::env::var("UM_API_URL").unwrap_or_else(|_| "http://um-api:8084".to_owned());
        let response = reqwest::Client::new()
            .post(format!("{}{path}", base.trim_end_matches('/')))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|err| ApiError {
                status: 0,
                message: err.to_string(),
            })?;
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        if (200..300).contains(&status) {
            Ok(text)
        } else {
            Err(decode::<serde_json::Value>(status, &text)
                .err()
                .unwrap_or(ApiError {
                    status,
                    message: String::new(),
                }))
        }
    }
}

#[cfg(not(feature = "ssr"))]
fn form_request(
    path: String,
    body: String,
) -> impl Future<Output = Result<String, ApiError>> + Send + 'static {
    send_wrapper::SendWrapper::new(async move {
        #[cfg(feature = "hydrate")]
        {
            let response = gloo_net::http::Request::post(&path)
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(body)
                .map_err(|err| ApiError {
                    status: 0,
                    message: err.to_string(),
                })?
                .send()
                .await
                .map_err(|err| ApiError {
                    status: 0,
                    message: err.to_string(),
                })?;
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            if (200..300).contains(&status) {
                Ok(text)
            } else {
                Err(decode::<serde_json::Value>(status, &text)
                    .err()
                    .unwrap_or(ApiError {
                        status,
                        message: String::new(),
                    }))
            }
        }
        #[cfg(not(feature = "hydrate"))]
        {
            let _ = (path, body);
            Err(ApiError {
                status: 0,
                message: "No transport in this build".to_owned(),
            })
        }
    })
}
