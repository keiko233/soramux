# Actor Supervision

> Status: Draft (Phase 1 scaffolding) · Canonical source: docs/SPEC.md §2.1

`soramuxd` keeps mutable orchestration state inside `ractor` actors. axum/connectrpc handlers are thin stateless translators: they resolve an `ActorRef`, send a typed message with `ractor::call!` or `ractor::cast!`, and await a reply. No handler owns domain state or mutates a repository directly.

## Design Rules

- Actor state is private and changed only through its own `&mut State` handler.
- Integration points are `ActorRef<Msg>`, typed message enums, and reply ports.
- `call!` is used when a result is required; `cast!` is used for fire-and-forget notifications.
- Cross-actor calls follow only the edges in this document. No hidden globals or `Arc<RwLock<...>>` stores.
- `OneForOne` is the restart strategy at every supervision level: a failed actor is restarted without restarting siblings.

## Supervision Tree

```mermaid
flowchart TD
    Root["RootSupervisor (OneForOne)"]
    Root --> Bus["EventBusActor"]
    Root --> Peer["PeerRegistryActor"]
    Root --> Quota["AccountQuotaActor"]
    Root --> Catalog["AgentCatalogActor (watch publisher)"]
    Root --> Cap["CapabilityRegistryActor"]
    Root --> Usage["UsageScannerActor"]
    Root --> WT["WorktreeManagerActor"]
    Root --> SessionSup["SessionSupervisor (OneForOne)"]
    SessionSup --> Session["SessionActor (1 per session)"]
    SessionSup --> OpTerm["OperatorTerminalActor (0..1 per session)"]
    Session --> Driver["RuntimeDriver handle"]
    Session --> ACP["AcpClientActor (PRIMARY, ACP transport)"]
    ACP --> Term["AcpTerminalActor [0..n]"]
    Session --> PTY["PtyIoActor (PtyOwner::Session)"]
    OpTerm --> OpPTY["PtyIoActor (PtyOwner::Terminal, PTY_KIND_TERMINAL)"]
```

`SessionActor` owns its runtime driver handle; the driver is a service object, not a supervised actor. Exactly one agent channel exists per session (plus an optional, decoupled `OperatorTerminalActor` for operator interactive shell access, ADR 0010 §5.3.3):

- **ACP (primary):** `AcpClientActor` is the session's child. It owns the ACP connection (official `agent-client-protocol` 5.6.x crate, stable protocol v1) over the agent process's stdio, negotiated capabilities/modes, and request IDs. It spawns `AcpTerminalActor [0..n]` children to back ACP `terminal/*` requests.
- **PTY (agent / standalone terminal):** `PtyIoActor` with `PtyOwner::Session` owns the PTY master, the 256 KiB scrollback ring (persisted to redb only for `PTY_KIND_AGENT`; skipped for `PTY_KIND_TERMINAL`), and `/ws/pty` frames.
- **Operator Terminal (on-demand):** `OperatorTerminalActor` (at most one per session, owned by `SessionSupervisor` and **not** counted in `ActiveCount`) hydrates from the stored `Session` row + `AccountQuotaActor` profile and owns a `PtyIoActor` with `PtyKind::PTY_KIND_TERMINAL` and `PtyOwner::Terminal`. It works on live, `FAILED`, and `STOPPED` host sessions (and after restarts); shell exit stops only the terminal actor without affecting the agent channel.

Because these are session-scoped children, a terminal, ACP, or container failure affects only that session.

## Actor Ownership and Boundaries

