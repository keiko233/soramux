//! Phase 3 federation gate (docs/architecture/multi-cluster-mesh.md#phase-3-verification-gate):
//! two real `soramuxd`s in one process, federated over loopback HTTPS + Ed25519 mTLS, driven
//! only through generated ConnectRPC clients and `/ws/pty` on Cluster A's zero-port UDS.
//!
//! 1. Pairing verifies Ed25519 identities and rejects unknown / changed keys.
//! 2. A delegates to B and receives B's child session id.
//! 3. A proxies B's `/ws/pty`: live output, `exited`, close `1000`.
//! 4. A receives B's `TaskReport` through a proxied `WatchEvents` with `cluster_id = B`.
//! 5. `x-cluster-id` routing for unary, streaming and `/ws/pty`; unknown ids fail closed.
//! 6. Untrusted peers, spoofed identity headers and certificate-less clients are rejected.
//! 7. Default (non-federated) mode opens zero TCP ports.
//!
//! The delegated child must be a real agent process, so this binary has a custom `main`
//! (`harness = false`): before any thread exists it puts a fake `cursor-agent` TUI (a script
//! running `cat`) first on `PATH`, which the daemon resolves like any installed agent CLI.
#![cfg_attr(
    not(target_os = "linux"),
    allow(unused, reason = "the E2E runs on Linux only")
)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    clippy::too_many_lines,
    clippy::assert_is_empty,
    reason = "test binary: panics and prints are the reporting mechanism"
)]

mod common;

use std::process::ExitCode;

const TESTS: [&str; 5] = [
    "default_mode_opens_zero_tcp_ports",
    "pairing_verifies_ed25519_identities_and_rejects_untrusted_peers",
    "delegation_pty_proxy_task_reports_and_routing",
    "browse_host_directory_routes_to_peer_cluster",
    "web_token_federation_relay_preserves_pty_kind_terminal",
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--list") {
        for test in TESTS {
            println!("{test}: test");
        }
        return ExitCode::SUCCESS;
    }
    #[cfg(target_os = "linux")]
    {
        let filter: Vec<&String> = args
            .iter()
            .skip(1)
            .filter(|a| !a.starts_with('-'))
            .collect();
        let fake_bin = e2e::install_fake_agent();
        let path = format!(
            "{}:{}",
            fake_bin.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        #[allow(
            unsafe_code,
            reason = "PATH must be set before the daemon spawns agents"
        )]
        // SAFETY: called from `main` before the tokio runtime (or any other thread) exists, so
        // no concurrent reader of the environment can observe the update.
        unsafe {
            std::env::set_var("PATH", path);
        }
        if std::env::var_os("RUST_LOG").is_some() {
            tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
                .with_test_writer()
                .init();
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let selected: Vec<&str> = TESTS
            .into_iter()
            .filter(|t| filter.is_empty() || filter.iter().any(|f| t.contains(f.as_str())))
            .collect();
        println!("running {} tests", selected.len());
        let mut failed = 0;
        for test in &selected {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                runtime.block_on(async {
                    match *test {
                        "default_mode_opens_zero_tcp_ports" => {
                            e2e::default_mode_opens_zero_tcp_ports().await;
                        }
                        "pairing_verifies_ed25519_identities_and_rejects_untrusted_peers" => {
                            e2e::pairing_verifies_ed25519_identities_and_rejects_untrusted_peers()
                                .await;
                        }
                        "browse_host_directory_routes_to_peer_cluster" => {
                            e2e::browse_host_directory_routes_to_peer_cluster().await;
                        }
                        "web_token_federation_relay_preserves_pty_kind_terminal" => {
                            e2e::web_token_federation_relay_preserves_pty_kind_terminal().await;
                        }
                        _ => e2e::delegation_pty_proxy_task_reports_and_routing().await,
                    }
                });
            }));
            if outcome.is_ok() {
                println!("test {test} ... ok");
            } else {
                println!("test {test} ... FAILED");
                failed += 1;
            }
        }
        drop(fake_bin);
        if failed > 0 {
            println!(
                "\ntest result: FAILED. {} passed; {failed} failed",
                selected.len() - failed
            );
            return ExitCode::FAILURE;
        }
        println!("\ntest result: ok. {} passed; 0 failed", selected.len());
    }
    ExitCode::SUCCESS
}

#[cfg(target_os = "linux")]
mod e2e {
    use std::sync::Arc;
    use std::time::Duration;

    use buffa::Message as _;
    use connectrpc::ErrorCode;
    use connectrpc::client::CallOptions;
    use futures::{SinkExt as _, StreamExt as _};
    use soramux_proto::connect::soramux::v1::{ClusterServiceClient, SessionServiceClient};
    use soramux_proto::v1::__buffa::oneof::daemon_event::Payload;
    use soramux_proto::v1::__buffa::oneof::ws_client_frame::Payload as ClientPayload;
    use soramux_proto::v1::__buffa::oneof::ws_server_frame::Payload as ServerPayload;
    use soramux_proto::v1::{
        AgentProvider, AgentTransport, AuthHandshake, BrowseHostDirectoryRequest,
        CreateSessionRequest, DelegateTaskRequest, Empty, GetSessionRequest, ListMessagesRequest,
        ListSessionsRequest, PingRequest, PtyKind, RegisterPeerRequest, ReportTaskStatusRequest,
        SendMessageRequest, Session, WatchEventsRequest, WsClientFrame, WsServerFrame,
    };
    use soramux_transport::{PeerClient, PeerIdentity, PeerPqPolicy, PeerPublicKey};
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    use crate::common::{TestDaemon, assert_code, git_repo, wait_for};

