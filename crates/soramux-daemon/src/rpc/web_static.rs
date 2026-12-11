//! WebUI assets on the `--web` loopback bridge (docs/protocols/connectrpc-and-pty.md, ADR 0021).
//!
//! Only plain `GET` / `HEAD` requests outside `/ws/*` and `/soramux.*` reach this layer (see
//! [`Route`]). They need no bearer token: a browser navigation cannot send one, and the token
//! lives in the URL fragment, which the browser never transmits. The Host allowlist and
//! Origin exact match have already been enforced by the listener.
//!
//! Asset resolution precedence (ADR 0021 §2.1):
//! 1. Explicit `--web-dir <path>` disk directory (`tower-http`'s `ServeDir`: traversal-safe, SPA
//!    fallback to `index.html`).
//! 2. Compile-time `embed-web` bundle (`$OUT_DIR/embedded_web_assets.rs`), with SPA fallback to
//!    `index.html` on client routes and `404` on missing static assets.
//! 3. Minimal placeholder page on `GET /` and `404` elsewhere when neither source is available.

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse as _, Response};
use http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderValue};
use http::{HeaderName, Method, StatusCode};
use tower::ServiceExt as _;
use tower_http::services::{ServeDir, ServeFile};

use crate::rpc::Route;

#[cfg(feature = "embed-web")]
mod embedded_manifest {
    include!(concat!(env!("OUT_DIR"), "/embedded_web_assets.rs"));
}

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

/// Strict Content-Security-Policy applied to every served WebUI HTML / asset response (ADR 0021).
pub(crate) const WEB_UI_CSP: &str = "default-src 'self'; connect-src 'self' ws://127.0.0.1:* ws://localhost:* wss:; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; font-src 'self' data:; worker-src 'self'; manifest-src 'self'; frame-src 'self' http://*.localhost:* http://127.0.0.1:*; frame-ancestors 'self'; script-src 'self'; object-src 'none'; base-uri 'self'";

/// Immutable cache header for content-hashed Vite bundles under `/assets/*`.
const IMMUTABLE_ASSET_CACHE: &str = "public, max-age=31536000, immutable";

/// Response headers applied to every asset on the bridge. `SAMEORIGIN` lets the WebUI embed
/// same-origin sub-routes (such as `/settings` dialogs and `/inspector/...` embedded panes) in
/// multi-window iframes, while cross-origin framing remains blocked. The placeholder below instead
/// pins `frame-ancestors 'none'` because it has no sub-routes to embed.
const HARDENING: [(HeaderName, &str); 3] = [
    (http::header::REFERRER_POLICY, "no-referrer"),
    (http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (http::header::X_FRAME_OPTIONS, "SAMEORIGIN"),
];

/// In-memory asset slice entry `(relative_path, mime_type, bytes)`.
type EmbeddedAsset = (&'static str, &'static str, &'static [u8]);

/// The WebUI asset source.
#[derive(Debug)]
pub struct WebAssets {
    dir: Option<ServeDir<ServeFile>>,
    embedded: &'static [EmbeddedAsset],
}

impl WebAssets {
    /// Serves `dir` (already canonicalized) first, falling back to `embed-web` assets when
    /// compiled in, or the placeholder page when neither is present.
    pub fn new(dir: Option<PathBuf>) -> Self {
        #[cfg(feature = "embed-web")]
        let embedded: &'static [EmbeddedAsset] = embedded_manifest::EMBEDDED_WEB_ASSETS;
        #[cfg(not(feature = "embed-web"))]
        let embedded: &'static [EmbeddedAsset] = &[];

        Self {
            dir: dir.map(|dir| {
                let index = dir.join("index.html");
                ServeDir::new(dir)
                    .append_index_html_on_directories(true)
                    .fallback(ServeFile::new(index))
            }),
            embedded,
        }
    }

    #[cfg(test)]
    fn with_embedded_for_test(dir: Option<PathBuf>, embedded: &'static [EmbeddedAsset]) -> Self {
        let mut assets = Self::new(dir);
        assets.embedded = embedded;
        assets
    }

    async fn respond(&self, request: Request) -> Response {
        let req_path = request.uri().path().to_owned();
        let method = request.method().clone();

        if let Some(dir) = &self.dir {
            let served: Result<_, Infallible> = dir.clone().oneshot(request).await;
            let mut response = match served {
                Ok(response) => response.map(Body::new),
                Err(never) => match never {},
            };
            apply_web_ui_policy_headers(&req_path, &mut response);
            return response;
        }

        if !self.embedded.is_empty() {
            return serve_embedded_slice(self.embedded, &method, &req_path);
        }

        if req_path == "/" {
            let mut response = Html(PLACEHOLDER).into_response();
            let headers = response.headers_mut();
            headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            headers.insert(
                CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"),
            );
            response
        } else {
            (StatusCode::NOT_FOUND, "404 Not Found\n").into_response()
        }
    }
}

fn apply_web_ui_policy_headers(request_path: &str, response: &mut Response) {
    let status = response.status();
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(WEB_UI_CSP),
    );
    if status.is_success() || status == StatusCode::NOT_MODIFIED {
        let cache_value = if is_immutable_hashed_asset(request_path) {
            IMMUTABLE_ASSET_CACHE
        } else {
            "no-store"
        };
        headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache_value));
    }
}