| Actor                     | Responsibility and owned state                                                                                                                                                                                                             | Mailbox boundary                                                                                                                              | Talks to                                                                                                                                 | Restart                                                                                          |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| `EventBusActor`           | Assigns global monotonic `seq`, persists `DaemonEvent` bytes to redb, fans out `WatchEvents`; owns `latest_seq`, ring config, subscribers and filters                                                                                      | Only event publication and stream subscribe/unsubscribe                                                                                       | redb event table; returns events to subscribers                                                                                          | `OneForOne`; reload redb and `latest_seq`; dropped streams resume from client cursor             |
| `PeerRegistryActor`       | Peer identity, Ed25519 keys, health, RTT, HTTP/2 pools; owns `HashMap<ClusterId, PeerRecord>` and probes                                                                                                                                   | Pairing, peer administration, endpoint resolution                                                                                             | SQLite peer store; remote peers and `ClusterRouterLayer`                                                                                 | `OneForOne`; reload peers; in-flight forwards fail unavailable                                   |
| `AccountQuotaActor`       | Profiles, 5-minute quota cache, 429 backoff; owns profile handles, cache entries, probe schedules                                                                                                                                          | Account/quota RPCs, read-only profile lookup (`FindDefaultProfile`, `GetProfile`), internal probe timers                                      | redb quota + capability cache cleanup, SQLite profiles, provider probes, `EventBusActor`                                                 | `OneForOne`; cache survives; probes are rescheduled                                              |
| `AgentCatalogActor`       | Sole writer of versioned `AgentCatalog` snapshots (built-ins + read-only `<data_dir>/agents.toml` + SQLite `custom_agents` / `installed_adapters` + in-memory Tier 2 verification); publishes `Arc<AgentCatalog>` via `tokio::sync::watch` | Config reloads (`ReloadAgentConfig` / `SIGHUP`), custom-agent CRUD, `AdapterInstalled`, background `cursor-agent --help` verification results | SQLite `AgentConfigStore`, read-only `agents.toml`, `HostDriver::run_helper_bounded` (Cursor check)                                      | `OneForOne`; `RootSupervisor` retains the `watch::Sender` so restarts reuse the same channel     |
| `CapabilityRegistryActor` | Profile-, runtime-, and `provider_id`-scoped dynamic agent capabilities, catalog-driven detection/fingerprints, single-flight probe set, CAS merge state, bounded warm-up (`max 2` concurrent)                                             | Capability list/get/refresh RPCs, live ACP `RecordLiveCapabilities`, `CatalogChanged` (from `watch` listener task), `SyncCatalog`             | redb `capabilities_cache_v1`, SQLite profiles, `AccountQuotaActor`, `CapabilityProbe`, `EventBusActor`, lock-free `SharedCtx::catalog()` | `OneForOne`; hydrates from redb (normalizing legacy rows) and warms stale entries in background  |
| `UsageScannerActor`       | Incremental JSONL/SQLite log scans into `usage_turns`; owns offsets, cursors, scan cadence                                                                                                                                                 | Background timers and admin controls; summary reads do not trigger scans                                                                      | SQLite usage store                                                                                                                       | `OneForOne`; in-process offsets plus deterministic turn ids make scans idempotent                |
| `WorktreeManagerActor`    | Serialized worktree create/analyze/lock/unlock/prune; owns per-project queue, locks, cache mode                                                                                                                                            | All project worktree mutations; read-only file access stays outside                                                                           | Git adapter, SQLite `worktrees`, `SessionActor`                                                                                          | `OneForOne`; interrupted operation fails; next mutation re-analyzes first                        |
| `SessionSupervisor`       | Creates/stops `SessionActor`s and on-demand `OperatorTerminalActor`s (0..1 per session, excluded from `ActiveCount`); owns both maps                                                                                                       | Session lifecycle RPCs, `OpenOperatorTerminal`/`CloseOperatorTerminal`, supervision events                                                    | `WorktreeManagerActor`, `AccountQuotaActor`, `EventBusActor`                                                                             | `OneForOne`; child sessions and operator terminals are isolated                                  |
| `SessionActor`            | One session state machine and runtime lifecycle; owns `Session` (incl. `container_id`), status, driver handle, child refs, generations                                                                                                     | Session commands and child notifications only                                                                                                 | Driver, `AcpClientActor` **or** `PtyIoActor` (exactly one), `WorktreeManagerActor`, `EventBusActor`                                      | `OneForOne`; fatal runtime/channel becomes `SESSION_STATUS_FAILED`; no automatic agent restart   |
| `OperatorTerminalActor`   | On-demand operator interactive shell for one session (ACP/PTY); owns linked `PtyIoActor` (`PTY_KIND_TERMINAL`), client count, 10-minute idle timer                                                                                         | `PtyChannel`, `ClientsChanged`, `ShellExited`, `IdleTimeout`, `Stop`                                                                          | `PtyIoActor` (`PtyOwner::Terminal`), `SessionSupervisor`                                                                                 | Controlled by `SessionSupervisor`; exit/timeout stops only the terminal actor                    |
| `AcpClientActor`          | Primary ACP client (ACP-transport sessions); owns the `agent-client-protocol` connection over the agent's stdio, request IDs, negotiated protocol version, capability and mode state                                                       | ACP `session/update` fan-in, prompt/cancel/set_mode, permission and `fs/*`/`terminal/*` callbacks                                             | Agent stdio (via driver), child `AcpTerminalActor`s, parent `SessionActor`, `EventBusActor`                                              | Controlled by session; connection/protocol failure escalates to session failure                  |
| `AcpTerminalActor`        | One per ACP `terminal/*` terminal; owns terminal id, capped output ring, exit status                                                                                                                                                       | ACP terminal create/output/wait_for_exit/kill/release                                                                                         | `RuntimeDriver::exec_helper`, parent `AcpClientActor`                                                                                    | Controlled by `AcpClientActor`; a single terminal failure does not fail the session              |
| `PtyIoActor`              | PTY master, 256 KiB in-memory ring, ordered `/ws/pty` frames; `PtyKind`-aware (skips redb scrollback for `PTY_KIND_TERMINAL`); `PtyOwner` (`Session` or `Terminal`)                                                                        | PTY input, resize, attach/detach, output, kill                                                                                                | PTY backend, redb scrollback (`PTY_KIND_AGENT` only), `PtyOwner` (`SessionActor` or `OperatorTerminalActor`)                             | Controlled by owner; exit notifies `SessionMsg::PtyExited` or `OperatorTerminalMsg::ShellExited` |

