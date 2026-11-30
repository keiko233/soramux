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
`http://127.0.0.1:<port>/#token=<CSPRNG>` to open the WebUI. The token lives in
the URL fragment so it is not sent in logs or `Referer` headers. The bridge
enforces:

- **Host allowlist**: exactly `127.0.0.1:<port>`, `localhost:<port>`,
  `[::1]:<port>`; anything else is `403` (DNS rebinding defense).
- **Origin exact match** for browser requests; cross-origin is `403`.
- **Bearer token / WS `AuthHandshake`**: missing or wrong token is `401`;
  blocks cross-site WebSocket hijacking.

The same connect router and the same `/ws/pty` handler run behind the bridge.
This is still a local-only surface: no LAN interface is bound.

### `x-cluster-id`

Every RPC may carry the HTTP header `x-cluster-id`. Default `"local"`.
`ClusterRouterLayer` reads it and either serves locally or proxies to a
registered `PeerNode` (Phase 3, docs/SPEC.md §8).

- The header is a **routing hint**, not an authorization grant. Peer
  authentication is Ed25519/mTLS; a scoped agent token cannot escalate by
  changing the header (docs/SPEC.md §6.3).
- `/ws/pty` carries the same information as the `cluster_id` query parameter
  because WebSocket handshakes cannot carry arbitrary application headers from
  browsers reliably.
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

| RPC              | Purpose                                                                                                         |
| :--------------- | :-------------------------------------------------------------------------------------------------------------- |
| `GetClusterInfo` | Daemon version, self `ClusterRef`, `latest_event_seq`, active sessions, detected providers, available runtimes. |
| `ListPeers`      | Known peers with online state, RTT, last-seen.                                                                  |
| `RegisterPeer`   | Add a peer (alias, endpoint, Ed25519 public key, auth token).                                                   |
| `RemovePeer`     | Forget a peer by `cluster_id`.                                                                                  |
| `Ping`           | Clock/RTT probe; echoes client and server `*_unix_ms`.                                                          |

### AccountService

| RPC                    | Purpose                                                         |
| :--------------------- | :-------------------------------------------------------------- |
| `ListAccounts`         | List account profiles, optionally filtered by provider.         |
| `CreateAccountProfile` | Create an isolated config-dir profile for a provider.           |
| `DeleteAccountProfile` | Delete a profile, optionally wiping its config dir (admin).     |
| `GetQuotaSnapshots`    | Cached quota windows for one or more profiles.                  |
| `RefreshQuota`         | Force a quota probe (hard floor 60 s; default cache TTL 300 s). |
| `GetUsageSummary`      | Token/cost rollup per model over `[from_unix_ms, to_unix_ms]`.  |

### SessionService

| RPC                    | Purpose                                                                                             |
| :--------------------- | :-------------------------------------------------------------------------------------------------- |
| `CreateSession`        | Start an agent session (provider, profile, runtime, optional worktree/branch, initial prompt).      |
| `ListSessions`         | List sessions, optionally including stopped ones.                                                   |
| `GetSession`           | Read one session by `session_id`.                                                                   |
| `StopSession`          | Stop a session; optional `force_kill` and `cleanup_worktree`.                                       |
| `SendPrompt`           | Send text to a running session's agent.                                                             |
| `SwitchSessionAccount` | Rebind a session to a different profile, optionally auto-resume.                                    |
| `CancelPrompt`         | ACP sessions: cancel the in-flight turn (`session/cancel`); `failed_precondition` for PTY sessions. |
| `SetSessionMode`       | ACP sessions: switch agent mode (`session/set_mode`).                                               |
| `GetTranscript`        | Page the stored ACP transcript (`AcpUpdate`, verbatim ACP JSON) by `after_index`.                   |
| `WatchEvents`          | Server-streaming, cursor-resumable `DaemonEvent` feed (see below).                                  |

### CoordinationService (agent + human surface)

| RPC                | Purpose                                                                                                               |
| :----------------- | :-------------------------------------------------------------------------------------------------------------------- |
| `AskHuman`         | Post a question to the human inbox; `blocking` holds the call until `ResolveAsk` and returns `AskRequest.resolution`. |
| `ResolveAsk`       | Answer an ask (human client side).                                                                                    |
| `ListPendingAsks`  | List unanswered asks.                                                                                                 |
| `SendMessage`      | Send an inter-session message, optionally cross-cluster, with artifact paths.                                         |
| `ListMessages`     | Read recent messages for a session, with a limit.                                                                     |
| `DelegateTask`     | Spawn a child session (same or remote cluster) with a prompt.                                                         |
| `ReportTaskStatus` | Report `progress` / `done` / `blocked` / `failed` with a summary and artifacts.                                       |

