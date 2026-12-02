//! Negative security E2E for the hardened `--web` loopback bridge (docs/SPEC.md §6.2,
//! docs/protocols/connectrpc-and-pty.md#--web-loopback-bridge): a real `soramuxd` with
//! `web_enabled`, attacked over raw loopback TCP with hostile `Host` / `Origin` /
//! `Authorization` headers and `/ws/pty` handshakes.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests panic on unexpected failures"
)]

mod common;

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::time::Duration;

use buffa::Message as _;
use common::TestDaemon;
use futures::{SinkExt as _, StreamExt as _};
use soramux_proto::v1::__buffa::oneof::ws_client_frame::Payload as ClientPayload;
use soramux_proto::v1::__buffa::oneof::ws_server_frame::Payload as ServerPayload;
use soramux_proto::v1::{
    AgentProvider, AgentTransport, AuthHandshake, CreateSessionRequest, PtyKind, WsClientFrame,
    WsServerFrame,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const GET_CLUSTER_INFO: &str = "/soramux.v1.ClusterService/GetClusterInfo";
const IO_TIMEOUT: Duration = Duration::from_secs(15);

async fn web_daemon() -> TestDaemon {
    TestDaemon::start_with(|config| config.web_enabled = true).await
}

fn web_addr(daemon: &TestDaemon) -> SocketAddr {
    daemon.handle().web_addr().expect("--web bridge is running")
}

fn web_token(daemon: &TestDaemon) -> String {
    daemon
        .handle()
        .web_token()
        .expect("--web bridge is running")
        .to_owned()
}

fn good_host(addr: SocketAddr) -> String {
    format!("127.0.0.1:{}", addr.port())
}

fn good_origin(addr: SocketAddr) -> String {
    format!("http://127.0.0.1:{}", addr.port())
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// One raw HTTP/1.1 exchange over loopback TCP; `request_headers` are sent verbatim (so a test
/// can forge or omit `Host`).
async fn http_response(
    addr: SocketAddr,
    method: &str,
    path: &str,
    request_headers: &[(&str, &str)],
    body: &str,
) -> HttpResponse {
    let mut request = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    for (name, value) in request_headers {
        write!(request, "{name}: {value}\r\n").unwrap();
    }
    if !body.is_empty() || method == "POST" {
        write!(request, "Content-Length: {}\r\n", body.len()).unwrap();
    }
    request.push_str("\r\n");
    request.push_str(body);

    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(IO_TIMEOUT, stream.read_to_end(&mut raw))
        .await
        .expect("HTTP response timed out")
        .unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("not an HTTP response: {text:?}"));
    let (head, body) = text
        .split_once("\r\n\r\n")
        .map_or((text.as_str(), ""), |(head, body)| (head, body));
    let headers = head
        .lines()
        .skip(1)
        .filter_map(|line| {
            line.split_once(':')
                .map(|(name, value)| (name.to_owned(), value.trim().to_owned()))
        })
        .collect();
    HttpResponse {
        status,
        headers,
        body: body.to_owned(),
    }
}

/// One raw HTTP/1.1 exchange over loopback TCP, returning `(status, body)`.
async fn http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let response = http_response(addr, method, path, headers, body).await;
    (response.status, response.body)
}

