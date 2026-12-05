# ConnectRPC and PTY Protocols

> Status: Draft (Phase 1 scaffolding) · Canonical source: docs/SPEC.md §5–§6

This document describes how clients talk to `soramuxd`: the ConnectRPC surface
from the canonical contract in `proto/soramux/v1/`, the `WatchEvents` cursor
protocol, and the binary WebSocket framing used by `GET /ws/pty`. The
`.proto` files are authoritative for wire types; this document is authoritative
for the _behavior_ layered on them (headers, cursor rules, close codes).

## Transport

### Local default: zero TCP ports

| Platform      | Endpoint                                   | Hardening                                                                                                                             |
| :------------ | :----------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------ |
| Linux / macOS | `$XDG_RUNTIME_DIR/soramux.sock` (UDS)      | socket mode `0600`, `SO_PEERCRED` check `cred.uid() == getuid()`                                                                      |
| Windows       | `\\.\pipe\soramux-<username>` (Named Pipe) | `first_pipe_instance(true)`, `reject_remote_clients(true)`, SDDL DACL for current-user SID + SYSTEM, pre-created next server instance |

ConnectRPC is served on **HTTP/1.1 and HTTP/2 cleartext (h2c)** over those
endpoints. Unary calls and server streaming (`WatchEvents`) both use the
Connect protocol (POST with a binary or JSON body, framed envelopes for
streams). `buffa` owns message encoding; `connectrpc/connect-rust` owns the
protocol envelopes and service traits.

### `--web` loopback bridge

`soramuxd --web` binds `127.0.0.1:0` and prints
`http://127.0.0.1:<port>/#token=<CSPRNG>` once to stdout to open the WebUI
(embedders read it from `DaemonHandle::web_url()`). The token is 32 bytes from
the OS CSPRNG, base64url without padding; it lives only in daemon memory and in
the URL fragment, so it is not sent in requests, logs or `Referer` headers, and
it rotates on every restart. It is never written to `tracing` (`WebToken`'s
`Debug` is redacted). Without `--web` the daemon opens zero TCP ports.

The bridge enforces, in order:

- **Host allowlist** (listener, every request): exactly `127.0.0.1:<port>`,
  `localhost:<port>`, `[::1]:<port>` (hostname case-insensitive). Any other,
  duplicate or missing `Host` — or a non-matching absolute-form / HTTP/2
  `:authority` — is `403` (DNS rebinding defense).
- **Origin exact match** (listener, every request): when `Origin` is present it
  must be exactly `http://127.0.0.1:<port>`, `http://localhost:<port>` or
  `http://[::1]:<port>`; anything else (other scheme/port, `null`, trailing
  slash, duplicates) is `403`. This includes the `/ws/pty` upgrade, which is
  refused **before** upgrading (cross-site WebSocket hijacking defense).
  Requests without `Origin` (non-browser clients) proceed to token checks.
- **Bearer token** (router):
  - ConnectRPC (`/soramux.v1.*`, any method) requires
    `Authorization: Bearer <token>`; missing or wrong is `401`
    (`unauthenticated`). The loopback token (constant-time compare) is the
    operator; a scoped agent session token is accepted with the usual agent
    allowlist.
  - `GET /ws/pty` requires a **non-empty** `AuthHandshake.bearer_token`: the
    loopback token (operator) or a scoped token for that session (valid only for
    `PTY_KIND_AGENT` on `AGENT_TRANSPORT_PTY` sessions; scoped agent tokens are
    always rejected for `PTY_KIND_TERMINAL`). An empty or wrong token gets
    `auth_ack{ok=false}` and close `1008`. (On local IPC an empty token remains
    the OS-authenticated operator.)
  - Plain `GET`/`HEAD` for the WebUI needs no token (a navigation cannot carry
    one). With `--web-dir <PATH>` the built assets are served confined to that
    directory (`..` rejected) with SPA fallback to `index.html`; without it,
    `GET /` returns a placeholder page. Asset responses carry
    `Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff` and
    `X-Frame-Options: SAMEORIGIN` (the WebUI embeds same-origin sub-routes such
    as `/settings` in multi-window iframe dialogs; cross-origin framing stays
    blocked).

The same connect router and the same `/ws/pty` handler run behind the bridge;
each request carries a `TransportKind` (`LocalIpc` / `WebLoopback` /
`PeerFederation`) extension set by the listener, and an untagged request is
treated as `WebLoopback` (fail closed). This is still a local-only surface: no
LAN interface is bound.

### Federation listener (opt-in)

`soramuxd --peer-listen <addr>` serves the same router over HTTPS (HTTP/2 and
HTTP/1.1 for the `/ws/pty` upgrade) with **mandatory** TLS 1.3 mutual
authentication and hybrid post-quantum key exchange preferred
(`X25519MLKEM768`, `X25519` fallback; `--peer-pq-policy required` enforces PQ,
ADR 0013): the client must present a self-signed Ed25519 certificate whose key
signs the handshake. Every request must then carry `x-soramux-peer-id`,
`x-soramux-peer-ts` (Unix ms, ±60 s) and `x-soramux-peer-sig` signed by the
same key, for a peer id paired with exactly that key; anything else is
`unauthenticated`. An unpaired key may only call `ClusterService.RegisterPeer`
with the configured pairing token. Without `--peer-listen` no TCP port is
opened for federation.