## Accepted Message Types

```rust
enum EventBusMsg {
    Publish { event: DaemonEvent, reply: RpcReplyPort<u64> },
    Subscribe { after_seq: u64, session_ids: Vec<String>, sink: mpsc::Sender<Result<DaemonEvent, Status>> },
    Unsubscribe { subscriber_id: SubscriberId },
    LatestSeq { reply: RpcReplyPort<u64> },
}

enum PeerRegistryMsg {
    Pair { request: RegisterPeerRequest, reply: RpcReplyPort<PeerNode> },          // operator ceremony
    Accept { cluster_id: String, key: PeerPublicKey, endpoint_url: String, auth_token: String, reply: RpcReplyPort<PeerNode> },
    Remove { cluster_id: String, reply: RpcReplyPort<()> },
    List { reply: RpcReplyPort<Vec<PeerNode>> },
    Resolve { cluster_id: String, reply: RpcReplyPort<ResolvedPeer> },              // ClusterRouterLayer
    KeyOf { cluster_id: String, reply: RpcReplyPort<Option<PeerPublicKey>> },        // federation auth
    RecordHealth { cluster_id: String, rtt_ms: u32, online: bool },
}

enum AccountQuotaMsg {
    CreateProfile { request: CreateAccountProfileRequest, reply: RpcReplyPort<AccountProfile> },
    DefaultProfile { provider: AgentProvider, reply: RpcReplyPort<AccountProfile> },
    FindDefaultProfile { provider: AgentProvider, reply: RpcReplyPort<Option<AccountProfile>> },
    GetProfile { profile_id: String, reply: RpcReplyPort<Option<AccountProfile>> },
    DeleteProfile { request: DeleteAccountProfileRequest, reply: RpcReplyPort<()> },
    ListProfiles { provider_filter: Option<AgentProvider>, reply: RpcReplyPort<Vec<AccountProfile>> },
    Refresh { profile_id: String, force: bool, reply: RpcReplyPort<QuotaSnapshot> },
    Snapshots { profile_ids: Vec<String>, reply: RpcReplyPort<Vec<QuotaSnapshot>> },
}

enum AgentCatalogMsg {
    Reload { reply: RpcReplyPort<DaemonResult<Arc<AgentCatalog>>> },
    UpsertCustomAgent { config: CustomAgentConfig, reply: RpcReplyPort<DaemonResult<Arc<AgentCatalog>>> },
    RemoveCustomAgent { slug: String, reply: RpcReplyPort<DaemonResult<Arc<AgentCatalog>>> },
    AdapterInstalled { record: InstalledAdapterRecord, reply: Option<RpcReplyPort<DaemonResult<Arc<AgentCatalog>>>> },
    Tier2VerificationCompleted { provider_id: String, binary_fingerprint: String, supported: bool },
}

enum CapabilityRegistryMsg {
    List { reply: RpcReplyPort<Vec<AgentCapability>> },
    Get { provider: Option<AgentProvider>, provider_id: Option<String>, profile_id: Option<String>, reply: RpcReplyPort<Vec<AgentCapability>> },
    Refresh { provider: Option<AgentProvider>, provider_id: Option<String>, profile_id: Option<String>, force: bool, reply: RpcReplyPort<Vec<AgentCapability>> },
    RecordLiveCapabilities { profile_id: String, provider: AgentProvider, provider_id: String, runtime_kind: RuntimeKind, is_scratch: bool, initial_handshake: bool, outcome: CapabilityProbeOutcome },
    CatalogChanged { generation: u64 },
    SyncCatalog { reply: RpcReplyPort<()> },
}

enum UsageScannerMsg {
    AcpUsage(AcpUsageSample),
    ScanNow { reply: RpcReplyPort<u64> },
    ScanTick,
    SetPaused { paused: bool },
    Status { reply: RpcReplyPort<ScannerStatus> },
}

enum WorktreeMsg {
    Create { project_id: String, session_id: String, branch_name: Option<String>, reply: RpcReplyPort<WorktreeInfo> },
    Analyze { project_id: String, reply: RpcReplyPort<AnalyzeWorktreesResponse> },
    Prune { project_id: String, dry_run: bool, include_dirty: bool, reply: RpcReplyPort<PruneWorktreesResponse> },
    Lock { path: String, session_id: String, reply: RpcReplyPort<()> },
    Unlock { path: String, reply: RpcReplyPort<()> },
}

enum SessionSupervisorMsg {
    Create { request: Box<CreateSessionRequest>, reply: RpcReplyPort<Session> },
    Stop { session_id: String, force_kill: bool, cleanup_worktree: bool, reply: RpcReplyPort<()> },
    Lookup { session_id: String, reply: RpcReplyPort<Option<ActorRef<SessionMsg>>> },
    ActiveCount { reply: RpcReplyPort<u32> },
    OpenOperatorTerminal { session_id: String, reply: RpcReplyPort<ActorRef<PtyIoMsg>> },
    CloseOperatorTerminal { session_id: String },
    ShutdownAll { reply: RpcReplyPort<()> },
}

enum OperatorTerminalMsg {
    PtyChannel { reply: RpcReplyPort<Option<ActorRef<PtyIoMsg>>> },
    ClientsChanged { count: usize },
    ShellExited { exit_code: i32 },
    IdleTimeout { generation: u64 },
    Stop { reply: RpcReplyPort<()> },
}

enum SessionMsg {
    SendPrompt { text: String, reply: RpcReplyPort<()> },
    SwitchAccount { new_profile_id: String, auto_resume: bool, reply: RpcReplyPort<Session> },
    Stop { force_kill: bool, cleanup_worktree: bool, reply: RpcReplyPort<()> },
    GetSnapshot { reply: RpcReplyPort<Session> },
    PtyOutput { bytes: Vec<u8> },
    PtyExit { exit_code: i32 },
    AcpUpdate { update: AcpUpdate },
    TurnEnded { ended: PromptTurnEnded },
    RuntimeTerminated { reason: String },
}

enum PtyIoMsg {
    Attach { bearer_token: String, replay_scrollback: bool, sink: mpsc::Sender<WsServerFrame> },
    ClientFrame { frame: WsClientFrame },
    Detach { subscriber_id: SubscriberId },
    WriteScrollbackSnapshot { session_id: String },
}

enum AcpClientMsg {
    Prompt { request: SendPromptRequest, reply: RpcReplyPort<()> },
    Cancel { reply: RpcReplyPort<()> },
    SetMode { mode_id: String, reply: RpcReplyPort<Session> },
    ResolvePermission { ask_id: String, option_id: String },
    GetSnapshot { reply: RpcReplyPort<Session> },
    Shutdown,
}

enum AcpTerminalMsg {
    Create { command: String, args: Vec<String>, reply: RpcReplyPort<TerminalId> },
    Output { terminal_id: TerminalId, reply: RpcReplyPort<TerminalOutput> },
    WaitForExit { terminal_id: TerminalId, reply: RpcReplyPort<ExitStatus> },
    Kill { terminal_id: TerminalId },
    Release { terminal_id: TerminalId },
}
```