    const TOKEN_A: &str = "pairing-token-a";
    const TOKEN_B: &str = "pairing-token-b";

    /// A temp dir holding an executable `cursor-agent` that just runs `cat`.
    pub fn install_fake_agent() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::Builder::new()
            .prefix("smux-bin")
            .tempdir()
            .unwrap();
        let script = dir.path().join("cursor-agent");
        std::fs::write(&script, "#!/bin/sh\nexec /bin/cat\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    /// Listening TCP sockets owned by this process (Linux `/proc`).
    fn listening_tcp_sockets_of_this_process() -> Vec<String> {
        let mut ours = std::collections::HashSet::new();
        for entry in std::fs::read_dir("/proc/self/fd").unwrap().flatten() {
            if let Ok(target) = std::fs::read_link(entry.path()) {
                let target = target.to_string_lossy().into_owned();
                if let Some(inode) = target
                    .strip_prefix("socket:[")
                    .and_then(|s| s.strip_suffix(']'))
                {
                    ours.insert(inode.to_owned());
                }
            }
        }
        let mut listening = Vec::new();
        for table in ["/proc/self/net/tcp", "/proc/self/net/tcp6"] {
            let Ok(text) = std::fs::read_to_string(table) else {
                continue;
            };
            for line in text.lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() > 9 && cols[3] == "0A" && ours.contains(cols[9]) {
                    listening.push(line.to_owned());
                }
            }
        }
        listening
    }

    async fn federated(cluster_id: &str, token: &str) -> TestDaemon {
        let cluster_id = cluster_id.to_owned();
        let token = token.to_owned();
        TestDaemon::start_with(move |config| {
            config.cluster_id = cluster_id;
            config.peer_listen = Some("127.0.0.1:0".parse().unwrap());
            config.pairing_token = Some(token);
            config.peer_probe_interval = Duration::from_millis(300);
        })
        .await
    }

    fn routed(cluster: &str) -> CallOptions {
        CallOptions::default().with_header("x-cluster-id", cluster.to_owned())
    }

    fn peer_url(daemon: &TestDaemon) -> String {
        daemon
            .handle()
            .peer_url()
            .expect("federation URL")
            .to_owned()
    }

    async fn pair(
        from: &TestDaemon,
        to: &TestDaemon,
        alias: &str,
        pubkey: &str,
        token: &str,
    ) -> Result<soramux_proto::v1::PeerNode, connectrpc::ConnectError> {
        from.cluster(None)
            .register_peer(RegisterPeerRequest {
                alias: alias.to_owned(),
                endpoint_url: peer_url(to),
                ed25519_pubkey: pubkey.to_owned(),
                auth_token: token.to_owned(),
                ..Default::default()
            })
            .await
            .map(connectrpc::UnaryResponse::into_owned)
    }

    async fn peers_of(daemon: &TestDaemon) -> Vec<soramux_proto::v1::PeerNode> {
        daemon
            .cluster(None)
            .list_peers(Empty::default())
            .await
            .unwrap()
            .into_owned()
            .peers
    }