### `x-cluster-id`

Every RPC may carry the HTTP header `x-cluster-id`. Default `"local"`.
`ClusterRouterLayer` reads it and either serves locally or proxies to a
registered `PeerNode` (Phase 3, docs/SPEC.md §8; details in
[multi-cluster-mesh.md](../architecture/multi-cluster-mesh.md)).

- Local: absent, empty, `local`, this daemon's cluster id or its Ed25519 fingerprint.
- Remote: a paired peer's canonical id or alias. The request is forwarded unchanged (method,
  path, body, end-to-end headers, status and Connect error details; server streams relayed live)
  over pinned Ed25519 mTLS, signed with `x-soramux-peer-*` headers. `Authorization`, `Host`,
  hop-by-hop and client-supplied `x-soramux-peer-*` headers are stripped.
- Only the local operator may route with the header; agent tokens get `permission_denied` (they
  use `DelegateTask.target_cluster_id` / `SendMessage.to_cluster_id`). Requests that arrived from
  a peer are never forwarded again.

- The header is a **routing hint**, not an authorization grant. Peer
  authentication is Ed25519/mTLS; a scoped agent token cannot escalate by
  changing the header (docs/SPEC.md §6.3).
- `/ws/pty` carries the same information as the `cluster_id` query parameter
  because WebSocket handshakes cannot carry arbitrary application headers from
  browsers reliably. For a remote `cluster_id` the daemon is a transparent
  gateway: it authenticates the client locally, opens a signed mTLS WebSocket to
  the owning peer and relays binary frames verbatim (including `auth_ack`,
  `exited` and close codes). Only an `auth` frame carrying the local `--web`
  token is re-encoded (with an empty token, preserving `replay_scrollback` and
  `kind`) so that token never leaves the daemon; other tokens are validated end
  to end by the peer. Unknown cluster: `auth_ack{ok=false}` + `1008`;
  unreachable peer: `auth_ack{ok=false}` + `1011`.
- Unknown cluster: do not silently fall back to local; return
  `unavailable` (or `not_found` if the cluster is explicitly unknown to
  `PeerRegistryActor`). See "Error mapping" below.

### Identifiers and timestamps

- All IDs are **UUIDv7 strings** (`cluster_id` may be `"local"` or an Ed25519
  fingerprint/alias; `PeerNode.ed25519_pubkey` is not a UUID).
- All timestamps are **`*_unix_ms` `int64`**: milliseconds since the Unix
  epoch, UTC. There are no ISO-8601 timestamps and no `chrono` in the
  workspace (`jiff` is the Rust time crate; docs/SPEC.md §4.2).
- `WatchEvents` `seq` is a `uint64`; it is not a timestamp and must not be
  compared across clusters.

## Services and RPC surface

One line per RPC. "Admin" marks RPCs the scoped agent token may not call
(docs/SPEC.md §6.3).

### ClusterService (admin)

