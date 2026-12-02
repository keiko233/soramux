//! `OciDriver`: runs agents in rootless Podman / Docker Engine containers through `bollard`
//! over the engine's local UDS or Named Pipe (docs/architecture/runtime-isolation.md,
//! docs/SPEC.md §2.4, §3.1, §6.4).
//!
//! - **Engine discovery** ([`socket_candidates`], [`OciDriver::detect`]): rootless Podman first
//!   (`$XDG_RUNTIME_DIR/podman/podman.sock`, `/run/user/<uid>/podman/podman.sock`), then Docker
//!   (`DOCKER_HOST` when it names a `unix://` / `npipe://` endpoint, `/var/run/docker.sock`,
//!   `\\.\pipe\docker_engine`). TCP / TLS / SSH engines are never used.
//! - **Mount plan** ([`build_container_mounts`]): a pure, validated plan that mounts exactly the
//!   session worktree at `/workspace`, the common `.git` dir at its own path, the isolated
//!   profile dir at the provider's container config path, the per-session restricted proxy at
//!   `/run/soramux/agent.sock`, and optional shared build caches. The host admin socket, the
//!   host home directory and host credential directories are rejected.
//! - **Driver** ([`OciDriver`]): one driver per session container. ACP agents get the
//!   container's attached stdio; PTY agents get a container TTY behind the regular
//!   [`PtyHandle`]; helpers run through the exec API in the same container. Teardown stops and
//!   force-removes the container and is idempotent.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bollard::Docker;
use bollard::container::LogOutput;
use bollard::exec::{StartExecOptions, StartExecResults};
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountType};
use bollard::query_parameters::{
    AttachContainerOptions, CreateContainerOptions, RemoveContainerOptions,
    ResizeContainerTTYOptions, ResizeExecOptions, StopContainerOptions, WaitContainerOptions,
};
use futures::{Stream, StreamExt as _};
use tokio::io::{AsyncWrite, AsyncWriteExt as _, DuplexStream};
use tokio::task::JoinHandle;

use soramux_core::proto::{AgentProvider, AgentTransport, RuntimeKind};
use soramux_core::runtime::{HelperOutput, PtySize, RuntimeDriver, SpawnSpec};

use crate::RuntimeError;
use crate::pty::PtyHandle;

/// Container path of the session worktree.
pub const CONTAINER_WORKSPACE: &str = "/workspace";
/// Container path of the per-session restricted soramux proxy socket.
pub const CONTAINER_AGENT_SOCKET: &str = "/run/soramux/agent.sock";
/// `HOME` of the agent user inside the container.
pub const CONTAINER_HOME: &str = "/home/agent";
/// Container path of the shared `sccache` directory.
pub const CONTAINER_SCCACHE_DIR: &str = "/cache/sccache";
/// Container path of the shared pnpm content-addressable store.
pub const CONTAINER_PNPM_STORE_DIR: &str = "/cache/pnpm-store";
/// File name of the daemon's host admin socket; never mounted into a container.
pub const ADMIN_SOCKET_FILE: &str = "soramux.sock";
/// Label marking containers created by soramuxd.
pub const LABEL_MANAGED: &str = "io.soramux.managed";
/// Label carrying the owning session id.
pub const LABEL_SESSION_ID: &str = "io.soramux.session-id";
/// Host variables passed into containers and in-container shells (everything else is computed,
/// never inherited from the host environment).
pub const CONTAINER_ENV_PASSTHROUGH: &[&str] = &["TERM", "COLORTERM", "LANG", "LC_ALL", "LC_CTYPE"];

/// Host-home entries that hold credentials and must never be mounted (nor anything inside them).
const HOST_CREDENTIAL_ENTRIES: &[&str] = &[
    ".claude",
    ".claude.json",
    ".codex",
    ".gemini",
    ".cursor",
    ".config",
    ".ssh",
    ".gnupg",
    ".aws",
    ".docker",
    ".kube",
];

/// Engine request timeout (seconds) for API calls; streams (attach/exec) are not limited.
const ENGINE_TIMEOUT_SECS: u64 = 120;
/// Capacity of the in-memory pipes that demultiplex attached container stdio.
const PIPE_CAPACITY: usize = 64 * 1024;
/// Default grace period before `stop` escalates to `SIGKILL`.
const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Engine discovery
// ---------------------------------------------------------------------------

/// Which OCI engine serves a socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OciEngineKind {
    /// Podman (rootless preferred) via its Docker-compatible API.
    Podman,
    /// Docker Engine.
    Docker,
}

impl OciEngineKind {
    /// The matching protobuf [`RuntimeKind`].
    #[must_use]
    pub const fn runtime_kind(self) -> RuntimeKind {
        match self {
            Self::Podman => RuntimeKind::RUNTIME_KIND_PODMAN,
            Self::Docker => RuntimeKind::RUNTIME_KIND_DOCKER,
        }
    }

    /// The engine serving `kind`, if it is an OCI runtime.
    #[must_use]
    pub const fn from_runtime_kind(kind: RuntimeKind) -> Option<Self> {
        match kind {
            RuntimeKind::RUNTIME_KIND_PODMAN => Some(Self::Podman),
            RuntimeKind::RUNTIME_KIND_DOCKER => Some(Self::Docker),
            _ => None,
        }
    }

    /// Lower-case display name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Podman => "podman",
            Self::Docker => "docker",
        }
    }
}

/// Where a candidate socket came from (discovery order is documented on [`socket_candidates`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OciSocketSource {
    /// `$XDG_RUNTIME_DIR/podman/podman.sock` (rootless Podman).
    XdgRuntimeDir,
    /// `/run/user/<uid>/podman/podman.sock` (rootless Podman).
    RunUser,
    /// `DOCKER_HOST` (`unix://` or `npipe://` only).
    DockerHost,
    /// `/var/run/docker.sock`.
    DefaultUnix,
    /// `\\.\pipe\docker_engine`.
    DefaultNamedPipe,
    /// An explicitly configured socket.
    Explicit,
}

/// One engine socket candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciSocketResolution {
    /// The engine expected behind the socket.
    pub engine: OciEngineKind,
    /// Unix socket path or Windows named pipe path (no URI scheme).
    pub address: String,
    /// Discovery source.
    pub source: OciSocketSource,
}

/// Engine selection settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OciConfig {
    /// Restrict discovery to one engine.
    pub engine: Option<OciEngineKind>,
    /// Use exactly this socket instead of discovery.
    pub socket: Option<OciSocketResolution>,
}

/// Rootless Podman socket candidates, in preference order.
#[must_use]
pub fn podman_socket_candidates(
    env: impl Fn(&str) -> Option<String>,
    uid: Option<u32>,
) -> Vec<OciSocketResolution> {
    let mut out = Vec::new();
    if cfg!(windows) {
        return out;
    }
    if let Some(dir) = env("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        out.push(OciSocketResolution {
            engine: OciEngineKind::Podman,
            address: Path::new(&dir)
                .join("podman")
                .join("podman.sock")
                .to_string_lossy()
                .into_owned(),
            source: OciSocketSource::XdgRuntimeDir,
        });
    }
    if let Some(uid) = uid {
        out.push(OciSocketResolution {
            engine: OciEngineKind::Podman,
            address: format!("/run/user/{uid}/podman/podman.sock"),
            source: OciSocketSource::RunUser,
        });
    }
    dedup(out)
}

