//! Zero-port local IPC listener and client transport (docs/SPEC.md §6.1).
//!
//! Clients reach the daemon through a Unix domain socket or a Windows named
//! pipe, never a TCP port. Both endpoints speak HTTP/1.1 and HTTP/2 cleartext
//! (h2c), so a ConnectRPC router can be served directly by [`serve_local`] and
//! consumed by connectrpc generated clients through [`LocalConnector`].

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use connectrpc::client::{BoxFuture, ClientBody, ClientConfig, ClientTransport};
use http::uri::{Authority, PathAndQuery, Scheme};
use http::{Request, Response, Uri};
use hyper::body::{Body, Incoming};
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use hyper_util::service::TowerToHyperService;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tower::Service;

use crate::{LOCAL_HTTP_AUTHORITY, LocalEndpoint, TransportError, TransportKind};

/// Boxed error accepted by hyper's connection drivers.
pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Wire protocol used by [`LocalConnector`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LocalProtocol {
    /// HTTP/1.1 (ConnectRPC unary and server-streaming both work).
    #[default]
    Http1,
    /// HTTP/2 cleartext with prior knowledge (h2c).
    Http2,
}

/// Platform stream used for one local IPC connection.
#[cfg(unix)]
pub type LocalStream = tokio::net::UnixStream;
#[cfg(windows)]
pub type LocalStream = tokio::net::windows::named_pipe::NamedPipeClient;

/// Tower connector that dials the configured [`LocalEndpoint`].
///
/// hyper's legacy client passes the request URI, but the endpoint — not the
/// URI — selects the peer. The URI only supplies `Host` / `:authority`.
#[derive(Debug, Clone)]
struct LocalConnect {
    endpoint: LocalEndpoint,
}

impl Service<Uri> for LocalConnect {
    type Response = TokioIo<LocalStream>;
    type Error = TransportError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _uri: Uri) -> Self::Future {
        let endpoint = self.endpoint.clone();
        Box::pin(async move {
            let stream = open_stream(&endpoint).await?;
            Ok(TokioIo::new(stream))
        })
    }
}

/// Client transport for the daemon's local IPC endpoint.
///
/// `LocalConnector` implements [`connectrpc::client::ClientTransport`], so it
/// plugs straight into every generated `*ServiceClient<T>`:
///
/// ```rust,ignore
/// let connector = LocalConnector::new(default_endpoint(|k| std::env::var(k).ok())?);
/// let config = ClientConfig::new(LOCAL_HTTP_AUTHORITY.parse()?);
/// let client = SessionServiceClient::new(connector, config);
/// ```
///
/// It maintains a hyper connection pool per authority, so repeated CLI/MCP
/// calls reuse one HTTP/1.1 connection (or one multiplexed h2c connection).
#[derive(Debug, Clone)]
pub struct LocalConnector {
    endpoint: LocalEndpoint,
    protocol: LocalProtocol,
    client: Client<LocalConnect, ClientBody>,
}

impl LocalConnector {
    /// Builds an HTTP/1.1 connector for `endpoint`.
    #[must_use]
    pub fn new(endpoint: LocalEndpoint) -> Self {
        Self::with_protocol(endpoint, LocalProtocol::Http1)
    }

    /// Builds a connector using the requested wire protocol.
    #[must_use]
    pub fn with_protocol(endpoint: LocalEndpoint, protocol: LocalProtocol) -> Self {
        let connector = LocalConnect {
            endpoint: endpoint.clone(),
        };
        let mut builder = Client::builder(TokioExecutor::new());
        builder.http2_only(protocol == LocalProtocol::Http2);
        let client = builder.build(connector);
        Self {
            endpoint,
            protocol,
            client,
        }
    }

    /// The endpoint this connector dials.
    #[must_use]
    pub fn endpoint(&self) -> &LocalEndpoint {
        &self.endpoint
    }

    /// The wire protocol this connector uses.
    #[must_use]
    pub fn protocol(&self) -> LocalProtocol {
        self.protocol
    }

