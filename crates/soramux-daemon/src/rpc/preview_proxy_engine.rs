//! Isolated-origin loopback HTTP/1.1 + WebSocket HMR reverse proxy, port scanner,
//! and opt-in Design Mode DOM inspector injection (ADR 0018).

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use http::header::{
    ACCEPT_ENCODING, CACHE_CONTROL, CONNECTION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE,
    COOKIE, ETAG, HOST, LOCATION, ORIGIN, SET_COOKIE, TRANSFER_ENCODING, UPGRADE,
};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use soramux_core::proto::PreviewEndpoint;
use soramux_transport::WebToken;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// One-time query parameter minted in `PreviewEndpoint.local_preview_url`.
pub(super) const PREVIEW_TICKET_PARAM: &str = "__soramux_preview_ticket";

/// `HttpOnly` cookie set on the isolated preview origin after ticket exchange.
pub(super) const PREVIEW_AUTH_COOKIE: &str = "__soramux_preview_auth";

/// Virtual path serving the zero-dependency Design Mode DOM picker script.
pub(super) const INSPECTOR_SCRIPT_PATH: &str = "/__soramux_inspector.js";

/// Script tag injected before `</body>` when `design_mode_enabled == true`.
const INSPECTOR_SCRIPT_TAG: &str = "<script defer src=\"/__soramux_inspector.js\"></script>";

/// Maximum uncompressed HTML response buffered for Design Mode script injection (8 MiB).
const MAX_INJECTABLE_HTML_BYTES: usize = 8 * 1024 * 1024;

/// Default lower bound of the Linux ephemeral port range when `/proc/sys` is unreadable.
const DEFAULT_EPHEMERAL_PORT_LOW: u16 = 32_768;

/// Common database/cache ports skipped during blind `/proc/net/tcp` scanning unless
/// explicitly announced as `http://...` in the session scrollback or transcript.
const NON_HTTP_INFRA_PORTS: &[u16] = &[3306, 5432, 5672, 6379, 9042, 11211, 27017];

/// Self-contained (< 6 KiB, zero dependencies) DOM hover highlighter and element picker.
const INSPECTOR_JS: &str = r##"(function () {
  if (window.__soramuxInspectorInstalled) return;
  window.__soramuxInspectorInstalled = true;

  var armed = true;
  var overlay = null;
  var badge = null;

  function ensureOverlay() {
    if (overlay && document.documentElement.contains(overlay)) return;
    overlay = document.createElement("div");
    overlay.setAttribute("data-soramux-inspector", "overlay");
    overlay.style.cssText =
      "position:fixed;pointer-events:none;z-index:2147483646;display:none;" +
      "border:2px solid #38bdf8;background:rgba(56,189,248,0.12);box-sizing:border-box;" +
      "transition:all 40ms ease-out;";
    badge = document.createElement("div");
    badge.setAttribute("data-soramux-inspector", "badge");
    badge.style.cssText =
      "position:fixed;pointer-events:none;z-index:2147483647;display:none;" +
      "background:#090d16;color:#e2e8f0;border:1px solid #38bdf8;padding:2px 6px;" +
      "font:500 11px/1.35 ui-monospace,SFMono-Regular,Menlo,monospace;white-space:nowrap;" +
      "max-width:360px;overflow:hidden;text-overflow:ellipsis;";
    document.documentElement.appendChild(overlay);
    document.documentElement.appendChild(badge);
  }

  function hideOverlay() {
    if (overlay) overlay.style.display = "none";
    if (badge) badge.style.display = "none";
  }

  function isInspectorNode(node) {
    return !!(node && node.closest && node.closest("[data-soramux-inspector]"));
  }

  function cssEscapeIdent(raw) {
    if (window.CSS && typeof window.CSS.escape === "function") {
      return window.CSS.escape(raw);
    }
    return String(raw).replace(/[^a-zA-Z0-9_-]/g, "\\$&");
  }

  function safeClasses(el) {
    if (!el.classList) return [];
    var out = [];
    for (var i = 0; i < el.classList.length && out.length < 8; i++) {
      var cls = el.classList[i];
      if (cls && cls.length <= 48) out.push(cls);
    }
    return out;
  }

  function computeSelector(el) {
    if (!el || el.nodeType !== 1) return "body";
    if (el.id && document.querySelectorAll("#" + cssEscapeIdent(el.id)).length === 1) {
      return "#" + cssEscapeIdent(el.id);
    }
    var parts = [];
    var cur = el;
    var depth = 0;
    while (cur && cur.nodeType === 1 && depth < 5) {
      var tag = cur.tagName.toLowerCase();
      if (cur.id && document.querySelectorAll("#" + cssEscapeIdent(cur.id)).length === 1) {
        parts.unshift("#" + cssEscapeIdent(cur.id));
        break;
      }
      var seg = tag;
      var classes = safeClasses(cur).slice(0, 2);
      for (var c = 0; c < classes.length; c++) {
        seg += "." + cssEscapeIdent(classes[c]);
      }
      var parent = cur.parentElement;
      if (parent) {
        var siblings = [];
        for (var k = 0; k < parent.children.length; k++) {
          if (parent.children[k].tagName === cur.tagName) siblings.push(parent.children[k]);
        }
        if (siblings.length > 1) {
          seg += ":nth-of-type(" + (siblings.indexOf(cur) + 1) + ")";
        }
      }
      parts.unshift(seg);
      if (tag === "body" || tag === "main") break;
      cur = parent;
      depth++;
    }
    return parts.join(" > ") || el.tagName.toLowerCase();
  }

  function isSensitiveElement(el) {
    var tag = el.tagName ? el.tagName.toLowerCase() : "";
    if (tag === "input") {
      var type = (el.getAttribute("type") || "").toLowerCase();
      if (type === "password" || type === "hidden") return true;
    }
    return (
      el.hasAttribute("data-token") ||
      el.hasAttribute("data-secret") ||
      !!(el.closest && el.closest("[data-secret],[data-token]"))
    );
  }

  function extractTextExcerpt(el) {
    if (isSensitiveElement(el)) return "[redacted]";
    var clone = el.cloneNode(true);
    if (clone.querySelectorAll) {
      var secrets = clone.querySelectorAll(
        'input[type="password"],input[type="hidden"],[data-token],[data-secret]'
      );
      for (var i = 0; i < secrets.length; i++) {
        secrets[i].remove();
      }
    }
    var raw = (clone.textContent || "").replace(/\s+/g, " ").trim();
    return raw.length > 200 ? raw.slice(0, 200) + "…" : raw;
  }

  function detectFrameworkSource(el) {
    var cur = el;
    var depth = 0;
    while (cur && cur.nodeType === 1 && depth < 6) {
      var attr =
        cur.getAttribute("data-insp-path") ||
        cur.getAttribute("data-source-loc") ||
        cur.getAttribute("data-v-inspector") ||
        cur.getAttribute("data-sentry-source-file");
      if (attr) return String(attr).slice(0, 200);
      cur = cur.parentElement;
      depth++;
    }
    return "";
  }

  function updateHighlight(el) {
    if (!armed || !el || el.nodeType !== 1 || isInspectorNode(el)) {
      hideOverlay();
      return;
    }
    ensureOverlay();
    var rect = el.getBoundingClientRect();
    overlay.style.display = "block";
    overlay.style.left = Math.round(rect.left) + "px";
    overlay.style.top = Math.round(rect.top) + "px";
    overlay.style.width = Math.max(0, Math.round(rect.width)) + "px";
    overlay.style.height = Math.max(0, Math.round(rect.height)) + "px";

    var tag = el.tagName.toLowerCase();
    var classes = safeClasses(el).slice(0, 2);
    var label = "<" + tag + (classes.length ? "." + classes.join(".") : "") + "> · " +
      Math.round(rect.width) + " × " + Math.round(rect.height);
    badge.textContent = label;
    badge.style.display = "block";
    var badgeTop = rect.top >= 24 ? rect.top - 22 : Math.min(window.innerHeight - 22, rect.bottom + 4);
    badge.style.left = Math.max(4, Math.min(window.innerWidth - 260, Math.round(rect.left))) + "px";
    badge.style.top = Math.max(4, Math.round(badgeTop)) + "px";
  }

  document.addEventListener(
    "mousemove",
    function (event) {
      if (!armed) return;
      updateHighlight(event.target);
    },
    true
  );

  document.addEventListener(
    "scroll",
    function () {
      hideOverlay();
    },
    true
  );

  document.addEventListener(
    "keydown",
    function (event) {
      if (event.key === "Escape") hideOverlay();
    },
    true
  );

  document.addEventListener(
    "click",
    function (event) {
      if (!armed) return;
      var el = event.target;
      if (!el || el.nodeType !== 1 || isInspectorNode(el)) return;
      event.preventDefault();
      event.stopPropagation();

      var rect = el.getBoundingClientRect();
      var cs = window.getComputedStyle(el);
      var payload = {
        selector: computeSelector(el),
        tagName: el.tagName.toLowerCase(),
        id: el.id || "",
        classes: safeClasses(el),
        textExcerpt: extractTextExcerpt(el),
        role: el.getAttribute("role") || "",
        ariaLabel: isSensitiveElement(el) ? "" : (el.getAttribute("aria-label") || "").slice(0, 120),
        frameworkSource: detectFrameworkSource(el),
        pagePath: window.location.pathname + window.location.search,
        boundingBox: {
          x: Math.round(rect.left),
          y: Math.round(rect.top),
          width: Math.round(rect.width),
          height: Math.round(rect.height)
        },
        computedStyles: {
          display: cs.display || "",
          position: cs.position || "",
          color: cs.color || "",
          backgroundColor: cs.backgroundColor || "",
          fontSize: cs.fontSize || "",
          fontWeight: cs.fontWeight || "",
          padding: cs.padding || "",
          margin: cs.margin || "",
          borderRadius: cs.borderRadius || "",
          gap: cs.gap || ""
        }
      };
      if (window.parent && window.parent !== window) {
        window.parent.postMessage(
          { type: "soramux:design-element-picked", element: payload },
          "*"
        );
      }
    },
    true
  );

  window.addEventListener("message", function (event) {
    var data = event && event.data;
    if (!data || typeof data !== "object") return;
    if (data.type === "soramux:design-mode-set" && typeof data.enabled === "boolean") {
      armed = data.enabled;
      if (!armed) hideOverlay();
    }
  });
})();
"##;