/// Docker Engine socket candidates, in preference order. A `DOCKER_HOST` with a network scheme
/// (`tcp://`, `ssh://`, …) is ignored: soramux only talks to local engines.
#[must_use]
pub fn docker_socket_candidates(env: impl Fn(&str) -> Option<String>) -> Vec<OciSocketResolution> {
    let mut out = Vec::new();
    if let Some(host) = env("DOCKER_HOST").filter(|h| !h.is_empty()) {
        let local = host
            .strip_prefix("unix://")
            .or_else(|| host.strip_prefix("npipe://"));
        if let Some(address) = local.filter(|a| !a.is_empty()) {
            out.push(OciSocketResolution {
                engine: if address.contains("podman") {
                    OciEngineKind::Podman
                } else {
                    OciEngineKind::Docker
                },
                address: address.to_owned(),
                source: OciSocketSource::DockerHost,
            });
        }
    }
    if cfg!(windows) {
        out.push(OciSocketResolution {
            engine: OciEngineKind::Docker,
            address: r"\\.\pipe\docker_engine".to_owned(),
            source: OciSocketSource::DefaultNamedPipe,
        });
    } else {
        out.push(OciSocketResolution {
            engine: OciEngineKind::Docker,
            address: "/var/run/docker.sock".to_owned(),
            source: OciSocketSource::DefaultUnix,
        });
    }
    dedup(out)
}

/// Every candidate in preference order: rootless Podman first, then Docker.
#[must_use]
pub fn socket_candidates(
    env: impl Fn(&str) -> Option<String>,
    uid: Option<u32>,
) -> Vec<OciSocketResolution> {
    let mut out = podman_socket_candidates(&env, uid);
    out.extend(docker_socket_candidates(&env));
    dedup(out)
}

/// The first candidate whose socket exists (no connection is attempted).
#[must_use]
pub fn resolve_socket(
    env: impl Fn(&str) -> Option<String>,
    uid: Option<u32>,
    exists: impl Fn(&Path) -> bool,
) -> Option<OciSocketResolution> {
    socket_candidates(env, uid)
        .into_iter()
        .find(|c| exists(Path::new(&c.address)))
}

fn dedup(list: Vec<OciSocketResolution>) -> Vec<OciSocketResolution> {
    let mut out: Vec<OciSocketResolution> = Vec::with_capacity(list.len());
    for item in list {
        if !out.iter().any(|o| o.address == item.address) {
            out.push(item);
        }
    }
    out
}

/// The daemon's real uid (Unix), used for `/run/user/<uid>` and the container user.
#[must_use]
pub fn current_uid() -> Option<u32> {
    #[cfg(unix)]
    {
        Some(rustix::process::getuid().as_raw())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// A connected, version-negotiated OCI engine. Cheap to clone.
#[derive(Clone)]
pub struct OciEngine {
    docker: Docker,
    kind: OciEngineKind,
    address: String,
}

impl std::fmt::Debug for OciEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OciEngine")
            .field("kind", &self.kind)
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

impl OciEngine {
    /// Engine kind (refined from the engine's `/version` components).
    #[must_use]
    pub const fn kind(&self) -> OciEngineKind {
        self.kind
    }

    /// Socket path / pipe name.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The underlying `bollard` client.
    #[must_use]
    pub const fn client(&self) -> &Docker {
        &self.docker
    }

    /// Ids of all containers (running or not) labelled `key=value`.
    ///
    /// # Errors
    /// Engine failures.
    pub async fn containers_with_label(
        &self,
        key: &str,
        value: &str,
    ) -> Result<Vec<String>, RuntimeError> {
        let options = bollard::query_parameters::ListContainersOptions {
            all: true,
            limit: None,
            size: false,
            filters: Some(HashMap::from([(
                "label".to_owned(),
                vec![format!("{key}={value}")],
            )])),
        };
        Ok(self
            .docker
            .list_containers(Some(options))
            .await
            .map_err(|e| oci_err("list containers", &e))?
            .into_iter()
            .filter_map(|c| c.id)
            .collect())
    }

    /// Whether `image` is present locally (no pull is attempted).
    ///
    /// # Errors
    /// Engine failures other than "not found".
    pub async fn has_image(&self, image: &str) -> Result<bool, RuntimeError> {
        match self
            .docker
            .inspect_image(
                image,
                None::<bollard::query_parameters::InspectImageOptions>,
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(e) if is_status(&e, 404) => Ok(false),
            Err(e) => Err(oci_err("inspect image", &e)),
        }
    }
}

// ---------------------------------------------------------------------------
// Mount plan
// ---------------------------------------------------------------------------

/// Optional shared build caches (docs/SPEC.md §3.2). Never a profile or credential dir.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OciCacheMounts {
    /// Shared `sccache` directory (mounted at [`CONTAINER_SCCACHE_DIR`]).
    pub sccache_dir: Option<PathBuf>,
    /// Shared pnpm store (`PNPM_STORE_DIR`, mounted at [`CONTAINER_PNPM_STORE_DIR`]).
    pub pnpm_store_dir: Option<PathBuf>,
}

/// Inputs for [`build_container_mounts`]. Pure data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciMountSpec {
    /// Agent provider (selects the container config path).
    pub provider: AgentProvider,
    /// Session worktree (`<repo_root>/.worktree/<slug>`), or the repo/scratch dir.
    pub worktree_path: PathBuf,
    /// Common git dir (`<repo_root>/.git`) when the session runs in a linked worktree.
    pub common_git_dir: Option<PathBuf>,
    /// Isolated profile directory (`<data_dir>/profiles/<profile_id>`). `None` for profile-less
    /// standalone Terminal sessions (ADR 0010 §5.1).
    pub profile_dir: Option<PathBuf>,
    /// Per-session restricted proxy socket (`<data_dir>/run/<session_id>.sock`).
    pub proxy_socket: PathBuf,
    /// Shared caches.
    pub caches: OciCacheMounts,
    /// The daemon's host admin socket (rejected if any mount would expose it).
    pub admin_socket: Option<PathBuf>,
    /// The host user's home directory (rejected, as are its ancestors and credential dirs).
    pub host_home: Option<PathBuf>,
}

/// What a planned mount is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OciMountKind {
    /// Session worktree at `/workspace`.
    Workspace,
    /// Common git dir at its matching absolute path.
    CommonGitDir,
    /// Isolated account profile at the provider's config path.
    Profile,
    /// Per-session restricted soramux proxy socket.
    AgentSocket,
    /// Shared `sccache` dir.
    Sccache,
    /// Shared pnpm store.
    PnpmStore,
}

/// One validated bind mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciMount {
    /// Purpose.
    pub kind: OciMountKind,
    /// Absolute host path.
    pub host: PathBuf,
    /// Absolute container path.
    pub container: String,
    /// Mounted read-only.
    pub read_only: bool,
}

impl OciMount {
    /// Docker `-v`-style bind string (`host:container:rw|ro`), for display and inspection.
    #[must_use]
    pub fn bind(&self) -> String {
        format!(
            "{}:{}:{}",
            self.host.display(),
            self.container,
            if self.read_only { "ro" } else { "rw" }
        )
    }

    fn to_engine_mount(&self) -> Mount {
        Mount {
            target: Some(self.container.clone()),
            source: Some(self.host.to_string_lossy().into_owned()),
            typ: Some(MountType::BIND),
            read_only: Some(self.read_only),
            ..Default::default()
        }
    }
}

/// Container path where `provider`'s isolated profile directory is mounted.
#[must_use]
pub const fn container_config_dir(provider: AgentProvider) -> &'static str {
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => "/home/agent/.claude",
        AgentProvider::AGENT_PROVIDER_CODEX => "/home/agent/.codex",
        AgentProvider::AGENT_PROVIDER_OPENCODE => "/home/agent/.config/opencode",
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => "/home/agent/.gemini",
        AgentProvider::AGENT_PROVIDER_CURSOR => "/home/agent/.cursor",
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => {
            "/home/agent/.config/soramux-profile"
        }
    }
}