    /// A [`ClientConfig`] whose base URI matches [`LOCAL_HTTP_AUTHORITY`].
    ///
    /// Paired with [`LocalConnector`], the URI is a routing formality: the
    /// endpoint decides where bytes go.
    #[must_use]
    pub fn client_config(&self) -> ClientConfig {
        ClientConfig::new(Uri::from_static(LOCAL_HTTP_AUTHORITY))
    }
}

impl ClientTransport for LocalConnector {
    type ResponseBody = Incoming;
    type Error = TransportError;

    fn send(
        &self,
        request: Request<ClientBody>,
    ) -> BoxFuture<'static, Result<Response<Self::ResponseBody>, Self::Error>> {
        let client = self.client.clone();
        Box::pin(async move {
            let request = with_local_authority(request)?;
            client
                .request(request)
                .await
                .map_err(TransportError::Client)
        })
    }
}

/// Connects to `endpoint` and returns a ready-to-use [`LocalConnector`].
///
/// The probe opens (and immediately drops) one transport connection, so a
/// missing or unresponsive daemon surfaces here instead of on the first RPC.
///
/// # Errors
/// Returns [`TransportError::Connect`] when the socket / pipe cannot be opened,
/// or [`TransportError::UnsupportedEndpoint`] for an endpoint that does not
/// belong to this host.
pub async fn connect_local(endpoint: LocalEndpoint) -> Result<LocalConnector, TransportError> {
    let stream = open_stream(&endpoint).await?;
    drop(stream);
    Ok(LocalConnector::new(endpoint))
}

/// Gives a relative request URI the local HTTP authority required by hyper.
fn with_local_authority(
    mut request: Request<ClientBody>,
) -> Result<Request<ClientBody>, TransportError> {
    if request.uri().scheme().is_some() && request.uri().authority().is_some() {
        return Ok(request);
    }
    let mut parts = request.uri().clone().into_parts();
    parts.scheme.get_or_insert(Scheme::HTTP);
    parts
        .authority
        .get_or_insert(Authority::from_static("localhost"));
    parts
        .path_and_query
        .get_or_insert(PathAndQuery::from_static("/"));
    let uri = Uri::from_parts(parts).map_err(|_| TransportError::InvalidUri)?;
    *request.uri_mut() = uri;
    Ok(request)
}

#[cfg(unix)]
async fn open_stream(endpoint: &LocalEndpoint) -> Result<LocalStream, TransportError> {
    match endpoint {
        LocalEndpoint::Unix(path) => {
            tokio::net::UnixStream::connect(path)
                .await
                .map_err(|source| TransportError::Connect {
                    endpoint: path.display().to_string(),
                    source,
                })
        }
        LocalEndpoint::NamedPipe(name) => Err(TransportError::UnsupportedEndpoint {
            endpoint: name.clone(),
            reason: "named pipes are only available on Windows",
        }),
    }
}

/// Opens a raw local IPC stream for protocols layered directly over the socket,
/// such as the daemon's binary WebSocket PTY endpoint.
///
/// # Errors
/// Returns [`TransportError::Connect`] when the endpoint cannot be opened and
/// [`TransportError::UnsupportedEndpoint`] when it belongs to another platform.
pub async fn connect_local_stream(endpoint: &LocalEndpoint) -> Result<LocalStream, TransportError> {
    open_stream(endpoint).await
}

#[cfg(windows)]
async fn open_stream(endpoint: &LocalEndpoint) -> Result<LocalStream, TransportError> {
    match endpoint {
        LocalEndpoint::NamedPipe(name) => {
            let connect_name = name.clone();
            let opened = tokio::task::spawn_blocking(move || {
                tokio::net::windows::named_pipe::ClientOptions::new().open(connect_name)
            })
            .await
            .map_err(|source| TransportError::Io {
                context: "joining the named-pipe connect task",
                source: std::io::Error::other(source),
            })?;
            opened.map_err(|source| TransportError::Connect {
                endpoint: name.clone(),
                source,
            })
        }
        LocalEndpoint::Unix(path) => Err(TransportError::UnsupportedEndpoint {
            endpoint: path.display().to_string(),
            reason: "Unix domain sockets are only available on Unix",
        }),
    }
}