| RPC                        | Purpose                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| :------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `GetClusterInfo`           | Daemon version, self `ClusterRef`, `latest_event_seq`, active sessions, detected providers, available runtimes, `detected_agents` (incl. ADR 0010 resolution metadata & `default_transport`), Ed25519 public key, advertised peer endpoint.                                                                                                                                                                                                                                                                               |
| `ListAgentCapabilities`    | Legacy provider-wide surface: one `AgentCapability` per catalog entry (built-ins plus each `registry:*` / `custom:*` entry), with detection/resolution metadata and the default profile's cached models/efforts. Unaffected by profile selection; no subprocess probes.                                                                                                                                                                                                                                                   |
| `GetProfileCapabilities`   | Operator: profile-scoped cached capabilities. `GetProfileCapabilitiesRequest{provider = UNSPECIFIED → all providers, profile_id = "" → the existing default profile (never auto-created), provider_id}` returns `ListAgentCapabilitiesResponse` from the `CapabilityRegistryActor` cache without spawning anything. Each entry reports `profile_id`, `fetched_unix_ms`, `auth_required`, `error_message`, `source_kind`, `in_flight`, per-model `supported_efforts` / `default_effort`, and ADR 0010 resolution metadata. |
| `RefreshAgentCapabilities` | Operator: `RefreshAgentCapabilitiesRequest{provider, profile_id, force, provider_id}` validates arguments, enqueues bounded background probes, and returns **immediately** with the current `ListAgentCapabilitiesResponse` and `in_flight = true` on queued entries. It never blocks on a probe (so it cannot hit `CALL_TIMEOUT`); `force` bypasses the soft TTL subject to the per-key 15 s floor. Completion arrives as `DaemonEvent.capability_updated`.                                                              |
| `ListPeers`                | Known peers with online state, RTT, last-seen.                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `RegisterPeer`             | Operator: pair with a peer (alias, endpoint, optional pinned Ed25519 key, the peer's pairing token). Peer: self-registration over mTLS.                                                                                                                                                                                                                                                                                                                                                                                   |
| `RemovePeer`               | Forget a peer by `cluster_id` or alias (operator only; re-pair to rotate keys).                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `Ping`                     | Clock/RTT probe; echoes client and server `*_unix_ms`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `SyncAcpRegistry`          | Operator (ADR 0010): fetch and cache the official ACP Registry (`registry.json`) over WebPKI HTTPS.                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `ListAcpRegistry`          | Operator (ADR 0010): list cached ACP Registry entries with optional substring `query`.                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `InstallAgentAdapter`      | Operator (ADR 0010): start an async, single-flight Tier 3 adapter installation; progress streams on `DaemonEvent.adapter_install_updated`.                                                                                                                                                                                                                                                                                                                                                                                |
| `UpsertCustomAgent`        | Operator (ADR 0010): create or update an RPC-managed `custom:<slug>` agent entry in SQLite (`FAILED_PRECONDITION` for slugs defined in read-only `agents.toml`).                                                                                                                                                                                                                                                                                                                                                          |
| `RemoveCustomAgent`        | Operator (ADR 0010): delete an RPC-managed `custom:<slug>` agent entry (`FAILED_PRECONDITION` for slugs defined in read-only `agents.toml`).                                                                                                                                                                                                                                                                                                                                                                              |
| `ReloadAgentConfig`        | Operator (ADR 0010): reload read-only `<data_dir>/agents.toml` and return updated capabilities.                                                                                                                                                                                                                                                                                                                                                                                                                           |

`RefreshAgentCapabilities`, `GetProfileCapabilities`, and the six ADR 0010 operator management RPCs
(`SyncAcpRegistry`, `ListAcpRegistry`, `InstallAgentAdapter`, `UpsertCustomAgent`,
`RemoveCustomAgent`, `ReloadAgentConfig`) are excluded from `AGENT_ALLOWED_PROCEDURES`: scoped
agent tokens receive `permission_denied`. Both capability RPCs route through `ClusterRouterLayer`
via `x-cluster-id`, so a client can inspect a peer's profiles.

`CapabilitySource` (field 17, `source_kind`) is ordered by precedence:
`CAPABILITY_SOURCE_NONE` < `LOCAL_CACHE` < `CLI_PROBE` < `ACP_PROBE` < `ACP_LIVE`. The legacy
string field 12 (`source`) is still echoed for older clients.

### AccountService

| RPC                    | Purpose                                                                                                                                                                                                                                                                                               |
| :--------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ListAccounts`         | List account profiles, optionally filtered by provider.                                                                                                                                                                                                                                               |
| `CreateAccountProfile` | Create an isolated config-dir profile for a provider.                                                                                                                                                                                                                                                 |
| `DeleteAccountProfile` | Delete a profile, optionally wiping its config dir (admin).                                                                                                                                                                                                                                           |
| `GetQuotaSnapshots`    | Cached quota windows for one or more profiles.                                                                                                                                                                                                                                                        |
| `RefreshQuota`         | Probe one profile's quota (ADR 0011 §3.2): `force = true` honors a 60 s hard floor plus 429 exponential backoff; `force = false` honors the provider TTL (5 min, 10 min Claude). Inside the floor/TTL/backoff the cached snapshot is returned with `next_allowed_probe_unix_ms` set — never an error. |
| `RefreshAllQuotas`     | Same semantics as `RefreshQuota` for every profile (or `profile_ids`); the Web UI calls it with `force = false` when the quota panel opens.                                                                                                                                                           |
| `UpdateAccountProfile` | Rename a profile and/or set its 1–4 char `short_badge` (proto3 `optional` fields; unset = unchanged).                                                                                                                                                                                                 |
| `GetUsageSummary`      | Token/cost rollup per model over `[from_unix_ms, to_unix_ms]`.                                                                                                                                                                                                                                        |

### SessionService

| RPC                     | Purpose                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| :---------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `CreateSession`         | Start an agent or standalone Terminal session (provider / `provider_id`, profile, runtime, optional project/worktree/branch, `transport`, `model_id`, `reasoning_effort`, initial prompt). Empty `project_id` runs in `<data_dir>/scratch/<session_id>` (requires `create_worktree = false`). With the default `allow_pty_fallback = false`, `UNSPECIFIED` resolves to the catalog entry's `default_transport` (ACP for agents or `FAILED_PRECONDITION`; `TERMINAL` for `"terminal"` / terminal `custom:<slug>`). Standalone `AGENT_TRANSPORT_TERMINAL` accepts an optional profile of any provider, mints no session token, and rejects `initial_prompt` / `inject_orchestrator_prompt` (`INVALID_ARGUMENT`). |
| `ListSessions`          | List sessions, optionally including stopped ones.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `GetSession`            | Read one session by `session_id`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `StopSession`           | Stop a session (tearing down any `OperatorTerminalActor` first); optional `force_kill` and `cleanup_worktree`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `SendPrompt`            | Send text to a running ACP or legacy PTY session's agent (`failed_precondition` on `AGENT_TRANSPORT_TERMINAL` sessions).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `SwitchSessionAccount`  | Rebind a session to a different profile, optionally auto-resume (`failed_precondition` on `AGENT_TRANSPORT_TERMINAL` sessions).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `CancelPrompt`          | ACP sessions: cancel the in-flight turn (`session/cancel`); `failed_precondition` for PTY sessions.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `SetSessionMode`        | ACP sessions: switch agent mode (`session/set_mode`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `SetSessionRuntimeMode` | Switch the session's `RuntimeMode` permission policy live (ADR 0011 §4): `approval-required`, `auto-accept-edits`, `auto`, `full-access`. Applied to subsequent ACP `session/request_permission` calls; orthogonal to the ACP mode id (`default` / `plan`).                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `SetSessionModel`       | ACP sessions: change `model_id` and/or `reasoning_effort` live (`session/set_config_option`); `failed_precondition` for PTY sessions.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `GetTranscript`         | Page the stored ACP transcript (`AcpUpdate`, verbatim ACP JSON) by `after_index`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `WatchEvents`           | Server-streaming, cursor-resumable `DaemonEvent` feed (see below), including `capability_updated`, `adapter_install_updated`, and `delegated_task_updated`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |

`DaemonEvent.capability_updated` carries an `AgentCapability` (payload field 19) whenever a
profile's cached capabilities change, and `DaemonEvent.adapter_install_updated` carries an
`AdapterInstallEvent` (payload field 20, ADR 0010) for async adapter installation progress. Both
are **broadcast**: `EventBusActor::concerned_sessions` returns `None` for them, so unfiltered and
session-filtered streams both receive them, and neither event has `session_id` filter semantics.
Clients upsert `capability_updated` into caches scoped by
`(cluster_id, provider_id, profile_id)` (falling back to the `AgentProvider` enum only for callers
that do not send `provider_id`); UI code uses the cluster-provider-id-profile query key and must
not apply an event for one profile or catalog entry to a different query.

### CoordinationService (agent + human surface)

| RPC                                                                                                | Purpose                                                                                                                                                                                                                                                                                                                                                                    |
| :------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `AskHuman`                                                                                         | Post a question to the human inbox; `blocking` holds the call until `ResolveAsk` and returns `AskRequest.resolution`.                                                                                                                                                                                                                                                      |
| `ResolveAsk`                                                                                       | Answer an ask (human client side).                                                                                                                                                                                                                                                                                                                                         |
| `ListPendingAsks`                                                                                  | List unanswered asks.                                                                                                                                                                                                                                                                                                                                                      |
| `SendMessage`                                                                                      | Send an inter-session message, optionally cross-cluster, with artifact paths.                                                                                                                                                                                                                                                                                              |
| `ListMessages`                                                                                     | Read recent messages for a session, with a limit.                                                                                                                                                                                                                                                                                                                          |
| `DelegateTask`                                                                                     | Spawn a linked subagent (same or remote cluster) with a prompt (optional `provider_id`, ADR 0010; `model_id`, `reasoning_effort`, `role`, `isolation`, `mode` async/wait, `timeout_ms`, `runtime_mode`, `interaction_mode`, `title`, `client_request_id`, ADR 0011). Persists a `DelegatedTask`; the parent is woken reactively when the child finishes, fails, or blocks. |
| `ReportTaskStatus`                                                                                 | Report `progress` / `done` / `blocked` / `failed` with a summary and artifacts; updates the caller's `DelegatedTask`.                                                                                                                                                                                                                                                      |
| `GetOrchestratorCapabilities`                                                                      | Read-only, secret-free discovery of providers, profiles (badge, auth readiness), cached models/efforts, runtime-mode ceiling and orchestration limits.                                                                                                                                                                                                                     |
| `GetTaskStatus` / `CancelTask` / `ListSubagents`                                                   | Inspect, cancel, or list the caller's own delegated tasks (`GetTaskStatus` marks terminal results delivered).                                                                                                                                                                                                                                                              |
| `LaunchSession` / `ListManagedSessions` / `ReadSession` / `SendToSession` / `CancelManagedSession` | Independent top-level sessions (`parent_session_id = ""`) launched and managed by an agent or operator; agents are scoped to sessions they launched.                                                                                                                                                                                                                       |

### WorkspaceService

| RPC                     | Purpose                                                                                                                                                                                                                                                                                                 |
| :---------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `RegisterProject`       | Register `<repo_root>`, default runtime, shared-build-cache flag (admin). Idempotent on `(cluster_id, repo_root)`: re-opening an existing repo returns the existing `Project` and updates `last_used_unix_ms`. Accepts plain (non-git) folders; `Project.is_git_repo` reports which can host worktrees. |
| `ListProjects`          | List registered projects ordered by `last_used_unix_ms DESC, name ASC`, including `cluster_display_name`.                                                                                                                                                                                               |
| `AnalyzeWorktrees`      | Per-worktree disk usage, dirty state, unmerged commits, orphans (agent-scoped).                                                                                                                                                                                                                         |
| `PruneWorktrees`        | Remove orphaned/clean worktrees; `dry_run` by default unless explicitly applied (agent-scoped for own project).                                                                                                                                                                                         |
| `LockWorktree`          | Lock a worktree (`git worktree lock --reason`) so cleanup/prune never removes it.                                                                                                                                                                                                                       |
| `UnlockWorktree`        | Remove the lock.                                                                                                                                                                                                                                                                                        |
| `ListDirectory`         | Read-only directory listing relative to a session's working dir.                                                                                                                                                                                                                                        |
| `ReadFile`              | Read-only file read with `max_bytes`, `truncated`, `is_binary`.                                                                                                                                                                                                                                         |
| `GetGitDiff`            | Unified diff for a session (staged or unstaged).                                                                                                                                                                                                                                                        |
| `GetGitStatus`          | Branch, base/upstream branch, ahead/behind counts, worktree flag/path, and per-file `M`/`A`/`D`/`R`/`C`/`?`/`U` line stats (agent-scoped to own session).                                                                                                                                               |
| `GetPrStatus`           | `gh pr view` PR number/title/url/state and summarized CI status for a session (Phase 3).                                                                                                                                                                                                                |
| `BrowseHostDirectory`   | Operator-only, read-only, directories-only host browser confined to configured `--browse-root` directories (default: user home) with git repo/branch badges; routes via `x-cluster-id` to browse peers (admin).                                                                                         |
| `ListWorkspaceLayouts`  | Operator-only: list daemon-persisted `WorkspaceLayoutPreset` rows; optional `scope` / `clientKind` filters, empty means all. Native clients call this after startup to merge settings with their local startup cache.                                                                                   |
| `SaveWorkspaceLayout`   | Operator-only: upsert a custom Dockview layout preset (`presetId`, `name`, `scope` default `"global"`, `clientKind` default `"web"`, `schemaVersion >= 1`, `layoutJson` <= 256 KiB, `isDefault`). Returns the stored row and emits `workspace_layout_changed`.                                          |
| `DeleteWorkspaceLayout` | Operator-only: delete a preset by `presetId`, emitting `workspace_layout_changed{deleted = true}`.                                                                                                                                                                                                      |

`GetGitStatus` runs `git status --porcelain=v2 --branch -z --untracked-files=all` and
`git diff --numstat -M -z` (with bounded worktree-confined line counting for untracked text
files). Non-git session directories (such as empty-`project_id` scratch sessions under
`<data_dir>/scratch/<session_id>`) return `is_git_repo = false` instead of failing.

`BrowseHostDirectory` is operator-only (scoped agent tokens receive `permission_denied`),
never returns regular files or file contents, and rejects `..` traversals, relative paths
other than `~` / `~/…`, symlinks escaping configured browse roots, and non-existent paths
outside configured roots with `permission_denied`. Configuring zero valid roots disables host
browsing (`failed_precondition`).

`GetPrStatus` runs `gh pr view --json number,title,url,state,statusCheckRollup` in the
session's working directory with a 15 s deadline, no prompts, and bounded output. A missing
`gh` binary, a branch without an associated PR, or a repository without a GitHub remote
returns `has_pr = false` (an empty response), never an RPC error. `ci_status` is `passing`,
`failing`, `pending`, or `none`, summarizing both `CheckRun` (`status` / `conclusion`) and
`StatusContext` (`state`) rollup entries.

`ListWorkspaceLayouts` / `SaveWorkspaceLayout` / `DeleteWorkspaceLayout` are scoped to the
operator surface and denied to scoped agent tokens. `layoutJson` is a Dockview
`SerializedDockview` document validated by the daemon as JSON (bounded to 256 KiB); clients must
still validate `schemaVersion` and the JSON shape before applying a preset so a future schema
cannot corrupt a live workspace. `WorkspaceLayoutPreset.scope` is `"global"`,
`"project:<project_id>"`, or `"session:<session_id>"`; `clientKind` is `"web"`, `"native"`, or
`"universal"`. At most one row per `(scope, clientKind)` may have `isDefault = true`.

`WorkspaceInvalidated` (`DaemonEvent.workspace_invalidated = 23`) is routed to the session in its
`session_id` and names the workspace groups that may have changed:

| `WorkspaceInvalidationKind` | Client invalidation                                                                       |
| :-------------------------- | :---------------------------------------------------------------------------------------- |
| `GIT_STATUS`                | `WorkspaceService.GetGitStatus` and `GetGitDiff` for that session.                        |
| `FILES`                     | `WorkspaceService.ListDirectory` and `ReadFile` for that session.                         |
| `PR_STATUS`                 | `WorkspaceService.GetPrStatus` for that session.                                          |
| `UNSPECIFIED` / empty       | Fallback: invalidate all four groups above (older daemons and clients valid at any time). |

The daemon emits `workspace_invalidated` on a completed turn and on mutating tool completions
with a human-readable `reason` such as `"turn_ended"` or `"tool_completed"`. Clients should
debounce per window and invalidate only the reported `kinds`; ACP JSON is never the source of
truth for workspace state.

`WorkspaceLayoutChanged` (`DaemonEvent.workspace_layout_changed = 24`) is a broadcast event (not
session-filtered) carrying `preset_id`, `scope`, `client_kind`, `deleted`, and the full `preset`
when `deleted = false`. Web and native clients patch their `ListWorkspaceLayouts` caches and
local startup mirrors from it instead of polling.

### PTY (not a Connect service)

`proto/soramux/v1/pty.proto` defines `WsClientFrame` / `WsServerFrame` (`AuthHandshake.kind` of
type `PtyKind`, ADR 0010, plus ADR 0014 attach roles). They are **protobuf messages, not RPCs**,
and are carried by a WebSocket upgrade at `GET /ws/pty`. They are not part of the connect service
registry.

`/ws/pty` serves two distinct channel kinds selected by `AuthHandshake.kind` (ADR 0010 §5.3):

- **`PTY_KIND_AGENT = 1`** — attaches to the agent-TUI PTY of a live `AGENT_TRANSPORT_PTY`
  session (rejected on `AGENT_TRANSPORT_ACP` and `AGENT_TRANSPORT_TERMINAL` sessions).
- **`PTY_KIND_TERMINAL = 2`** — operator-only interactive shell PTY (scoped agent tokens are
  always rejected with `auth_ack{ok=false}` and close `1008`). On `AGENT_TRANSPORT_ACP` and
  `AGENT_TRANSPORT_PTY` sessions it attaches to an on-demand `OperatorTerminalActor` hydrated
  from the stored `Session` row (working for live and `FAILED`/`STOPPED` host sessions and
  after restarts; container runtimes require a live container, else `FAILED_PRECONDITION`).
  On a live `AGENT_TRANSPORT_TERMINAL` session it attaches directly to the session's own PTY
  (stopped standalone sessions are rejected).
- **`PTY_KIND_UNSPECIFIED = 0`** — resolved from the session's stored transport:
  `AGENT_TRANSPORT_PTY` → `PTY_KIND_AGENT`, `AGENT_TRANSPORT_TERMINAL` → `PTY_KIND_TERMINAL`,
  `AGENT_TRANSPORT_ACP` → rejected (`auth_ack{ok=false}`, close `1008`: clients must specify
  `PTY_KIND_TERMINAL`). Unknown enum values are rejected (`1008`).

ACP agent transcripts themselves continue to stream through `WatchEvents` (`acp_update` /
`turn_ended`) and `GetTranscript`; see [acp-integration.md](acp-integration.md).

## Error mapping

Use Connect error codes consistently so the TS client and `EventStreamManager`
can branch reliably. Guidance:

| Code                 | When                                                                                                                                                                               |
| :------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `invalid_argument`   | Malformed/empty required fields, bad `after_seq` type, resize with `cols == 0`, invalid branch name.                                                                               |
| `unauthenticated`    | Missing/invalid bearer token or `AuthHandshake`, expired scoped token, peer auth failure.                                                                                          |
| `permission_denied`  | Valid token but the call is outside scope (agent calling admin RPC, worktree tool for another project, resolving an ask as an agent).                                              |
| `not_found`          | Unknown `session_id` / `project_id` / `ask_id` / `profile_id` / `cluster_id`, or unknown peer route.                                                                               |
| `resource_exhausted` | Rate-limit / capacity refusals (provider 429, too many sessions for a project, delegation concurrency limit). `RefreshQuota` inside the floor returns the cached snapshot instead. |
| `out_of_range`       | Cursor loss on `WatchEvents` (see below), or numeric argument outside an allowed range (e.g. `limit` beyond the documented max).                                                   |
| `unavailable`        | Daemon shutting down, actor mailbox unavailable, peer offline/unreachable, PTY backend gone.                                                                                       |

Codes follow the Connect/gRPC canonical set; `aborted`, `deadline_exceeded`,
`already_exists`, `failed_precondition`, `internal`, `unknown` are used
sparingly and are not part of the client contract above. Never return an
HTTP 200 with an error payload.

## `WatchEvents` cursor semantics

`SessionService.WatchEvents(WatchEventsRequest) returns (stream DaemonEvent)`.

- `seq` is a **per-cluster strictly monotonic `u64`** assigned by
  `EventBusActor` and persisted in `redb`. It is gap-free for retained events.
- `redb` `events` is a **ring capped at 50,000 entries** (docs/SPEC.md §2.2).
  Eviction is by oldest `seq`.
- `after_seq = 0` means **live only**: no replay; the client receives events
  assigned after the subscription was accepted.
- `after_seq > 0` means **replay then live**: the server emits every retained
  event with `seq > after_seq`, then continues with live events with **no gap
  and no duplicate**.
- Cursor loss: if `after_seq` is older than what the ring can still replay
  (i.e. the ring no longer holds every `seq` in `(after_seq, latest]`),
  the server fails the stream with **`out_of_range`**. The client must:
  1. re-snapshot state via the appropriate `List*`/`Get*` RPCs,
  2. read `ClusterInfoResponse.latest_event_seq`,
  3. resubscribe with `after_seq = latest_event_seq`.

  Re-snapshot then resume is correct because the snapshot reflects the state
  at least as new as `latest_event_seq`; any event emitted after that snapshot
  arrives live.

- A cursor **ahead** of `latest_event_seq` (e.g. from another daemon's data dir) is also
  `out_of_range`.
- The stream never ends silently: daemon shutdown, an `EventBusActor` restart or a lagging
  subscriber (more than 4,096 undelivered events) ends it with **`unavailable`**; the client
  resumes from the highest `seq` it received.
- Events from different actors are not causally ordered with each other (e.g. a session's
  `session_upserted{WAITING_ASK}` may precede the matching `ask_created`); each publisher's
  own events are in order, and a turn's `acp_update`s always precede its `turn_ended`.
- **Clients dedupe by `seq`.** Reconnect races can deliver an already-seen
  event; apply events idempotently (upsert by ID).
- `session_ids` filters the stream server-side: empty means all sessions in
  the cluster; non-empty means only events whose payload concerns those
  sessions. A filtered stream still uses cluster-wide `seq`, so a filtered
  client sees gaps in `seq` that are _not_ cursor loss; cursor loss is judged
  against cluster-wide retention, not per-filter continuity.
- `seq` **must not** be assumed contiguous per client if filtering, and must
  not be persisted as a "last seen" value when the filter set changes; store
  the highest cluster-wide `seq` actually received.

### Reconnect policy

The `EventStreamManager` in `packages/web-ui` (docs/SPEC.md §7) reconnects with
**jittered exponential backoff** (base delay, multiplier, cap, plus random jitter
to avoid synchronized reconnects) and resumes from the highest received `seq`.
On `out_of_range` it performs the snapshot-then-resume flow above. It must
never replace the stream with polling.

### Resume sequence

```mermaid
sequenceDiagram
  participant UI as WebUI EventStreamManager
  participant RPC as soramuxd Connect handler
  participant Bus as EventBusActor
  participant DB as redb events ring with 50000 cap

  Note over UI,RPC: Reconnect with after_seq = highest received seq
  UI->>RPC: WatchEvents after_seq 1200
  RPC->>Bus: subscribe after_seq 1200
  alt ring can replay 1201 to latest
    Bus->>DB: scan events after 1200
    DB-->>Bus: retained DaemonEvents
    Bus-->>RPC: replay batch
    RPC-->>UI: stream replay seq 1201 and up
    Bus-->>RPC: live tail
    RPC-->>UI: stream live, no gap, no duplicate
  else after_seq older than oldest retained
    Bus-->>RPC: ring gap
    RPC-->>UI: error out_of_range
    UI->>RPC: List or Get re-snapshot
    UI->>RPC: GetClusterInfo
    RPC-->>UI: latest_event_seq 9800
    UI->>RPC: WatchEvents after_seq 9800
  end
```

## `/ws/pty` binary framing

Endpoint: **`GET /ws/pty?session_id=<id>&cluster_id=<id>`** (WebSocket upgrade).
The session's `PtyIoActor` owns the PTY master and a 256 KiB scrollback ring;
this socket is only a view.

### Framing rules

- **Every WebSocket BINARY message is exactly one protobuf message**:
  client→server `WsClientFrame`, server→client `WsServerFrame`. No
  concatenated messages in one WS frame, no JSON, no base64.
- **Text messages are rejected.** A text frame is a protocol violation and
  closes the connection; the close code (`1003` unsupported data is proposed)
  is not pinned by the spec.
- **First client frame MUST be `auth` (`AuthHandshake`) within 5 s**, else
  close with `1008` (policy violation). The server replies with `auth_ack`
  (`ok = true` or `ok = false` + message).
- `AuthHandshake.bearer_token` is the same loopback/scoped token as HTTP
  (required on the `--web` bridge, may be empty only on local IPC or from a
  verified paired peer over federation); `replay_scrollback = true` asks for
  terminal history; `kind` selects `PTY_KIND_AGENT`, `PTY_KIND_TERMINAL`, or
  `PTY_KIND_UNSPECIFIED` (resolved from the session's stored transport).
- `AuthHandshake.role` (`PtyAttachRole`) selects `PTY_ATTACH_ROLE_CONTROLLER` or
  `PTY_ATTACH_ROLE_OBSERVER`; omitted/unspecified is the backward-compatible controller default
  (`take_control = true`). `client_id` is a stable per-window/panel identity (the daemon assigns
  one when empty, and `AuthAck.controller_client_id` names the current resize controller).
  `take_control = true` immediately claims resize control for a controller; a later
  `WsClientFrame.claim_control = true` steals it. Every control change broadcasts
  `WsServerFrame.control_changed` (`PtyControlChanged{controller_client_id, cols, rows}`) so all
  attached views can relabel their local resize authority without guessing from output.
- Only the active controller may write `stdin_data` or (re)size (`PtyResize`) the PTY; observers
  receive output, `exited`, and ping/pong but have stdin/resize rejected. Legacy clients that
  omit `role`/`client_id`/`take_control` remain controllers.
- **Scrollback replay & hygiene**: when `replay_scrollback` is true, after
  `auth_ack` the server first sends **up to 256 KiB** of scrollback as one or
  more `stdout_data` frames, then switches to live output. The client must not
  assume a marker separates replay from live; it is ordered terminal bytes.
  `PTY_KIND_TERMINAL` never persists scrollback to `redb` (`pty_scrollback_v1`);
  it keeps only the in-memory ring for live reconnects and discards it on exit.
- **Input**: `stdin_data` bytes are written to the PTY master. `resize`
  (`cols`, `rows`) resizes the PTY; both are `u32` and must be non-zero.
- **Attach/control**: `AuthAck.granted_role` echoes the effective role. An observer never
  receives stdin/resize authority; a controller can `claim_control` to take over from a stale
  panel, and `control_changed` announces the new `controller_client_id` plus the controller's
  current size. Closing a controller promotes/reassigns control according to daemon policy
  without killing the attached observers or the child process.
- **App-level heartbeat**: client sends `ping_nonce` every 15 s; server
  echoes `pong_nonce`. **2 missed pongs** (30 s of silence) closes the
  connection; the client reconnects.
- **Process exit**: on PTY child exit the server sends an `exited`
  (`PtyExit.exit_code`) frame, then closes with **`1000`** (normal closure).
- **Errors during the session**: `WsServerFrame.error` carries a human-readable
  string; the server then closes (proposed `1011`) unless a more specific
  code applies.
- **Slow consumers**: each connection has a bounded send queue of 1,024 frames;
  if it overflows, the server closes with **`1013`** ("try again later") and
  the client reconnects with `replay_scrollback = true`.
- **Token & operator-only gate**: an empty `bearer_token` on local IPC, the
  `--web` loopback token, or a verified paired peer over federation is an
  operator. A scoped agent token (`SORAMUX_SESSION_TOKEN`) must cover exactly
  this `session_id` and is **always refused** (`auth_ack{ok=false}` then `1008`)
  whenever `kind` is or resolves to `PTY_KIND_TERMINAL` (checked both on the
  explicit `kind` before session lookup and on the resolved `kind` after).
  `PTY_KIND_AGENT` is accepted only on `AGENT_TRANSPORT_PTY` sessions, and
  `PTY_KIND_UNSPECIFIED` on an ACP session is refused with `1008`.
- **Invalid resize** (`cols` or `rows` = 0) is answered with an `error` frame; the socket
  stays open.

### Close codes

| Code   | Meaning                                                 |
| :----- | :------------------------------------------------------ |
| `1000` | Normal: PTY exited and `exited` frame was sent.         |
| `1001` | Daemon shutting down, or 30 s without any client frame. |
| `1003` | Received a text frame (binary framing is mandatory).    |
| `1008` | Auth missing/late/invalid, or policy violation.         |
| `1011` | Server-side failure (PTY backend gone, actor error).    |
| `1013` | Slow consumer / queue overflow.                         |

### Attach sequence

```mermaid
sequenceDiagram
  participant UI as xterm.js client
  participant WS as daemon ws-pty handler
  participant PTY as PtyIoActor
  participant Child as Agent process

  UI->>WS: GET ws-pty with session_id and cluster_id
  WS-->>UI: 101 Switching Protocols
  UI->>WS: WsClientFrame auth with token and replay_scrollback true
  WS->>PTY: verify token for cluster_id and session_id
  PTY-->>WS: ok
  WS-->>UI: WsServerFrame auth_ack ok true
  PTY->>WS: scrollback up to 256 KiB
  WS-->>UI: stdout_data replay
  Note over UI,PTY: Live terminal input and output
  Child-->>PTY: output bytes
  PTY-->>WS: stdout_data
  WS-->>UI: stdout_data
  UI->>WS: stdin_data
  WS->>PTY: write to master
  UI->>WS: resize cols and rows
  WS->>PTY: TIOCSWINSZ
  loop every 15 s
    UI->>WS: ping_nonce
    WS-->>UI: pong_nonce
  end
  Child-->>PTY: exit with code
  PTY-->>WS: exited
  WS-->>UI: WsServerFrame exited with exit_code
  WS-->>UI: close 1000
```

## Prohibited: 1-second JSON WebSocket polling

**No client or server may poll state over a JSON WebSocket every second.**
This is the `clash-nyanpasu#5819`-style heap-fragmentation pattern that
docs/SPEC.md §4.2 explicitly prohibits. Live state comes from
`WatchEvents` (Connect server streaming) and live terminal bytes come from
`/ws/pty` (binary protobuf frames). Any "poll every N seconds" workaround
needs an ADR and is rejected by default.

## Open Questions

- `--web` WS auth flow: the daemon requires the token in the
  `AuthHandshake.bearer_token` frame (implemented); whether the browser should
  additionally offer it as a `Sec-WebSocket-Protocol` value is open until the
  web client exists.
- ~~`/ws/pty` `cluster_id` proxying in Phase 3: transparent or re-framed?~~
  Resolved: transparent (messages relayed byte for byte), except the `--web`
  token rewrite described above.
- Does `replay_scrollback` include only bytes, or should it also replay a
  terminal-reset sequence so the client grid is coherent? The spec says
  "bounded raw terminal bytes"; a reset marker would be a contract-adjacent
  addition and needs review.