/// Passively discovered listening port candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DetectedPort {
    pub(crate) port: u16,
    pub(crate) label: String,
}

/// Active isolated-origin loopback reverse proxy tunnel.
#[derive(Debug)]
pub(super) struct PreviewTunnelHandle {
    pub(super) tunnel_id: String,
    pub(super) session_id: String,
    pub(super) target_port: u16,
    pub(super) preview_port: u16,
    local_preview_url: String,
    label: Arc<Mutex<String>>,
    design_mode_enabled: Arc<AtomicBool>,
    pub(super) detected_unix_ms: i64,
    shutdown: CancellationToken,
    server_task: JoinHandle<()>,
}

#[derive(Clone)]
struct ProxyState {
    target_port: u16,
    preview_port: u16,
    ticket: WebToken,
    cookie_token: WebToken,
    design_mode_enabled: Arc<AtomicBool>,
    shutdown: CancellationToken,
}

impl PreviewTunnelHandle {
    /// Binds an isolated `127.0.0.1:0` loopback listener and starts serving the reverse proxy.
    pub(super) async fn bind_and_serve(
        session_id: String,
        target_port: u16,
        label: String,
        design_mode: bool,
        detected_unix_ms: i64,
        parent_shutdown: CancellationToken,
    ) -> Result<Self, String> {
        let ticket = WebToken::generate().map_err(|e| format!("generating preview ticket: {e}"))?;
        let cookie_token =
            WebToken::generate().map_err(|e| format!("generating preview cookie: {e}"))?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|e| format!("binding preview listener: {e}"))?;
        let bound_addr: SocketAddr = listener
            .local_addr()
            .map_err(|e| format!("reading preview listener addr: {e}"))?;
        let preview_port = bound_addr.port();

        let tunnel_id = format!("tun_{}", uuid::Uuid::now_v7());
        let local_preview_url = format!(
            "http://127.0.0.1:{preview_port}/?{PREVIEW_TICKET_PARAM}={}",
            ticket.expose()
        );
        let design_mode_enabled = Arc::new(AtomicBool::new(design_mode));
        let label_state = Arc::new(Mutex::new(label));
        let shutdown = parent_shutdown.child_token();

        let state = Arc::new(ProxyState {
            target_port,
            preview_port,
            ticket,
            cookie_token,
            design_mode_enabled: Arc::clone(&design_mode_enabled),
            shutdown: shutdown.clone(),
        });