/// Bound local IPC listener that cleans up its socket on drop.
///
/// Use [`LocalListener::bind`] + [`LocalListener::serve`] when the daemon needs
/// to inspect the bound endpoint before serving, or [`serve_local`] for the
/// common bind-and-serve flow.
pub struct LocalListener {
    endpoint: LocalEndpoint,
    #[cfg(unix)]
    listener: tokio::net::UnixListener,
    #[cfg(unix)]
    _socket_guard: SocketGuard,
    #[cfg(windows)]
    pipe: tokio::net::windows::named_pipe::NamedPipeServer,
}

impl fmt::Debug for LocalListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalListener")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl LocalListener {
    /// The endpoint this listener owns.
    #[must_use]
    pub fn endpoint(&self) -> &LocalEndpoint {
        &self.endpoint
    }
}

/// Creates the socket's parent directory when needed, private to the user.
#[cfg(unix)]
async fn ensure_private_parent_directory(path: &std::path::Path) -> Result<(), TransportError> {
    let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Ok(());
    };
    // Collect every missing ancestor so each newly created directory is
    // restricted to the user, not just the immediate parent.
    let mut missing = Vec::new();
    let mut current = Some(parent);
    while let Some(directory) = current {
        match tokio::fs::metadata(directory).await {
            Ok(metadata) if metadata.is_dir() => break,
            Ok(_) => {
                return Err(TransportError::Io {
                    context: "creating the socket directory",
                    source: std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "socket parent path exists and is not a directory",
                    ),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(directory.to_path_buf());
                current = directory.parent().filter(|p| !p.as_os_str().is_empty());
            }
            Err(source) => {
                return Err(TransportError::Io {
                    context: "inspecting the socket directory",
                    source,
                });
            }
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|source| TransportError::Io {
            context: "creating the socket directory",
            source,
        })?;
    for directory in missing.iter().rev() {
        set_socket_mode(directory, 0o700).await?;
    }
    Ok(())
}

#[cfg(unix)]
async fn set_socket_mode(path: &std::path::Path, mode: u32) -> Result<(), TransportError> {
    use std::os::unix::fs::PermissionsExt as _;

    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .await
        .map_err(|source| TransportError::Io {
            context: "restricting local IPC permissions",
            source,
        })
}

/// Removes a dead socket file, but refuses to touch a live one or a non-socket.
#[cfg(unix)]
async fn prepare_unix_socket_path(path: &std::path::Path) -> Result<(), TransportError> {
    use std::os::unix::fs::FileTypeExt as _;

    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => {
            if !metadata.file_type().is_socket() {
                return Err(TransportError::Io {
                    context: "inspecting the socket path",
                    source: std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "path exists and is not a Unix socket",
                    ),
                });
            }
            match tokio::net::UnixStream::connect(path).await {
                Ok(stream) => {
                    drop(stream);
                    return Err(TransportError::AlreadyInUse {
                        endpoint: path.display().to_string(),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                    tokio::fs::remove_file(path)
                        .await
                        .map_err(|source| TransportError::Io {
                            context: "removing the stale Unix socket",
                            source,
                        })?;
                }
                // A live socket owned by another user refuses the probe
                // instead of yielding `ConnectionRefused`; never touch it.
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    return Err(TransportError::AlreadyInUse {
                        endpoint: path.display().to_string(),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(TransportError::Io {
                        context: "probing the existing Unix socket",
                        source,
                    });
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(TransportError::Io {
                context: "inspecting the socket path",
                source,
            });
        }
    }
    ensure_private_parent_directory(path).await
}

#[cfg(unix)]
fn verify_peer_uid(stream: &tokio::net::UnixStream) -> Result<(), TransportError> {
    let credentials = stream
        .peer_cred()
        .map_err(TransportError::PeerCredentials)?;
    let expected_uid = rustix::process::getuid().as_raw();
    let peer_uid = credentials.uid();
    if peer_uid == expected_uid {
        Ok(())
    } else {
        Err(TransportError::PeerUidMismatch {
            peer_uid,
            expected_uid,
        })
    }
}

/// Removes the Unix socket when the listener is dropped.
#[cfg(unix)]
#[derive(Debug)]
struct SocketGuard {
    path: std::path::PathBuf,
}

#[cfg(unix)]
impl Drop for SocketGuard {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.path) {
            Ok(()) => tracing::debug!(path = %self.path.display(), "removed local IPC socket"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(
                    path = %self.path.display(),
                    %error,
                    "failed to remove local IPC socket",
                );
            }
        }
    }
}

#[cfg(windows)]
impl LocalListener {
    /// Creates the first named-pipe server instance.
    ///
    /// # Errors
    /// Returns [`TransportError::Windows`] when the SDDL security descriptor
    /// cannot be built, and [`TransportError::Io`] when the pipe cannot be
    /// created (including `ACCESS_DENIED` for a second live daemon).
    #[allow(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "signature mirrors the Unix async bind and is awaited by serve_local"
    )]
    pub async fn bind(endpoint: LocalEndpoint) -> Result<Self, TransportError> {
        let name = match &endpoint {
            LocalEndpoint::NamedPipe(name) => name.clone(),
            LocalEndpoint::Unix(path) => {
                return Err(TransportError::UnsupportedEndpoint {
                    endpoint: path.display().to_string(),
                    reason: "Unix domain sockets are only available on Unix",
                });
            }
        };
        let pipe = windows_pipe::create_instance(&name, true)?;
        Ok(Self { endpoint, pipe })
    }

    /// Waits for pipe clients and serves each connected instance.
    ///
    /// # Errors
    /// Returns [`TransportError::Io`] when waiting for a client or creating the
    /// next pre-connected instance fails.
    pub async fn serve<S, B>(
        mut self,
        service: S,
        shutdown: CancellationToken,
    ) -> Result<(), TransportError>
    where
        S: Service<Request<Incoming>, Response = Response<B>> + Clone + Send + 'static,
        S::Future: Send + 'static,
        S::Error: Into<BoxError>,
        B: Body + Send + 'static,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        let name = match &self.endpoint {
            LocalEndpoint::NamedPipe(name) => name.clone(),
            LocalEndpoint::Unix(path) => {
                return Err(TransportError::UnsupportedEndpoint {
                    endpoint: path.display().to_string(),
                    reason: "Unix domain sockets are only available on Unix",
                });
            }
        };
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                connected = self.pipe.connect() => {
                    connected.map_err(|source| TransportError::Io {
                        context: "waiting for a named-pipe client",
                        source,
                    })?;
                    let next = windows_pipe::create_instance(&name, false)?;
                    let connected_pipe = std::mem::replace(&mut self.pipe, next);
                    let connection_service = service.clone();
                    let connection_shutdown = shutdown.child_token();
                    tasks.spawn(async move {
                        if let Err(error) =
                            serve_http_connection(connected_pipe, connection_service, TransportKind::LocalIpc, connection_shutdown)
                                .await
                        {
                            tracing::debug!(%error, "local IPC connection closed with error");
                        }
                    });
                }
                Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Err(error) = joined {
                        tracing::debug!(%error, "local IPC connection task failed");
                    }
                }
            }
        }

        tracing::debug!(endpoint = %self.endpoint.display(), "local IPC listener shutting down");
        while tasks.join_next().await.is_some() {}
        Ok(())
    }
}

