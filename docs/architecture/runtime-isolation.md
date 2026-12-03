# Runtime Isolation

> Status: Draft (Phase 1 scaffolding) · Canonical source: docs/SPEC.md §2.3, §2.4, §2.5, §6.4, §6.5

All agent execution goes through a `RuntimeDriver` abstraction. Host, OCI, Apple Container, WSL, Windows Sandbox, and Kubernetes topologies differ in process custody and isolation, but session actors see the same lifecycle: prepare, spawn, and tear down. How soramuxd talks to a spawned agent is decided by the transport: ACP sessions run the ACP connection over piped stdio, legacy `AGENT_TRANSPORT_PTY` sessions attach a pseudo-terminal, and standalone `AGENT_TRANSPORT_TERMINAL` sessions are an operator shell PTY with no agent channel. An ACP session may additionally open an on-demand operator shell inside its runtime without turning its agent channel into a PTY (ADR 0010).

## `RuntimeDriver` Trait

`soramux-core` owns the trait and domain types; `soramux-runtime` provides implementations. The trait is async and uses typed `thiserror` errors.

```rust
pub struct SpawnSpec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,                  // <repo_root>/.worktree/<slug> or the repo root
    pub env: BTreeMap<String, String>, // sanitized; account isolation already applied
    pub transport: AgentTransport,     // ACP: piped stdio; PTY: pseudo-terminal
    pub pty_size: (u16, u16),          // ignored for ACP
}

pub trait RuntimeDriver: Send + Sync {
    type Process: Send;
    type Error: std::error::Error + Send + Sync + 'static;

    fn prepare_env(&self, spec: &SpawnSpec)
        -> impl Future<Output = Result<(), Self::Error>> + Send;

    fn spawn_agent(&self, spec: SpawnSpec)
        -> impl Future<Output = Result<Self::Process, Self::Error>> + Send;

    fn exec_helper(&self, spec: SpawnSpec)
        -> impl Future<Output = Result<Self::Process, Self::Error>> + Send;

    fn teardown(&self, process: Self::Process)
        -> impl Future<Output = Result<(), Self::Error>> + Send;
}
```

- `prepare_env` validates the project/worktree, profile directory, runtime availability, and mount paths before any process starts.
- `spawn_agent` starts the entrypoint chosen by `SpawnSpec.transport`: the provider's ACP entrypoint with piped stdio for ACP, or the TUI command on a pseudo-terminal of `pty_size` for PTY. It returns a handle carrying runtime identity, container/process IDs, and generation metadata.
- `exec_helper` runs bounded, non-interactive commands such as `git`, `gh`, or file inspection in the same isolation boundary. It backs ACP `terminal/*` requests (via `AcpTerminalActor`) and the git helpers.
- `teardown` is idempotent and must release processes, containers, mounts, and temporary sockets even after partial startup.

### Transport Selection (ACP, Terminal, or legacy PTY)

`SpawnSpec.transport` is resolved once at session creation and never changes:

- **`AGENT_TRANSPORT_ACP`** — the driver spawns the provider's ACP entrypoint with **piped stdio** inside the session's isolation (host env or container). `AcpClientActor` then speaks ACP over those pipes; soramuxd is the ACP client. In container mode this is the container's attached stdio, so no extra host socket is involved.
- **`AGENT_TRANSPORT_TERMINAL`** — the driver spawns the configured command or synthesized `$SHELL` attached to a pseudo-terminal of `pty_size`; this is an operator shell session (`provider_id` `"terminal"` or a terminal-transport `custom:<slug>`), not an agent channel. `PtyIoActor` owns it and `PTY_KIND_TERMINAL` requires an operator caller.
- **`AGENT_TRANSPORT_PTY`** — deprecated explicit opt-in: the driver spawns the TUI command attached to a pseudo-terminal of `pty_size`; `PtyIoActor` owns it. Under the default `[acp].allow_pty_fallback = false`, `AGENT_TRANSPORT_UNSPECIFIED` never selects this silently.