        let accept_shutdown = shutdown.clone();
        let server_task = tokio::spawn(async move {
            serve_preview_listener(listener, state, accept_shutdown).await;
        });

        Ok(Self {
            tunnel_id,
            session_id,
            target_port,
            preview_port,
            local_preview_url,
            label: label_state,
            design_mode_enabled,
            detected_unix_ms,
            shutdown,
            server_task,
        })
    }

    /// Updates `design_mode_enabled` and optional label in-place without rotating the origin.
    pub(super) fn update_settings(&self, label: &str, design_mode: bool) {
        self.design_mode_enabled
            .store(design_mode, Ordering::Release);
        if !label.trim().is_empty() {
            let mut guard = self
                .label
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.clear();
            guard.push_str(label.trim());
        }
    }

    /// Snapshots this tunnel into the protobuf [`PreviewEndpoint`] message.
    pub(super) fn to_proto(&self) -> PreviewEndpoint {
        let label = self
            .label
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        PreviewEndpoint {
            tunnel_id: self.tunnel_id.clone(),
            session_id: self.session_id.clone(),
            target_port: u32::from(self.target_port),
            label,
            local_preview_url: self.local_preview_url.clone(),
            design_mode_enabled: self.design_mode_enabled.load(Ordering::Acquire),
            active: true,
            detected_unix_ms: self.detected_unix_ms,
            ..Default::default()
        }
    }

    /// Stops accepting connections and cancels active proxied streams.
    pub(super) fn close(self) {
        self.shutdown.cancel();
        self.server_task.abort();
    }
}

async fn serve_preview_listener(
    listener: TcpListener,
    state: Arc<ProxyState>,
    shutdown: CancellationToken,
) {
    loop {
        let accepted = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            res = listener.accept() => res,
        };
        let Ok((stream, _peer)) = accepted else {
            continue;
        };
        let _ = stream.set_nodelay(true);
        let conn_state = Arc::clone(&state);
        let conn_shutdown = shutdown.clone();
        tokio::spawn(async move {
            let service = service_fn(move |req: Request<Incoming>| {
                let req_state = Arc::clone(&conn_state);
                async move { Ok::<_, Infallible>(handle_proxy_request(req, &req_state).await) }
            });
            let conn = hyper::server::conn::http1::Builder::new()
                .preserve_header_case(true)
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades();
            tokio::select! {
                biased;
                () = conn_shutdown.cancelled() => {}
                _ = conn => {}
            }
        });
    }
}

async fn handle_proxy_request(req: Request<Incoming>, state: &ProxyState) -> Response<Body> {
    if !has_allowed_host(&req, state.preview_port) {
        return plain_response(
            StatusCode::FORBIDDEN,
            "403 Forbidden: invalid preview Host header",
        );
    }

    let ws_upgrade = is_websocket_upgrade(req.headers());
    if let Some(presented_ticket) = extract_ticket_param(req.uri().query()) {
        if !state.ticket.verify(&presented_ticket) {
            return plain_response(
                StatusCode::UNAUTHORIZED,
                "401 Unauthorized: invalid preview ticket",
            );
        }
        if !ws_upgrade {
            return ticket_exchange_redirect(req.uri(), state.cookie_token.expose());
        }
    } else if !has_valid_auth_cookie(req.headers(), &state.cookie_token) {
        return plain_response(
            StatusCode::UNAUTHORIZED,
            "401 Unauthorized: preview authentication required",
        );
    }

    let design_mode = state.design_mode_enabled.load(Ordering::Acquire);
    if design_mode && req.method() == Method::GET && req.uri().path() == INSPECTOR_SCRIPT_PATH {
        return inspector_script_response();
    }

    if ws_upgrade {
        return Box::pin(proxy_websocket_upgrade(req, state)).await;
    }

    Box::pin(proxy_http_request(req, state, design_mode)).await
}

fn plain_response(status: StatusCode, text: &'static str) -> Response<Body> {
    let mut response = Response::new(Body::from(text));
    *response.status_mut() = status;
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn inspector_script_response() -> Response<Body> {
    let mut response = Response::new(Body::from(INSPECTOR_JS));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn ticket_exchange_redirect(uri: &Uri, cookie_value: &str) -> Response<Body> {
    let location = clean_location_without_ticket(uri);
    let cookie = format!("{PREVIEW_AUTH_COOKIE}={cookie_value}; HttpOnly; SameSite=Lax; Path=/");
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::FOUND;
    if let Ok(loc) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(LOCATION, loc);
    } else {
        response
            .headers_mut()
            .insert(LOCATION, HeaderValue::from_static("/"));
    }
    if let Ok(set_cookie) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(SET_COOKIE, set_cookie);
    }
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn has_allowed_host(req: &Request<Incoming>, preview_port: u16) -> bool {
    let mut hosts = req.headers().get_all(HOST).iter();
    let Some(first) = hosts.next() else {
        return req
            .uri()
            .authority()
            .is_some_and(|auth| is_allowed_host_authority(auth.as_str(), preview_port));
    };
    if hosts.next().is_some() {
        return false;
    }
    first
        .to_str()
        .is_ok_and(|host| is_allowed_host_authority(host, preview_port))
}

fn is_allowed_host_authority(authority: &str, port: u16) -> bool {
    let expected = [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ];
    expected
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(authority))
}

fn extract_ticket_param(query: Option<&str>) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key == PREVIEW_TICKET_PARAM {
            return Some(value.to_owned());
        }
    }
    None
}

fn clean_location_without_ticket(uri: &Uri) -> String {
    let path = if uri.path().is_empty() {
        "/"
    } else {
        uri.path()
    };
    let Some(query) = uri.query() else {
        return path.to_owned();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            !pair.is_empty()
                && pair.split_once('=').map_or(*pair, |(k, _)| k) != PREVIEW_TICKET_PARAM
        })
        .collect();
    if kept.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{}", kept.join("&"))
    }
}

fn has_valid_auth_cookie(headers: &HeaderMap, expected: &WebToken) -> bool {
    for header in headers.get_all(COOKIE) {
        let Ok(raw) = header.to_str() else {
            continue;
        };
        for segment in raw.split(';') {
            let trimmed = segment.trim();
            if let Some((name, value)) = trimmed.split_once('=')
                && name.trim() == PREVIEW_AUTH_COOKIE
                && expected.verify(value.trim())
            {
                return true;
            }
        }
    }
    false
}