### WorkspaceService

| RPC                | Purpose                                                                                                         |
| :----------------- | :-------------------------------------------------------------------------------------------------------------- |
| `RegisterProject`  | Register `<repo_root>`, default runtime, shared-build-cache flag (admin).                                       |
| `ListProjects`     | List registered projects.                                                                                       |
| `AnalyzeWorktrees` | Per-worktree disk usage, dirty state, unmerged commits, orphans (agent-scoped).                                 |
| `PruneWorktrees`   | Remove orphaned/clean worktrees; `dry_run` by default unless explicitly applied (agent-scoped for own project). |
| `LockWorktree`     | Lock a worktree (`git worktree lock --reason`) so cleanup/prune never removes it.                               |
| `UnlockWorktree`   | Remove the lock.                                                                                                |
| `ListDirectory`    | Read-only directory listing relative to a session's working dir.                                                |
| `ReadFile`         | Read-only file read with `max_bytes`, `truncated`, `is_binary`.                                                 |
| `GetGitDiff`       | Unified diff for a session (staged or unstaged).                                                                |
| `GetPrStatus`      | `gh`-backed PR number/title/url/state/CI status for a session (Phase 3).                                        |

### PTY (not a Connect service)

`proto/soramux/v1/pty.proto` defines `WsClientFrame` / `WsServerFrame`.
They are **protobuf messages, not RPCs**, and are carried by a WebSocket
upgrade at `GET /ws/pty`. They are not part of the connect service registry.

`/ws/pty` is used only by sessions with `transport = AGENT_TRANSPORT_PTY`. ACP sessions stream
structured `acp_update` / `turn_ended` events through `WatchEvents` instead; see
[acp-integration.md](acp-integration.md).

## Error mapping

Use Connect error codes consistently so the TS client and `EventStreamManager`
can branch reliably. Guidance:

| Code                 | When                                                                                                                                  |
| :------------------- | :------------------------------------------------------------------------------------------------------------------------------------ |
| `invalid_argument`   | Malformed/empty required fields, bad `after_seq` type, resize with `cols == 0`, invalid branch name.                                  |
| `unauthenticated`    | Missing/invalid bearer token or `AuthHandshake`, expired scoped token, peer auth failure.                                             |
| `permission_denied`  | Valid token but the call is outside scope (agent calling admin RPC, worktree tool for another project, resolving an ask as an agent). |
| `not_found`          | Unknown `session_id` / `project_id` / `ask_id` / `profile_id` / `cluster_id`, or unknown peer route.                                  |
| `resource_exhausted` | Quota/rate-limit refusals (provider 429, `RefreshQuota` under the 60 s hard floor, too many sessions for a project).                  |
| `out_of_range`       | Cursor loss on `WatchEvents` (see below), or numeric argument outside an allowed range (e.g. `limit` beyond the documented max).      |
| `unavailable`        | Daemon shutting down, actor mailbox unavailable, peer offline/unreachable, PTY backend gone.                                          |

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
- `AuthHandshake.bearer_token` is the same loopback/scoped token as HTTP;
  `replay_scrollback = true` asks for terminal history.
- **Scrollback replay**: when `replay_scrollback` is true, after `auth_ack`
  the server first sends **up to 256 KiB** of scrollback as one or more
  `stdout_data` frames, then switches to live output. The client must not
  assume a marker separates replay from live; it is ordered terminal bytes.
- **Input**: `stdin_data` bytes are written to the PTY master. `resize`
  (`cols`, `rows`) resizes the PTY; both are `u32` and must be non-zero.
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
- **Token**: an empty `bearer_token` is the OS-authenticated local operator; a scoped
  agent token must cover exactly this `session_id`. Failures get `auth_ack{ok=false}` then
  `1008`. ACP sessions are refused the same way (they stream through `WatchEvents`).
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

- Exact `--web` WS auth flow: does the browser send the token as the
  `AuthHandshake.bearer_token` frame, a `Sec-WebSocket-Protocol` token, or both?
  The spec requires `AuthHandshake`; document the token source once the web
  client exists.
- `/ws/pty` `cluster_id` proxying in Phase 3: is the gateway transparent (the
  WS bytes pass through unchanged) or does it re-frame? Transparent is assumed.
- Does `replay_scrollback` include only bytes, or should it also replay a
  terminal-reset sequence so the client grid is coherent? The spec says
  "bounded raw terminal bytes"; a reset marker would be a contract-adjacent
  addition and needs review.
