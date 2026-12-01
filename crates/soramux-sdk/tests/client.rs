//! The SDK must attach headers and map errors over the real local IPC transport.

#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test harness: panic immediately on a broken fixture"
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use connectrpc::{
    ConnectError, ConnectRpcService, RequestContext, Response, Router, ServiceRequest,
    ServiceResult,
};
use soramux_proto::connect::soramux::v1::CoordinationService;
use soramux_proto::v1::{
    AgentMessage, AskHumanRequest, AskRequest, AskResolution, DelegateTaskRequest,
    DelegateTaskResponse, Empty, ListMessagesRequest, ListMessagesResponse,
    ListPendingAsksResponse, ReportTaskStatusRequest, ResolveAskRequest, SendMessageRequest,
    TaskReport,
};
use soramux_sdk::{
    ClusterId, LocalEndpoint, SdkError, SoramuxClient, SoramuxClientConfig,
    connect::soramux::v1::CoordinationServiceExt as _,
};
use soramux_transport::LocalListener;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

/// One recorded inbound request's identity headers.
#[derive(Debug, Clone)]
struct RecordedHeaders {
    cluster: Option<String>,
    authorization: Option<String>,
}

/// Server state shared with the test.
#[derive(Debug, Default)]
struct TestState {
    requests: Mutex<Vec<RecordedHeaders>>,
    deny: AtomicBool,
}

impl TestState {
    fn record(&self, context: &RequestContext) {
        let cluster = context
            .header("x-cluster-id")
            .map(|value| value.to_str().unwrap_or("<non-utf8>").to_owned());
        let authorization = context
            .header("authorization")
            .map(|value| value.to_str().unwrap_or("<non-utf8>").to_owned());
        self.requests.lock().unwrap().push(RecordedHeaders {
            cluster,
            authorization,
        });
    }

    fn recorded(&self) -> Vec<RecordedHeaders> {
        self.requests.lock().unwrap().clone()
    }
}

#[derive(Debug)]
struct TestCoordination {
    state: Arc<TestState>,
}

#[allow(
    refining_impl_trait,
    clippy::unused_async_trait_impl,
    reason = "test handlers return owned messages and stay async for trait parity"
)]
impl CoordinationService for TestCoordination {
    async fn ask_human(
        &self,
        context: RequestContext,
        request: ServiceRequest<'_, AskHumanRequest>,
    ) -> ServiceResult<AskRequest> {
        self.state.record(&context);
        if self.state.deny.load(Ordering::SeqCst) {
            return Err(ConnectError::permission_denied(
                "agent token cannot ask here",
            ));
        }
        let request = request.to_owned_message();
        Ok(Response::new(AskRequest {
            ask_id: "ask-1".to_owned(),
            cluster_id: "local".to_owned(),
            session_id: request.session_id,
            question: request.question,
            suggested_options: request.suggested_options,
            ..Default::default()
        }))
    }

    async fn resolve_ask(
        &self,
        _context: RequestContext,
        request: ServiceRequest<'_, ResolveAskRequest>,
    ) -> ServiceResult<AskResolution> {
        Ok(Response::new(AskResolution {
            ask_id: request.ask_id.to_owned(),
            answer: request.answer.to_owned(),
            ..Default::default()
        }))
    }