fn strip_preview_cookie(raw_cookie: &str) -> Option<String> {
    let kept: Vec<&str> = raw_cookie
        .split(';')
        .map(str::trim)
        .filter(|segment| {
            !segment.is_empty()
                && segment
                    .split_once('=')
                    .map_or(*segment, |(name, _)| name.trim())
                    != PREVIEW_AUTH_COOKIE
        })
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join("; "))
    }
}

fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    let has_upgrade_conn = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
    let is_ws = headers
        .get(UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("websocket"));
    has_upgrade_conn && is_ws
}

fn is_hop_by_hop_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn forward_request_headers(
    src: &HeaderMap,
    dst: &mut HeaderMap,
    target_port: u16,
    preview_port: u16,
    preserve_upgrade: bool,
    force_identity_encoding: bool,
) {
    let mut forwarded_cookies: Vec<String> = Vec::new();
    for (name, value) in src {
        if name == HOST || name == CONTENT_LENGTH {
            continue;
        }
        if name == COOKIE {
            if let Ok(raw) = value.to_str()
                && let Some(cleaned) = strip_preview_cookie(raw)
            {
                forwarded_cookies.push(cleaned);
            }
            continue;
        }
        if !preserve_upgrade && is_hop_by_hop_header(name) {
            continue;
        }
        if name == ORIGIN
            && let Ok(origin) = value.to_str()
            && is_preview_loopback_origin(origin, preview_port)
        {
            if let Ok(rewritten) = HeaderValue::from_str(&format!("http://127.0.0.1:{target_port}"))
            {
                dst.insert(ORIGIN, rewritten);
            }
            continue;
        }
        dst.append(name.clone(), value.clone());
    }
    if !forwarded_cookies.is_empty()
        && let Ok(joined) = HeaderValue::from_str(&forwarded_cookies.join("; "))
    {
        dst.insert(COOKIE, joined);
    }
    if let Ok(host_val) = HeaderValue::from_str(&format!("127.0.0.1:{target_port}")) {
        dst.insert(HOST, host_val);
    }
    if force_identity_encoding {
        dst.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    }
}

fn is_preview_loopback_origin(origin: &str, preview_port: u16) -> bool {
    let candidates = [
        format!("http://127.0.0.1:{preview_port}"),
        format!("http://localhost:{preview_port}"),
        format!("http://[::1]:{preview_port}"),
    ];
    candidates
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(origin))
}

fn upstream_target_uri(uri: &Uri) -> String {
    let clean = clean_location_without_ticket(uri);
    if clean.is_empty() {
        "/".to_owned()
    } else {
        clean
    }
}

async fn proxy_websocket_upgrade(mut req: Request<Incoming>, state: &ProxyState) -> Response<Body> {
    let Ok(upstream_tcp) = TcpStream::connect((Ipv4Addr::LOCALHOST, state.target_port)).await
    else {
        return plain_response(
            StatusCode::BAD_GATEWAY,
            "502 Bad Gateway: upstream dev server is not listening",
        );
    };
    let _ = upstream_tcp.set_nodelay(true);

    let Ok((mut sender, conn)) =
        hyper::client::conn::http1::handshake(TokioIo::new(upstream_tcp)).await
    else {
        return plain_response(
            StatusCode::BAD_GATEWAY,
            "502 Bad Gateway: upstream HTTP handshake failed",
        );
    };
    let conn_shutdown = state.shutdown.clone();
    tokio::spawn(async move {
        let upgraded = conn.with_upgrades();
        tokio::select! {
            biased;
            () = conn_shutdown.cancelled() => {}
            _ = upgraded => {}
        }
    });

    let target_uri = upstream_target_uri(req.uri());
    let mut upstream_req = Request::new(Full::new(Bytes::new()));
    *upstream_req.method_mut() = req.method().clone();
    if let Ok(parsed_uri) = target_uri.parse::<Uri>() {
        *upstream_req.uri_mut() = parsed_uri;
    }
    forward_request_headers(
        req.headers(),
        upstream_req.headers_mut(),
        state.target_port,
        state.preview_port,
        true,
        false,
    );

    let client_upgrade = hyper::upgrade::on(&mut req);
    let Ok(mut upstream_response) = sender.send_request(upstream_req).await else {
        return plain_response(
            StatusCode::BAD_GATEWAY,
            "502 Bad Gateway: upstream WebSocket request failed",
        );
    };

    if upstream_response.status() != StatusCode::SWITCHING_PROTOCOLS {
        let status = upstream_response.status();
        let headers = upstream_response.headers().clone();
        let body_bytes = upstream_response
            .into_body()
            .collect()
            .await
            .map_or_else(|_| Bytes::new(), http_body_util::Collected::to_bytes);
        let mut out = Response::new(Body::from(body_bytes));
        *out.status_mut() = status;
        *out.headers_mut() = headers;
        return out;
    }

    let response_headers = upstream_response.headers().clone();
    let upstream_upgrade = hyper::upgrade::on(&mut upstream_response);
    let relay_shutdown = state.shutdown.clone();
    tokio::spawn(async move {
        let joined = tokio::select! {
            biased;
            () = relay_shutdown.cancelled() => return,
            pair = async { tokio::join!(client_upgrade, upstream_upgrade) } => pair,
        };
        if let (Ok(client_io), Ok(upstream_io)) = joined {
            let mut client_io = TokioIo::new(client_io);
            let mut upstream_io = TokioIo::new(upstream_io);
            tokio::select! {
                biased;
                () = relay_shutdown.cancelled() => {}
                _ = tokio::io::copy_bidirectional(&mut client_io, &mut upstream_io) => {}
            }
        }
    });

    let mut out = Response::new(Body::empty());
    *out.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    *out.headers_mut() = response_headers;
    out
}