Messages are intentionally narrow. `SessionSupervisor` accepts lifecycle and supervision traffic; prompts go directly to `SessionActor` after lookup. `EventBusActor` never receives session commands. `WorktreeManagerActor` is the only actor that mutates git worktrees for a project.

## Session Status Derivation (ACP)

For ACP sessions, `SessionStatus` is derived from protocol state only — never from terminal screen-scraping:

| ACP protocol state                                           | `SessionStatus`               |
| ------------------------------------------------------------ | ----------------------------- |
| process spawned, before `initialize`/`session/new` completes | `SESSION_STATUS_STARTING`     |
| connected, no prompt turn in flight                          | `SESSION_STATUS_IDLE`         |
| `session/prompt` request in flight                           | `SESSION_STATUS_RUNNING`      |
| pending `session/request_permission` or `elicitation/create` | `SESSION_STATUS_WAITING_ASK`  |
| agent reports a rate limit (error or notice)                 | `SESSION_STATUS_RATE_LIMITED` |
| process exited cleanly after `StopSession`/`session/close`   | `SESSION_STATUS_STOPPED`      |
| process crashed or protocol error                            | `SESSION_STATUS_FAILED`       |

Standalone `AGENT_TRANSPORT_TERMINAL` sessions use `STARTING` → `IDLE`/`RUNNING`-equivalent live shell state and transition to `STOPPED` (not `FAILED`) when the shell exits; legacy explicit `AGENT_TRANSPORT_PTY` sessions keep the `STARTING`/`RUNNING`/`STOPPED`/`FAILED` transitions driven by `PtyIoActor`.