/// `ClusterService/GetClusterInfo` as Connect unary JSON with extra headers.
async fn get_cluster_info(addr: SocketAddr, headers: &[(&str, &str)]) -> (u16, String) {
    let mut all = vec![
        ("Content-Type", "application/json"),
        ("Connect-Protocol-Version", "1"),
    ];
    all.extend_from_slice(headers);
    http(addr, "POST", GET_CLUSTER_INFO, &all, "{}").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn default_mode_opens_no_web_bridge() {
    let daemon = TestDaemon::start().await;
    assert!(daemon.handle().web_url().is_none());
    assert!(daemon.handle().web_addr().is_none());
    assert!(daemon.handle().web_token().is_none());
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn web_url_is_loopback_with_a_fragment_token() {
    let daemon = web_daemon().await;
    let addr = web_addr(&daemon);
    let token = web_token(&daemon);
    assert!(addr.ip().is_loopback());
    assert_eq!(
        daemon.handle().web_url().unwrap(),
        format!("http://127.0.0.1:{}/#token={token}", addr.port())
    );
    assert_eq!(token.len(), 43);
    assert!(
        !format!("{:?}", daemon.handle()).contains(&token),
        "Debug must redact the web token"
    );
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn foreign_host_is_forbidden_on_rpc_and_static() {
    let daemon = web_daemon().await;
    let addr = web_addr(&daemon);
    let token = web_token(&daemon);
    let bearer = format!("Bearer {token}");
    let port_host = format!("evil.com:{}", addr.port());

    for host in ["evil.com", port_host.as_str()] {
        let (status, _) =
            get_cluster_info(addr, &[("Host", host), ("Authorization", &bearer)]).await;
        assert_eq!(status, 403, "RPC with Host {host}");
        let (status, body) = http(addr, "GET", "/", &[("Host", host)], "").await;
        assert_eq!(status, 403, "GET / with Host {host}");
        assert!(!body.contains("soramuxd is running"));
    }
    // No Host at all (HTTP/1.0 style) is refused too.
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(b"GET / HTTP/1.0\r\n\r\n").await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(IO_TIMEOUT, stream.read_to_end(&mut raw))
        .await
        .unwrap()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&raw).starts_with("HTTP/1.0 403"),
        "{}",
        String::from_utf8_lossy(&raw)
    );
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_origin_rpc_is_forbidden() {
    let daemon = web_daemon().await;
    let addr = web_addr(&daemon);
    let host = good_host(addr);
    let bearer = format!("Bearer {}", web_token(&daemon));
    let other_port = format!("http://127.0.0.1:{}", addr.port().wrapping_add(1));

    for origin in [
        "https://evil.com",
        "null",
        other_port.as_str(),
        &format!("https://127.0.0.1:{}", addr.port()),
    ] {
        let (status, _) = get_cluster_info(
            addr,
            &[
                ("Host", &host),
                ("Origin", origin),
                ("Authorization", &bearer),
            ],
        )
        .await;
        assert_eq!(status, 403, "Origin {origin}");
    }
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rpc_without_or_with_a_wrong_bearer_is_unauthorized() {
    let daemon = web_daemon().await;
    let addr = web_addr(&daemon);
    let host = good_host(addr);
    let origin = good_origin(addr);
    let token = web_token(&daemon);
    let truncated = format!("Bearer {}", &token[..token.len() - 1]);

    let (status, body) = get_cluster_info(addr, &[("Host", &host), ("Origin", &origin)]).await;
    assert_eq!(status, 401, "missing Authorization: {body}");
    assert!(body.contains("unauthenticated"), "{body}");

    for authorization in [
        "Bearer wrong-token",
        "Bearer ",
        token.as_str(),
        truncated.as_str(),
    ] {
        let (status, body) = get_cluster_info(
            addr,
            &[
                ("Host", &host),
                ("Origin", &origin),
                ("Authorization", authorization),
            ],
        )
        .await;
        assert_eq!(status, 401, "Authorization {authorization:?}");
        assert!(
            !body.contains(&token),
            "error bodies never echo the token: {body}"
        );
    }
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn valid_host_origin_and_bearer_reach_the_rpc() {
    let daemon = web_daemon().await;
    let addr = web_addr(&daemon);
    let bearer = format!("Bearer {}", web_token(&daemon));
    let origins = [
        format!("http://127.0.0.1:{}", addr.port()),
        format!("http://localhost:{}", addr.port()),
        format!("http://[::1]:{}", addr.port()),
    ];
    let hosts = [
        format!("127.0.0.1:{}", addr.port()),
        format!("LOCALHOST:{}", addr.port()),
        format!("[::1]:{}", addr.port()),
    ];
    for (host, origin) in hosts.iter().zip(&origins) {
        let (status, body) = get_cluster_info(
            addr,
            &[
                ("Host", host),
                ("Origin", origin),
                ("Authorization", &bearer),
            ],
        )
        .await;
        assert_eq!(status, 200, "Host {host} / Origin {origin}: {body}");
        assert!(body.contains("\"clusterId\":\"local\""), "{body}");
    }
    // Non-browser clients send no Origin at all.
    let (status, _) =
        get_cluster_info(addr, &[("Host", &hosts[0]), ("Authorization", &bearer)]).await;
    assert_eq!(status, 200);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn static_root_loads_without_a_token() {
    let daemon = web_daemon().await;
    let addr = web_addr(&daemon);
    let host = good_host(addr);
    let response = http_response(addr, "GET", "/", &[("Host", &host)], "").await;
    assert_eq!(response.status, 200);
    assert!(
        response.body.contains("soramuxd is running"),
        "{}",
        response.body
    );
    assert_eq!(
        response.header("X-FRAME-OPTIONS"),
        Some("SAMEORIGIN"),
        "static placeholder framing policy"
    );
    let (status, _) = http(addr, "GET", "/missing.js", &[("Host", &host)], "").await;
    assert_eq!(status, 404);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn static_dir_is_confined_with_spa_fallback() {
    let assets = tempfile::tempdir().unwrap();
    let www = assets.path().join("www");
    std::fs::create_dir_all(www.join("assets")).unwrap();
    std::fs::write(www.join("index.html"), "<!doctype html>SPA-INDEX").unwrap();
    std::fs::write(www.join("assets/app.js"), "console.log('APP-JS')").unwrap();
    std::fs::write(assets.path().join("secret.txt"), "TOP-SECRET").unwrap();

    let daemon = TestDaemon::start_with(|config| {
        config.web_enabled = true;
        config.web_static_dir = Some(www.clone());
    })
    .await;
    let addr = web_addr(&daemon);
    let host = good_host(addr);

    let response = http_response(addr, "GET", "/", &[("Host", &host)], "").await;
    assert_eq!(response.status, 200);
    assert!(response.body.contains("SPA-INDEX"), "{}", response.body);
    assert_eq!(
        response.header("x-frame-options"),
        Some("SAMEORIGIN"),
        "served static asset framing policy"
    );
    let response = http_response(addr, "GET", "/assets/app.js", &[("Host", &host)], "").await;
    assert_eq!(response.status, 200);
    assert!(response.body.contains("APP-JS"), "{}", response.body);
    assert_eq!(
        response.header("X-FRAME-OPTIONS"),
        Some("SAMEORIGIN"),
        "served static asset framing policy"
    );
    let (status, body) = http(addr, "GET", "/sessions/123", &[("Host", &host)], "").await;
    assert_eq!(status, 200, "SPA fallback");
    assert!(body.contains("SPA-INDEX"), "{body}");

    for inspector_route in [
        "/inspector/sess-1/changes",
        "/inspector/sess-1/context",
        "/inspector/sess-1/terminal",
        "/inspector/sess-1/files",
    ] {
        let response = http_response(addr, "GET", inspector_route, &[("Host", &host)], "").await;
        assert_eq!(
            response.status, 200,
            "inspector deep link {inspector_route}"
        );
        assert!(
            response.body.contains("SPA-INDEX"),
            "{inspector_route}: {}",
            response.body
        );
        assert_eq!(
            response.header("X-FRAME-OPTIONS"),
            Some("SAMEORIGIN"),
            "inspector deep link {inspector_route} framing policy"
        );
    }

    for traversal in [
        "/../secret.txt",
        "/assets/../../secret.txt",
        "/inspector/../../secret.txt",
        "/..%2fsecret.txt",
        "/%2e%2e/secret.txt",
        "/assets/%2e%2e/%2e%2e/secret.txt",
    ] {
        let (_, body) = http(addr, "GET", traversal, &[("Host", &host)], "").await;
        assert!(!body.contains("TOP-SECRET"), "{traversal} escaped: {body}");
    }
    daemon.stop().await;
}

// --- /ws/pty over the bridge -------------------------------------------------------------

type Ws = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

/// A running PTY session (`cat`), created over local IPC.
async fn pty_session_id(daemon: &TestDaemon) -> String {
    daemon
        .session(None)
        .create_session(CreateSessionRequest {
            title: "pty cat".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
            custom_command: "cat".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
            ..Default::default()
        })
        .await
        .expect("CreateSession (PTY)")
        .into_owned()
        .session_id
}

/// Upgrades `/ws/pty` over the bridge with an optional `Origin` / `Host` override.
async fn ws_connect(
    addr: SocketAddr,
    session_id: &str,
    origin: Option<&str>,
    host: Option<&str>,
) -> Result<Ws, tungstenite::Error> {
    let url = format!(
        "ws://127.0.0.1:{}/ws/pty?session_id={session_id}&cluster_id=local",
        addr.port()
    );
    let mut request = url.into_client_request().unwrap();
    if let Some(origin) = origin {
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
    }
    if let Some(host) = host {
        request.headers_mut().insert("host", host.parse().unwrap());
    }
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    tokio_tungstenite::client_async(request, stream)
        .await
        .map(|(ws, _)| ws)
}

fn assert_upgrade_forbidden(result: Result<Ws, tungstenite::Error>) {
    match result {
        Err(tungstenite::Error::Http(response)) => assert_eq!(response.status(), 403),
        Err(other) => panic!("expected HTTP 403, got {other}"),
        Ok(_) => panic!("expected HTTP 403, but the WebSocket upgraded"),
    }
}

async fn ws_auth(ws: &mut Ws, bearer_token: &str) {
    let frame = WsClientFrame {
        payload: Some(ClientPayload::Auth(Box::new(AuthHandshake {
            bearer_token: bearer_token.to_owned(),
            ..Default::default()
        }))),
        ..Default::default()
    };
    ws.send(WsMessage::Binary(frame.encode_to_vec().into()))
        .await
        .unwrap();
}

/// Next server frame; `Err(code)` when the server closed.
async fn ws_next(ws: &mut Ws) -> Result<WsServerFrame, Option<CloseCode>> {
    loop {
        let message = tokio::time::timeout(IO_TIMEOUT, ws.next())
            .await
            .expect("ws frame timed out");
        match message {
            Some(Ok(WsMessage::Binary(bytes))) => {
                return Ok(WsServerFrame::decode_from_slice(&bytes).unwrap());
            }
            Some(Ok(WsMessage::Close(frame))) => return Err(frame.map(|f| f.code)),
            Some(Ok(_)) => {}
            Some(Err(_)) | None => return Err(None),
        }
    }
}

async fn expect_ack(ws: &mut Ws) -> (bool, String) {
    match ws_next(ws).await.expect("auth_ack").payload {
        Some(ServerPayload::AuthAck(ack)) => (ack.ok, ack.message.clone()),
        other => panic!("expected auth_ack, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_origin_or_foreign_host_ws_upgrade_is_forbidden() {
    let daemon = web_daemon().await;
    let addr = web_addr(&daemon);
    let sid = pty_session_id(&daemon).await;

    assert_upgrade_forbidden(ws_connect(addr, &sid, Some("https://evil.com"), None).await);
    assert_upgrade_forbidden(ws_connect(addr, &sid, Some("null"), None).await);
    let evil_host = format!("evil.com:{}", addr.port());
    assert_upgrade_forbidden(
        ws_connect(addr, &sid, Some(&good_origin(addr)), Some(&evil_host)).await,
    );
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ws_pty_over_web_rejects_empty_and_wrong_tokens() {
    let daemon = web_daemon().await;
    let addr = web_addr(&daemon);
    let sid = pty_session_id(&daemon).await;
    let other_session_token = daemon.handle().mint_session_token("someone-else", None);

    for token in ["", "wrong-token", other_session_token.as_str()] {
        let mut ws = ws_connect(addr, &sid, Some(&good_origin(addr)), None)
            .await
            .expect("same-origin upgrade succeeds");
        ws_auth(&mut ws, token).await;
        let (ok, message) = expect_ack(&mut ws).await;
        assert!(!ok, "token {token:?} must be refused");
        assert!(
            token.is_empty() || !message.contains(token),
            "never echo the token"
        );
        assert_eq!(ws_next(&mut ws).await.unwrap_err(), Some(CloseCode::Policy));
    }
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ws_pty_over_web_accepts_the_web_token_and_scoped_session_token() {
    let daemon = web_daemon().await;
    let addr = web_addr(&daemon);
    let sid = pty_session_id(&daemon).await;
    let session_token = daemon.handle().mint_session_token(&sid, None);

    for token in [web_token(&daemon), session_token] {
        let mut ws = ws_connect(addr, &sid, Some(&good_origin(addr)), None)
            .await
            .expect("same-origin upgrade succeeds");
        ws_auth(&mut ws, &token).await;
        let (ok, message) = expect_ack(&mut ws).await;
        assert!(ok, "{message}");
        let _ = ws.close(None).await;
    }
    // Non-browser clients without an Origin header are fine too.
    let mut ws = ws_connect(addr, &sid, None, None)
        .await
        .expect("upgrade without Origin succeeds");
    ws_auth(&mut ws, &web_token(&daemon)).await;
    assert!(expect_ack(&mut ws).await.0);
    let _ = ws.close(None).await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ws_pty_over_web_enforces_operator_only_pty_kind_terminal() {
    let daemon = web_daemon().await;
    let addr = web_addr(&daemon);
    let sid = pty_session_id(&daemon).await;
    let session_token = daemon.handle().mint_session_token(&sid, None);
    let operator_token = web_token(&daemon);

    // Scoped agent token is rejected for PTY_KIND_TERMINAL over `--web` (auth_ack{ok=false} + 1008).
    let mut agent_ws = ws_connect(addr, &sid, Some(&good_origin(addr)), None)
        .await
        .expect("same-origin upgrade succeeds");
    let frame = WsClientFrame {
        payload: Some(ClientPayload::Auth(Box::new(AuthHandshake {
            bearer_token: session_token,
            replay_scrollback: false,
            kind: PtyKind::PTY_KIND_TERMINAL.into(),
            ..Default::default()
        }))),
        ..Default::default()
    };
    agent_ws
        .send(WsMessage::Binary(frame.encode_to_vec().into()))
        .await
        .unwrap();
    let (ok, _) = expect_ack(&mut agent_ws).await;
    assert!(!ok, "agent token must be rejected for PTY_KIND_TERMINAL");
    assert_eq!(
        ws_next(&mut agent_ws).await.unwrap_err(),
        Some(CloseCode::Policy)
    );

    // Loopback web_token (operator) is accepted for PTY_KIND_TERMINAL.
    let mut op_ws = ws_connect(addr, &sid, Some(&good_origin(addr)), None)
        .await
        .expect("same-origin upgrade succeeds");
    let frame = WsClientFrame {
        payload: Some(ClientPayload::Auth(Box::new(AuthHandshake {
            bearer_token: operator_token,
            replay_scrollback: false,
            kind: PtyKind::PTY_KIND_TERMINAL.into(),
            ..Default::default()
        }))),
        ..Default::default()
    };
    op_ws
        .send(WsMessage::Binary(frame.encode_to_vec().into()))
        .await
        .unwrap();
    let (ok, message) = expect_ack(&mut op_ws).await;
    assert!(
        ok,
        "web_token must be accepted for PTY_KIND_TERMINAL: {message}"
    );
    let _ = op_ws.close(None).await;
    daemon.stop().await;
}