The per-provider ACP entrypoint comes from the `AgentCatalog` snapshot (built-in defaults overlaid by read-only `agents.toml`, SQLite `custom_agents` / `installed_adapters`, and Tier 2 verification state; SPEC §2.5) and is resolved by the pure four-tier `soramux_runtime::resolver::resolve_acp_entrypoint` (ADR 0010 §3.2). Under the default `allow_pty_fallback = false`, an agent with no ACP entrypoint fails with `FAILED_PRECONDITION` and remediation hints instead of resolving to PTY; Cursor only launches over ACP when its native `acp` subcommand is verified or an override/Tier 3 adapter exists.

### ACP Client Capabilities (Sandboxed)

soramuxd implements the ACP client side inside the same isolation boundary (SPEC §6.5):

- `fs/read_text_file` and `fs/write_text_file` are confined to `Session.working_dir`; paths are canonicalized and escapes (including symlink escapes) are rejected with a JSON-RPC error, never silently redirected.
- `terminal/create|output|wait_for_exit|kill|release` execute through `RuntimeDriver::exec_helper` in the same container, microVM, WSL distribution, or sanitized host sandbox, never in the daemon's own environment.
- `session/new` passes the `soramux mcp` stdio server in `mcpServers`, so ACP agents get `ask_human`, `send_message`, `delegate_task`, `report_task_status` and worktree tools natively.

```rust
// soramux-runtime::pty
pub trait PtyBackend: Send + Sync {
    /// Spawns `spec.argv` on a new PTY of `spec.pty_size` with exactly `spec.env`.
    fn open(&self, spec: &SpawnSpec)
        -> impl Future<Output = Result<PtyHandle, RuntimeError>> + Send;
}

impl PtyHandle {
    pub async fn read(&mut self, buf: &mut [u8]) -> Result<usize, RuntimeError>; // 0 = EOF
    pub async fn write(&mut self, bytes: &[u8]) -> Result<(), RuntimeError>;
    pub fn resize(&self, size: PtySize) -> Result<(), RuntimeError>;
    pub fn try_wait(&mut self) -> Result<Option<i32>, RuntimeError>;
    pub async fn wait(&mut self) -> Result<i32, RuntimeError>;
    pub async fn kill(&mut self) -> Result<(), RuntimeError>; // dropping the handle also kills
}
```

`PtyBackend` backs legacy `AGENT_TRANSPORT_PTY` sessions, standalone `AGENT_TRANSPORT_TERMINAL` sessions, and on-demand operator shells (`OperatorTerminalActor` via `soramux_runtime::pty::spawn_interactive`, ADR 0010 §5.3). The agent channel of an ACP session still runs strictly over piped stdio (never a PTY); an operator may separately open an interactive shell PTY inside the session's runtime via `InteractiveExecTarget` (`Host { cwd }`, `Oci { engine, container_id }`, `Apple { container_name }`, `Wsl { distro }`), which lives in `soramux-runtime` rather than on the `soramux-core` `RuntimeDriver` trait:

- **Host:** spawns a local PTY rooted at `working_dir` with sanitized profile env (`soramux_env: None`, omitting `SORAMUX_SESSION_TOKEN`) and rc-skipping flags (`bash --norc --noprofile`, `zsh -f`, or `sh`; `%COMSPEC%` on Windows) for profile-bound shells unless `[terminal] source_rc_files = true`.
- **OCI:** runs bollard `create_exec` / `start_exec` (`tty: Some(true)`) + `resize_exec` inside `Session.container_id` with `cwd = /workspace`, `container_config_dir(provider)`, `HOME=/home/agent`, and `CONTAINER_ENV_PASSTHROUGH`; shell exit or kill never removes the container.
- **Apple Container:** runs `container exec --tty --interactive` against `Session.container_id` with in-container `/workspace` paths and env.
- **WSL2:** runs `wsl.exe [-d <distro>] --cd <translated working_dir>` with translated profile paths and `CONTAINER_ENV_PASSTHROUGH`.