#[cfg(windows)]
mod windows_pipe {
    #![allow(
        unsafe_code,
        reason = "windows 0.62 exposes the SDDL security-descriptor APIs only as FFI"
    )]

    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;

    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
    use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows::Win32::Security::{
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::{HSTRING, Owned, PWSTR};

    use crate::TransportError;

    /// `ERROR_ACCESS_DENIED`, returned by `CreateNamedPipeW` when another
    /// server instance already owns the pipe name.
    const ERROR_ACCESS_DENIED: i32 = 5;

    /// Creates one named-pipe server instance with the hardened SDDL DACL.
    ///
    /// `first` must be `true` exactly once per pipe name: Windows rejects a
    /// second `first_pipe_instance(true)` instance with `ACCESS_DENIED`, which
    /// is the zero-port equivalent of "port already in use".
    #[allow(
        clippy::cast_possible_truncation,
        reason = "SECURITY_ATTRIBUTES is far smaller than u32::MAX"
    )]
    pub(super) fn create_instance(
        name: &str,
        first: bool,
    ) -> Result<NamedPipeServer, TransportError> {
        let sid = current_user_sid()?;
        let sddl = format!("D:(A;;GA;;;{sid})(A;;GA;;;SY)");
        let descriptor = SecurityDescriptor::from_sddl(&sddl)?;
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.as_ptr(),
            bInheritHandle: false.into(),
        };
        let mut options = ServerOptions::new();
        options
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .access_inbound(true)
            .access_outbound(true);
        // SAFETY: `attributes` points at a live SECURITY_DESCRIPTOR that stays
        // alive for the whole call, as CreateNamedPipeW requires. Tokio's
        // wrapper forwards the pointer unchanged and the pipe object does not
        // retain it afterwards.
        let created = unsafe {
            options.create_with_security_attributes_raw(
                name,
                ptr::addr_of_mut!(attributes).cast::<c_void>(),
            )
        };
        created.map_err(|source| {
            if first && source.raw_os_error() == Some(ERROR_ACCESS_DENIED) {
                TransportError::AlreadyInUse {
                    endpoint: name.to_owned(),
                }
            } else {
                TransportError::Io {
                    context: "creating the named pipe",
                    source,
                }
            }
        })
    }

    /// SDDL string security descriptor that is freed with `LocalFree`.
    struct SecurityDescriptor {
        descriptor: PSECURITY_DESCRIPTOR,
        _owner: Owned<HLOCAL>,
    }

    impl SecurityDescriptor {
        fn from_sddl(sddl: &str) -> Result<Self, TransportError> {
            let sddl = HSTRING::from(sddl);
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            // SAFETY: `descriptor` is a valid out-pointer; on success Windows
            // returns a LocalAlloc'd descriptor and `sddl` outlives the call.
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    &sddl,
                    SDDL_REVISION_1,
                    ptr::addr_of_mut!(descriptor),
                    None,
                )
            }
            .map_err(TransportError::Windows)?;
            // SAFETY: the successful conversion above returned exactly one
            // owned LocalAlloc allocation, freed when `_owner` drops.
            let owner = unsafe { Owned::new(HLOCAL(descriptor.0)) };
            Ok(Self {
                descriptor,
                _owner: owner,
            })
        }

        fn as_ptr(&self) -> *mut c_void {
            self.descriptor.0
        }
    }

    /// Returns the current user's SID as its `S-1-...` string form.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the byte count comes from a Windows u32 and grows by less than one word"
    )]
    fn current_user_sid() -> Result<String, TransportError> {
        // SAFETY: GetCurrentProcess returns a pseudo-handle for this process
        // that must not be closed and is valid for the process lifetime.
        let process = unsafe { GetCurrentProcess() };
        let mut raw_token = HANDLE::default();
        // SAFETY: `process` is valid and `raw_token` is a writable out-pointer;
        // on success the caller owns the returned token handle.
        unsafe { OpenProcessToken(process, TOKEN_QUERY, ptr::addr_of_mut!(raw_token)) }
            .map_err(TransportError::Windows)?;
        // SAFETY: OpenProcessToken succeeded, so `raw_token` is owned; the
        // wrapper closes it with CloseHandle on drop.
        let token = unsafe { Owned::new(raw_token) };

        let mut needed = 0u32;
        // SAFETY: a null buffer with length zero is the documented size query.
        let _ =
            unsafe { GetTokenInformation(*token, TokenUser, None, 0, ptr::addr_of_mut!(needed)) };
        if needed == 0 {
            return Err(TransportError::Windows(windows::core::Error::from_thread()));
        }

        let words = (needed as usize).div_ceil(size_of::<usize>());
        let mut buffer = vec![0usize; words];
        let capacity = (buffer.len() * size_of::<usize>()) as u32;
        // SAFETY: `buffer` is writable for `capacity` bytes and aligned for
        // TOKEN_USER; `needed` receives the actual number of bytes written.
        unsafe {
            GetTokenInformation(
                *token,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                capacity,
                ptr::addr_of_mut!(needed),
            )
        }
        .map_err(TransportError::Windows)?;

        // SAFETY: on success Windows wrote a TOKEN_USER at the start of
        // `buffer`; `read_unaligned` avoids relying on the Vec's alignment.
        let token_user = unsafe { ptr::read_unaligned(buffer.as_ptr().cast::<TOKEN_USER>()) };
        let mut sid_string = PWSTR::null();
        // SAFETY: `token_user.User.Sid` points into `buffer`, which is alive for
        // this call; on success `sid_string` is a LocalAlloc'd UTF-16 string.
        unsafe { ConvertSidToStringSidW(token_user.User.Sid, ptr::addr_of_mut!(sid_string)) }
            .map_err(TransportError::Windows)?;
        // SAFETY: the conversion succeeded, so `sid_string` is a valid
        // NUL-terminated UTF-16 string owned by LocalAlloc.
        let converted = unsafe { sid_string.to_string() };
        // SAFETY: `sid_string` is the LocalAlloc allocation created above and
        // is freed exactly once here.
        let _ = unsafe { LocalFree(Some(HLOCAL(sid_string.0.cast()))) };
        converted.map_err(|_| TransportError::Io {
            context: "converting the current user SID",
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, "SID is not valid UTF-16"),
        })
    }
}