## ACP Permission and Elicitation Flow

ACP `session/request_permission` and `elicitation/create` arrive on the `AcpClientActor` connection, not from a PTY. The actor maps each to an `AskRequest`—`kind = ASK_KIND_PERMISSION` with `options` mirroring ACP `PermissionOptionKind`, or `kind = ASK_KIND_ELICITATION` with `acp_schema_json`—persists it, and publishes `DaemonEvent.ask_created` through `EventBusActor`; the session moves to `WAITING_ASK`. When a client calls `ResolveAsk` (`selected_option_id` for permissions, `answer` for elicitations, or `cancelled`), the handler routes `AcpClientMsg::ResolvePermission { ask_id, option_id }` to the same `AcpClientActor`, which answers the pending ACP request and returns the session to `RUNNING`/`IDLE`. Mapping details: `docs/protocols/acp-integration.md` §1.3.

## Message Edges

| From                      | To                                       | Kind              | Purpose                                                            |
| ------------------------- | ---------------------------------------- | ----------------- | ------------------------------------------------------------------ |
| RPC handler               | Target actor                             | `call!` / `cast!` | Request/reply translation                                          |
| `SessionSupervisor`       | `SessionActor`                           | `call!` / `cast!` | Session lifecycle                                                  |
| `SessionSupervisor`       | `OperatorTerminalActor`                  | `call!`           | On-demand operator shell lookup and teardown                       |
| `SessionActor`            | `SessionSupervisor`                      | `cast!`           | Close operator terminal on `SwitchSessionAccount`                  |
| `SessionActor`            | `AcpClientActor`                         | `call!` / `cast!` | Prompt, cancel, set mode, resolve permission                       |
| `AcpClientActor`          | `AcpTerminalActor`                       | `call!`           | ACP `terminal/*`                                                   |
| `AcpClientActor`          | `EventBusActor`                          | `call!`           | Publish `acp_update`, `turn_ended`, `ask_created`                  |
| `AcpClientActor`          | `SessionActor`                           | `cast!`           | Updates, turn ended, status transition                             |
| `SessionActor`            | `PtyIoActor`                             | `call!` / `cast!` | Attach, input, resize                                              |
| `OperatorTerminalActor`   | `PtyIoActor`                             | `call!`           | Kill on idle timeout or teardown                                   |
| `SessionActor`            | `WorktreeManagerActor`                   | `call!`           | Create/cleanup worktree                                            |
| `SessionActor`            | `CapabilityRegistryActor`                | `cast!`           | Record live ACP `configOptions` observations                       |
| `SessionActor`            | `EventBusActor`                          | `call!`           | Session upsert/terminal status                                     |
| `PtyIoActor`              | `SessionActor` / `OperatorTerminalActor` | `cast!`           | `PtyExited` (session) or `ShellExited`/`ClientsChanged` (terminal) |
| `AccountQuotaActor`       | `EventBusActor`                          | `call!`           | Quota snapshot publication                                         |
| `AgentCatalogActor`       | `watch::Sender`                          | lock-free publish | Publish immutable `Arc<AgentCatalog>` snapshots                    |
| `CapabilityRegistryActor` | `AccountQuotaActor`                      | `call!`           | Read-only profile lookup (`FindDefaultProfile` / `ListProfiles`)   |
| `CapabilityRegistryActor` | `EventBusActor`                          | `cast!`           | Change-only `capability_updated` broadcast                         |
| `AdapterInstaller` task   | `AgentCatalogActor`                      | `call!`           | Persist `installed_adapters` via `AdapterInstalled` on completion  |
| `AdapterInstaller` task   | `EventBusActor`                          | `cast!`           | Broadcast `DaemonEvent.adapter_install_updated` progress           |
| `UsageScannerActor`       | SQLite                                   | storage trait     | Usage ledger writes                                                |
| `PeerRegistryActor`       | Remote peer                              | HTTP/2            | Health and proxied RPCs                                            |

