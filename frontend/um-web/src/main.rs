//! The um-web server: renders each page's first paint and serves the built browser bundle.
//!
//! `/api/*` is not served here. In production the reverse proxy sends it to um-api; for running
//! this binary alone, `UM_API_URL` set and `UM_WEB_PROXY_API=1` makes it pass `/api/*` through
//! itself, so a browser pointed straight at um-web still works.
// Release builds check the whole nested view type of each page; the default limit is too low for
// the larger pages (the player, downloads, the grab dialogs).
#![recursion_limit = "1024"]

#[cfg(feature = "ssr")]
#[tokio::main]
async fn main() {
    use axum::Router;
    use leptos::prelude::*;
    use leptos_axum::{generate_route_list, LeptosRoutes};
    use tracing_subscriber::EnvFilter;
    use um_web::app::{shell, App};

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let conf = get_configuration(None).expect("leptos configuration");
    let options = conf.leptos_options;
    let addr = options.site_addr;
    let routes = generate_route_list(App);

    let mut app = Router::new()
        .leptos_routes(&options, routes, {
            let options = options.clone();
            move || shell(options.clone())
        })
        .fallback(leptos_axum::file_and_error_handler(shell))
        .with_state(options)
        .layer(axum::middleware::from_fn(files::revalidate));

    if std::env::var("UM_WEB_PROXY_API").as_deref() == Ok("1") {
        app = Router::new()
            .nest_service("/api", proxy::service())
            .merge(app);
    }

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("binding the address");
    tracing::info!(%addr, "um-web listening");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .expect("serving");
}

#[cfg(feature = "ssr")]
mod files {
    //! How long a browser may keep the site's own files. Their names stay the same from one build
    //! to the next, and with no word on it a browser keeps a file for a tenth of its age: after a
    //! deploy it would run last week's app against today's pages. So it has to ask each time, and
    //! the version tag makes the answer for an unchanged file (the app is 7 MB) an empty one.

    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
    use axum::middleware::Next;
    use axum::response::{IntoResponse, Response};

    /// Weak, so the reverse proxy passes it on unchanged when it compresses the file.
    fn tag(headers: &HeaderMap) -> Option<String> {
        let part = |name| headers.get(name).and_then(|v| v.to_str().ok());
        Some(format!(
            "W/\"{}-{}\"",
            part(header::LAST_MODIFIED)?,
            part(header::CONTENT_LENGTH).unwrap_or_default()
        ))
    }

    pub async fn revalidate(request: Request, next: Next) -> Response {
        let held = request.headers().get(header::IF_NONE_MATCH).cloned();
        let mut response = next.run(request).await;
        if response.status() != StatusCode::OK {
            return response;
        }
        // Only files have a modified time; pages do not.
        let Some(tag) = tag(response.headers()).and_then(|t| HeaderValue::from_str(&t).ok()) else {
            return response;
        };
        let headers = response.headers_mut();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        if held.as_ref() == Some(&tag) {
            let mut same = StatusCode::NOT_MODIFIED.into_response();
            *same.body_mut() = Body::empty();
            same.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            same.headers_mut().insert(header::ETAG, tag);
            return same;
        }
        headers.insert(header::ETAG, tag);
        response
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn file(modified: &'static str) -> HeaderMap {
            let mut h = HeaderMap::new();
            h.insert(header::LAST_MODIFIED, HeaderValue::from_static(modified));
            h.insert(header::CONTENT_LENGTH, HeaderValue::from_static("10"));
            h
        }

        #[tokio::test]
        async fn a_new_build_reaches_a_browser_that_has_the_old_one() {
            use std::sync::{Arc, Mutex};

            let modified = Arc::new(Mutex::new("Fri, 25 Dec 2026 02:57:07 GMT"));
            let served = modified.clone();
            let app = axum::Router::new()
                .route(
                    "/pkg/um-web.js",
                    axum::routing::get(move || {
                        let headers = file(*served.lock().unwrap());
                        async move { (headers, "0123456789") }
                    }),
                )
                .route("/", axum::routing::get(|| async { "page" }))
                .layer(axum::middleware::from_fn(revalidate));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let ask = |tag: Option<String>| {
                let mut r = reqwest::Client::new().get(format!("{base}/pkg/um-web.js"));
                if let Some(tag) = tag {
                    r = r.header("if-none-match", tag);
                }
                async move { r.send().await.unwrap() }
            };

            let first = ask(None).await;
            assert_eq!(first.status(), 200);
            assert_eq!(first.headers()["cache-control"], "no-cache");
            let tag = first.headers()["etag"].to_str().unwrap().to_owned();
            assert_eq!(ask(Some(tag.clone())).await.status(), 304);
            // Another build, an older one put back included.
            *modified.lock().unwrap() = "Thu, 24 Dec 2026 02:57:07 GMT";
            assert_eq!(ask(Some(tag)).await.status(), 200);
            // Pages are left alone.
            let page = reqwest::get(&base).await.unwrap();
            assert!(!page.headers().contains_key("cache-control"));
        }
    }
}

#[cfg(feature = "ssr")]
mod proxy {
    //! A plain pass-through of `/api/*` to `UM_API_URL`, body and headers untouched.

    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::{HeaderName, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::any;
    use axum::Router;

    pub fn service() -> Router {
        Router::new().fallback(any(forward))
    }

    async fn forward(request: Request) -> Response {
        let base = std::env::var("UM_API_URL").unwrap_or_else(|_| "http://um-api:8084".to_owned());
        let path = request
            .uri()
            .path_and_query()
            .map(|p| p.as_str())
            .unwrap_or("/");
        let url = format!("{}/api{path}", base.trim_end_matches('/'));
        let method = request.method().clone();
        let headers = request.headers().clone();
        let Ok(body) = axum::body::to_bytes(request.into_body(), 64 * 1024 * 1024).await else {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        };
        let mut upstream = reqwest::Client::new().request(method, &url).body(body);
        for (name, value) in &headers {
            if name != "host" && name != "content-length" {
                upstream = upstream.header(name, value);
            }
        }
        match upstream.send().await {
            Ok(answer) => {
                let mut response = Response::builder().status(answer.status().as_u16());
                for (name, value) in answer.headers() {
                    if let Ok(name) = HeaderName::from_bytes(name.as_str().as_bytes()) {
                        if name != "transfer-encoding" {
                            response = response.header(name, value.as_bytes());
                        }
                    }
                }
                response
                    .body(Body::from_stream(answer.bytes_stream()))
                    .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
            }
            Err(_) => StatusCode::BAD_GATEWAY.into_response(),
        }
    }
}

#[cfg(not(feature = "ssr"))]
fn main() {}