    /// Pairs A → B (which also registers A on B) with pinned keys.
    async fn pair_a_with_b(a: &TestDaemon, b: &TestDaemon) {
        let node = pair(a, b, "b", &b.handle().peer_public_key(), TOKEN_B)
            .await
            .expect("pairing A with B");
        assert_eq!(node.r#ref.as_option().unwrap().cluster_id, "cluster-b");
        assert_eq!(node.r#ref.as_option().unwrap().display_name, "b");
        assert_eq!(node.ed25519_pubkey, b.handle().peer_public_key());
        assert!(node.online);
    }

    pub async fn default_mode_opens_zero_tcp_ports() {
        let daemon = TestDaemon::start().await;
        assert!(daemon.handle().peer_addr().is_none());
        assert!(daemon.handle().peer_url().is_none());
        let info = daemon
            .cluster(None)
            .get_cluster_info(Empty::default())
            .await
            .unwrap()
            .into_owned();
        assert_eq!(info.self_.as_option().unwrap().cluster_id, "local");
        // The identity exists (owner-only key file) even though nothing listens.
        let key = PeerPublicKey::decode(&info.ed25519_pubkey).expect("Ed25519 public key");
        assert_eq!(key.encode(), daemon.handle().peer_public_key());
        assert!(info.peer_endpoint_url.is_empty());
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(daemon.data_dir().join("peer_identity.key"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "identity key must be owner-only");
        }
        assert_eq!(
            listening_tcp_sockets_of_this_process(),
            Vec::<String>::new(),
            "default mode must not open TCP ports"
        );
        // Unknown routing targets still fail closed without federation.
        assert_code(
            daemon
                .cluster(None)
                .ping_with_options(PingRequest::default(), routed("cluster-b"))
                .await,
            ErrorCode::NotFound,
        );
        daemon.stop().await;

        // Sanity check of the probe itself: opting in does open exactly one listener.
        let federated = federated("cluster-x", TOKEN_A).await;
        assert_eq!(listening_tcp_sockets_of_this_process().len(), 1);
        let info = federated
            .cluster(None)
            .get_cluster_info(Empty::default())
            .await
            .unwrap()
            .into_owned();
        assert_eq!(info.peer_endpoint_url, peer_url(&federated));
        federated.stop().await;
        assert_eq!(
            listening_tcp_sockets_of_this_process(),
            Vec::<String>::new()
        );
    }

    pub async fn pairing_verifies_ed25519_identities_and_rejects_untrusted_peers() {
        let a = federated("cluster-a", TOKEN_A).await;
        let b = federated("cluster-b", TOKEN_B).await;
        let b_key = PeerPublicKey::decode(&b.handle().peer_public_key()).unwrap();

        // A pinned key that is not B's is refused before anything is registered on B.
        let wrong = PeerIdentity::generate().unwrap().public_key().encode();
        assert_code(
            pair(&a, &b, "b", &wrong, TOKEN_B).await,
            ErrorCode::Unauthenticated,
        );
        // A malformed key is a usage error.
        assert_code(
            pair(&a, &b, "b", "AAAA", TOKEN_B).await,
            ErrorCode::InvalidArgument,
        );
        // B refuses an unknown key without its pairing token.
        assert_code(
            pair(&a, &b, "b", &b.handle().peer_public_key(), "wrong-token").await,
            ErrorCode::Unauthenticated,
        );
        assert!(peers_of(&a).await.is_empty());
        assert!(peers_of(&b).await.is_empty());

        // Verified pairing: both sides record the other's Ed25519 identity.
        pair_a_with_b(&a, &b).await;
        let on_a = peers_of(&a).await;
        assert_eq!(on_a.len(), 1);
        assert_eq!(on_a[0].ed25519_pubkey, b.handle().peer_public_key());
        let on_b = peers_of(&b).await;
        assert_eq!(on_b.len(), 1);
        assert_eq!(on_b[0].r#ref.as_option().unwrap().cluster_id, "cluster-a");
        assert_eq!(on_b[0].ed25519_pubkey, a.handle().peer_public_key());
        assert_eq!(on_b[0].endpoint_url, peer_url(&a));
        // Re-pairing with the same identity is idempotent.
        pair_a_with_b(&a, &b).await;
        assert_eq!(peers_of(&b).await.len(), 1);

        // An untrusted key cannot call anything but RegisterPeer…
        let b_url = peer_url(&b);
        let stranger = Arc::new(PeerIdentity::generate().unwrap());
        let stranger_id = stranger.fingerprint();
        let client = PeerClient::new(
            &b_url,
            b_key,
            Arc::clone(&stranger),
            stranger_id.clone(),
            PeerPqPolicy::default(),
        )
        .unwrap();
        assert_code(
            SessionServiceClient::new(client.clone(), client.client_config())
                .list_sessions(ListSessionsRequest::default())
                .await,
            ErrorCode::Unauthenticated,
        );
        // …and RegisterPeer still needs the pairing token.
        let register = |token: &str, alias: &str, key: &str| RegisterPeerRequest {
            alias: alias.to_owned(),
            ed25519_pubkey: key.to_owned(),
            auth_token: token.to_owned(),
            ..Default::default()
        };
        let stranger_cluster = ClusterServiceClient::new(client.clone(), client.client_config());
        assert_code(
            stranger_cluster
                .register_peer(register(
                    "nope",
                    &stranger_id,
                    &stranger.public_key().encode(),
                ))
                .await,
            ErrorCode::Unauthenticated,
        );
        // The registered body key must be the key proven by mTLS + signature.
        assert_code(
            stranger_cluster
                .register_peer(register(
                    TOKEN_B,
                    &stranger_id,
                    &a.handle().peer_public_key(),
                ))
                .await,
            ErrorCode::Unauthenticated,
        );

        // Spoofed identity: a different key claiming to be cluster-a is rejected, whether it
        // calls an RPC or tries to re-register ("changed key") with a valid pairing token.
        let spoof = PeerClient::new(
            &b_url,
            b_key,
            Arc::clone(&stranger),
            "cluster-a",
            PeerPqPolicy::default(),
        )
        .unwrap();
        assert_code(
            ClusterServiceClient::new(spoof.clone(), spoof.client_config())
                .ping(PingRequest::default())
                .await,
            ErrorCode::Unauthenticated,
        );
        assert_code(
            ClusterServiceClient::new(spoof.clone(), spoof.client_config())
                .register_peer(register(
                    TOKEN_B,
                    "cluster-a",
                    &stranger.public_key().encode(),
                ))
                .await,
            ErrorCode::Unauthenticated,
        );
        assert_eq!(
            peers_of(&b).await[0].ed25519_pubkey,
            a.handle().peer_public_key()
        );

        // The trusted peer key works, and peers may not administer B's trust store.
        let a_identity_client = {
            // Cluster A's own identity, loaded from its data dir.
            let identity = PeerIdentity::load_or_create(&a.data_dir()).unwrap();
            PeerClient::new(
                &b_url,
                b_key,
                Arc::new(identity),
                "cluster-a",
                PeerPqPolicy::default(),
            )
            .unwrap()
        };
        let pong =
            ClusterServiceClient::new(a_identity_client.clone(), a_identity_client.client_config())
                .ping(PingRequest::default())
                .await
                .expect("paired peer is trusted")
                .into_owned();
        assert_eq!(pong.cluster_id, "cluster-b");
        assert_code(
            ClusterServiceClient::new(a_identity_client.clone(), a_identity_client.client_config())
                .remove_peer(soramux_proto::v1::RemovePeerRequest {
                    cluster_id: "cluster-a".to_owned(),
                    ..Default::default()
                })
                .await,
            ErrorCode::PermissionDenied,
        );

        // A client without a certificate never gets an HTTP response from the peer listener.
        assert!(
            no_client_cert_request(b.handle().peer_addr().unwrap()).await,
            "certificate-less TLS clients must be refused"
        );

        // Key rotation needs an explicit remove + re-pair.
        a.cluster(None)
            .remove_peer(soramux_proto::v1::RemovePeerRequest {
                cluster_id: "b".to_owned(),
                ..Default::default()
            })
            .await
            .expect("remove by alias");
        assert!(peers_of(&a).await.is_empty());
        assert_code(
            a.cluster(None)
                .ping_with_options(PingRequest::default(), routed("cluster-b"))
                .await,
            ErrorCode::NotFound,
        );
        a.stop().await;
        b.stop().await;
    }

    /// Opens TLS to the peer listener without a client certificate and sends a request.
    /// Returns `true` when no HTTP response comes back.
    async fn no_client_cert_request(addr: std::net::SocketAddr) -> bool {
        use rustls::client::danger::{
            HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
        };
        use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
        use rustls::{DigitallySignedStruct, SignatureScheme};
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        #[derive(Debug)]
        struct AcceptAny;
        impl ServerCertVerifier for AcceptAny {
            fn verify_server_cert(
                &self,
                _: &CertificateDer<'_>,
                _: &[CertificateDer<'_>],
                _: &ServerName<'_>,
                _: &[u8],
                _: UnixTime,
            ) -> Result<ServerCertVerified, rustls::Error> {
                Ok(ServerCertVerified::assertion())
            }
            fn verify_tls12_signature(
                &self,
                _: &[u8],
                _: &CertificateDer<'_>,
                _: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, rustls::Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn verify_tls13_signature(
                &self,
                _: &[u8],
                _: &CertificateDer<'_>,
                _: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, rustls::Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
                vec![SignatureScheme::ED25519]
            }
        }

        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAny))
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let Ok(mut tls) = connector
            .connect(ServerName::try_from("peer.invalid").unwrap(), tcp)
            .await
        else {
            return true;
        };
        let request = b"POST /soramux.v1.ClusterService/Ping HTTP/1.1\r\nHost: peer\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{}";
        if tls.write_all(request).await.is_err() {
            return true;
        }
        let mut buf = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(5), tls.read_to_end(&mut buf)).await;
        !matches!(read, Ok(Ok(_)) if buf.starts_with(b"HTTP/"))
    }

    type Ws = tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>;

    async fn ws_connect(daemon: &TestDaemon, session_id: &str, cluster_id: &str) -> Ws {
        let soramux_daemon::LocalEndpoint::Unix(path) = &daemon.endpoint else {
            unreachable!()
        };
        let stream = tokio::net::UnixStream::connect(path).await.unwrap();
        let url = format!("ws://localhost/ws/pty?session_id={session_id}&cluster_id={cluster_id}");
        let (ws, _) = tokio_tungstenite::client_async(url, stream)
            .await
            .expect("WebSocket upgrade over UDS");
        ws
    }

    async fn ws_send(ws: &mut Ws, payload: ClientPayload) {
        let frame = WsClientFrame {
            payload: Some(payload),
            ..Default::default()
        };
        ws.send(WsMessage::Binary(frame.encode_to_vec().into()))
            .await
            .unwrap();
    }

    /// Next server frame; `Err(code)` once the server closed.
    async fn ws_next(ws: &mut Ws) -> Result<WsServerFrame, Option<CloseCode>> {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(20), ws.next())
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

    async fn ws_auth(ws: &mut Ws, token: &str, replay: bool) -> (bool, String) {
        ws_send(
            ws,
            ClientPayload::Auth(Box::new(AuthHandshake {
                bearer_token: token.to_owned(),
                replay_scrollback: replay,
                ..Default::default()
            })),
        )
        .await;
        match ws_next(ws).await.expect("auth_ack").payload {
            Some(ServerPayload::AuthAck(ack)) => (ack.ok, ack.message),
            other => panic!("expected auth_ack, got {other:?}"),
        }
    }

    async fn ws_read_until(ws: &mut Ws, needle: &str) -> String {
        let mut out = String::new();
        while !out.contains(needle) {
            match ws_next(ws).await {
                Ok(WsServerFrame {
                    payload: Some(ServerPayload::StdoutData(bytes)),
                    ..
                }) => out.push_str(&String::from_utf8_lossy(&bytes)),
                Ok(_) => {}
                Err(code) => panic!("socket closed ({code:?}) before `{needle}`; got {out:?}"),
            }
        }
        out
    }

    async fn pty_parent(daemon: &TestDaemon) -> Session {
        daemon
            .session(None)
            .create_session(CreateSessionRequest {
                title: "parent on A".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                custom_command: "cat".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
                ..Default::default()
            })
            .await
            .expect("CreateSession (parent PTY)")
            .into_owned()
    }

    pub async fn delegation_pty_proxy_task_reports_and_routing() {
        let a = federated("cluster-a", TOKEN_A).await;
        let b = federated("cluster-b", TOKEN_B).await;
        pair_a_with_b(&a, &b).await;
        let parent = pty_parent(&a).await;

        // Gate 5 (unary): the operator routes by id or alias; spoofed peer headers are replaced.
        for target in ["cluster-b", "b"] {
            let pong = a
                .cluster(None)
                .ping_with_options(
                    PingRequest::default(),
                    routed(target)
                        .with_header("x-soramux-peer-id", "evil")
                        .with_header("x-soramux-peer-sig", "forged"),
                )
                .await
                .expect("routed Ping")
                .into_owned();
            assert_eq!(pong.cluster_id, "cluster-b");
        }
        assert_eq!(
            a.cluster(None)
                .ping_with_options(PingRequest::default(), routed("local"))
                .await
                .unwrap()
                .into_owned()
                .cluster_id,
            "cluster-a"
        );
        assert_code(
            a.cluster(None)
                .ping_with_options(PingRequest::default(), routed("mars"))
                .await,
            ErrorCode::NotFound,
        );
        // Remote error details survive the proxy unchanged.
        let missing = a
            .session(None)
            .get_session_with_options(
                GetSessionRequest {
                    session_id: parent.session_id.clone(),
                    ..Default::default()
                },
                routed("cluster-b"),
            )
            .await
            .expect_err("A's session does not exist on B");
        assert_eq!(missing.code, ErrorCode::NotFound);
        assert!(
            missing
                .message
                .unwrap_or_default()
                .contains(&parent.session_id),
            "B's error message is relayed"
        );
        // Agents cannot route with the header (they use target_cluster_id instead).
        let agent = a.handle().mint_session_token(&parent.session_id, None);
        assert_code(
            a.coordination(Some(&agent))
                .list_messages_with_options(ListMessagesRequest::default(), routed("cluster-b"))
                .await,
            ErrorCode::PermissionDenied,
        );

        // Gate 5 (streaming): unknown ids fail closed; B's live stream is proxied through A.
        let unknown = a
            .session(None)
            .watch_events_with_options(WatchEventsRequest::default(), routed("mars"))
            .await;
        match unknown {
            Err(error) => assert_eq!(error.code, ErrorCode::NotFound, "{error}"),
            Ok(mut stream) => {
                let error = stream
                    .message::<soramux_proto::v1::DaemonEvent>()
                    .await
                    .expect_err("unknown cluster stream must fail");
                assert_eq!(error.code, ErrorCode::NotFound, "{error}");
            }
        }
        let mut events = a
            .session(None)
            .watch_events_with_options(WatchEventsRequest::default(), routed("cluster-b"))
            .await
            .expect("proxied WatchEvents");

        // Gate 2: under Milestone 2 defaults (`allow_pty_fallback = false`), delegating to
        // Cursor (unverified ACP) with UNSPECIFIED transport fails with FAILED_PRECONDITION.
        let unverified_err = a
            .coordination(Some(&agent))
            .delegate_task(DelegateTaskRequest {
                target_cluster_id: "b".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CURSOR.into(),
                prompt: "hello-from-cluster-a".to_owned(),
                ..Default::default()
            })
            .await
            .expect_err("Cursor UNSPECIFIED must fail closed in Milestone 2");
        assert_eq!(unverified_err.code, ErrorCode::FailedPrecondition);
        assert!(
            unverified_err
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("runner_available="),
            "expected remediation hint in error: {unverified_err}"
        );

        // Opting into `allow_pty_fallback = true` via cluster-b's agents.toml + ReloadAgentConfig
        // enables legacy PTY fallback for the cross-cluster delegation + /ws/pty proxy test.
        std::fs::write(
            b.data_dir().join("agents.toml"),
            "[acp]\nallow_pty_fallback = true\n",
        )
        .expect("write cluster-b agents.toml");
        b.cluster(None)
            .reload_agent_config(Empty::default())
            .await
            .expect("ReloadAgentConfig on cluster-b");

        let delegated = a
            .coordination(Some(&agent))
            .delegate_task(DelegateTaskRequest {
                target_cluster_id: "b".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CURSOR.into(),
                prompt: "hello-from-cluster-a".to_owned(),
                ..Default::default()
            })
            .await
            .expect("DelegateTask to cluster-b")
            .into_owned();
        assert_eq!(delegated.target_cluster_id, "cluster-b");
        let child_id = delegated.child_session_id.clone();
        let child = b
            .session(None)
            .get_session(GetSessionRequest {
                session_id: child_id.clone(),
                ..Default::default()
            })
            .await
            .expect("child exists on B")
            .into_owned();
        assert_eq!(child.cluster_id, "cluster-b");
        assert_eq!(child.transport, AgentTransport::AGENT_TRANSPORT_PTY);
        assert!(child.parent_session_id.is_empty(), "the parent lives on A");
        assert!(
            child
                .title
                .contains(&format!("cluster-a/{}", parent.session_id)),
            "{}",
            child.title
        );
        // Not created locally on A.
        assert_code(
            a.session(None)
                .get_session(GetSessionRequest {
                    session_id: child_id.clone(),
                    ..Default::default()
                })
                .await,
            ErrorCode::NotFound,
        );
        let (upserted, _) = wait_for(
            &mut events,
            |e| matches!(&e.payload, Some(Payload::SessionUpserted(s)) if s.session_id == child_id),
        )
        .await;
        assert_eq!(upserted.cluster_id, "cluster-b");
        // Remote failures are typed and never fall back to local.
        assert_code(
            a.coordination(None)
                .delegate_task(DelegateTaskRequest {
                    parent_session_id: parent.session_id.clone(),
                    target_cluster_id: "cluster-b".to_owned(),
                    provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                    prompt: "no command".to_owned(),
                    ..Default::default()
                })
                .await,
            ErrorCode::InvalidArgument,
        );
        assert_code(
            a.coordination(None)
                .delegate_task(DelegateTaskRequest {
                    parent_session_id: parent.session_id.clone(),
                    target_cluster_id: "mars".to_owned(),
                    prompt: "nowhere".to_owned(),
                    ..Default::default()
                })
                .await,
            ErrorCode::NotFound,
        );

        // Cross-cluster message keeps the sender's cluster.
        let message = a
            .coordination(Some(&agent))
            .send_message(SendMessageRequest {
                to_session_id: child_id.clone(),
                to_cluster_id: "cluster-b".to_owned(),
                body: "status?".to_owned(),
                ..Default::default()
            })
            .await
            .expect("SendMessage to cluster-b")
            .into_owned();
        assert_eq!(message.from_cluster_id, "cluster-a");
        assert_eq!(message.from_session_id, parent.session_id);
        assert_eq!(message.to_cluster_id, "cluster-b");
        let on_b = b
            .coordination(None)
            .list_messages(ListMessagesRequest {
                session_id: child_id.clone(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned()
            .messages;
        assert!(on_b.iter().any(|m| m.message_id == message.message_id));

        // Gate 3: A proxies B's /ws/pty — live output, input, heartbeat.
        let mut ws = ws_connect(&a, &child_id, "cluster-b").await;
        let (ok, why) = ws_auth(&mut ws, "", true).await;
        assert!(ok, "{why}");
        ws_read_until(&mut ws, "hello-from-cluster-a").await;
        ws_send(
            &mut ws,
            ClientPayload::StdinData(b"through-the-gateway\n".to_vec()),
        )
        .await;
        ws_read_until(&mut ws, "through-the-gateway").await;
        ws_send(&mut ws, ClientPayload::PingNonce(7)).await;
        loop {
            match ws_next(&mut ws).await.unwrap().payload {
                Some(ServerPayload::PongNonce(n)) => {
                    assert_eq!(n, 7);
                    break;
                }
                Some(ServerPayload::StdoutData(_)) => {}
                other => panic!("expected pong, got {other:?}"),
            }
        }
        // A's own scoped tokens never cover B's sessions; B validates its own end to end.
        let mut denied = ws_connect(&a, &child_id, "cluster-b").await;
        let (ok, _) = ws_auth(&mut denied, &agent, false).await;
        assert!(!ok);
        assert_eq!(
            ws_next(&mut denied).await.unwrap_err(),
            Some(CloseCode::Policy)
        );
        let b_token = b.handle().mint_session_token(&child_id, None);
        let mut scoped = ws_connect(&a, &child_id, "cluster-b").await;
        let (ok, why) = ws_auth(&mut scoped, &b_token, false).await;
        assert!(ok, "B's scoped token is validated by B: {why}");
        let mut wrong = ws_connect(&a, &child_id, "cluster-b").await;
        let (ok, _) = ws_auth(&mut wrong, "forged-token", false).await;
        assert!(!ok, "B rejects a forged token");
        assert_eq!(
            ws_next(&mut wrong).await.unwrap_err(),
            Some(CloseCode::Policy)
        );
        // Gate 5 (WebSocket): unknown clusters fail closed.
        let mut nowhere = ws_connect(&a, &child_id, "mars").await;
        let (ok, why) = ws_auth(&mut nowhere, "", false).await;
        assert!(!ok);
        assert!(why.contains("mars"), "{why}");
        assert_eq!(
            ws_next(&mut nowhere).await.unwrap_err(),
            Some(CloseCode::Policy)
        );

        // Gate 4: B's TaskReport reaches A through the proxied WatchEvents with cluster_id = B.
        let report = b
            .coordination(Some(&b_token))
            .report_task_status(ReportTaskStatusRequest {
                state: "done".to_owned(),
                summary: "remote work finished".to_owned(),
                ..Default::default()
            })
            .await
            .expect("ReportTaskStatus on B")
            .into_owned();
        assert_eq!(report.cluster_id, "cluster-b");
        let (event, _) = wait_for(&mut events, |e| {
            matches!(&e.payload, Some(Payload::TaskReported(r)) if r.report_id == report.report_id)
        })
        .await;
        assert_eq!(event.cluster_id, "cluster-b");
        let Some(Payload::TaskReported(seen)) = event.payload else {
            unreachable!()
        };
        assert_eq!(seen.cluster_id, "cluster-b");
        assert_eq!(seen.session_id, child_id);
        assert_eq!(seen.summary, "remote work finished");

        // Gate 3 (exit): EOF ends the remote `cat`; `exited{0}` and close 1000 are relayed.
        ws_send(&mut ws, ClientPayload::StdinData(vec![0x04])).await;
        for socket in [&mut ws, &mut scoped] {
            loop {
                match ws_next(socket).await {
                    Ok(WsServerFrame {
                        payload: Some(ServerPayload::Exited(exit)),
                        ..
                    }) => {
                        assert_eq!(exit.exit_code, 0);
                        break;
                    }
                    Ok(_) => {}
                    Err(code) => panic!("closed ({code:?}) before `exited`"),
                }
            }
            assert_eq!(ws_next(socket).await.unwrap_err(), Some(CloseCode::Normal));
        }

        // B goes away: the live stream ends and every route reports `unavailable`.
        drop(b.stop().await);
        let ended = tokio::time::timeout(Duration::from_secs(30), async {
            while let Ok(Some(_)) = events.message::<soramux_proto::v1::DaemonEvent>().await {}
        })
        .await;
        assert!(ended.is_ok(), "the proxied stream ends when B stops");
        assert_code(
            a.cluster(None)
                .ping_with_options(PingRequest::default(), routed("cluster-b"))
                .await,
            ErrorCode::Unavailable,
        );
        assert_code(
            a.coordination(None)
                .delegate_task(DelegateTaskRequest {
                    parent_session_id: parent.session_id.clone(),
                    target_cluster_id: "cluster-b".to_owned(),
                    provider: AgentProvider::AGENT_PROVIDER_CURSOR.into(),
                    prompt: "while offline".to_owned(),
                    ..Default::default()
                })
                .await,
            ErrorCode::Unavailable,
        );
        let mut offline = ws_connect(&a, &child_id, "cluster-b").await;
        let (ok, _) = ws_auth(&mut offline, "", false).await;
        assert!(!ok);
        assert_eq!(
            ws_next(&mut offline).await.unwrap_err(),
            Some(CloseCode::Error)
        );
        // The prober has marked it offline.
        tokio::time::timeout(Duration::from_secs(10), async {
            while peers_of(&a).await[0].online {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("health prober marks B offline");
        // Nothing was created locally as a fallback.
        let local = a
            .session(None)
            .list_sessions(ListSessionsRequest {
                include_stopped: true,
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned()
            .sessions;
        assert_eq!(local.len(), 1, "only the parent exists on A");
        a.stop().await;
    }

    pub async fn browse_host_directory_routes_to_peer_cluster() {
        let host_b = tempfile::tempdir().unwrap();
        let b_root = host_b.path().join("b-home");
        let b_outside = host_b.path().join("b-outside");
        std::fs::create_dir_all(&b_root).unwrap();
        std::fs::create_dir_all(&b_outside).unwrap();
        let b_repo = git_repo(&b_root, "peer-repo");
        let canonical_b_root = std::fs::canonicalize(&b_root).unwrap();

        let a = federated("cluster-a", TOKEN_A).await;
        let b_browse_root = canonical_b_root.clone();
        let b = TestDaemon::start_with(move |config| {
            "cluster-b".clone_into(&mut config.cluster_id);
            config.peer_listen = Some("127.0.0.1:0".parse().unwrap());
            config.pairing_token = Some(TOKEN_B.to_owned());
            config.peer_probe_interval = Duration::from_millis(300);
            config.browse_roots = vec![b_browse_root];
        })
        .await;
        pair_a_with_b(&a, &b).await;

        let remote = a
            .workspace(None)
            .browse_host_directory_with_options(
                BrowseHostDirectoryRequest::default(),
                routed("cluster-b"),
            )
            .await
            .expect("routed BrowseHostDirectory on cluster-b")
            .into_owned();
        assert_eq!(remote.current_path, canonical_b_root.to_string_lossy());
        assert_eq!(remote.entries.len(), 1);
        assert_eq!(remote.entries[0].name, "peer-repo");
        assert!(remote.entries[0].is_git_repo);
        assert_eq!(remote.entries[0].git_branch, "main");
        assert_eq!(remote.entries[0].path, b_repo.to_string_lossy());

        // Confinement on Cluster B is enforced when routed from Cluster A.
        assert_code(
            a.workspace(None)
                .browse_host_directory_with_options(
                    BrowseHostDirectoryRequest {
                        path: b_outside.to_string_lossy().into_owned(),
                        ..Default::default()
                    },
                    routed("cluster-b"),
                )
                .await,
            ErrorCode::PermissionDenied,
        );

        b.stop().await;
        a.stop().await;
    }

    pub async fn web_token_federation_relay_preserves_pty_kind_terminal() {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

        // Cluster A has `--web` enabled; Cluster B owns a PTY session running `cat`.
        let a = TestDaemon::start_with(|config| {
            "cluster-a".clone_into(&mut config.cluster_id);
            config.peer_listen = Some("127.0.0.1:0".parse().unwrap());
            config.pairing_token = Some(TOKEN_A.to_owned());
            config.peer_probe_interval = Duration::from_millis(300);
            config.web_enabled = true;
        })
        .await;
        let b = federated("cluster-b", TOKEN_B).await;
        pair_a_with_b(&a, &b).await;

        let remote_session = b
            .session(None)
            .create_session(CreateSessionRequest {
                title: "cat on B".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                custom_command: "cat".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
                ..Default::default()
            })
            .await
            .expect("CreateSession on B")
            .into_owned();
        let sid = remote_session.session_id.clone();

        let web_addr = a.handle().web_addr().expect("--web bridge running");
        let web_token = a
            .handle()
            .web_token()
            .expect("--web bridge running")
            .to_owned();
        let ws_url = format!("ws://{web_addr}/ws/pty?session_id={sid}&cluster_id=cluster-b");

        let connect_web = |url: &str| {
            let mut req = url.into_client_request().unwrap();
            req.headers_mut()
                .insert("origin", format!("http://{web_addr}").parse().unwrap());
            tokio_tungstenite::connect_async(req)
        };

        // 1. Operator on A's `--web` bridge with A's web_token + PTY_KIND_TERMINAL:
        //    `upstream_auth` must strip `web_token` AND preserve `kind = PTY_KIND_TERMINAL`,
        //    so B opens `OperatorTerminalActor` (a shell, not `cat`).
        let (mut ws, _) = connect_web(&ws_url).await.expect("connect web /ws/pty");
        let auth = WsClientFrame {
            payload: Some(ClientPayload::Auth(Box::new(AuthHandshake {
                bearer_token: web_token,
                replay_scrollback: false,
                kind: PtyKind::PTY_KIND_TERMINAL.into(),
                ..Default::default()
            }))),
            ..Default::default()
        };
        ws.send(WsMessage::Binary(auth.encode_to_vec().into()))
            .await
            .unwrap();
        let ack_msg = tokio::time::timeout(Duration::from_secs(20), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WsMessage::Binary(bytes) = ack_msg else {
            panic!("expected binary auth_ack");
        };
        let frame = WsServerFrame::decode_from_slice(&bytes).unwrap();
        let Some(ServerPayload::AuthAck(ack)) = frame.payload else {
            panic!("expected auth_ack, got {frame:?}");
        };
        assert!(
            ack.ok,
            "web_token relay for PTY_KIND_TERMINAL failed: {}",
            ack.message
        );

        // Send a shell arithmetic expression: a real shell prints `fed-42`, whereas `cat` would
        // only echo the literal `$((40+2))`.
        let cmd = WsClientFrame {
            payload: Some(ClientPayload::StdinData(b"echo fed-$((40+2))\n".to_vec())),
            ..Default::default()
        };
        ws.send(WsMessage::Binary(cmd.encode_to_vec().into()))
            .await
            .unwrap();
        let mut out = String::new();
        while !out.contains("fed-42") {
            let msg = tokio::time::timeout(Duration::from_secs(20), ws.next())
                .await
                .expect("timed out waiting for shell output")
                .expect("ws ended")
                .expect("ws error");
            if let WsMessage::Binary(bytes) = msg
                && let Ok(WsServerFrame {
                    payload: Some(ServerPayload::StdoutData(data)),
                    ..
                }) = WsServerFrame::decode_from_slice(&bytes)
            {
                out.push_str(&String::from_utf8_lossy(&data));
            }
        }
        drop(ws);

        // 2. B's scoped agent token relayed through A with PTY_KIND_TERMINAL must be rejected by B.
        let b_agent_token = b.handle().mint_session_token(&sid, None);
        let (mut denied, _) = connect_web(&ws_url).await.expect("connect web /ws/pty");
        let agent_auth = WsClientFrame {
            payload: Some(ClientPayload::Auth(Box::new(AuthHandshake {
                bearer_token: b_agent_token,
                replay_scrollback: false,
                kind: PtyKind::PTY_KIND_TERMINAL.into(),
                ..Default::default()
            }))),
            ..Default::default()
        };
        denied
            .send(WsMessage::Binary(agent_auth.encode_to_vec().into()))
            .await
            .unwrap();
        let msg = tokio::time::timeout(Duration::from_secs(20), denied.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WsMessage::Binary(bytes) = msg else {
            panic!("expected binary auth_ack");
        };
        let frame = WsServerFrame::decode_from_slice(&bytes).unwrap();
        let Some(ServerPayload::AuthAck(ack)) = frame.payload else {
            panic!("expected auth_ack, got {frame:?}");
        };
        assert!(!ack.ok, "B must reject agent token for PTY_KIND_TERMINAL");
        let close = tokio::time::timeout(Duration::from_secs(20), denied.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            matches!(close, WsMessage::Close(Some(ref f)) if f.code == CloseCode::Policy),
            "expected close 1008, got {close:?}"
        );

        b.stop().await;
        a.stop().await;
    }
}