/// Bind `endpoint` and serve `service` over HTTP/1.1 + h2c until `shutdown`.
///
/// The returned future only completes after every accepted connection has
/// finished its graceful shutdown and the socket / pipe has been released.
///
/// # Errors
/// Returns [`TransportError::AlreadyInUse`] when another live daemon owns the
/// endpoint, [`TransportError::UnsupportedEndpoint`] on a platform mismatch,
/// and the usual I/O errors while binding or accepting.
pub async fn serve_local<S, B>(
    endpoint: LocalEndpoint,
    service: S,
    shutdown: CancellationToken,
) -> Result<(), TransportError>
where
    S: Service<Request<Incoming>, Response = Response<B>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Into<BoxError>,
    B: Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<BoxError>,
{
    LocalListener::bind(endpoint)
        .await?
        .serve(service, shutdown)
        .await
}

/// Tower middleware that stamps every request with the [`TransportKind`] that accepted it.
#[derive(Debug, Clone)]
struct TagTransport<S> {
    inner: S,
    kind: TransportKind,
    peer: Option<crate::peer::PeerTlsIdentity>,
}

impl<S, ReqBody> Service<Request<ReqBody>> for TagTransport<S>
where
    S: Service<Request<ReqBody>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut request: Request<ReqBody>) -> Self::Future {
        // Overwrite anything already present: the listener, never the client, decides.
        request.extensions_mut().insert(self.kind);
        match self.peer {
            Some(peer) => {
                request.extensions_mut().insert(peer);
            }
            None => {
                request
                    .extensions_mut()
                    .remove::<crate::peer::PeerTlsIdentity>();
            }
        }
        self.inner.call(request)
    }
}