async fn proxy_http_request(
    req: Request<Incoming>,
    state: &ProxyState,
    design_mode: bool,
) -> Response<Body> {
    let Ok(upstream_tcp) = TcpStream::connect((Ipv4Addr::LOCALHOST, state.target_port)).await
    else {
        return plain_response(
            StatusCode::BAD_GATEWAY,
            "502 Bad Gateway: upstream dev server is not listening",
        );
    };
    let _ = upstream_tcp.set_nodelay(true);

    let Ok((mut sender, conn)) =
        hyper::client::conn::http1::handshake(TokioIo::new(upstream_tcp)).await
    else {
        return plain_response(
            StatusCode::BAD_GATEWAY,
            "502 Bad Gateway: upstream HTTP handshake failed",
        );
    };
    let conn_shutdown = state.shutdown.clone();
    tokio::spawn(async move {
        tokio::select! {
            biased;
            () = conn_shutdown.cancelled() => {}
            _ = conn => {}
        }
    });

    let method = req.method().clone();
    let target_uri = upstream_target_uri(req.uri());
    let req_headers = req.headers().clone();
    let mut upstream_req = Request::new(req.into_body());
    *upstream_req.method_mut() = method.clone();
    if let Ok(parsed_uri) = target_uri.parse::<Uri>() {
        *upstream_req.uri_mut() = parsed_uri;
    }
    forward_request_headers(
        &req_headers,
        upstream_req.headers_mut(),
        state.target_port,
        state.preview_port,
        false,
        design_mode,
    );
    if let Some(content_len) = req_headers.get(CONTENT_LENGTH) {
        upstream_req
            .headers_mut()
            .insert(CONTENT_LENGTH, content_len.clone());
    }

    let Ok(upstream_response) = sender.send_request(upstream_req).await else {
        return plain_response(
            StatusCode::BAD_GATEWAY,
            "502 Bad Gateway: upstream request failed",
        );
    };

    let status = upstream_response.status();
    let mut out_headers = sanitize_response_headers(
        upstream_response.headers(),
        state.target_port,
        state.preview_port,
    );
    let body = upstream_response.into_body();

    if should_inject_inspector(&method, status, &out_headers, design_mode) {
        let Ok(collected) = Limited::new(body, MAX_INJECTABLE_HTML_BYTES)
            .collect()
            .await
        else {
            return plain_response(
                StatusCode::BAD_GATEWAY,
                "502 Bad Gateway: failed reading upstream HTML body",
            );
        };
        let injected = inject_inspector_script(&collected.to_bytes());
        out_headers.remove(TRANSFER_ENCODING);
        out_headers.remove(ETAG);
        out_headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Ok(len_val) = HeaderValue::from_str(&injected.len().to_string()) {
            out_headers.insert(CONTENT_LENGTH, len_val);
        }
        let mut out = Response::new(Body::from(injected));
        *out.status_mut() = status;
        *out.headers_mut() = out_headers;
        return out;
    }

    let mut out = Response::new(Body::new(body));
    *out.status_mut() = status;
    *out.headers_mut() = out_headers;
    out
}

fn sanitize_response_headers(src: &HeaderMap, target_port: u16, preview_port: u16) -> HeaderMap {
    let mut dst = HeaderMap::new();
    for (name, value) in src {
        if is_hop_by_hop_header(name) || name.as_str().eq_ignore_ascii_case("x-frame-options") {
            continue;
        }
        if name == LOCATION
            && let Ok(loc) = value.to_str()
            && let Some(rewritten) = rewrite_upstream_location(loc, target_port, preview_port)
            && let Ok(hv) = HeaderValue::from_str(&rewritten)
        {
            dst.insert(LOCATION, hv);
            continue;
        }
        dst.append(name.clone(), value.clone());
    }
    dst
}

fn rewrite_upstream_location(
    location: &str,
    target_port: u16,
    preview_port: u16,
) -> Option<String> {
    let prefixes = [
        format!("http://127.0.0.1:{target_port}"),
        format!("http://localhost:{target_port}"),
        format!("http://[::1]:{target_port}"),
    ];
    for prefix in &prefixes {
        if location.len() >= prefix.len() && location[..prefix.len()].eq_ignore_ascii_case(prefix) {
            let suffix = &location[prefix.len()..];
            let normalized_suffix = if suffix.is_empty() { "/" } else { suffix };
            return Some(format!(
                "http://127.0.0.1:{preview_port}{normalized_suffix}"
            ));
        }
    }
    None
}

fn should_inject_inspector(
    method: &Method,
    status: StatusCode,
    headers: &HeaderMap,
    design_mode: bool,
) -> bool {
    if !design_mode
        || *method == Method::HEAD
        || status.is_informational()
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::NOT_MODIFIED
    {
        return false;
    }
    let is_html = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            let media_type = ct.split(';').next().unwrap_or("").trim();
            media_type.eq_ignore_ascii_case("text/html")
        });
    if !is_html {
        return false;
    }
    headers
        .get(CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_none_or(|enc| {
            let trimmed = enc.trim();
            trimmed.is_empty() || trimmed.eq_ignore_ascii_case("identity")
        })
}

/// Injects `<script defer src="/__soramux_inspector.js"></script>` before `</body>`
/// (case-insensitive), falling back to `</html>` or the end of the document.
pub(super) fn inject_inspector_script(html: &[u8]) -> Bytes {
    if contains_ascii_case_insensitive(html, b"/__soramux_inspector.js") {
        return Bytes::copy_from_slice(html);
    }
    let insert_at = rfind_ascii_case_insensitive(html, b"</body>")
        .or_else(|| rfind_ascii_case_insensitive(html, b"</html>"))
        .unwrap_or(html.len());
    let tag = INSPECTOR_SCRIPT_TAG.as_bytes();
    let mut out = Vec::with_capacity(html.len() + tag.len());
    out.extend_from_slice(&html[..insert_at]);
    out.extend_from_slice(tag);
    out.extend_from_slice(&html[insert_at..]);
    Bytes::from(out)
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    rfind_ascii_case_insensitive(haystack, needle).is_some()
}

fn rfind_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .rev()
        .find(|&idx| haystack[idx..idx + needle.len()].eq_ignore_ascii_case(needle))
}

/// Infers a concise framework or protocol label for a dev-server port.
pub(super) const fn infer_port_label(port: u16) -> &'static str {
    match port {
        3000 | 3001 => "next/dev",
        4173 => "vite/preview",
        4200 => "angular",
        4321 => "astro",
        5173 | 5174 => "vite",
        6006 => "storybook",
        8000 => "python/http",
        8787 => "wrangler",
        _ => "http",
    }
}

