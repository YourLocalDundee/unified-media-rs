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
        .with_state(options);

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