/// Drives one hyper HTTP/1.1-or-h2c connection, honouring `shutdown`. Every request is
/// tagged with `kind` (a [`TransportKind`] request extension).
pub(crate) async fn serve_http_connection<I, S, B>(
    io: I,
    service: S,
    kind: TransportKind,
    shutdown: CancellationToken,
) -> Result<(), BoxError>
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    S: Service<Request<Incoming>, Response = Response<B>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Into<BoxError>,
    B: Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<BoxError>,
{
    serve_tagged_connection(io, service, kind, None, shutdown).await
}

/// [`serve_http_connection`] that also tags every request with the connection's verified
/// federation client identity (`None` removes any such extension).
pub(crate) async fn serve_tagged_connection<I, S, B>(
    io: I,
    service: S,
    kind: TransportKind,
    peer: Option<crate::peer::PeerTlsIdentity>,
    shutdown: CancellationToken,
) -> Result<(), BoxError>
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    S: Service<Request<Incoming>, Response = Response<B>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Into<BoxError>,
    B: Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<BoxError>,
{
    let builder = AutoBuilder::new(TokioExecutor::new());
    let hyper_service = TowerToHyperService::new(TagTransport {
        inner: service,
        kind,
        peer,
    });
    // Upgrades must stay enabled: `/ws/pty` is an HTTP/1.1 WebSocket upgrade over this
    // same connection (docs/protocols/connectrpc-and-pty.md). Upgraded connections leave the
    // hyper connection future and are owned (and shut down) by their handler.
    let connection = builder.serve_connection_with_upgrades(TokioIo::new(io), hyper_service);
    tokio::pin!(connection);

    tokio::select! {
        result = connection.as_mut() => {
            result
        }
        () = shutdown.cancelled() => {
            connection.as_mut().graceful_shutdown();
            if let Err(source) = connection.as_mut().await {
                tracing::debug!(error = %source, "local IPC connection did not shut down cleanly");
            }
            Ok(())
        }
    }
}