fn is_immutable_hashed_asset(request_path: &str) -> bool {
    request_path.starts_with("/assets/") && !request_path.contains("..")
}

fn normalize_asset_path(raw_path: &str) -> Option<&str> {
    if raw_path.contains('\0') || raw_path.contains('\\') {
        return None;
    }
    let trimmed = raw_path.trim_start_matches('/');
    if trimmed.is_empty() {
        return Some("index.html");
    }
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return None;
        }
    }
    Some(trimmed)
}

fn looks_like_static_file(normalized_path: &str) -> bool {
    if normalized_path.starts_with("assets/") {
        return true;
    }
    let last_segment = normalized_path
        .rsplit_once('/')
        .map_or(normalized_path, |(_, leaf)| leaf);
    last_segment.contains('.')
}

fn serve_embedded_slice(
    table: &'static [EmbeddedAsset],
    method: &Method,
    raw_path: &str,
) -> Response {
    let Some(normalized) = normalize_asset_path(raw_path) else {
        return (StatusCode::NOT_FOUND, "404 Not Found\n").into_response();
    };

    let matched = find_embedded(table, normalized).or_else(|| {
        if looks_like_static_file(normalized) {
            None
        } else {
            find_embedded(table, "index.html")
        }
    });

    let Some((served_path, mime, bytes)) = matched else {
        return (StatusCode::NOT_FOUND, "404 Not Found\n").into_response();
    };

    let body = if *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    if let Ok(content_type) = HeaderValue::from_str(mime) {
        response.headers_mut().insert(CONTENT_TYPE, content_type);
    }
    let effective_cache_path = if served_path == "index.html" {
        "/index.html"
    } else {
        raw_path
    };
    apply_web_ui_policy_headers(effective_cache_path, &mut response);
    response
}

fn find_embedded(
    table: &'static [EmbeddedAsset],
    target: &str,
) -> Option<(&'static str, &'static str, &'static [u8])> {
    table
        .binary_search_by_key(&target, |(path, _, _)| *path)
        .ok()
        .map(|idx| table[idx])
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

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "unit tests build static HTTP requests and inspect headers"
)]
mod tests {
    use axum::Router;
    use axum::middleware::from_fn_with_state;
    use axum::routing::get;
    use http_body_util::BodyExt as _;

    use super::*;

    static SAMPLE_EMBEDDED: &[EmbeddedAsset] = &[
        (
            "assets/app-abc123.js",
            "text/javascript; charset=utf-8",
            b"console.log('embedded');",
        ),
        (
            "index.html",
            "text/html; charset=utf-8",
            b"<!doctype html><title>embedded-soramux</title>",
        ),
        (
            "manifest.webmanifest",
            "application/manifest+json; charset=utf-8",
            b"{\"name\":\"soramux\"}",
        ),
    ];

    fn test_router(assets: WebAssets) -> Router {
        Router::new()
            .route("/soramux.v1.ClusterService/Ping", get(|| async { "rpc" }))
            .layer(from_fn_with_state(Arc::new(assets), serve))
    }

    #[tokio::test]
    async fn embedded_assets_serve_immutable_bundles_and_spa_fallback_with_csp() {
        let app = test_router(WebAssets::with_embedded_for_test(None, SAMPLE_EMBEDDED));

        // Hashed bundle under /assets/* gets 1-year immutable Cache-Control + strict CSP.
        let bundle_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/assets/app-abc123.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bundle_res.status(), StatusCode::OK);
        assert_eq!(
            bundle_res.headers().get(CACHE_CONTROL).unwrap(),
            IMMUTABLE_ASSET_CACHE
        );
        assert_eq!(
            bundle_res.headers().get(CONTENT_SECURITY_POLICY).unwrap(),
            WEB_UI_CSP
        );
        let bytes = bundle_res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], b"console.log('embedded');");

        // Extensionless client route falls back to index.html with Cache-Control: no-store.
        let spa_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/session/sess-01")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(spa_res.status(), StatusCode::OK);
        assert_eq!(spa_res.headers().get(CACHE_CONTROL).unwrap(), "no-store");
        let spa_bytes = spa_res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            &spa_bytes[..],
            b"<!doctype html><title>embedded-soramux</title>"
        );

        // Missing hashed chunk returns 404 rather than HTML.
        let missing_res = app
            .oneshot(
                Request::builder()
                    .uri("/assets/missing-chunk.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing_res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn disk_web_dir_overrides_embedded_bundle() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("index.html"),
            "<!doctype html><title>disk-override</title>",
        )
        .unwrap();

        let app = test_router(WebAssets::with_embedded_for_test(
            Some(dir.path().to_path_buf()),
            SAMPLE_EMBEDDED,
        ));
        let res = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers().get(CONTENT_SECURITY_POLICY).unwrap(),
            WEB_UI_CSP
        );
        let body = res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"<!doctype html><title>disk-override</title>");
    }
}