/// Environment for the shared caches (`SCCACHE_DIR`/`RUSTC_WRAPPER`, `PNPM_STORE_DIR`).
#[must_use]
pub fn cache_env(caches: &OciCacheMounts) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if caches.sccache_dir.is_some() {
        env.insert("SCCACHE_DIR".to_owned(), CONTAINER_SCCACHE_DIR.to_owned());
        env.insert("RUSTC_WRAPPER".to_owned(), "sccache".to_owned());
    }
    if caches.pnpm_store_dir.is_some() {
        env.insert(
            "PNPM_STORE_DIR".to_owned(),
            CONTAINER_PNPM_STORE_DIR.to_owned(),
        );
        env.insert(
            "npm_config_store_dir".to_owned(),
            CONTAINER_PNPM_STORE_DIR.to_owned(),
        );
    }
    env
}

fn reject(what: &str, path: &Path, why: &str) -> RuntimeError {
    RuntimeError::InvalidSpec(format!(
        "refusing to mount {what} `{}`: {why}",
        path.display()
    ))
}

/// Rejects relative paths, `..`/`.` components, the admin socket and the host home directory.
fn validate_host_path(what: &str, path: &Path, spec: &OciMountSpec) -> Result<(), RuntimeError> {
    if !path.is_absolute() {
        return Err(reject(what, path, "host mount paths must be absolute"));
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(reject(what, path, "host mount paths must be normalized"));
    }
    if path.file_name().is_some_and(|n| n == ADMIN_SOCKET_FILE) {
        return Err(reject(
            what,
            path,
            "the daemon admin socket is never mounted",
        ));
    }
    if let Some(admin) = &spec.admin_socket
        && admin.starts_with(path)
    {
        return Err(reject(
            what,
            path,
            "it is (or contains) the daemon admin socket",
        ));
    }
    if let Some(home) = &spec.host_home {
        if home.starts_with(path) {
            return Err(reject(
                what,
                path,
                "it is (or contains) the host home directory",
            ));
        }
        if let Some(entry) = HOST_CREDENTIAL_ENTRIES
            .iter()
            .find(|entry| path.starts_with(home.join(entry)))
        {
            return Err(reject(
                what,
                path,
                &format!("it is inside the host credential path `~/{entry}`"),
            ));
        }
    }
    Ok(())
}

/// Builds and validates the bind mounts for one session container.
///
/// The plan contains, in order: the worktree at [`CONTAINER_WORKSPACE`], the common git dir at
/// its own absolute path (when set), the profile dir at [`container_config_dir`], the proxy
/// socket at [`CONTAINER_AGENT_SOCKET`], then the optional caches. All mounts are read-write.
///
/// # Errors
/// [`RuntimeError::InvalidSpec`] if any host path is relative or unnormalized, is (or contains)
/// the admin socket or the host home directory, lies inside a host credential directory
/// (`~/.claude`, `~/.codex`, …), if the common git dir contains the worktree (i.e. it would
/// expose the repository root), if a cache overlaps the profile dir, if the proxy socket is
/// the admin socket, or if two mounts share a container target.
pub fn build_container_mounts(spec: &OciMountSpec) -> Result<Vec<OciMount>, RuntimeError> {
    let mut mounts = Vec::new();

    validate_host_path("worktree", &spec.worktree_path, spec)?;
    mounts.push(OciMount {
        kind: OciMountKind::Workspace,
        host: spec.worktree_path.clone(),
        container: CONTAINER_WORKSPACE.to_owned(),
        read_only: false,
    });

    if let Some(git) = &spec.common_git_dir {
        validate_host_path("common git dir", git, spec)?;
        if spec.worktree_path.starts_with(git) {
            return Err(reject(
                "common git dir",
                git,
                "it contains the worktree (the repository root is never mounted)",
            ));
        }
        let container = git.to_string_lossy().replace('\\', "/");
        if !container.starts_with('/') {
            return Err(reject(
                "common git dir",
                git,
                "it has no POSIX-absolute container equivalent",
            ));
        }
        mounts.push(OciMount {
            kind: OciMountKind::CommonGitDir,
            host: git.clone(),
            container,
            read_only: false,
        });
    }

    if let Some(profile_dir) = &spec.profile_dir {
        validate_host_path("profile dir", profile_dir, spec)?;
        if profile_dir.starts_with(&spec.worktree_path)
            || spec.worktree_path.starts_with(profile_dir)
        {
            return Err(reject(
                "profile dir",
                profile_dir,
                "it overlaps the worktree",
            ));
        }
        mounts.push(OciMount {
            kind: OciMountKind::Profile,
            host: profile_dir.clone(),
            container: container_config_dir(spec.provider).to_owned(),
            read_only: false,
        });
    }

    validate_host_path("agent proxy socket", &spec.proxy_socket, spec)?;
    if spec.admin_socket.as_deref() == Some(spec.proxy_socket.as_path()) {
        return Err(reject(
            "agent proxy socket",
            &spec.proxy_socket,
            "it is the daemon admin socket",
        ));
    }
    mounts.push(OciMount {
        kind: OciMountKind::AgentSocket,
        host: spec.proxy_socket.clone(),
        container: CONTAINER_AGENT_SOCKET.to_owned(),
        read_only: false,
    });

    push_cache_mounts(spec, &mut mounts)?;

    for (i, m) in mounts.iter().enumerate() {
        if mounts[..i].iter().any(|o| o.container == m.container) {
            return Err(reject(
                "path",
                &m.host,
                &format!("container target `{}` is mounted twice", m.container),
            ));
        }
    }
    Ok(mounts)
}