/// Strips ANSI terminal CSI escape sequences so dev-server URLs with colored ports parse cleanly.
fn strip_ansi_codes(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            i += 2;
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Extracts `http://(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\]):(\d{2,5})` endpoints
/// and nearby framework hints from PTY scrollback or transcript text.
pub(super) fn extract_ports_from_text(text: &str) -> Vec<DetectedPort> {
    const HOSTS: &[&str] = &["localhost:", "127.0.0.1:", "0.0.0.0:", "[::1]:", "[::]:"];

    let cleaned = strip_ansi_codes(text);
    let mut found: BTreeMap<u16, String> = BTreeMap::new();
    let context_hint = infer_hint_from_banner(&cleaned);

    for line in cleaned.lines() {
        let line_hint = infer_hint_from_banner(line).or(context_hint);
        let lower = line.to_ascii_lowercase();
        let mut cursor = 0;
        while let Some(rel) = lower[cursor..].find("http://") {
            let after_scheme = cursor + rel + "http://".len();
            let rest = &lower[after_scheme..];
            if let Some(host_prefix) = HOSTS.iter().find(|h| rest.starts_with(**h)) {
                let port_str_start = after_scheme + host_prefix.len();
                let digits: String = lower[port_str_start..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                if (2..=5).contains(&digits.len())
                    && let Ok(port) = digits.parse::<u16>()
                    && port > 0
                {
                    let label = line_hint
                        .unwrap_or_else(|| infer_port_label(port))
                        .to_owned();
                    found.entry(port).or_insert(label);
                }
            }
            cursor = after_scheme;
        }
    }

    found
        .into_iter()
        .map(|(port, label)| DetectedPort { port, label })
        .collect()
}

fn infer_hint_from_banner(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("vite") {
        Some("vite")
    } else if lower.contains("next.js") || lower.contains("next dev") {
        Some("next/dev")
    } else if lower.contains("astro") {
        Some("astro")
    } else if lower.contains("storybook") {
        Some("storybook")
    } else if lower.contains("wrangler") {
        Some("wrangler")
    } else if lower.contains("angular") {
        Some("angular")
    } else {
        None
    }
}

/// Parses Linux `/proc/net/tcp` or `/proc/net/tcp6` rows in `0A` (`TCP_LISTEN`) state,
/// keeping loopback and wildcard local listeners on non-privileged ports (`>= 1024`).
pub(super) fn parse_proc_net_tcp(contents: &str, is_ipv6: bool) -> Vec<u16> {
    let mut ports = BTreeSet::new();
    for (idx, line) in contents.lines().enumerate() {
        if idx == 0 {
            continue;
        }
        let mut cols = line.split_whitespace();
        let _slot = cols.next();
        let Some(local_addr) = cols.next() else {
            continue;
        };
        let _rem_addr = cols.next();
        let Some(state) = cols.next() else {
            continue;
        };
        if !state.eq_ignore_ascii_case("0A") {
            continue;
        }
        let Some((ip_hex, port_hex)) = local_addr.split_once(':') else {
            continue;
        };
        if !is_local_or_wildcard_proc_ip(ip_hex, is_ipv6) {
            continue;
        }
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        if port >= 1024 {
            ports.insert(port);
        }
    }
    ports.into_iter().collect()
}

fn is_local_or_wildcard_proc_ip(ip_hex: &str, is_ipv6: bool) -> bool {
    if !is_ipv6 {
        if ip_hex.len() != 8 {
            return false;
        }
        // `00000000` (0.0.0.0), little-endian `..7F` (127.x.x.x on x86/ARM), or big-endian `7F..`.
        return ip_hex == "00000000"
            || ip_hex[6..8].eq_ignore_ascii_case("7F")
            || ip_hex[0..2].eq_ignore_ascii_case("7F");
    }
    if ip_hex.len() != 32 {
        return false;
    }
    // `::` (all zeros), `::1` (little-endian word 3 = `01000000` or big-endian `...0001`),
    // or IPv4-mapped `::ffff:127.0.0.1`.
    ip_hex.bytes().all(|b| b == b'0')
        || ip_hex.eq_ignore_ascii_case("00000000000000000000000001000000")
        || ip_hex.eq_ignore_ascii_case("00000000000000000000000000000001")
        || (ip_hex[16..24].eq_ignore_ascii_case("FFFF0000")
            && ip_hex[30..32].eq_ignore_ascii_case("7F"))
}

/// Reads Linux `/proc/net/tcp` and `/proc/net/tcp6` listening dev-server ports,
/// filtering out OS ephemeral ports and excluded daemon/tunnel ports.
pub(super) async fn scan_linux_listening_ports(excluded_ports: &BTreeSet<u16>) -> Vec<u16> {
    let ephemeral_low = read_ephemeral_port_low().await;
    let (tcp4, tcp6) = tokio::join!(
        tokio::fs::read_to_string("/proc/net/tcp"),
        tokio::fs::read_to_string("/proc/net/tcp6"),
    );
    let mut ports = BTreeSet::new();
    if let Ok(contents) = tcp4 {
        for port in parse_proc_net_tcp(&contents, false) {
            if port < ephemeral_low
                && !excluded_ports.contains(&port)
                && !NON_HTTP_INFRA_PORTS.contains(&port)
            {
                ports.insert(port);
            }
        }
    }
    if let Ok(contents) = tcp6 {
        for port in parse_proc_net_tcp(&contents, true) {
            if port < ephemeral_low
                && !excluded_ports.contains(&port)
                && !NON_HTTP_INFRA_PORTS.contains(&port)
            {
                ports.insert(port);
            }
        }
    }
    ports.into_iter().collect()
}

async fn read_ephemeral_port_low() -> u16 {
    let Ok(raw) = tokio::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").await else {
        return DEFAULT_EPHEMERAL_PORT_LOW;
    };
    raw.split_whitespace()
        .next()
        .and_then(|tok| tok.parse::<u16>().ok())
        .filter(|&low| low >= 1024)
        .unwrap_or(DEFAULT_EPHEMERAL_PORT_LOW)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use futures::{SinkExt as _, StreamExt as _};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
    use tokio_tungstenite::tungstenite::protocol::Message as TungsteniteMessage;

    async fn send_raw_http(
        port: u16,
        method: Method,
        path_and_query: &str,
        headers: &[(&str, &str)],
    ) -> anyhow::Result<(StatusCode, HeaderMap, Bytes)> {
        let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp)).await?;
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let mut req = Request::new(Full::new(Bytes::new()));
        *req.method_mut() = method;
        *req.uri_mut() = path_and_query.parse::<Uri>()?;
        let mut has_host = false;
        for (name, value) in headers {
            if name.eq_ignore_ascii_case("host") {
                has_host = true;
            }
            let header_name = HeaderName::from_bytes(name.as_bytes())?;
            let header_val = HeaderValue::from_str(value)?;
            req.headers_mut().append(header_name, header_val);
        }
        if !has_host {
            req.headers_mut()
                .insert(HOST, HeaderValue::from_str(&format!("127.0.0.1:{port}"))?);
        }

        let res = sender.send_request(req).await?;
        let status = res.status();
        let response_headers = res.headers().clone();
        let body = res.into_body().collect().await?.to_bytes();
        Ok((status, response_headers, body))
    }

    fn extract_set_cookie_pair(headers: &HeaderMap) -> anyhow::Result<String> {
        let raw = headers
            .get(SET_COOKIE)
            .ok_or_else(|| anyhow::anyhow!("missing Set-Cookie header"))?
            .to_str()?;
        anyhow::ensure!(raw.contains("HttpOnly"), "cookie must be HttpOnly: {raw}");
        anyhow::ensure!(
            raw.contains("SameSite=Lax"),
            "cookie must set SameSite=Lax: {raw}"
        );
        anyhow::ensure!(raw.contains("Path=/"), "cookie must set Path=/: {raw}");
        let pair = raw
            .split(';')
            .next()
            .ok_or_else(|| anyhow::anyhow!("empty Set-Cookie"))?
            .trim()
            .to_owned();
        anyhow::ensure!(
            pair.starts_with("__soramux_preview_auth="),
            "unexpected cookie name: {pair}"
        );
        Ok(pair)
    }

    #[test]
    fn extract_ports_and_proc_net_tcp_parsing() {
        let scrollback = "\u{1b}[32m  VITE v8.4.0\u{1b}[0m  ready in 142 ms\n\
            ➜  Local:   \u{1b}[36mhttp://localhost:\u{1b}[1m5173\u{1b}[0m/\n\
            ➜  Network: http://0.0.0.0:8080/\n\
            Next.js started server on [::1], url: http://[::1]:3000\n\
            Astro preview at http://127.0.0.1:4321/docs";
        let detected = extract_ports_from_text(scrollback);
        assert_eq!(
            detected,
            vec![
                DetectedPort {
                    port: 3000,
                    label: "next/dev".to_owned(),
                },
                DetectedPort {
                    port: 4321,
                    label: "astro".to_owned(),
                },
                DetectedPort {
                    port: 5173,
                    label: "vite".to_owned(),
                },
                DetectedPort {
                    port: 8080,
                    label: "vite".to_owned(),
                },
            ]
        );

        let proc_tcp = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12345 1 0 100 0
   1: 00000000:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12346 1 0 100 0
   2: 0100007F:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 12347 1 0 100 0
   3: 0100007F:1F90 0100007F:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 12348 1 0 100 0
   4: 0201A8C0:2328 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12349 1 0 100 0";
        assert_eq!(parse_proc_net_tcp(proc_tcp, false), vec![3000, 5173]);

        let proc_tcp6 = "\
  sl  local_address                         remote_address                        st tx_queue rx_queue
   0: 00000000000000000000000001000000:10E1 00000000000000000000000000000000:0000 0A 00000000:00000000";
        assert_eq!(parse_proc_net_tcp(proc_tcp6, true), vec![4321]);
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "end-to-end HTTP ticket exchange and Design Mode injection integration test"
    )]
    async fn isolated_origin_http_auth_cookie_exchange_and_design_mode_injection()
    -> anyhow::Result<()> {
        let app = Router::new()
            .route(
                "/",
                get(|headers: HeaderMap| async move {
                    let cookie_seen = headers
                        .get(COOKIE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let html = format!(
                        "<!doctype html><html><body><h1>App</h1><p data-cookie=\"{cookie_seen}\"></p></body></html>"
                    );
                    (
                        [
                            (CONTENT_TYPE, "text/html; charset=utf-8"),
                            (HeaderName::from_static("x-frame-options"), "DENY"),
                        ],
                        html,
                    )
                }),
            )
            .route(
                "/api/ping",
                get(|| async {
                    (
                        [(CONTENT_TYPE, "application/json")],
                        "{\"ok\":true,\"body\":\"</body>\"}",
                    )
                }),
            )
            .route(
                "/compressed",
                get(|| async {
                    (
                        [
                            (CONTENT_TYPE, "text/html"),
                            (CONTENT_ENCODING, "gzip"),
                        ],
                        Bytes::from_static(&[0x1f, 0x8b, 0x08, 0x00]),
                    )
                }),
            );

        let upstream_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let upstream_port = upstream_listener.local_addr()?.port();
        let upstream_shutdown = CancellationToken::new();
        let upstream_cancel = upstream_shutdown.clone();
        tokio::spawn(async move {
            let _ = axum::serve(upstream_listener, app)
                .with_graceful_shutdown(async move { upstream_cancel.cancelled().await })
                .await;
        });

        let root_shutdown = CancellationToken::new();
        let tunnel = PreviewTunnelHandle::bind_and_serve(
            "sess_test".to_owned(),
            upstream_port,
            "vite".to_owned(),
            false,
            1_765_000_000_000,
            root_shutdown.clone(),
        )
        .await
        .map_err(|e| anyhow::anyhow!(e))?;

        let preview_port = tunnel.preview_port;
        assert_ne!(preview_port, upstream_port);

        // 1. Unauthenticated & bad-ticket requests return 401; non-loopback Host returns 403.
        let (status_no_auth, _, _) = send_raw_http(preview_port, Method::GET, "/", &[]).await?;
        assert_eq!(status_no_auth, StatusCode::UNAUTHORIZED);

        let (status_bad_ticket, _, _) = send_raw_http(
            preview_port,
            Method::GET,
            "/?__soramux_preview_ticket=forged_ticket",
            &[],
        )
        .await?;
        assert_eq!(status_bad_ticket, StatusCode::UNAUTHORIZED);

        let (status_bad_host, _, _) = send_raw_http(
            preview_port,
            Method::GET,
            "/",
            &[("Host", "evil.attacker.invalid:80")],
        )
        .await?;
        assert_eq!(status_bad_host, StatusCode::FORBIDDEN);

        // 2. Ticket exchange sets HttpOnly cookie and 302-redirects to clean `/`.
        let endpoint = tunnel.to_proto();
        let parsed_url: Uri = endpoint.local_preview_url.parse()?;
        let path_and_query = parsed_url
            .path_and_query()
            .ok_or_else(|| anyhow::anyhow!("missing path_and_query"))?
            .as_str();
        let (status_exchange, exchange_headers, _) =
            send_raw_http(preview_port, Method::GET, path_and_query, &[]).await?;
        assert_eq!(status_exchange, StatusCode::FOUND);
        assert_eq!(
            exchange_headers.get(LOCATION).and_then(|v| v.to_str().ok()),
            Some("/")
        );
        let auth_cookie = extract_set_cookie_pair(&exchange_headers)?;

        // 3. Design Mode OFF: HTML is NOT mutated, X-Frame-Options is stripped, and upstream
        //    never receives `__soramux_preview_auth` while user cookies pass through.
        let cookie_header = format!("{auth_cookie}; app_theme=dark");
        let (status_html, html_headers, html_body) = send_raw_http(
            preview_port,
            Method::GET,
            "/",
            &[("Cookie", &cookie_header)],
        )
        .await?;
        assert_eq!(status_html, StatusCode::OK);
        assert!(html_headers.get("x-frame-options").is_none());
        let html_str = std::str::from_utf8(&html_body)?;
        assert!(!html_str.contains("/__soramux_inspector.js"));
        assert!(!html_str.contains("__soramux_preview_auth"));
        assert!(html_str.contains("data-cookie=\"app_theme=dark\""));

        // 4. Design Mode ON: uncompressed HTML gets inspector script injected before `</body>`,
        //    `/__soramux_inspector.js` is served, and JSON / gzipped payloads stay untouched.
        tunnel.update_settings("vite", true);

        let (status_dm_html, _, dm_html_body) =
            send_raw_http(preview_port, Method::GET, "/", &[("Cookie", &auth_cookie)]).await?;
        assert_eq!(status_dm_html, StatusCode::OK);
        let dm_html_str = std::str::from_utf8(&dm_html_body)?;
        assert!(
            dm_html_str.contains("<script defer src=\"/__soramux_inspector.js\"></script></body>")
        );

        let (status_js, js_headers, js_body) = send_raw_http(
            preview_port,
            Method::GET,
            INSPECTOR_SCRIPT_PATH,
            &[("Cookie", &auth_cookie)],
        )
        .await?;
        assert_eq!(status_js, StatusCode::OK);
        assert_eq!(
            js_headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
            Some("application/javascript; charset=utf-8")
        );
        let js_str = std::str::from_utf8(&js_body)?;
        assert!(js_str.contains("soramux:design-element-picked"));

        let (_, _, json_body) = send_raw_http(
            preview_port,
            Method::GET,
            "/api/ping",
            &[("Cookie", &auth_cookie)],
        )
        .await?;
        assert_eq!(
            std::str::from_utf8(&json_body)?,
            "{\"ok\":true,\"body\":\"</body>\"}"
        );

        let (_, _, gz_body) = send_raw_http(
            preview_port,
            Method::GET,
            "/compressed",
            &[("Cookie", &auth_cookie)],
        )
        .await?;
        assert_eq!(gz_body.as_ref(), &[0x1f, 0x8b, 0x08, 0x00]);

        tunnel.close();
        upstream_shutdown.cancel();
        root_shutdown.cancel();
        Ok(())
    }

    async fn ws_echo_handler(ws: WebSocketUpgrade) -> impl IntoResponse {
        ws.on_upgrade(|mut socket: WebSocket| async move {
            while let Some(Ok(msg)) = socket.recv().await {
                match msg {
                    WsMessage::Text(text) => {
                        let reply = format!("hmr:{text}");
                        if socket.send(WsMessage::Text(reply.into())).await.is_err() {
                            break;
                        }
                    }
                    WsMessage::Binary(bin) => {
                        if socket.send(WsMessage::Binary(bin)).await.is_err() {
                            break;
                        }
                    }
                    WsMessage::Close(_) => break,
                    _ => {}
                }
            }
        })
    }

    #[tokio::test]
    async fn websocket_hmr_upgrade_proxies_bidirectionally() -> anyhow::Result<()> {
        let app = Router::new().route("/__vite_hmr", get(ws_echo_handler));
        let upstream_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let upstream_port = upstream_listener.local_addr()?.port();
        let upstream_shutdown = CancellationToken::new();
        let upstream_cancel = upstream_shutdown.clone();
        tokio::spawn(async move {
            let _ = axum::serve(upstream_listener, app)
                .with_graceful_shutdown(async move { upstream_cancel.cancelled().await })
                .await;
        });

        let root_shutdown = CancellationToken::new();
        let tunnel = PreviewTunnelHandle::bind_and_serve(
            "sess_ws".to_owned(),
            upstream_port,
            "vite".to_owned(),
            true,
            1_765_000_000_000,
            root_shutdown.clone(),
        )
        .await
        .map_err(|e| anyhow::anyhow!(e))?;

        let preview_port = tunnel.preview_port;

        // Unauthenticated WS upgrade is rejected with 401 before touching upstream.
        let unauth_url = format!("ws://127.0.0.1:{preview_port}/__vite_hmr");
        let unauth_res = tokio_tungstenite::connect_async(&unauth_url).await;
        assert!(unauth_res.is_err(), "unauthenticated WS upgrade must fail");

        // Exchange ticket -> cookie, then connect WebSocket with the preview auth cookie.
        let parsed_url: Uri = tunnel.to_proto().local_preview_url.parse()?;
        let path_and_query = parsed_url
            .path_and_query()
            .ok_or_else(|| anyhow::anyhow!("missing path_and_query"))?
            .as_str();
        let (_, exchange_headers, _) =
            send_raw_http(preview_port, Method::GET, path_and_query, &[]).await?;
        let auth_cookie = extract_set_cookie_pair(&exchange_headers)?;

        let mut ws_req =
            format!("ws://127.0.0.1:{preview_port}/__vite_hmr").into_client_request()?;
        ws_req
            .headers_mut()
            .insert(COOKIE, HeaderValue::from_str(&auth_cookie)?);

        let (mut ws_stream, response) = tokio_tungstenite::connect_async(ws_req).await?;
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);

        ws_stream
            .send(TungsteniteMessage::Text("update:/src/App.tsx".into()))
            .await?;
        let first = ws_stream
            .next()
            .await
            .ok_or_else(|| anyhow::anyhow!("stream ended before text reply"))??;
        assert_eq!(
            first,
            TungsteniteMessage::Text("hmr:update:/src/App.tsx".into())
        );

        ws_stream
            .send(TungsteniteMessage::Binary(Bytes::from_static(&[
                1, 2, 3, 4,
            ])))
            .await?;
        let second = ws_stream
            .next()
            .await
            .ok_or_else(|| anyhow::anyhow!("stream ended before binary reply"))??;
        assert_eq!(
            second,
            TungsteniteMessage::Binary(Bytes::from_static(&[1, 2, 3, 4]))
        );

        let _ = ws_stream.close(None).await;
        tunnel.close();
        upstream_shutdown.cancel();
        root_shutdown.cancel();
        Ok(())
    }
}