`SessionActor` persists `Session.container_id` on OCI/Apple container start, updates it on `SwitchSessionAccount`, and clears it in `release_runtime()` (and `recover_stale_sessions` clears it on restart). Container/WSL sessions whose runtime was released reject operator shell requests with `failed_precondition`.

The PTY backend is selected behind `#[cfg]` and never leaks into actor logic. On Unix, `pty-process` is the preferred async split. On Windows, `conpty` is the preferred backend. A cross-platform `portable-pty-psmux` or pinned `portable-pty = "0.8"` remains the fastest Phase 1 fallback behind the same trait. **Never use unpatched `portable-pty = "0.9"`**: its Windows ConPTY `PSEUDOCONSOLE_INHERIT_CURSOR` handling can hang indefinitely.

## Driver and Topology Matrix

| Driver                 | Topology / target                                       | Implementation                                                          | Isolation model                                                                    | Phase    |
| ---------------------- | ------------------------------------------------------- | ----------------------------------------------------------------------- | ---------------------------------------------------------------------------------- | -------- |
| `HostDriver`           | Bare-metal Linux, macOS, Windows                        | Local process plus sanitized environment (ACP over piped stdio, or PTY) | Per-profile env/config directories; no container                                   | 1        |
| `OciDriver`            | Rootless Podman first; Docker and macOS/Windows engines | `bollard` over UDS or Named Pipe                                        | One worktree at `/workspace`; one profile volume at the standard agent config path | 2        |
| `SelfContained`        | Linux or cloud VPS                                      | Daemon and agents in one container or Pod                               | Single deployment boundary; still profile-scoped inside                            | 2        |
| `AppleContainerDriver` | macOS 26+ Apple Silicon                                 | Apple `container` CLI / Containerization framework                      | Dedicated lightweight microVM per agent                                            | 3+       |
| `WslDriver`            | Windows 11 with WSL2                                    | `wsl.exe` (default) or `wslc`                                           | Linux namespace inside WSL; Windows host remains outside                           | 3+       |
| `WinSandboxDriver`     | Windows 11                                              | Windows Sandbox                                                         | Disposable sandbox per agent                                                       | 3+       |
| `KubeDriver`           | Kubernetes                                              | `kube-rs`                                                               | Pod-level isolation; reserved                                                      | Reserved |

## Lifecycle Phases

1. **Validate:** resolve project, worktree, profile, provider, image, and runtime kind. Reject an unavailable runtime before creating a session record.
2. **Prepare:** canonicalize paths, verify the worktree is under `<repo_root>/.worktree/`, create profile/config directories, and compute environment and mounts.
3. **Spawn:** start the entrypoint selected by `SpawnSpec.transport` with the sanitized environment and working directory. Record the runtime handle and generation.
4. **Connect/Attach:** for ACP, `AcpClientActor` runs `initialize` → `session/new` (cwd = worktree, `mcpServers` includes `soramux mcp`), or `session/load` when resuming, over piped stdio. For PTY, open the PTY at the initial rows/columns and hand it to `PtyIoActor`.
5. **Serve:** for ACP, stream `session/update`, deliver prompts/cancel, and service `fs/*`, `terminal/*`, and permission requests; for PTY, stream bytes, accept prompts, proxy helper commands, and watch for exit or OOM.
6. **Teardown:** stop children, remove the container, clean up mounts and per-session sockets, and release the worktree lock. Teardown runs on stop, failure, and daemon shutdown.

Every phase transition is persisted and emitted as a session event. A failure after step 3 still runs teardown, so partially created containers cannot leak.

## Multi-Account Env Isolation

One profile maps to exactly one config directory and one set of provider credentials. Session creation accepts a `profile_id`; the driver derives the environment from that profile, never from ambient host variables.

### Host Mode