fn push_cache_mounts(spec: &OciMountSpec, mounts: &mut Vec<OciMount>) -> Result<(), RuntimeError> {
    let caches = [
        (
            OciMountKind::Sccache,
            "sccache dir",
            spec.caches.sccache_dir.as_ref(),
            CONTAINER_SCCACHE_DIR,
        ),
        (
            OciMountKind::PnpmStore,
            "pnpm store",
            spec.caches.pnpm_store_dir.as_ref(),
            CONTAINER_PNPM_STORE_DIR,
        ),
    ];
    for (kind, what, host, container) in caches {
        let Some(host) = host else { continue };
        validate_host_path(what, host, spec)?;
        if let Some(profile_dir) = &spec.profile_dir
            && (host.starts_with(profile_dir) || profile_dir.starts_with(host))
        {
            return Err(reject(
                what,
                host,
                "a profile directory is never a shared cache",
            ));
        }
        mounts.push(OciMount {
            kind,
            host: host.clone(),
            container: container.to_owned(),
            read_only: false,
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Container spec & driver
// ---------------------------------------------------------------------------

/// Everything needed to create one session container. Pure data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciContainerSpec {
    /// Image reference (must already be present; no pulls are performed).
    pub image: String,
    /// Container name (unique per engine).
    pub name: String,
    /// Validated mounts from [`build_container_mounts`].
    pub mounts: Vec<OciMount>,
    /// Labels (the driver adds [`LABEL_MANAGED`]).
    pub labels: BTreeMap<String, String>,
    /// `user[:group]` the agent runs as; defaults to the daemon's uid:gid so the proxy
    /// socket's `SO_PEERCRED` check and file ownership match.
    pub user: Option<String>,
    /// Network mode (`None` keeps the engine default).
    pub network_mode: Option<String>,
    /// Grace period before stop escalates to `SIGKILL`.
    pub stop_timeout: Duration,
}

impl OciContainerSpec {
    /// A spec with defaults for the optional fields.
    #[must_use]
    pub fn new(image: impl Into<String>, name: impl Into<String>, mounts: Vec<OciMount>) -> Self {
        Self {
            image: image.into(),
            name: name.into(),
            mounts,
            labels: BTreeMap::new(),
            user: None,
            network_mode: None,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
        }
    }

    /// Host worktree mounted at `/workspace`.
    fn workspace_host(&self) -> Option<&Path> {
        self.mounts
            .iter()
            .find(|m| m.kind == OciMountKind::Workspace)
            .map(|m| m.host.as_path())
    }

    /// Maps a host path to its container path through the mount table.
    ///
    /// # Errors
    /// [`RuntimeError::InvalidSpec`] if `host` is outside every mount.
    pub fn container_path(&self, host: &Path) -> Result<String, RuntimeError> {
        container_path_in_mounts(&self.mounts, host)
    }
}

/// Maps a host path into a container path through a validated mount table.
///
/// The socket mount is excluded: a path that lives only behind the agent socket is not a
/// valid working directory for agents or helpers.
///
/// # Errors
/// [`RuntimeError::InvalidSpec`] if `host` is outside every mount.
pub fn container_path_in_mounts(mounts: &[OciMount], host: &Path) -> Result<String, RuntimeError> {
    if host.as_os_str().is_empty() {
        return Ok(CONTAINER_WORKSPACE.to_owned());
    }
    mounts
        .iter()
        .filter(|m| m.kind != OciMountKind::AgentSocket)
        .find_map(|m| {
            let rel = host.strip_prefix(&m.host).ok()?;
            let mut out = m.container.trim_end_matches('/').to_owned();
            for part in rel.components() {
                out.push('/');
                out.push_str(&part.as_os_str().to_string_lossy());
            }
            if out.is_empty() {
                out.push('/');
            }
            Some(out)
        })
        .ok_or_else(|| {
            RuntimeError::InvalidSpec(format!(
                "`{}` is not mounted into the session container",
                host.display()
            ))
        })
}

/// A created session container. Cheap to clone; [`OciContainer::remove`] is idempotent.
#[derive(Clone)]
pub struct OciContainer {
    engine: OciEngine,
    id: String,
    stop_timeout: Duration,
    removed: Arc<AtomicBool>,
}

impl std::fmt::Debug for OciContainer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OciContainer")
            .field("id", &self.id)
            .field("engine", &self.engine.kind)
            .finish_non_exhaustive()
    }
}

impl OciContainer {
    /// Engine container id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Engine the container lives in.
    #[must_use]
    pub const fn engine(&self) -> &OciEngine {
        &self.engine
    }

    /// Stops (with the configured grace period) and force-removes the container. Calling it
    /// again, or on a container that is already gone, succeeds.
    ///
    /// # Errors
    /// Engine failures other than "not found" / "already stopped".
    ///
    /// Cancel-safe: the container only counts as removed once the engine confirmed it, so a
    /// removal interrupted by task cancellation is retried by the next call.
    pub async fn remove(&self) -> Result<(), RuntimeError> {
        if self.removed.load(Ordering::Acquire) {
            return Ok(());
        }
        let docker = &self.engine.docker;
        let t = i32::try_from(self.stop_timeout.as_secs()).unwrap_or(i32::MAX);
        match docker
            .stop_container(
                &self.id,
                Some(StopContainerOptions {
                    t: Some(t),
                    signal: None,
                }),
            )
            .await
        {
            Ok(_) => {}
            Err(e) if is_status(&e, 404) || is_status(&e, 304) => {}
            Err(e) => {
                tracing::debug!(container = %self.id, error = %e, "stop failed; forcing removal");
            }
        }
        self.force_remove().await
    }

    /// Kills (`SIGKILL`) and removes the container without a grace period. Idempotent and
    /// cancel-safe like [`OciContainer::remove`].
    ///
    /// # Errors
    /// Engine failures other than "not found" / "removal in progress".
    pub async fn force_remove(&self) -> Result<(), RuntimeError> {
        if self.removed.load(Ordering::Acquire) {
            return Ok(());
        }
        match self
            .engine
            .docker
            .remove_container(
                &self.id,
                Some(RemoveContainerOptions {
                    force: true,
                    v: true,
                    link: false,
                }),
            )
            .await
        {
            // 404: already gone; 409: removal already in progress.
            Ok(()) => {}
            Err(e) if is_status(&e, 404) || is_status(&e, 409) => {}
            Err(e) => return Err(oci_err("remove container", &e)),
        }
        self.removed.store(true, Ordering::Release);
        Ok(())
    }

    /// Spawns [`OciContainer::force_remove`] on the current runtime (used from `Drop`).
    fn remove_in_background(&self) {
        if self.removed.load(Ordering::Acquire) {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let this = self.clone();
            handle.spawn(async move {
                if let Err(error) = this.force_remove().await {
                    tracing::warn!(container = %this.id, %error, "background container removal failed");
                }
            });
        } else {
            tracing::warn!(container = %self.id, "no runtime to remove a dropped container");
        }
    }

    /// Waits for the container's main process and returns its exit code.
    async fn wait_exit(&self) -> i32 {
        let mut stream = self.engine.docker.wait_container(
            &self.id,
            Some(WaitContainerOptions {
                condition: "not-running".to_owned(),
            }),
        );
        match stream.next().await {
            Some(Ok(resp)) => i32::try_from(resp.status_code).unwrap_or(-1),
            Some(Err(bollard::errors::Error::DockerContainerWaitError { code, .. })) => {
                i32::try_from(code).unwrap_or(-1)
            }
            Some(Err(_)) | None => -1,
        }
    }
}

type OutputStream = Pin<Box<dyn Stream<Item = Result<LogOutput, bollard::errors::Error>> + Send>>;
type InputSink = Pin<Box<dyn AsyncWrite + Send>>;

/// Attached container / exec standard input. `Sync` (the engine's writer is only `Send`), so
/// handles can live in state that is shared across `.await`s.
pub struct OciStdin {
    inner: Mutex<InputSink>,
}

impl std::fmt::Debug for OciStdin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OciStdin").finish_non_exhaustive()
    }
}

impl OciStdin {
    fn new(inner: InputSink) -> Self {
        Self {
            inner: Mutex::new(inner),
        }
    }

    fn sink(&mut self) -> std::io::Result<&mut InputSink> {
        self.inner
            .get_mut()
            .map_err(|_| std::io::Error::other("container stdin poisoned"))
    }
}

impl AsyncWrite for OciStdin {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut().sink() {
            Ok(sink) => sink.as_mut().poll_write(cx, buf),
            Err(e) => std::task::Poll::Ready(Err(e)),
        }
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut().sink() {
            Ok(sink) => sink.as_mut().poll_flush(cx),
            Err(e) => std::task::Poll::Ready(Err(e)),
        }
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut().sink() {
            Ok(sink) => sink.as_mut().poll_shutdown(cx),
            Err(e) => std::task::Poll::Ready(Err(e)),
        }
    }
}

/// ACP agent attached to a container's stdio (demultiplexed into readers).
pub struct OciPipedProcess {
    /// Agent standard input (the container's attached stdin).
    pub stdin: Option<OciStdin>,
    /// Agent standard output.
    pub stdout: Option<DuplexStream>,
    /// Agent standard error (drain it, or output stalls once the pipe fills).
    pub stderr: Option<DuplexStream>,
    /// The container.
    pub container: OciContainer,
    pump: JoinHandle<()>,
}

