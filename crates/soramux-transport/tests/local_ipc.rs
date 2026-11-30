//! Unix-domain-socket integration tests for the zero-port local IPC transport.

#![cfg(unix)]

use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;

use connectrpc::client::{ClientTransport as _, full_body};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use soramux_transport::{
    LocalConnector, LocalEndpoint, LocalListener, LocalProtocol, TransportError, connect_local,
    serve_local,
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use tower::Service;

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type EchoFuture =
    Pin<Box<dyn Future<Output = Result<Response<Full<VecDeque<u8>>>, BoxError>> + Send>>;

fn echo_service() -> impl Service<
    Request<Incoming>,
    Response = Response<Full<VecDeque<u8>>>,
    Error = BoxError,
    Future = EchoFuture,
> + Clone {
    tower::service_fn(echo_handler)
}

fn echo_handler(request: Request<Incoming>) -> EchoFuture {
    Box::pin(async move {
        let path = request.uri().path().to_owned();
        let body = request
            .into_body()
            .collect()
            .await
            .map_err(|error| -> BoxError { Box::new(error) })?
            .to_bytes();
        let mut output = VecDeque::from(path.into_bytes());
        output.push_back(b':');
        output.extend(body.iter().copied());
        Ok::<_, BoxError>(Response::new(Full::new(output)))
    })
}

#[allow(clippy::expect_used, reason = "integration-test assertion helper")]
async fn assert_echo(connector: &LocalConnector, payload: &'static [u8]) {
    let request = Request::builder()
        .method(Method::POST)
        .uri("http://localhost/health")
        .header("content-type", "application/octet-stream")
        .body(full_body(payload.into()))
        .expect("request");

    let response = connector.send(request).await.expect("send");
    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("response body")
        .to_bytes();
    let expected = [b"/health:".as_slice(), payload].concat();
    assert_eq!(body.as_ref(), expected.as_slice());
}

async fn wait_for_socket(path: &Path) {
    for _ in 0..200 {
        if tokio::fs::try_exists(path).await.unwrap_or(false) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("socket {} was not created", path.display());
}

#[allow(clippy::expect_used, reason = "integration-test assertion helper")]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unix_socket_is_private_and_round_trips_http1_and_h2c() {
    let directory = TempDir::new().expect("temp dir");
    let private_parent = directory.path().join("private");
    let nested_parent = private_parent.join("nested");
    let socket_path = nested_parent.join("soramux.sock");
    let endpoint = LocalEndpoint::Unix(socket_path.clone());

    let listener = LocalListener::bind(endpoint.clone())
        .await
        .expect("bind listener");
    assert_eq!(mode(&socket_path), 0o600);
    assert_eq!(mode(&private_parent), 0o700);
    assert_eq!(mode(&nested_parent), 0o700);
    assert!(matches!(
        LocalListener::bind(endpoint.clone()).await,
        Err(TransportError::AlreadyInUse { .. })
    ));

    let probe = tokio::net::UnixStream::connect(&socket_path)
        .await
        .expect("probe connect");
    assert_eq!(
        probe.peer_cred().expect("peer cred").uid(),
        rustix::process::getuid().as_raw()
    );
    drop(probe);

    let shutdown = CancellationToken::new();
    let server = tokio::spawn({
        let shutdown = shutdown.clone();
        async move { listener.serve(echo_service(), shutdown).await }
    });

    let connector = connect_local(endpoint.clone())
        .await
        .expect("connect_local");
    assert_eq!(connector.protocol(), LocalProtocol::Http1);
    assert_echo(&connector, b"h1").await;

    let h2c = LocalConnector::with_protocol(endpoint.clone(), LocalProtocol::Http2);
    assert_echo(&h2c, b"h2").await;

    shutdown.cancel();
    server.await.expect("server task").expect("serve result");
    assert!(!socket_path.exists(), "socket must be removed on shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_local_cleans_up_the_socket() {
    let directory = TempDir::new().expect("temp dir");
    let socket_path = directory.path().join("soramux.sock");
    let endpoint = LocalEndpoint::Unix(socket_path.clone());
    let shutdown = CancellationToken::new();

    let server = tokio::spawn({
        let endpoint = endpoint.clone();
        let shutdown = shutdown.clone();
        async move { serve_local(endpoint, echo_service(), shutdown).await }
    });

    wait_for_socket(&socket_path).await;
    assert_echo(&LocalConnector::new(endpoint), b"serve-local").await;

    shutdown.cancel();
    server
        .await
        .expect("server task")
        .expect("serve_local result");
    assert!(!socket_path.exists(), "socket must be removed on shutdown");
}

#[test]
fn stale_socket_is_replaced_and_regular_files_are_preserved() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let directory = TempDir::new().expect("temp dir");
        let stale_path = directory.path().join("stale.sock");
        let stale = std::os::unix::net::UnixListener::bind(&stale_path).expect("stale listener");
        drop(stale);
        assert!(stale_path.exists());

        let listener = LocalListener::bind(LocalEndpoint::Unix(stale_path.clone()))
            .await
            .expect("replace stale socket");
        assert!(stale_path.exists());
        drop(listener);
        assert!(!stale_path.exists());

        let regular_path = directory.path().join("regular-file");
        std::fs::write(&regular_path, b"keep me").expect("write regular file");
        let error = LocalListener::bind(LocalEndpoint::Unix(regular_path.clone()))
            .await
            .expect_err("regular file must be refused");
        assert!(matches!(error, TransportError::Io { .. }));
        assert_eq!(
            std::fs::read(&regular_path).expect("read regular file"),
            b"keep me"
        );
    });
}
