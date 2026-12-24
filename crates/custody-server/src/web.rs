//! The client, built into the binary. It needs no build step and loads nothing from elsewhere.

use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;

/// Scripts and styles only from this service; media only from what the page fetched itself.
const POLICY: &str = "default-src 'self'; img-src 'self' blob:; media-src blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";

fn file(media: &'static str, body: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, media),
            (header::CONTENT_SECURITY_POLICY, POLICY),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
}

pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    const JS: &str = "text/javascript; charset=utf-8";
    Router::new()
        .route(
            "/",
            get(|| async {
                file(
                    "text/html; charset=utf-8",
                    include_str!("../../../web/index.html"),
                )
            }),
        )
        .route(
            "/app.js",
            get(|| async { file(JS, include_str!("../../../web/app.js")) }),
        )
        .route(
            "/app.css",
            get(|| async {
                file(
                    "text/css; charset=utf-8",
                    include_str!("../../../web/app.css"),
                )
            }),
        )
        .route(
            "/verify.js",
            get(|| async { file(JS, include_str!("../../../demo/verify.js")) }),
        )
}