impl std::fmt::Debug for OciPipedProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OciPipedProcess")
            .field("container", &self.container)
            .finish_non_exhaustive()
    }
}

/// A helper command running through the exec API in the session container.
pub struct OciExecProcess {
    /// Exec id.
    pub exec_id: String,
    /// Helper standard input.
    pub stdin: Option<OciStdin>,
    /// Helper standard output.
    pub stdout: Option<DuplexStream>,
    /// Helper standard error.
    pub stderr: Option<DuplexStream>,
    engine: OciEngine,
    pump: JoinHandle<()>,
}

impl std::fmt::Debug for OciExecProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OciExecProcess")
            .field("exec_id", &self.exec_id)
            .finish_non_exhaustive()
    }
}

impl OciExecProcess {
    /// Stops relaying the helper's output (the exec API cannot signal the process; it ends at
    /// the latest when the session container is removed).
    pub fn detach(&mut self) {
        self.pump.abort();
    }

    /// Waits for the helper's output to end, then returns its exit code (`-1` if unknown).
    ///
    /// # Errors
    /// Engine failures while inspecting the exec.
    pub async fn wait(&mut self) -> Result<i32, RuntimeError> {
        if !self.pump.is_finished() {
            // The pump ends when the exec's output stream closes (the process exited).
            let _ = (&mut self.pump).await;
        }
        for _ in 0..50 {
            let info = self
                .engine
                .docker
                .inspect_exec(&self.exec_id)
                .await
                .map_err(|e| oci_err("inspect exec", &e))?;
            if info.running != Some(true) {
                return Ok(info
                    .exit_code
                    .and_then(|c| i32::try_from(c).ok())
                    .unwrap_or(-1));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(-1)
    }
}

/// Handle to a process started by [`OciDriver`].
#[derive(Debug)]
pub enum OciProcess {
    /// ACP agent with attached stdio.
    Acp(OciPipedProcess),
    /// TUI agent attached to the container TTY.
    Pty(PtyHandle),
    /// Helper command (exec API).
    Helper(OciExecProcess),
}

/// Container TTY behind a [`PtyHandle`] (`PtyHandle::from_container`).
pub(crate) struct OciTty {
    container: OciContainer,
    output: Mutex<OutputStream>,
    input: OciStdin,
    pending: Vec<u8>,
    exit: Option<i32>,
}

impl std::fmt::Debug for OciTty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OciTty")
            .field("container", &self.container)
            .field("exit", &self.exit)
            .finish_non_exhaustive()
    }
}

impl OciTty {
    pub(crate) async fn read(&mut self, buf: &mut [u8]) -> Result<usize, RuntimeError> {
        let output = self
            .output
            .get_mut()
            .map_err(|_| RuntimeError::Pty("container tty poisoned".to_owned()))?;
        while self.pending.is_empty() {
            match output.next().await {
                Some(Ok(chunk)) => self.pending.extend_from_slice(chunk.as_ref()),
                Some(Err(e)) => return Err(oci_err("read container tty", &e)),
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.pending.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }

    pub(crate) async fn write(&mut self, bytes: &[u8]) -> Result<(), RuntimeError> {
        self.input
            .write_all(bytes)
            .await
            .map_err(|e| RuntimeError::io("write container tty", e))?;
        self.input
            .flush()
            .await
            .map_err(|e| RuntimeError::io("flush container tty", e))
    }

    /// Resizes asynchronously (the engine call is fire-and-forget; failures are logged).
    pub(crate) fn resize(&self, size: PtySize) -> Result<(), RuntimeError> {
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|e| RuntimeError::Pty(format!("resize outside a runtime: {e}")))?;
        let docker = self.container.engine.docker.clone();
        let id = self.container.id.clone();
        handle.spawn(async move {
            let options = ResizeContainerTTYOptions {
                h: i32::from(size.rows),
                w: i32::from(size.cols),
            };
            if let Err(error) = docker.resize_container_tty(&id, options).await {
                tracing::debug!(container = %id, %error, "container tty resize failed");
            }
        });
        Ok(())
    }

    pub(crate) const fn try_wait(&self) -> Option<i32> {
        self.exit
    }

    pub(crate) async fn wait(&mut self) -> i32 {
        if let Some(code) = self.exit {
            return code;
        }
        let code = self.container.wait_exit().await;
        self.exit = Some(code);
        code
    }

    pub(crate) async fn kill(&mut self) -> Result<(), RuntimeError> {
        self.container.force_remove().await?;
        self.exit.get_or_insert(-1);
        Ok(())
    }
}

impl Drop for OciTty {
    fn drop(&mut self) {
        // Matches native PTYs: dropping the handle never leaves the agent running.
        self.container.remove_in_background();
    }
}

/// Interactive TTY exec inside an already-running session container (ADR 0010 §5.3.3).
///
/// Unlike [`OciTty`], killing or dropping this handle **never** stops or removes the container:
/// the container belongs to the session's agent channel, while this handle backs only an
/// on-demand operator shell.
pub(crate) struct OciExecTty {
    engine: OciEngine,
    exec_id: String,
    output: Mutex<OutputStream>,
    input: OciStdin,
    pending: Vec<u8>,
    exit: Option<i32>,
}

impl std::fmt::Debug for OciExecTty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OciExecTty")
            .field("exec_id", &self.exec_id)
            .field("engine", &self.engine.kind)
            .field("exit", &self.exit)
            .finish_non_exhaustive()
    }
}