## Failure Isolation

When a PTY panic, agent crash, or container OOM reaches `SessionActor`:

1. Stop accepting new prompts and record the failure reason.
2. Set `SessionStatus::Failed` (`SESSION_STATUS_FAILED`) in SQLite.
3. Publish a `DaemonEvent` with the failed `Session` through `EventBusActor`.
4. Stop `AcpClientActor` (and its `AcpTerminalActor` children) or `PtyIoActor`, tear down the runtime, and release session resources.
5. `SessionSupervisor` observes `SupervisionEvent::ActorTerminated` and removes the handle without touching other sessions.
6. Do not restart the agent automatically; a human or orchestrator may create a new session or retry explicitly.

If `SessionActor` itself terminates unexpectedly, `SessionSupervisor` is responsible for persisting `SESSION_STATUS_FAILED` and publishing the corresponding `DaemonEvent` before removing the dead handle.

Root failures are isolated similarly. An `EventBusActor` restart disconnects streams but leaves sessions running; clients resume from cursor. A `PeerRegistryActor` failure affects federation only, not local execution.

## Thin RPC Handlers

```rust
async fn send_prompt(State(ctx): State<AppContext>, req: SendPromptRequest) -> Result<(), Status> {
    let session = ctx.sessions_lookup(req.session_id).await?;
    ractor::call!(session, SessionMsg::SendPrompt, req.text).await?;
    Ok(())
}
```

- `SessionService` handlers resolve a handle through `SessionSupervisor`, then call `SessionMsg`; `CancelPrompt`/`SetSessionMode` reach the session's `AcpClientActor` (`FAILED_PRECONDITION` for PTY sessions), and `GetTranscript` reads storage.
- `CoordinationService` handlers call the owning session or event/ask coordinator, then await the reply.
- `AccountService` handlers call `AccountQuotaMsg`; `WorkspaceService` mutations call `WorktreeMsg`; `ClusterService` calls `PeerRegistryMsg` and `CapabilityRegistryMsg` (`ListAgentCapabilities`, `GetProfileCapabilities`, `RefreshAgentCapabilities`).
- `/ws/pty` upgrades the socket and translates frames into `PtyIoMsg`; it does not read PTY bytes itself.

## Shutdown Ordering

Shutdown is the reverse of startup, bounded by a grace period:

1. Stop accepting new RPCs and close the listener.
2. Reject new session creation; mark stopping sessions `SESSION_STATUS_STOPPED`.
3. Stop `SessionSupervisor`, tearing down every `OperatorTerminalActor` and `SessionActor` with its `AcpClientActor`/`AcpTerminalActor` or `PtyIoActor`.
4. Let `WorktreeManagerActor` finish or fail in-flight mutations; never prune automatically during shutdown.
5. Stop `UsageScannerActor` after its current write; stop `CapabilityRegistryActor` (cancelling in-flight background probes); stop `AgentCatalogActor` (after `CapabilityRegistryActor`, reversing `ActorKind::CHILDREN` startup order); stop `AccountQuotaActor` and persist quota cache.
6. Stop `PeerRegistryActor` and close HTTP/2 pools.
7. Flush `EventBusActor`, persist `latest_seq`, and close event streams.
8. Stop `RootSupervisor` and close SQLite/redb handles.

Forced shutdown may terminate containers or child processes, but must not skip SQLite WAL checkpointing or redb commit completion.

## Implementation Notes (Phase 1)

- **`CoordinationActor`** is a root child alongside the actors above. It owns the ask inbox
  (including the `oneshot` waiters of blocking `AskHuman` calls), messages, task reports and
  delegation (which calls `SessionSupervisor` from a spawned task, never blocking the inbox).
- **`AgentCatalogActor` and `AdapterInstaller`** (ADR 0010): `DaemonHandle::spawn` loads
  `<data_dir>/agents.toml` + SQLite `custom_agents`/`installed_adapters` and builds the initial
  `AgentCatalog` snapshot _before_ constructing `SharedCtx` and starting actors, so
  `CapabilityRegistryActor::pre_start` fingerprints against the real catalog without invalidating
  Tier 1/3 cache entries on restart. `CapabilityRegistryActor` subscribes via a lightweight
  `watch::Receiver::changed()` task that casts `CatalogChanged` to itself (keeping the
  supervision graph acyclic). Asynchronous `ClusterService.InstallAgentAdapter` jobs are
  single-flight per `(agent_id, version)` in `AdapterInstaller`, stream
  `DaemonEvent.adapter_install_updated`, and call `AgentCatalogMsg::AdapterInstalled` before
  emitting `COMPLETED`.
- **`AcpClientActor`** is realized as a managed ACP pump task owned by `SessionActor` (the
  handle is `Send + Sync`); its failures surface to the session as `Disconnected` and fail
  the session. ACP terminals are owned by the runtime's terminal manager inside the ACP
  connection rather than separate `AcpTerminalActor`s.
- **Names and restarts**: root children are registered in ractor's registry under
  `soramuxd/<instance-uuid>/<actor>`; handlers resolve them per call, so a child restarted by
  `RootSupervisor` (`OneForOne`, unbounded for now) is picked up transparently and calls
  during the gap fail `unavailable`.
- **No call cycles**: `SessionActor → CoordinationActor` (`RegisterAsk`, `MarkResolved`) and
  `CoordinationActor → SessionActor` (`ResolvePermission`) are casts; long work (agent
  start-up, `session/set_mode`, session stop) runs in spawned tasks that reply on the
  original port.
- **Shutdown**: `DaemonHandle::shutdown` cancels the listener and a shared shutdown token
  (ending `WatchEvents`, `/ws/pty` and blocking asks so connections drain), runs
  `SessionSupervisor::ShutdownAll`, then `RootSupervisor` stops its children in the order
  above and finally the SQLite WAL is checkpointed (`PRAGMA wal_checkpoint(TRUNCATE)`).
  Sessions left non-terminal by a crash are recorded `STOPPED` on the next start.

## Open Questions

- **Proposed:** `SessionSupervisor` re-adoption of live child handles after its own restart depends on ractor's supervision support and is not specified.
- **Proposed:** Supervisor restart budgets, backoff, and maximum restart intensity are undefined.
- **Proposed:** How `AcpClientActor` should behave on reconnect mid-prompt (fail the turn versus resume the ACP session via `session/load`) needs an ADR.
- **Proposed:** Shutdown grace periods and per-session termination deadlines need operational defaults.