- **Claude Code:** set `CLAUDE_CONFIG_DIR=<profile_dir>`. Unset `ANTHROPIC_API_KEY` unless the profile explicitly configures it. On macOS set `CLAUDE_SECURESTORAGE_CONFIG_DIR=""`. Verify `.credentials.json` isolation on Linux and WSL2.
- **Codex CLI:** set `CODEX_HOME=<profile_dir>` and ensure `cli_auth_credentials_store = "file"` in the profile's `config.toml`.
- **Common:** unset inherited provider API keys, `XDG_CONFIG_HOME` side channels, and any host credential variables not explicitly present in `extra_env`. Sanitize `PATH`, `HOME`, and locale deterministically.
- **Verification:** startup checks that two profiles do not resolve to the same config directory and that a session cannot read another profile's credentials.

### Container Mode

`OciDriver` bind-mounts only the assigned worktree at `/workspace` and the assigned profile directory at the standard config path, such as `/root/.claude` or `/home/agent/.claude`. It must not mount the host's `~/.claude`, `~/.codex`, or the daemon admin socket. This removes host credential leakage and permits `--dangerously-skip-permissions` inside the isolated boundary.

Mount rules:

- One worktree per container; never mount the repository root when a worktree is active.
- Mount `<repo_root>/.git` at its matching common-gitdir path so `git commit` and `git diff` work.
- Optionally mount shared `sccache` and `PNPM_STORE_DIR` caches read-write, but never mount a profile or credential directory as a shared cache.
- Use a per-session network namespace where the provider does not require host networking.

Implementation (`soramux_runtime::oci`, Phase 2):

- **Engine discovery** prefers rootless Podman — `$XDG_RUNTIME_DIR/podman/podman.sock`, then
  `/run/user/<uid>/podman/podman.sock` — and falls back to Docker: `DOCKER_HOST` (only `unix://` /
  `npipe://`; network schemes are ignored), `/var/run/docker.sock`, `\\.\pipe\docker_engine`.
  `bollard` is built with only its `pipe` feature (no TCP/TLS/SSH, no `chrono`).
  `ClusterInfoResponse.available_runtimes` lists `RUNTIME_KIND_PODMAN` / `_DOCKER` when the
  engine answers a bounded probe.
- **Mount plan** (`build_container_mounts`, pure and unit-tested): worktree → `/workspace`;
  `<repo_root>/.git` → same path (linked-worktree sessions only); profile dir → the provider's
  config path (`/home/agent/.claude`, `.codex`, `.config/opencode`, `.gemini`, `.cursor`, or
  `.config/soramux-profile` for custom agents); per-session proxy → `/run/soramux/agent.sock`;
  optional `sccache` → `/cache/sccache` and `PNPM_STORE_DIR` → `/cache/pnpm-store`. The plan is
  rejected if any host path is relative or contains `..`, is or contains the admin socket (or is
  named `soramux.sock`), is or contains `$HOME`, lies in a host credential path (`~/.claude`,
  `~/.codex`, `~/.gemini`, `~/.config`, `~/.ssh`, …), if the "git dir" contains the worktree,
  or if a cache overlaps the profile.
- **Container**: `argv` is authoritative (entrypoint = `argv[0]`), the engine's init reaps
  zombies, `no-new-privileges`, `cap_drop: ALL`, and the agent runs as the daemon's `uid:gid`
  (`userns=keep-id` on Podman) so the proxy's `SO_PEERCRED` check and file ownership match.
  The environment is computed: provider config vars point at the container paths, `HOME` is
  `/home/agent`, `SORAMUX_SOCKET=/run/soramux/agent.sock`, `PATH` comes from the image, and
  only `TERM`/`COLORTERM`/`LANG`/`LC_*` are taken from the host. Images are never pulled; a
  missing image fails session creation with `failed_precondition`. Defaults come from
  `SORAMUX_OCI_IMAGE`, `SORAMUX_OCI_ENGINE`, `SORAMUX_OCI_NETWORK`, `SORAMUX_OCI_MCP_COMMAND`
  (the `soramux` binary inside the image), `SCCACHE_DIR` and `PNPM_STORE_DIR`.
- **Transports**: ACP uses the container's attached stdio (demultiplexed); the ACP `cwd` is
  `/workspace`, and `fs/*` paths under it are mapped back onto the host worktree before
  confinement. ACP `terminal/*` runs through the exec API in the same container (the exec API
  cannot signal a helper, so `terminal/kill` detaches and the helper ends with the container
  at the latest). PTY sessions attach the container TTY behind the regular `PtyHandle`
  (resize = engine TTY resize; kill = force-remove).