    async fn list_pending_asks(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListPendingAsksResponse> {
        Ok(Response::new(ListPendingAsksResponse::default()))
    }

    async fn send_message(
        &self,
        context: RequestContext,
        request: ServiceRequest<'_, SendMessageRequest>,
    ) -> ServiceResult<AgentMessage> {
        self.state.record(&context);
        let request = request.to_owned_message();
        Ok(Response::new(AgentMessage {
            message_id: "message-1".to_owned(),
            from_cluster_id: "local".to_owned(),
            from_session_id: request.from_session_id,
            to_cluster_id: request.to_cluster_id,
            to_session_id: request.to_session_id,
            body: request.body,
            artifact_paths: request.artifact_paths,
            ..Default::default()
        }))
    }

    async fn list_messages(
        &self,
        _context: RequestContext,
        request: ServiceRequest<'_, ListMessagesRequest>,
    ) -> ServiceResult<ListMessagesResponse> {
        Ok(Response::new(ListMessagesResponse {
            messages: vec![AgentMessage {
                message_id: "message-1".to_owned(),
                to_session_id: request.session_id.to_owned(),
                body: "hello".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        }))
    }

    async fn delegate_task(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, DelegateTaskRequest>,
    ) -> ServiceResult<DelegateTaskResponse> {
        Ok(Response::new(DelegateTaskResponse {
            child_session_id: "child-1".to_owned(),
            ..Default::default()
        }))
    }

    async fn report_task_status(
        &self,
        _context: RequestContext,
        request: ServiceRequest<'_, ReportTaskStatusRequest>,
    ) -> ServiceResult<TaskReport> {
        Ok(Response::new(TaskReport {
            report_id: "report-1".to_owned(),
            state: request.state.to_owned(),
            summary: request.summary.to_owned(),
            ..Default::default()
        }))
    }
}

/// Starts an in-process ConnectRPC server on a temporary Unix socket.
struct TestServer {
    _directory: TempDir,
    endpoint: LocalEndpoint,
    state: Arc<TestState>,
    shutdown: CancellationToken,
    handle: tokio::task::JoinHandle<Result<(), soramux_transport::TransportError>>,
}

impl TestServer {
    async fn start(deny: bool) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let endpoint = LocalEndpoint::Unix(directory.path().join("soramux.sock"));
        let state = Arc::new(TestState::default());
        state.deny.store(deny, Ordering::SeqCst);
        let service = Arc::new(TestCoordination {
            state: Arc::clone(&state),
        });
        let router = service.register(Router::new());
        let listener = LocalListener::bind(endpoint.clone())
            .await
            .expect("bind listener");
        let shutdown = CancellationToken::new();
        let handle = tokio::spawn({
            let shutdown = shutdown.clone();
            async move {
                listener
                    .serve(ConnectRpcService::new(router), shutdown)
                    .await
            }
        });
        Self {
            _directory: directory,
            endpoint,
            state,
            shutdown,
            handle,
        }
    }

    fn endpoint(&self) -> LocalEndpoint {
        self.endpoint.clone()
    }

    fn recorded(&self) -> Vec<RecordedHeaders> {
        self.state.recorded()
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.handle
            .await
            .expect("server task")
            .expect("serve result");
    }
}

fn client_for(server: &TestServer, cluster: &str, token: Option<&str>) -> SoramuxClient {
    let mut config = SoramuxClientConfig::new(server.endpoint())
        .with_cluster_id(ClusterId::parse(cluster).expect("cluster id"));
    if let Some(token) = token {
        config = config.with_session_token(token);
    }
    SoramuxClient::new(config).expect("client")
}

fn assert_send_sync_clone<T: Send + Sync + Clone>() {}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attaches_headers_round_trips_and_maps_errors() {
    let server = TestServer::start(false).await;
    let client = client_for(&server, "edge-a", Some("secret-token"));
    assert_send_sync_clone::<SoramuxClient>();
    assert_eq!(client.cluster_id().as_str(), "edge-a");
    assert!(!format!("{client:?}").contains("secret-token"));

    let ask = client
        .ask_human(AskHumanRequest {
            session_id: "session-1".to_owned(),
            question: "ship it?".to_owned(),
            suggested_options: vec!["yes".to_owned()],
            ..Default::default()
        })
        .await
        .expect("ask human");
    assert_eq!(ask.ask_id, "ask-1");
    assert_eq!(ask.question, "ship it?");

    let recorded = server.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].cluster.as_deref(), Some("edge-a"));
    assert_eq!(
        recorded[0].authorization.as_deref(),
        Some("Bearer secret-token")
    );

    let message = client
        .send_message(SendMessageRequest {
            from_session_id: "session-1".to_owned(),
            to_session_id: "session-2".to_owned(),
            body: "hello".to_owned(),
            ..Default::default()
        })
        .await
        .expect("send message");
    assert_eq!(message.message_id, "message-1");
    assert_eq!(message.body, "hello");

    let listed = client
        .list_messages(ListMessagesRequest {
            session_id: "session-1".to_owned(),
            limit: 10,
            ..Default::default()
        })
        .await
        .expect("list messages");
    assert_eq!(listed.messages.len(), 1);

    let no_token = client_for(&server, "local", None);
    no_token
        .ask_human(AskHumanRequest {
            session_id: "session-1".to_owned(),
            question: "second?".to_owned(),
            ..Default::default()
        })
        .await
        .expect("ask without token");
    let recorded = server.recorded();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[2].cluster.as_deref(), Some("local"));
    assert!(recorded[2].authorization.is_none());

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn maps_permission_denied_without_inspecting_strings() {
    let server = TestServer::start(true).await;
    let client = client_for(&server, "local", Some("scoped"));
    let error = client
        .ask_human(AskHumanRequest {
            session_id: "session-1".to_owned(),
            question: "no?".to_owned(),
            ..Default::default()
        })
        .await
        .expect_err("permission denied");
    assert!(matches!(error, SdkError::PermissionDenied(_)));
    assert_eq!(
        error.to_string(),
        "not allowed for this session: agent token cannot ask here"
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_unreachable_daemon_as_typed_error() {
    let directory = TempDir::new().expect("temp dir");
    let endpoint = LocalEndpoint::Unix(directory.path().join("missing.sock"));
    let client = SoramuxClient::new(SoramuxClientConfig::new(endpoint)).expect("client");
    let error = client
        .ask_human(AskHumanRequest {
            session_id: "session-1".to_owned(),
            question: "anyone?".to_owned(),
            ..Default::default()
        })
        .await
        .expect_err("unreachable");
    assert!(matches!(error, SdkError::Unreachable(_)), "{error:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cluster_clone_reuses_local_endpoint_and_replaces_routing_header() {
    let server = TestServer::start(false).await;
    let original = client_for(&server, "first", Some("cluster-token"));
    let switched = original
        .for_cluster(ClusterId::parse("second").expect("cluster id"))
        .expect("cluster client");
    assert_eq!(switched.endpoint(), original.endpoint());
    assert_eq!(switched.cluster_id().as_str(), "second");
    assert_eq!(switched.config().session_token(), Some("cluster-token"));
    switched
        .ask_human(AskHumanRequest {
            session_id: "session-1".to_owned(),
            question: "cluster?".to_owned(),
            ..Default::default()
        })
        .await
        .expect("ask through switched client");
    let request = server.recorded().pop().expect("recorded request");
    assert_eq!(request.cluster.as_deref(), Some("second"));
    assert_eq!(
        request.authorization.as_deref(),
        Some("Bearer cluster-token")
    );
    server.stop().await;
}
