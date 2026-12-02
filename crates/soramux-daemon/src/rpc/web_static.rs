//! WebUI assets on the `--web` loopback bridge (docs/protocols/connectrpc-and-pty.md).
//!
//! Only plain `GET` / `HEAD` requests outside `/ws/*` and `/soramux.*` reach this layer (see
//! [`Route`]). They need no bearer token: a browser navigation cannot send one, and the token
//! lives in the URL fragment, which the browser never transmits. The Host allowlist and
//! Origin exact match have already been enforced by the listener.
//!
//! - With a static directory, `tower-http`'s `ServeDir` serves files confined to it (it rejects
//!   `..` and absolute components) with an SPA fallback to `index.html`.
//! - Without one, `GET /` returns a minimal placeholder page and everything else is `404`.

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse as _, Response};
use http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, HeaderValue};
use http::{HeaderName, StatusCode};
use tower::ServiceExt as _;
use tower_http::services::{ServeDir, ServeFile};

use crate::rpc::Route;

/// Shown on `GET /` when no WebUI build is configured.
const PLACEHOLDER: &str = "<!doctype html>
<html lang=\"en\">
<head>
<meta charset=\"utf-8\">
<meta name=\"referrer\" content=\"no-referrer\">
<title>soramux</title>
</head>
<body>
<h1>soramuxd is running</h1>
<p>The Web UI assets are not installed. Restart the daemon with
<code>soramuxd --web --web-dir &lt;path-to-web-ui-dist&gt;</code> to serve them.</p>
</body>
</html>
";

/// Response headers applied to every asset on the bridge. `SAMEORIGIN` lets the WebUI embed
/// same-origin sub-routes (such as `/settings` dialogs and `/inspector/...` embedded panes) in
/// multi-window iframes, while cross-origin framing remains blocked. The placeholder below instead
/// pins `frame-ancestors 'none'` because it has no sub-routes to embed.
const HARDENING: [(HeaderName, &str); 3] = [
    (http::header::REFERRER_POLICY, "no-referrer"),
    (http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (http::header::X_FRAME_OPTIONS, "SAMEORIGIN"),
];

/// The WebUI asset source.
#[derive(Debug)]
pub struct WebAssets {
    dir: Option<ServeDir<ServeFile>>,
}

impl WebAssets {
    /// Serves `dir` (already canonicalized) or, when `None`, the placeholder page.
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir: dir.map(|dir| {
                let index = dir.join("index.html");
                ServeDir::new(dir)
                    .append_index_html_on_directories(true)
                    .fallback(ServeFile::new(index))
            }),
        }
    }

    async fn respond(&self, request: Request) -> Response {
        match &self.dir {
            Some(dir) => {
                let served: Result<_, Infallible> = dir.clone().oneshot(request).await;
                match served {
                    Ok(response) => response.map(Body::new),
                    Err(never) => match never {},
                }
            }
            None if request.uri().path() == "/" => {
                let mut response = Html(PLACEHOLDER).into_response();
                let headers = response.headers_mut();
                headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
                headers.insert(
                    CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"),
                );
                response
            }
            None => (StatusCode::NOT_FOUND, "404 Not Found\n").into_response(),
        }
    }
}

/// Middleware that answers WebUI asset requests and passes everything else on.
pub async fn serve(State(assets): State<Arc<WebAssets>>, request: Request, next: Next) -> Response {
    if Route::of(request.method(), request.uri().path()) != Route::Static {
        return next.run(request).await;
    }
    let mut response = assets.respond(request).await;
    let headers = response.headers_mut();
    for (name, value) in HARDENING {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}