impl OciExecTty {
    pub(crate) async fn read(&mut self, buf: &mut [u8]) -> Result<usize, RuntimeError> {
        let output = self
            .output
            .get_mut()
            .map_err(|_| RuntimeError::Pty("container exec tty poisoned".to_owned()))?;
        while self.pending.is_empty() {
            match output.next().await {
                Some(Ok(chunk)) => self.pending.extend_from_slice(chunk.as_ref()),
                Some(Err(e)) => return Err(oci_err("read container exec tty", &e)),
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.pending.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }

    pub(crate) async fn write(&mut self, bytes: &[u8]) -> Result<(), RuntimeError> {
        self.input
            .write_all(bytes)
            .await
            .map_err(|e| RuntimeError::io("write container exec tty", e))?;
        self.input
            .flush()
            .await
            .map_err(|e| RuntimeError::io("flush container exec tty", e))
    }

    /// Resizes the exec TTY asynchronously via `resize_exec` (fire-and-forget; failures logged).
    pub(crate) fn resize(&self, size: PtySize) -> Result<(), RuntimeError> {
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|e| RuntimeError::Pty(format!("resize outside a runtime: {e}")))?;
        let docker = self.engine.docker.clone();
        let exec_id = self.exec_id.clone();
        handle.spawn(async move {
            let options = ResizeExecOptions {
                h: i32::from(size.rows),
                w: i32::from(size.cols),
            };
            if let Err(error) = docker.resize_exec(&exec_id, options).await {
                tracing::debug!(exec_id = %exec_id, %error, "container exec tty resize failed");
            }
        });
        Ok(())
    }

    pub(crate) const fn try_wait(&self) -> Option<i32> {
        self.exit
    }

    pub(crate) async fn wait(&mut self) -> i32 {
        if let Some(code) = self.exit {
            return code;
        }
        for _ in 0..50 {
            match self.engine.docker.inspect_exec(&self.exec_id).await {
                Ok(info) if info.running != Some(true) => {
                    let code = info
                        .exit_code
                        .and_then(|c| i32::try_from(c).ok())
                        .unwrap_or(-1);
                    self.exit = Some(code);
                    return code;
                }
                Ok(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                Err(_) => break,
            }
        }
        self.exit = Some(-1);
        -1
    }

    /// Closes exec stdin so the shell exits without removing the container.
    pub(crate) async fn kill(&mut self) -> Result<(), RuntimeError> {
        let _ = self.input.shutdown().await;
        self.exit.get_or_insert(-1);
        Ok(())
    }
}

/// Validates parameters for an interactive OCI container exec without contacting the engine.
///
/// # Errors
/// [`RuntimeError::InvalidSpec`] if `container_id`, `argv`, `workdir`, or `size` is invalid.
pub fn validate_interactive_exec_params(
    container_id: &str,
    argv: &[String],
    workdir: &str,
    size: PtySize,
) -> Result<(), RuntimeError> {
    if container_id.trim().is_empty()
        || container_id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(RuntimeError::InvalidSpec(format!(
            "container id `{container_id}` is invalid"
        )));
    }
    if argv.first().is_none_or(String::is_empty) {
        return Err(RuntimeError::InvalidSpec(
            "argv must contain a non-empty program".to_owned(),
        ));
    }
    if !workdir.starts_with('/') || workdir.contains('\0') {
        return Err(RuntimeError::InvalidSpec(format!(
            "container workdir `{workdir}` must be an absolute POSIX path"
        )));
    }
    if size.cols == 0 || size.rows == 0 {
        return Err(RuntimeError::InvalidSpec(format!(
            "pty size must be non-zero, got {}x{}",
            size.cols, size.rows
        )));
    }
    Ok(())
}

/// Starts an interactive TTY exec inside an already-running OCI container (ADR 0010 §5.3.3).
pub(crate) async fn spawn_interactive_exec(
    engine: &OciEngine,
    container_id: &str,
    argv: &[String],
    env: &BTreeMap<String, String>,
    workdir: &str,
    size: PtySize,
) -> Result<OciExecTty, RuntimeError> {
    validate_interactive_exec_params(container_id, argv, workdir, size)?;
    let created = engine
        .docker
        .create_exec(
            container_id,
            ExecConfig {
                attach_stdin: Some(true),
                attach_stdout: Some(true),
                attach_stderr: Some(true),
                tty: Some(true),
                env: Some(env_list(env)),
                cmd: Some(argv.to_vec()),
                working_dir: Some(workdir.to_owned()),
                user: default_user(),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| {
            if is_status(&e, 404) || is_status(&e, 409) {
                RuntimeError::Precondition(
                    "runtime released; open a standalone Terminal session for this project"
                        .to_owned(),
                )
            } else {
                oci_err("create interactive exec", &e)
            }
        })?;
    let started = engine
        .docker
        .start_exec(
            &created.id,
            Some(StartExecOptions {
                detach: false,
                tty: true,
                output_capacity: None,
            }),
        )
        .await
        .map_err(|e| {
            if is_status(&e, 404) || is_status(&e, 409) {
                RuntimeError::Precondition(
                    "runtime released; open a standalone Terminal session for this project"
                        .to_owned(),
                )
            } else {
                oci_err("start interactive exec", &e)
            }
        })?;
    let StartExecResults::Attached { output, input } = started else {
        return Err(RuntimeError::InvalidSpec(
            "interactive exec started detached".to_owned(),
        ));
    };
    let resize_opts = ResizeExecOptions {
        h: i32::from(size.rows),
        w: i32::from(size.cols),
    };
    if let Err(error) = engine.docker.resize_exec(&created.id, resize_opts).await {
        tracing::debug!(exec_id = %created.id, %error, "initial interactive exec tty resize failed");
    }
    Ok(OciExecTty {
        engine: engine.clone(),
        exec_id: created.id,
        output: Mutex::new(output),
        input: OciStdin::new(input),
        pending: Vec::new(),
        exit: None,
    })
}

/// Where helpers for an ACP session's `terminal/*` run: the session container plus the
/// host-worktree ↔ `/workspace` mapping.
#[derive(Debug, Clone)]
pub struct OciExecTarget {
    engine: OciEngine,
    container_id: String,
    spec: Arc<OciContainerSpec>,
}

impl OciExecTarget {
    /// Container id.
    #[must_use]
    pub fn container_id(&self) -> &str {
        &self.container_id
    }

    /// Runs `spec` in the container (cwd translated through the mount table).
    ///
    /// # Errors
    /// [`RuntimeError::InvalidSpec`] for an empty argv or an unmounted cwd; engine failures.
    pub async fn exec(&self, spec: &SpawnSpec) -> Result<OciExecProcess, RuntimeError> {
        exec_in(&self.engine, &self.container_id, &self.spec, spec).await
    }
}

/// Runs agents in one session container on a Podman / Docker engine.
#[derive(Debug, Clone)]
pub struct OciDriver {
    engine: OciEngine,
    spec: Arc<OciContainerSpec>,
    container: Arc<Mutex<Option<OciContainer>>>,
}

impl OciDriver {
    /// Connects to the socket at `address` (Unix socket path or named pipe) and negotiates
    /// the API version. `kind` is refined from the engine's `/version` components.
    ///
    /// # Errors
    /// [`RuntimeError::NotFound`] if the socket does not exist; engine failures.
    pub async fn connect_socket(
        address: &str,
        kind: OciEngineKind,
    ) -> Result<OciEngine, RuntimeError> {
        let docker =
            Docker::connect_with_socket(address, ENGINE_TIMEOUT_SECS, bollard::API_DEFAULT_VERSION)
                .map_err(|e| match e {
                    bollard::errors::Error::SocketNotFoundError(p) => {
                        RuntimeError::NotFound(p.into())
                    }
                    other => oci_err("connect", &other),
                })?;
        let docker = docker
            .negotiate_version()
            .await
            .map_err(|e| oci_err("negotiate API version", &e))?;
        let version = docker
            .version()
            .await
            .map_err(|e| oci_err("query engine version", &e))?;
        let is_podman = version
            .components
            .iter()
            .flatten()
            .any(|c| c.name.to_ascii_lowercase().contains("podman"));
        let kind = if is_podman {
            OciEngineKind::Podman
        } else if kind == OciEngineKind::Podman {
            OciEngineKind::Docker
        } else {
            kind
        };
        Ok(OciEngine {
            docker,
            kind,
            address: address.to_owned(),
        })
    }

    /// Connects with `bollard`'s platform defaults (`/var/run/docker.sock` or
    /// `\\.\pipe\docker_engine`).
    ///
    /// # Errors
    /// Engine failures.
    pub async fn connect_local_defaults() -> Result<OciEngine, RuntimeError> {
        let address = docker_socket_candidates(|_| None)
            .into_iter()
            .next()
            .map(|c| c.address)
            .ok_or_else(|| RuntimeError::InvalidSpec("no default engine socket".to_owned()))?;
        Self::connect_socket(&address, OciEngineKind::Docker).await
    }

    /// First reachable rootless Podman engine, if any.
    pub async fn detect_podman() -> Option<OciEngine> {
        let candidates = podman_socket_candidates(|k| std::env::var(k).ok(), current_uid());
        first_reachable(candidates, Some(OciEngineKind::Podman)).await
    }

    /// First reachable Docker engine, if any.
    pub async fn detect_docker() -> Option<OciEngine> {
        let candidates = docker_socket_candidates(|k| std::env::var(k).ok());
        first_reachable(candidates, Some(OciEngineKind::Docker)).await
    }

    /// Resolves an engine according to `config` (explicit socket, or discovery in preference
    /// order, optionally restricted to one engine kind).
    pub async fn detect(config: &OciConfig) -> Option<OciEngine> {
        if let Some(socket) = &config.socket {
            return match Self::connect_socket(&socket.address, socket.engine).await {
                Ok(engine) => Some(engine),
                Err(error) => {
                    tracing::debug!(address = %socket.address, %error, "configured OCI socket unreachable");
                    None
                }
            };
        }
        let candidates = socket_candidates(|k| std::env::var(k).ok(), current_uid());
        first_reachable(candidates, config.engine).await
    }

    /// A driver for one session container on `engine`.
    #[must_use]
    pub fn new(engine: OciEngine, spec: OciContainerSpec) -> Self {
        Self {
            engine,
            spec: Arc::new(spec),
            container: Arc::new(Mutex::new(None)),
        }
    }

    /// The engine.
    #[must_use]
    pub const fn engine(&self) -> &OciEngine {
        &self.engine
    }

    /// The container spec.
    #[must_use]
    pub fn spec(&self) -> &OciContainerSpec {
        &self.spec
    }

    /// The session container, once [`RuntimeDriver::spawn_agent`] created it.
    #[must_use]
    pub fn container(&self) -> Option<OciContainer> {
        self.container.lock().ok().and_then(|c| c.clone())
    }

    /// Where ACP `terminal/*` helpers run, once the container exists.
    #[must_use]
    pub fn exec_target(&self) -> Option<OciExecTarget> {
        self.container().map(|c| OciExecTarget {
            engine: self.engine.clone(),
            container_id: c.id,
            spec: Arc::clone(&self.spec),
        })
    }

    /// Runs a helper to completion in the container with a deadline and an output cap (each
    /// stream capped at `max_output_bytes`; excess sets `truncated`).
    ///
    /// # Errors
    /// [`RuntimeError::Timeout`], [`RuntimeError::InvalidSpec`] if no container is running,
    /// or engine failures.
    pub async fn run_helper_bounded(
        &self,
        spec: SpawnSpec,
        timeout: Duration,
        max_output_bytes: usize,
    ) -> Result<HelperOutput, RuntimeError> {
        let OciProcess::Helper(mut proc) = self.exec_helper(spec).await? else {
            return Err(RuntimeError::InvalidSpec(
                "exec_helper returned a non-helper process".to_owned(),
            ));
        };
        drop(proc.stdin.take());
        let stdout = proc.stdout.take();
        let stderr = proc.stderr.take();
        let run = async {
            let (out, err) = tokio::join!(
                crate::host::read_capped(stdout, max_output_bytes),
                crate::host::read_capped(stderr, max_output_bytes),
            );
            let exit_code = proc.wait().await?;
            let (stdout, out_trunc) = out?;
            let (stderr, err_trunc) = err?;
            Ok::<_, RuntimeError>(HelperOutput {
                exit_code,
                stdout,
                stderr,
                truncated: out_trunc || err_trunc,
            })
        };
        Box::pin(tokio::time::timeout(timeout, run))
            .await
            .map_err(|_| RuntimeError::Timeout(timeout))?
    }

    fn create_body(
        &self,
        spec: &SpawnSpec,
        tty: bool,
    ) -> Result<ContainerCreateBody, RuntimeError> {
        let Some((program, args)) = spec.argv.split_first() else {
            return Err(RuntimeError::InvalidSpec("argv is empty".to_owned()));
        };
        let cwd = self.spec.container_path(&spec.cwd)?;
        let mut labels: HashMap<String, String> = self
            .spec
            .labels
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        labels.insert(LABEL_MANAGED.to_owned(), "true".to_owned());
        let user = self.spec.user.clone().or_else(default_user);
        let userns_mode =
            (self.engine.kind == OciEngineKind::Podman && cfg!(unix)).then(|| "keep-id".to_owned());
        Ok(ContainerCreateBody {
            image: Some(self.spec.image.clone()),
            // `argv` is authoritative: the image's entrypoint wrapper is not run (the engine's
            // init process reaps zombies instead).
            entrypoint: Some(vec![program.clone()]),
            cmd: Some(args.to_vec()),
            env: Some(env_list(&spec.env)),
            working_dir: Some(cwd),
            user,
            tty: Some(tty),
            open_stdin: Some(true),
            stdin_once: Some(true),
            attach_stdin: Some(true),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            labels: Some(labels),
            host_config: Some(HostConfig {
                mounts: Some(
                    self.spec
                        .mounts
                        .iter()
                        .map(OciMount::to_engine_mount)
                        .collect(),
                ),
                network_mode: self.spec.network_mode.clone(),
                userns_mode,
                init: Some(true),
                security_opt: Some(vec!["no-new-privileges".to_owned()]),
                cap_drop: Some(vec!["ALL".to_owned()]),
                auto_remove: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    /// Creates the container, attaches to it (before start, so no output is lost) and starts it.
    async fn create_and_attach(
        &self,
        spec: &SpawnSpec,
        tty: bool,
    ) -> Result<(OciContainer, OutputStream, InputSink), RuntimeError> {
        let body = self.create_body(spec, tty)?;
        let docker = &self.engine.docker;
        let created = docker
            .create_container(
                Some(CreateContainerOptions {
                    name: Some(self.spec.name.clone()),
                    platform: String::new(),
                }),
                body,
            )
            .await
            .map_err(|e| oci_err("create container", &e))?;
        let container = OciContainer {
            engine: self.engine.clone(),
            id: created.id,
            stop_timeout: self.spec.stop_timeout,
            removed: Arc::new(AtomicBool::new(false)),
        };
        if let Ok(mut slot) = self.container.lock() {
            *slot = Some(container.clone());
        }
        let started = async {
            let attached = docker
                .attach_container(
                    &container.id,
                    Some(AttachContainerOptions {
                        stream: true,
                        stdin: true,
                        stdout: true,
                        stderr: true,
                        logs: false,
                        detach_keys: None,
                    }),
                )
                .await
                .map_err(|e| oci_err("attach container", &e))?;
            docker
                .start_container(&container.id, None)
                .await
                .map_err(|e| oci_err("start container", &e))?;
            if tty {
                let (cols, rows) = spec.pty_size;
                if cols > 0 && rows > 0 {
                    let options = ResizeContainerTTYOptions {
                        h: i32::from(rows),
                        w: i32::from(cols),
                    };
                    if let Err(error) = docker.resize_container_tty(&container.id, options).await {
                        tracing::debug!(%error, "initial container tty resize failed");
                    }
                }
            }
            Ok::<_, RuntimeError>((attached.output, attached.input))
        }
        .await;
        match started {
            Ok((output, input)) => Ok((container, output, input)),
            Err(error) => {
                // Partial start-up must not leak a container.
                if let Err(e) = container.remove().await {
                    tracing::warn!(container = %container.id, error = %e, "cleanup after failed start");
                }
                Err(error)
            }
        }
    }
}

async fn first_reachable(
    candidates: Vec<OciSocketResolution>,
    only: Option<OciEngineKind>,
) -> Option<OciEngine> {
    for candidate in candidates {
        if !Path::new(&candidate.address).exists() && !cfg!(windows) {
            continue;
        }
        match OciDriver::connect_socket(&candidate.address, candidate.engine).await {
            Ok(engine) if only.is_none_or(|k| k == engine.kind) => return Some(engine),
            Ok(engine) => {
                tracing::debug!(address = %candidate.address, kind = ?engine.kind, "engine kind not requested");
            }
            Err(error) => {
                tracing::debug!(address = %candidate.address, %error, "OCI socket unreachable");
            }
        }
    }
    None
}

/// The daemon's `uid:gid`, so container processes match the proxy socket's owner.
#[cfg(unix)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "mirrors the non-Unix variant, which has no numeric user"
)]
fn default_user() -> Option<String> {
    Some(format!(
        "{}:{}",
        rustix::process::getuid().as_raw(),
        rustix::process::getgid().as_raw()
    ))
}

#[cfg(not(unix))]
fn default_user() -> Option<String> {
    None
}

fn env_list(env: &BTreeMap<String, String>) -> Vec<String> {
    env.iter().map(|(k, v)| format!("{k}={v}")).collect()
}

/// Demultiplexes an attach/exec output stream into stdout/stderr pipes.
fn spawn_demux(mut output: OutputStream) -> (DuplexStream, DuplexStream, JoinHandle<()>) {
    let (mut stdout_tx, stdout_rx) = tokio::io::duplex(PIPE_CAPACITY);
    let (mut stderr_tx, stderr_rx) = tokio::io::duplex(PIPE_CAPACITY);
    let pump = tokio::spawn(async move {
        let mut out_open = true;
        let mut err_open = true;
        while let Some(item) = output.next().await {
            match item {
                Ok(LogOutput::StdOut { message } | LogOutput::Console { message }) => {
                    if out_open && stdout_tx.write_all(&message).await.is_err() {
                        out_open = false;
                    }
                }
                Ok(LogOutput::StdErr { message }) => {
                    if err_open && stderr_tx.write_all(&message).await.is_err() {
                        err_open = false;
                    }
                }
                Ok(LogOutput::StdIn { .. }) => {}
                Err(error) => {
                    tracing::debug!(%error, "container output stream ended with error");
                    break;
                }
            }
        }
        // Dropping the writers delivers EOF to the readers.
    });
    (stdout_rx, stderr_rx, pump)
}

async fn exec_in(
    engine: &OciEngine,
    container_id: &str,
    container_spec: &OciContainerSpec,
    spec: &SpawnSpec,
) -> Result<OciExecProcess, RuntimeError> {
    if spec.argv.first().is_none_or(String::is_empty) {
        return Err(RuntimeError::InvalidSpec(
            "argv must contain a non-empty program".to_owned(),
        ));
    }
    let cwd = container_spec.container_path(&spec.cwd)?;
    let created = engine
        .docker
        .create_exec(
            container_id,
            ExecConfig {
                attach_stdin: Some(true),
                attach_stdout: Some(true),
                attach_stderr: Some(true),
                tty: Some(false),
                env: Some(env_list(&spec.env)),
                cmd: Some(spec.argv.clone()),
                working_dir: Some(cwd),
                user: container_spec.user.clone().or_else(default_user),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| oci_err("create exec", &e))?;
    let started = engine
        .docker
        .start_exec(
            &created.id,
            Some(StartExecOptions {
                detach: false,
                tty: false,
                output_capacity: None,
            }),
        )
        .await
        .map_err(|e| oci_err("start exec", &e))?;
    let StartExecResults::Attached { output, input } = started else {
        return Err(RuntimeError::InvalidSpec(
            "exec started detached".to_owned(),
        ));
    };
    let (stdout, stderr, pump) = spawn_demux(output);
    Ok(OciExecProcess {
        exec_id: created.id,
        stdin: Some(OciStdin::new(input)),
        stdout: Some(stdout),
        stderr: Some(stderr),
        engine: engine.clone(),
        pump,
    })
}

impl RuntimeDriver for OciDriver {
    type Process = OciProcess;
    type Error = RuntimeError;

    async fn prepare_env(&self, spec: &SpawnSpec) -> Result<(), RuntimeError> {
        if spec.argv.first().is_none_or(String::is_empty) {
            return Err(RuntimeError::InvalidSpec(
                "argv must contain a non-empty program".to_owned(),
            ));
        }
        if self.spec.image.trim().is_empty() {
            return Err(RuntimeError::InvalidSpec(
                "a container image is required".to_owned(),
            ));
        }
        if self.spec.workspace_host().is_none() {
            return Err(RuntimeError::InvalidSpec(
                "the mount plan has no /workspace mount".to_owned(),
            ));
        }
        self.spec.container_path(&spec.cwd)?;
        for mount in &self.spec.mounts {
            if tokio::fs::symlink_metadata(&mount.host).await.is_err() {
                return Err(RuntimeError::NotFound(mount.host.clone()));
            }
        }
        if !self.engine.has_image(&self.spec.image).await? {
            return Err(RuntimeError::InvalidSpec(format!(
                "image `{}` is not present on the {} engine (pull it first)",
                self.spec.image,
                self.engine.kind.as_str()
            )));
        }
        Ok(())
    }

    async fn spawn_agent(&self, spec: SpawnSpec) -> Result<OciProcess, RuntimeError> {
        self.prepare_env(&spec).await?;
        match spec.transport {
            AgentTransport::AGENT_TRANSPORT_ACP => {
                let (container, output, input) = self.create_and_attach(&spec, false).await?;
                let (stdout, stderr, pump) = spawn_demux(output);
                Ok(OciProcess::Acp(OciPipedProcess {
                    stdin: Some(OciStdin::new(input)),
                    stdout: Some(stdout),
                    stderr: Some(stderr),
                    container,
                    pump,
                }))
            }
            AgentTransport::AGENT_TRANSPORT_PTY | AgentTransport::AGENT_TRANSPORT_TERMINAL => {
                let (cols, rows) = spec.pty_size;
                if cols == 0 || rows == 0 {
                    return Err(RuntimeError::InvalidSpec(format!(
                        "pty size must be non-zero, got {cols}x{rows}"
                    )));
                }
                let (container, output, input) = self.create_and_attach(&spec, true).await?;
                Ok(OciProcess::Pty(PtyHandle::from_container(OciTty {
                    container,
                    output: Mutex::new(output),
                    input: OciStdin::new(input),
                    pending: Vec::new(),
                    exit: None,
                })))
            }
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED => Err(RuntimeError::InvalidSpec(
                "transport must be resolved (ACP, PTY, or TERMINAL) before spawn".to_owned(),
            )),
        }
    }

    async fn exec_helper(&self, spec: SpawnSpec) -> Result<OciProcess, RuntimeError> {
        let container = self.container().ok_or_else(|| {
            RuntimeError::InvalidSpec("the session container is not running".to_owned())
        })?;
        exec_in(&self.engine, &container.id, &self.spec, &spec)
            .await
            .map(OciProcess::Helper)
    }

    async fn teardown(&self, process: OciProcess) -> Result<(), RuntimeError> {
        match process {
            OciProcess::Acp(mut p) => {
                // Closing stdin first lets well-behaved ACP agents exit on their own.
                if let Some(mut stdin) = p.stdin.take() {
                    let _ = stdin.shutdown().await;
                }
                let result = p.container.remove().await;
                p.pump.abort();
                result
            }
            OciProcess::Pty(mut pty) => pty.kill().await,
            OciProcess::Helper(p) => {
                // Exec processes end with the container; a finished helper needs nothing.
                p.pump.abort();
                Ok(())
            }
        }
    }
}

fn is_status(err: &bollard::errors::Error, code: u16) -> bool {
    matches!(err, bollard::errors::Error::DockerResponseServerError { status_code, .. } if *status_code == code)
}

fn oci_err(context: &str, err: &bollard::errors::Error) -> RuntimeError {
    RuntimeError::Oci(format!("{context}: {err}"))
}