- **Teardown** stops (grace period) and force-removes the container; it is idempotent and
  cancel-safe, runs on stop, failure, agent exit and daemon shutdown, and also shuts down the
  session's proxy socket. Containers carry `io.soramux.managed=true` and
  `io.soramux.session-id=<id>` labels.

### Apple Container (`soramux_runtime::apple_container`, Phase 3)

`AppleContainerDriver` targets macOS 26+ on Apple Silicon and shells out to the Apple
`container` CLI (Containerization framework); it does not use the Docker API. Availability is
platform-gated: `detect()` returns `None` off macOS, and on macOS probes
`container --version` with a 5-second deadline.

- **Mount plan**: delegates to the same `build_container_mounts` planner as `OciDriver`, so
  all host-path invariants apply unchanged: absolute normalized paths only, and no `$HOME`,
  admin socket, `soramux.sock`, or host credential directory such as `~/.claude`, `~/.codex`,
  `~/.gemini`, or `~/.ssh`.
- **Run argv** (pure and unit-tested): `container run --rm --name <name> --volume
<host>:<container> --workdir /workspace --env K=V <image> <argv…>`. PTY adds `--tty
--interactive`.
- **Transports**: ACP attaches the CLI's piped stdio; PTY runs the CLI under a native host PTY.
  Helper commands use `container exec --workdir <mapped cwd> --env K=V <name> <argv…>`;
  ACP `terminal/*` therefore stays inside the microVM.
- **Environment**: provider config paths point at `/home/agent/...`, `HOME=/home/agent`, and
  `SORAMUX_SOCKET=/run/soramux/agent.sock`; only terminal/locale variables pass through from
  the host.
- **Images**: never pulled. A missing local image fails session creation with
  `failed_precondition`.
- **Teardown**: force-deletes the named container (`container delete --force`) and is safe to
  call after a failed or partial start.

### WSL2 (`soramux_runtime::wsl`, Phase 3)

`WslDriver` targets Windows 11 with WSL2 and launches every agent and helper through
`wsl.exe` (or an explicit `wslc`). Availability is platform-gated: `detect()` returns `None`
off Windows, and on Windows probes `wsl.exe --status` with a 5-second deadline. `--status`
reports the machine-wide WSL service; a launch still fails with `failed_precondition` if the
selected distribution itself cannot start.

- **Path translation** (pure and unit-tested): `C:\Users\alice\repo` →
  `/mnt/c/Users/alice/repo`; `\\?\C:\...` verbatim prefixes are stripped; drive letters are
  lower-cased and separators normalized. Relative, UNC, `.`/`..`, control-character, `/`,
  and pre-mapped POSIX paths are rejected.
- **Launch argv**: `wsl.exe [-d <distro>] --cd <wsl-cwd> -- env -i K=V … <argv…>`. The Linux
  environment is explicit, so the Windows host's provider credentials and `PATH` are never
  inherited.
- **Transports**: ACP uses `wsl.exe`'s piped stdio; PTY runs `wsl.exe` through the native
  Windows PTY. ACP `terminal/*` runs in the same distribution via `exec_helper`. The ACP
  `cwd`/`agent_root` is the `/mnt/<drive>` worktree path, while `fs/*` paths are mapped back
  to the Windows worktree for confinement.