#[cfg(unix)]
impl LocalListener {
    /// Binds a Unix domain socket, removing a stale socket file if present.
    ///
    /// The parent directory is created with mode `0700` when missing; the
    /// socket itself is immediately restricted to `0600`.
    ///
    /// # Errors
    /// Returns [`TransportError::AlreadyInUse`] if the path is a live socket,
    /// [`TransportError::Io`] for filesystem failures, and
    /// [`TransportError::UnsupportedEndpoint`] for a named-pipe endpoint.
    pub async fn bind(endpoint: LocalEndpoint) -> Result<Self, TransportError> {
        let path = match &endpoint {
            LocalEndpoint::Unix(path) => path.clone(),
            LocalEndpoint::NamedPipe(name) => {
                return Err(TransportError::UnsupportedEndpoint {
                    endpoint: name.clone(),
                    reason: "named pipes are only available on Windows",
                });
            }
        };
        prepare_unix_socket_path(&path).await?;
        let listener = tokio::net::UnixListener::bind(&path).map_err(|source| {
            if source.kind() == std::io::ErrorKind::AddrInUse {
                TransportError::AlreadyInUse {
                    endpoint: path.display().to_string(),
                }
            } else {
                TransportError::Io {
                    context: "binding the Unix socket",
                    source,
                }
            }
        })?;
        set_socket_mode(&path, 0o600).await?;
        Ok(Self {
            endpoint,
            listener,
            _socket_guard: SocketGuard { path },
        })
    }

    /// Accepts connections, verifies `SO_PEERCRED`, and serves each one.
    ///
    /// # Errors
    /// Returns [`TransportError::Accept`] when the listener itself fails. A
    /// rejected peer (wrong uid or unreadable credentials) is logged and
    /// dropped without stopping the listener.
    pub async fn serve<S, B>(
        self,
        service: S,
        shutdown: CancellationToken,
    ) -> Result<(), TransportError>
    where
        S: Service<Request<Incoming>, Response = Response<B>> + Clone + Send + 'static,
        S::Future: Send + 'static,
        S::Error: Into<BoxError>,
        B: Body + Send + 'static,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                accepted = self.listener.accept() => {
                    let (stream, _address) = match accepted {
                        Ok(pair) => pair,
                        Err(source) if source.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(source) => {
                            tracing::warn!(error = %source, "local IPC accept failed");
                            return Err(TransportError::Accept(source));
                        }
                    };
                    if let Err(error) = verify_peer_uid(&stream) {
                        tracing::warn!(%error, "rejecting local IPC connection");
                        continue;
                    }
                    let connection_service = service.clone();
                    let connection_shutdown = shutdown.child_token();
                    tasks.spawn(async move {
                        if let Err(error) =
                            serve_http_connection(stream, connection_service, TransportKind::LocalIpc, connection_shutdown)
                                .await
                        {
                            tracing::debug!(%error, "local IPC connection closed with error");
                        }
                    });
                }
                Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Err(error) = joined {
                        tracing::debug!(%error, "local IPC connection task failed");
                    }
                }
            }
        }

        tracing::debug!(endpoint = %self.endpoint.display(), "local IPC listener shutting down");
        while tasks.join_next().await.is_some() {}
        Ok(())
    }
}