- **Profiles**: the isolated profile directory is translated to its `/mnt/<drive>` form and
  used for `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, or `XDG_CONFIG_HOME`.
- **Soramux IPC limitation**: WSL sessions currently do not receive a `soramux mcp` server or
  `SORAMUX_SOCKET`. The per-session agent proxy is a Windows named pipe (or a host UDS) and is
  not reachable from the Linux distribution without a TCP bridge, which the default
  zero-TCP-port mode forbids. A future WSL-native bridge must preserve the scoped-token gate
  before MCP injection is enabled.
- **Teardown**: kills the `wsl.exe` bridge; the Linux process exits with its controlling
  pipe/PTY.

## Container → Daemon Socket

Containerized agents never receive the host admin socket. When `OciDriver` runs an agent container on a host daemon, it bind-mounts a per-session restricted UDS proxy at `/run/soramux/agent.sock`. The injected `soramux` CLI inside the container uses this socket plus a short-lived `SORAMUX_SESSION_TOKEN` scoped to `(cluster_id, session_id)`.

The proxy listens at `<data_dir>/run/<session_id>.sock` (`0600`, `SO_PEERCRED`-checked) and is
created fresh (with a fresh token) on every agent (re)start. Unlike the admin socket it has no
operator mode: a request without a bearer token is `unauthenticated`, a token for another
session is `permission_denied`, and `/ws/*` is closed. The proxy permits only `CoordinationService` and read-only/project-scoped worktree tools. It rejects admin RPCs, account management, peer mutation, and cross-session access. The token is HMAC-SHA256 signed, expires quickly, and is rotated on session restart. The proxy must validate the token, enforce the session scope, and forward over the inherited connection without exposing the host socket path.

```mermaid
flowchart LR
    Agent["Agent CLI in container"]
    Sock["/run/soramux/agent.sock"]
    Proxy["Per-session UDS proxy"]
    Daemon["soramuxd ConnectRPC"]
    Agent -->|"scoped token"| Sock
    Sock --> Proxy
    Proxy -->|"allowed services only"| Daemon
```

## Security Invariants

- A session may operate only on its assigned worktree and profile.
- No agent receives the host admin UDS, the host home directory, or another profile's config directory.
- Environment variables are computed, not inherited: the driver starts with a minimal allowlist and applies profile `extra_env` deliberately.
- Runtime handles are generation-tagged; a stale handle from a previous container cannot tear down or write to a replacement.
- `exec_helper` is bounded by timeout, output size, and an explicit command allowlist where practical.
- Container images and custom commands are validated before spawn; secrets are injected as scoped tokens or mounts, never as command-line arguments.

## Failure Semantics

| Failure                                             | Result                                                                                           |
| --------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| Runtime unavailable during prepare                  | Session creation fails before persistence; no handle is created                                  |
| Agent exits non-zero                                | Session transitions to `SESSION_STATUS_FAILED`                                                   |
| ACP `initialize`/`session/new` fails (auth/adaptor) | Session transitions to `SESSION_STATUS_FAILED` with a message pointing at the account login flow |
| PTY backend fails                                   | `PtyIoActor` reports termination; session fails                                                  |
| Container OOM kill                                  | `SessionActor` observes exit and emits a failed session event                                    |
| Mount or socket proxy setup fails                   | Spawn is aborted and teardown removes partial resources                                          |
| Profile validation fails                            | Session creation is rejected with an auth/profile error                                          |

## Testing Rules

- Use temp directories and fake profile roots for env-isolation unit tests.
- Assert that generated environments contain only allowlisted variables plus explicit profile values.
- Run two profiles concurrently and verify that neither can read the other's credential files.
- OCI tests must inspect mounts and confirm there is no host admin socket or home-directory mount.
- PTY tests cover resize, binary data, and exit propagation on each supported backend.
- Teardown tests simulate failures after spawn and verify that no container, process, mount, or lock remains.

## Open Questions

- **Proposed:** The exact async trait pattern (`async_trait` versus native async traits) depends on the final Rust and `ractor` integration; the signatures above are the intended contract.
- **Proposed:** Whether `SelfContained` is a distinct driver or a deployment mode around `HostDriver` needs an ADR.
- **Proposed:** The Phase 1 PTY backend choice between `pty-process`/`conpty` and `portable-pty-psmux` should be recorded in an ADR.
- **Proposed:** The `exec_helper` allowlist and output/time limits are not specified.
- **Resolved:** Apple Container and WSL availability probes are platform-gated (`container
--version`, `wsl.exe --status`, both bounded) and map to `failed_precondition`.
