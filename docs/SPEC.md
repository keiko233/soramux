# Soramux — Distributed Multi-Agent Coding Orchestrator Specification (v1.0)

> **Project Name**: `soramux` (Daemon: `soramuxd`, CLI/MCP: `soramux` / `smux`)  
> **Positioning**: Distributed Multi-Agent Coding Orchestrator（多 Agent 编排工具）  
> **License**: `AGPL-3.0-or-later`  
> **Status**: Ready for Implementation (Coding-Agent Handoff Spec — 2026-11-30)  
> **Core Principles**:
> 1. **Community-First ("Buy Before Build")**: Always adopt mature community crates and frontend libraries unless they provably fail a hard requirement (requires an ADR before rolling custom code).
> 2. **Minimalist Human UX, Power-User Agent API**: Keep the human-facing UI radically clean and fast to onboard; expose heavy operational tools (worktree analyzer, manual worktree surgery, cross-cluster topology routing) primarily as CLI/MCP capabilities for agents and under an optional Advanced drawer.
> 3. **Single-Cluster Default → Seamless Multi-Cluster Federation**: Zero distributed overhead on one machine; `ClusterId`-native protocol scales cleanly across Linux, macOS, Windows, containers, and future Kubernetes clusters.
> 4. **Zero-Port Local Security & UI-Agnostic Native First-Class Support**: Local mode opens zero TCP ports (UDS / Named Pipe); Pure WebUI ships first while keeping native desktop/mobile clients as first-class, framework-agnostic targets (never hard-locked to a single UI toolkit).

---

## 1. Repository Root, Documentation Taxonomy & Engineering Standards

### 1.1 Monorepo & Workspace Layout

```text
soramux/
├── AGENTS.md                        # Canonical coding-agent instructions & architecture guardrails
├── CLAUDE.md -> AGENTS.md           # Symlink alias for Claude Code compatibility
├── LICENSE                          # AGPL-3.0-or-later
├── Cargo.toml                       # Rust Edition 2024 workspace root + strict workspace lints
├── rust-toolchain.toml              # Pins stable Rust 1.100.1+
├── buf.yaml                         # Protobuf lint & breaking-change rules
├── buf.gen.yaml                     # Generates Rust (connect-rust) & TS (connect-es / connect-query)
├── pnpm-workspace.yaml              # Frontend & design-token workspace
├── docs/
│   ├── SPEC.md                      # This master specification
│   ├── architecture/
│   │   ├── actor-supervision.md     # ractor supervision tree & mailbox boundaries
│   │   ├── storage-hybrid.md        # SQLite (sqlx) + redb split & migration rules
│   │   ├── runtime-isolation.md     # Bare-metal, Podman/Docker, Apple Container, WSLc, K8s
│   │   ├── worktree-management.md   # .worktree/ standard, Rust target/ cache sharing, analyzer
│   │   └── multi-cluster-mesh.md    # ClusterId routing, Ed25519 peering, gateway proxying
│   ├── standards/
│   │   ├── rust-style.md            # Google Rust Style Guide + clash-nyanpasu lints & rules
│   │   ├── frontend-style.md        # clash-nyanpasu-inspired TS/React/Tailwind/Query constraints
│   │   ├── architecture-ledger.md   # Automated crate/package dependency boundary rules (CI-checked)
│   │   └── agent-prompt-template.md # Injected prompt & MCP tool contract for managed agents
│   ├── protocols/
│   │   └── connectrpc-and-pty.md    # ConnectRPC, WatchEvents cursor semantics, /ws/pty framing
│   └── adr/
│       ├── 0001-connectrpc-over-tonic.md
│       ├── 0002-ractor-actor-model.md
│       ├── 0003-sqlite-redb-hybrid.md
│       └── 0004-worktree-dotdir-standard.md
├── proto/
│   └── soramux/
│       └── v1/
│           ├── common.proto         # ClusterRef, AgentProvider, RuntimeKind, SessionStatus
│           ├── cluster.proto        # ClusterService: info, peers, pairing, health
│           ├── account.proto        # AccountService: profiles, quota snapshots, token usage
│           ├── session.proto        # SessionService: lifecycle, WatchEvents server stream
│           ├── coordination.proto   # CoordinationService: AskHuman, SendMessage, DelegateTask
│           ├── workspace.proto      # WorkspaceService: files, git diff, worktree ops, gh PR/CI
│           └── pty.proto            # Binary WebSocket PTY frames (WsClientFrame / WsServerFrame)
├── crates/
│   ├── soramux-proto/               # Generated buffa/connect-rust types & service traits
│   ├── soramux-core/                # Pure domain types, traits (Storage, PtyBackend, RuntimeDriver)
│   ├── soramux-storage/             # SQLite (sqlx WAL) relational store + redb hot KV/event store
│   ├── soramux-transport/           # UDS, Windows Named Pipe (SDDL), TokioIo, --web hardening, mTLS
│   ├── soramux-runtime/             # RuntimeDriver impls (Host, Bollard/Podman, AppleContainer, WSL/Sandbox), PTY, ACP, WorktreeManager
│   ├── soramux-daemon/              # Headless daemon (`soramuxd`): ractor supervision tree + axum + connectrpc
│   ├── soramux-sdk/                 # UI-agnostic typed Rust client SDK (CLI, future native clients, peer RPC)
│   └── soramux-cli/                 # Companion CLI (`soramux`) + stdio MCP server (`soramux mcp`)
└── packages/
    ├── tokens/                      # W3C DTCG 2025.10 `tokens.json` → CSS @theme + generic JSON theme export
    ├── proto-ts/                    # Generated TS (`@connectrpc/connect-es` + `@connectrpc/connect-query`)
    └── web-ui/                      # Phase 2 Pure WebUI (Vite + TanStack Router/Query + Tailwind v4 + xterm.js)
```

### 1.2 Rust Code Standards (`docs/standards/rust-style.md`)
All Rust code MUST strictly obey the [**Google Rust Style Guide**](https://google.github.io/styleguide/rustguide.html) combined with [`clash-nyanpasu`](https://github.com/libnyanpasu/clash-nyanpasu) workspace conventions:
- **Formatting & Lints**: Mandatory `rustfmt` (`edition = "2024"`) and `[workspace.lints.clippy]` with `pedantic = "warn"`, `unwrap_used = "deny"`, `expect_used = "warn"` (allowed only in tests), `dbg_macro = "deny"`, plus Rust `1.100`'s `cargo::unused_dependencies = "warn"`.
- **Error Handling**: Library crates (`soramux-core`, `soramux-runtime`, `soramux-storage`, `soramux-transport`, `soramux-sdk`) MUST use typed `thiserror = "2"` enums; only binary entrypoints (`soramux-daemon`, `soramux-cli`) may use `anyhow = "1"`. Never swallow errors silently.
- **Crate Dependency Ledger**: `soramux-core` has zero I/O or network dependencies. `soramux-runtime`, `soramux-storage`, and `soramux-transport` depend only on `soramux-core` and `soramux-proto`, never on each other. Only `soramux-daemon` wires them together. Enforce this in CI (inspired by `clash-nyanpasu`'s `lint:architecture-ledger`).
- **Community-First Rule**: Before writing custom concurrency primitives, container HTTP clients, git parsers, or terminal emulators, coding agents MUST check and prefer established crates (`ractor`, `bollard`, `gix`/`git2`, `sqlx`, `redb`, `connectrpc`, `agent-client-protocol`). Any custom replacement requires a documented ADR in `docs/adr/`.

### 1.3 Frontend Code Standards (`docs/standards/frontend-style.md`)
Modeled after [`clash-nyanpasu`](https://github.com/libnyanpasu/clash-nyanpasu):
- **Tooling Gate**: `pnpm >= 9`, `oxlint` (zero warnings), `knip` (zero unused files/exports/dependencies), `prettier`, `vitest`, and `tsc --noEmit` in CI.
- **Strict Layering**:
  - `src/api/`: Generated `@connectrpc/connect-query` hooks and `EventStreamManager` ONLY. UI components MUST NEVER call raw `fetch` or construct raw `WebSocket` URLs directly.
  - `src/components/ui/`: Pure headless primitives (Radix UI + Tailwind v4 tokens from `@soramux/tokens`), zero domain logic.
  - `src/features/`: Domain slices (`sessions/`, `asks/`, `accounts/`, `terminal/`, `workspace/`).
- **Minimalist UX Constraint**: The primary workspace shows only **Active Sessions**, **Needs Attention (Ask/Approval Inbox)**, **Account Quota Bar**, and **Terminal/Diff**. Advanced worktree diagnostics, raw cluster peer debugging, and storage compaction live strictly behind an opt-in **Advanced / Inspector** drawer or agent CLI/MCP commands.

---

## 2. Core Backend Architecture: Actor Model, Storage, PTY & Containerization

### 2.1 Concurrency Architecture: `ractor` Supervision Tree
Instead of ad-hoc `Arc<RwLock<HashMap<...>>>` shared mutable state, `soramuxd` uses **[`ractor`](https://github.com/slawlor/ractor)** (`0.16.5+`, pure-Rust Erlang `gen_server` actor framework on `tokio`, with `ractor_actors` utilities) to isolate failure domains and cleanly manage child process lifecycles. *(Alternative evaluated: [`kameo`](https://github.com/tqwewe/kameo) `0.22.2`; `ractor` is selected for its explicit `SupervisionEvent` trees, `monitors` death-watch, and clean `&mut State` separation.)*

```text
RootSupervisor (OneForOne)
├── EventBusActor          # Assigns monotonic seq_id, persists to redb, fans out to WatchEvents streams
├── PeerRegistryActor      # Manages remote Cluster peers, Ed25519 auth, health pings & HTTP/2 pools
├── AccountQuotaActor      # Manages AccountProfiles, 5-min cached quota probes, 429 exponential backoff
├── UsageScannerActor      # Background incremental JSONL/SQLite log scanner → SQLite usage ledger
├── WorktreeManagerActor   # Serializes git worktree create/prune/analyze under <repo>/.worktree/
└── SessionSupervisor (OneForOne)
    └── SessionActor [1 per session]
        ├── RuntimeDriver handle (Host process / Podman / Docker / Apple Container / WSL)
        ├── PtyIoActor     # Owns PTY master, 256 KiB ring buffer, broadcasts frames to /ws/pty
        └── AcpBridgeActor # Optional structured ACP channel (agent-client-protocol v5.6.1)
```

- **Failure Isolation**: If an agent's PTY panics or its container OOM-kills, only that `SessionActor` receives `SupervisionEvent::ActorTerminated`, transitions the session to `SESSION_STATUS_FAILED`, emits a `DaemonEvent`, and leaves all other sessions and the daemon completely unaffected.
- **RPC Bridge**: `axum` / `connectrpc` handlers are thin stateless translators that send typed messages (`ractor::call!` / `ractor::cast!`) to the corresponding `ActorRef`.

### 2.2 Storage Evaluation & Recommended Hybrid (`SQLite` + `redb`)

| Dimension | SQLite (`sqlx` + WAL mode) | `redb` (Embedded ACID KV) | Decision for `soramux` |
| :--- | :--- | :--- | :--- |
| **Complex Queries & Analytics** | Native SQL `GROUP BY`, time-range rollups, full-text search across sessions/messages/usage | Manual key-range scans & secondary index maintenance | **Use SQLite (`sqlx`)** for relational state & usage analytics |
| **Hot Append-Only / Binary Blobs** | WAL write contention under high-frequency binary writes; SQL parsing overhead | Zero-copy B-tree KV, native `u64` key ordering, ideal for Protobuf blobs | **Use `redb`** for high-frequency `events` log, PTY scrollback snapshots, and `quota_cache` |
| **Schema Migrations** | Mature `sqlx::migrate!` SQL migrations | Manual versioned table migration | SQLite handles evolving relational tables cleanly |

**Concrete Split (abstracted behind `Storage` traits in `soramux-core`)**:
- **`~/.local/share/soramux/soramux.db` (SQLite via `sqlx`, `journal_mode = WAL`, `foreign_keys = ON`)**:
  - `clusters`, `peers`, `projects`, `worktrees`, `account_profiles`, `sessions`, `asks`, `messages`, `task_reports`, `usage_turns` (indexed by `(provider, profile_id, model, timestamp)` for instant 24h/7d/30d/90d cost & cache-hit SQL aggregations, retaining history permanently past Claude Code's 30-day pruning).
- **`~/.local/share/soramux/hot.redb` (`redb`)**:
  - `events`: `u64` (`seq`) → Protobuf `DaemonEvent` (capped ring, e.g., latest 50,000 events for fast `WatchEvents(after_seq)` replay).
  - `pty_scrollback`: `&str` (`session_id`) → bounded raw terminal bytes (256 KiB max) for instant reconnect replay.
  - `quota_cache`: `&str` (`profile_id`) → Protobuf `QuotaSnapshot` + backoff metadata.

### 2.3 PTY Backend Strategy (Beyond `portable-pty`)
Abstract PTY ownership behind a minimal `PtyBackend` trait in `soramux-core` so no actor depends on a concrete PTY crate:

| Candidate Crate | Platform Coverage | Pros / Cons (Nov 2026) | Role in `soramux` |
| :--- | :--- | :--- | :--- |
| **`pty-process` (Unix) + `conpty` (Windows)** | Split per OS behind `#[cfg]` | Pure Tokio async on Unix (no dedicated blocking OS thread per PTY); avoids `portable-pty 0.9` ConPTY DSR hang directly | **Preferred clean split** if minimizing OS threads |
| **`portable-pty-psmux`** (or pinned **`portable-pty = "0.8"`**) | Cross-platform single API | Battle-tested (`Paneflow`, `herdr`), `portable-pty-psmux` fixes ConPTY passthrough/resize quirks ([Lib.rs](https://lib.rs/crates/portable-pty-psmux)) | **Fastest Phase 1 default** behind `PtyBackend` trait |
| **`alacritty_terminal`** (v0.26+) | Cross-platform VTE grid | Optional server-side VTE state machine for headless OSC 7 (CWD) / OSC 133 (prompt boundary) / clean grid snapshots ([Paneflow write-up](https://dev.to/arthurj-dev/building-a-native-terminal-for-ai-coding-agents-in-rust-gpui-2bg4)) | **Optional Phase 2 enhancement** for smart stall detection & OSC parsing |

> **Hard Prohibition**: Never upgrade to unpatched `portable-pty = "0.9"` due to the Windows ConPTY `PSEUDOCONSOLE_INHERIT_CURSOR` indefinite hang.

### 2.4 Native Containerization, Platform Sandboxes & Deployment Topologies
All execution environments implement a unified `RuntimeDriver` trait (`prepare_env`, `spawn_agent`, `attach_pty`, `exec_helper`, `teardown`):

| Topology / Driver | Target OS | Underlying Crate / Tool | Isolation & Multi-Account Advantage | Phase |
| :--- | :--- | :--- | :--- | :--- |
| **Host Bare-Metal (`HostDriver`)** | Linux, macOS, Windows | Local PTY + sanitized env vars (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `XDG_*`) | Zero container overhead; works everywhere immediately | **Phase 1** |
| **Host Daemon + Podman/Docker (`OciDriver`)** | Linux (rootless Podman first-class), macOS/Win via engine | **[`bollard`](https://crates.io/crates/bollard)** (async Rust Docker/Podman API over UDS/Named Pipe) | **Cleanest multi-account & path isolation**: each container mounts ONLY its assigned `.worktree/<slug>` at `/workspace` and its isolated account volume at `/root/.claude` (or `/home/agent/.claude`), eliminating host `~/.claude` leakage (`claude-code#47661`) and allowing safe `--dangerously-skip-permissions` | **Phase 2** |
| **Full-Containerized (`SelfContained`)** | Linux / Cloud VPS | `soramuxd` + agents inside one container/Pod | Simple VPS/Docker Compose deployment | **Phase 2** |
| **macOS Native (`AppleContainerDriver`)** | macOS 26+ (Apple Silicon) | Apple [`container`](https://thenewstack.io/apple-containers-on-macos-a-technical-comparison-with-docker/) CLI / Containerization framework | Dedicated lightweight microVM per agent container with sub-second boot (note: does not speak Docker API, hence dedicated driver) | **Phase 3+** |
| **Windows Native (`WslDriver` / `WinSandboxDriver`)** | Windows 11 | WSL2 / `wslc` / Windows Sandbox | Exposes Windows-native isolation without forcing Docker Desktop | **Phase 3+** |
| **Cluster Orchestrator (`KubeDriver`)** | Kubernetes | `kube-rs` | Reserved behind `RuntimeDriver` + `ClusterId` federation for cloud agent fleets | **Reserved** |

**Container ↔ Daemon Socket Mounting**: When `OciDriver` runs an agent container on a host daemon, it bind-mounts a **per-session restricted UDS proxy** (or forwards `SORAMUX_SESSION_TOKEN` over a scoped socket) into the container at `/run/soramux/agent.sock` so the injected `soramux` CLI inside the container can call `CoordinationService` without ever accessing the host's admin socket!

---

## 3. Native Project & Git Worktree Management (`.worktree/` Standard)

Uncontrolled worktrees scattered across `/tmp` or sibling folders waste tens of gigabytes (especially Rust `target/` directories) and break container volume mounts.

### 3.1 Standardized Directory Convention
1. Every managed project registers its canonical Git repository root `<repo_root>`.
2. All `soramux`-created worktrees live strictly at:
   `<repo_root>/.worktree/<session-slug>/`
3. On first initialization, `WorktreeManagerActor` automatically appends `.worktree/` to `<repo_root>/.git/info/exclude` (never dirtying the repo's tracked `.gitignore`).
4. **1:1 Binding with Isolation**: When running via `OciDriver` (Podman/Docker), `<repo_root>/.worktree/<session-slug>` is mounted as `/workspace`, and `<repo_root>/.git` (common gitdir) is mounted at its matching path so `git commit` / `git diff` work seamlessly inside the container.

### 3.2 Rust & Monorepo Build-Cache Acceleration
To prevent 5 parallel Rust agents from compiling 5 separate 10 GB `target/` directories:
- **Shared Build Cache**: By default on host or container runs, `soramux` supports a project-level shared build cache strategy:
  - **Mode A (`sccache` + per-worktree `target/`)**: Safest for concurrent `cargo test` without Cargo lock contention; mounts a single shared `sccache` directory across all worktrees/containers.
  - **Mode B (Shared `CARGO_TARGET_DIR`)**: Optional per-project setting pointing all worktrees at `<repo_root>/.worktree/.shared-target` (with Cargo's built-in file locking) or CoW reflinks (`cp --reflink=auto`) on Btrfs/XFS/APFS.
  - **Node/pnpm**: Automatically shares host `PNPM_STORE_DIR` across worktrees/containers.

### 3.3 Agent-First Worktree Tools (Clean Human UX)
- **Human UI**: Simply asks "Create Session in `<project>` (isolated worktree: ON/OFF)". Cleanup happens automatically when a session is archived/merged.
- **Agent CLI & MCP (`soramux worktree ...`)**: Exposes deep worktree management primarily to orchestrator/maintenance agents:
  - `soramux worktree list --project <id>`
  - `soramux worktree analyze --project <id>` (reports disk usage per worktree, dirty files, unmerged commits, orphaned worktrees, `target/` bloat, branch conflict risk)
  - `soramux worktree prune --dry-run` / `--apply`
  - `soramux worktree lock / unlock`

---

## 4. Pinned Tech Stack & Prohibited Crates

### 4.1 Verified 2026 Rust & Frontend Stack
- **Rust**: Stable `1.100.1+` ([Rust 1.100.1](https://blog.rust-lang.org/2026/11/27/Rust-1.100.1/)), `edition = "2024"`, `resolver = "2"`. Use stable 1.100 features (`async` closures, `let_chains`, `if let` guards, `!` never type, `core::mem::DropGuard`, `Allocator` API `Vec::new_in` per-frame WS arenas, Cargo `min-publish-age`). Dev-only local speedups: `rust-lld` / `wild` / `cranelift` / Polonius Alpha (`-Z polonius=next`).
- **RPC & Transport**: [`connectrpc/connect-rust`](https://github.com/connectrpc/connect-rust/blob/main/README.md) (`0.9.x`, `buffa`), `axum = "0.8.9"`, `tower`, `hyper-util = "0.1.20"`, `tokio = "1.49+"`, `windows = "0.62"` (Windows SDDL Named Pipes).
- **Actors, Storage & Runtimes**: `ractor = "0.16.5+"`, `sqlx` (SQLite WAL), `redb`, `bollard` (Podman/Docker), `agent-client-protocol = "5.6.1+"` ([`rust-sdk`](https://github.com/agentclientprotocol/rust-sdk)), `pty-process` + `conpty` (or `portable-pty-psmux` / `portable-pty = "0.8"`), `jiff`, `ahash`/`foldhash`, `mimalloc = "0.1.52"`, `thiserror = "2"`, `clap = "4"`, `tracing = "0.1"`.
- **Pure WebUI (`packages/web-ui`)**: `pnpm >= 9`, `oxlint`, `knip`, `vitest`, Vite, React 19, TypeScript, `@tanstack/react-router`, `@tanstack/react-query` v5, `@connectrpc/connect-web`, [`@connectrpc/connect-query`](https://github.com/connectrpc/connect-query-es), Tailwind CSS v4, Radix UI, `xterm.js` (or evaluate `libghostty`/WebGPU in future), `react-hook-form` + `zod`.
- **Future Native Clients (Framework-Agnostic)**: Core SDK (`soramux-sdk`), Protobuf contracts, and W3C DTCG 2025.10 tokens (`packages/tokens/tokens.json`) are strictly decoupled from any specific UI toolkit—allowing future desktop/mobile clients to adopt whichever native framework is strongest (`gpui-kit`, `nsh`, `Tauri 2`, `SwiftUI`/`Kotlin`, `Flutter`, `Expo`, etc.) without backend changes.

### 4.2 Explicit Prohibited List
1. **NO `portable-pty = "0.9"`** (headless Windows ConPTY DSR hang).
2. **NO `gxhash` + `+aes` rustflags** (drops non-AES ARM devices).
3. **NO `mimalloc3` (`v3.2`)** (>4 GiB upstream memory bug).
4. **NO `openapi-typescript`, `openapi-fetch`, `openapi-react-query`, or `rspc`** (unmaintained/paused).
5. **NO `chrono`** (use `jiff` uniformly).
6. **NO unstable nightly language features (`gen_blocks`, `ergonomic_rc`)** in workspace crates.
7. **NO 1-second JSON WebSocket polling** (causes `clash-nyanpasu#5819`-style heap fragmentation).

---

## 5. Canonical Protobuf Contract (`proto/soramux/v1/`)

All RPCs accept `x-cluster-id` HTTP header (default `"local"`) for `ClusterRouterLayer` routing. All IDs are UUIDv7 strings.

### 5.1 `common.proto`

```protobuf
syntax = "proto3";
package soramux.v1;

message Empty {}

message ClusterRef {
  string cluster_id = 1;       // "local" or Ed25519 fingerprint / alias
  string display_name = 2;
  string os = 3;               // "linux", "windows", "macos"
  string arch = 4;             // "x86_64", "aarch64"
}

enum AgentProvider {
  AGENT_PROVIDER_UNSPECIFIED = 0;
  AGENT_PROVIDER_CLAUDE_CODE = 1;
  AGENT_PROVIDER_CODEX = 2;
  AGENT_PROVIDER_GEMINI_CLI = 3;
  AGENT_PROVIDER_OPENCODE = 4;
  AGENT_PROVIDER_CURSOR = 5;
  AGENT_PROVIDER_CUSTOM = 99;
}

enum RuntimeKind {
  RUNTIME_KIND_UNSPECIFIED = 0;
  RUNTIME_KIND_HOST = 1;            // Bare-metal host process + env isolation
  RUNTIME_KIND_PODMAN = 2;          // Rootless Podman via bollard
  RUNTIME_KIND_DOCKER = 3;          // Docker Engine via bollard
  RUNTIME_KIND_APPLE_CONTAINER = 4; // macOS 26+ native microVM container
  RUNTIME_KIND_WSL = 5;             // Windows WSL2 / wslc
  RUNTIME_KIND_WIN_SANDBOX = 6;     // Windows Sandbox
  RUNTIME_KIND_KUBERNETES = 7;      // Reserved for future K8s PodDriver
}

enum SessionStatus {
  SESSION_STATUS_UNSPECIFIED = 0;
  SESSION_STATUS_STARTING = 1;
  SESSION_STATUS_RUNNING = 2;
  SESSION_STATUS_WAITING_ASK = 3;
  SESSION_STATUS_RATE_LIMITED = 4;
  SESSION_STATUS_PAUSED = 5;
  SESSION_STATUS_COMPLETED = 6;
  SESSION_STATUS_FAILED = 7;
  SESSION_STATUS_STOPPED = 8;
}
```

### 5.2 `cluster.proto`

```protobuf
syntax = "proto3";
package soramux.v1;

import "soramux/v1/common.proto";

service ClusterService {
  rpc GetClusterInfo(Empty) returns (ClusterInfoResponse);
  rpc ListPeers(Empty) returns (ListPeersResponse);
  rpc RegisterPeer(RegisterPeerRequest) returns (PeerNode);
  rpc RemovePeer(RemovePeerRequest) returns (Empty);
  rpc Ping(PingRequest) returns (PingResponse);
}

message ClusterInfoResponse {
  ClusterRef self = 1;
  string daemon_version = 2;
  uint64 latest_event_seq = 3;
  uint32 active_sessions = 4;
  repeated AgentProvider detected_providers = 5;
  repeated RuntimeKind available_runtimes = 6;
}

message PeerNode {
  ClusterRef ref = 1;
  string endpoint_url = 2;
  string ed25519_pubkey = 3;
  bool online = 4;
  int64 last_seen_unix_ms = 5;
  uint32 rtt_ms = 6;
}

message ListPeersResponse {
  ClusterRef self = 1;
  repeated PeerNode peers = 2;
}

message RegisterPeerRequest {
  string alias = 1;
  string endpoint_url = 2;
  string ed25519_pubkey = 3;
  string auth_token = 4;
}

message RemovePeerRequest {
  string cluster_id = 1;
}

message PingRequest {
  int64 client_unix_ms = 1;
}

message PingResponse {
  int64 server_unix_ms = 1;
  string cluster_id = 2;
}
```

### 5.3 `account.proto`

```protobuf
syntax = "proto3";
package soramux.v1;

import "soramux/v1/common.proto";

service AccountService {
  rpc ListAccounts(ListAccountsRequest) returns (ListAccountsResponse);
  rpc CreateAccountProfile(CreateAccountProfileRequest) returns (AccountProfile);
  rpc DeleteAccountProfile(DeleteAccountProfileRequest) returns (Empty);
  rpc GetQuotaSnapshots(GetQuotaSnapshotsRequest) returns (GetQuotaSnapshotsResponse);
  rpc RefreshQuota(RefreshQuotaRequest) returns (QuotaSnapshot);
  rpc GetUsageSummary(GetUsageSummaryRequest) returns (UsageSummaryResponse);
}

message AccountProfile {
  string profile_id = 1;
  string cluster_id = 2;
  string name = 3;                 // e.g. "claude-work", "claude-personal"
  AgentProvider provider = 4;
  string isolated_config_dir = 5;  // Mounted as volume in container mode or env-injected on host
  map<string, string> extra_env = 6;
  bool auth_ready = 7;
  int64 created_unix_ms = 8;
}

message ListAccountsRequest {
  AgentProvider provider_filter = 1;
}

message ListAccountsResponse {
  repeated AccountProfile accounts = 1;
}

message CreateAccountProfileRequest {
  string name = 1;
  AgentProvider provider = 2;
  map<string, string> extra_env = 3;
}

message DeleteAccountProfileRequest {
  string profile_id = 1;
  bool wipe_config_dir = 2;
}

message QuotaWindow {
  string window_name = 1;          // "5h_session", "weekly", "monthly"
  double used_percent = 2;         // 0.0 .. 100.0
  int64 resets_at_unix_ms = 3;
}

message QuotaSnapshot {
  string profile_id = 1;
  string cluster_id = 2;
  AgentProvider provider = 3;
  repeated QuotaWindow windows = 4;
  int64 fetched_unix_ms = 5;
  string source = 6;               // "statusline_hook", "oauth_cached", "cli_probe"
  bool rate_limited = 7;
  string error_message = 8;
}

message GetQuotaSnapshotsRequest {
  repeated string profile_ids = 1;
}

message GetQuotaSnapshotsResponse {
  repeated QuotaSnapshot snapshots = 1;
}

message RefreshQuotaRequest {
  string profile_id = 1;
  bool force = 2;                  // Hard floor >= 60s; default cache TTL 300s to avoid 429
}

message GetUsageSummaryRequest {
  int64 from_unix_ms = 1;
  int64 to_unix_ms = 2;
  string profile_id = 3;
}

message ModelUsageRow {
  AgentProvider provider = 1;
  string profile_id = 2;
  string model = 3;
  uint64 input_tokens = 4;
  uint64 output_tokens = 5;
  uint64 cache_read_tokens = 6;
  uint64 cache_write_tokens = 7;
  double estimated_api_usd = 8;
}

message UsageSummaryResponse {
  repeated ModelUsageRow rows = 1;
  double total_estimated_api_usd = 2;
  double avg_cache_hit_ratio = 3;
}
```

### 5.4 `session.proto`

```protobuf
syntax = "proto3";
package soramux.v1;

import "soramux/v1/common.proto";
import "soramux/v1/account.proto";
import "soramux/v1/coordination.proto";

service SessionService {
  rpc CreateSession(CreateSessionRequest) returns (Session);
  rpc ListSessions(ListSessionsRequest) returns (ListSessionsResponse);
  rpc GetSession(GetSessionRequest) returns (Session);
  rpc StopSession(StopSessionRequest) returns (Empty);
  rpc SendPrompt(SendPromptRequest) returns (Empty);
  rpc SwitchSessionAccount(SwitchSessionAccountRequest) returns (Session);

  // ConnectRPC Server Streaming: replaces SSE with cursor-resumable typed events
  rpc WatchEvents(WatchEventsRequest) returns (stream DaemonEvent);
}

message Session {
  string session_id = 1;
  string cluster_id = 2;
  string title = 3;
  AgentProvider provider = 4;
  string profile_id = 5;
  RuntimeKind runtime_kind = 6;
  string container_id = 7;         // Non-empty when running in Podman/Docker/AppleContainer
  string project_id = 8;
  string working_dir = 9;          // <repo_root>/.worktree/<slug> or <repo_root>
  string git_branch = 10;
  bool is_worktree = 11;
  SessionStatus status = 12;
  string parent_session_id = 13;
  int64 created_unix_ms = 14;
  int64 updated_unix_ms = 15;
}

message CreateSessionRequest {
  string title = 1;
  AgentProvider provider = 2;
  string profile_id = 3;
  RuntimeKind runtime_kind = 4;    // Defaults to project/daemon default (HOST or PODMAN)
  string container_image = 5;      // Optional OCI image override
  string project_id = 6;
  bool create_worktree = 7;        // Creates under <repo_root>/.worktree/<slug>
  string branch_name = 8;
  string initial_prompt = 9;
  string custom_command = 10;
  string parent_session_id = 11;
  bool inject_orchestrator_prompt = 12;
}

message ListSessionsRequest {
  bool include_stopped = 1;
}

message ListSessionsResponse {
  repeated Session sessions = 1;
}

message GetSessionRequest {
  string session_id = 1;
}

message StopSessionRequest {
  string session_id = 1;
  bool force_kill = 2;
  bool cleanup_worktree = 3;
}

message SendPromptRequest {
  string session_id = 1;
  string text = 2;
}

message SwitchSessionAccountRequest {
  string session_id = 1;
  string new_profile_id = 2;
  bool auto_resume = 3;
}

message WatchEventsRequest {
  uint64 after_seq = 1;            // 0 = live only; >0 = replay missed events from redb
  repeated string session_ids = 2;
}

message DaemonEvent {
  uint64 seq = 1;
  string cluster_id = 2;
  int64 unix_ms = 3;
  oneof payload {
    Session session_upserted = 10;
    string session_removed_id = 11;
    AskRequest ask_created = 12;
    AskResolution ask_resolved = 13;
    AgentMessage message_posted = 14;
    QuotaSnapshot quota_updated = 15;
    TaskReport task_reported = 16;
  }
}
```

### 5.5 `coordination.proto` (Called by Injected `soramux` CLI & `soramux mcp`)

```protobuf
syntax = "proto3";
package soramux.v1;

import "soramux/v1/common.proto";

service CoordinationService {
  rpc AskHuman(AskHumanRequest) returns (AskRequest);
  rpc ResolveAsk(ResolveAskRequest) returns (AskResolution);
  rpc ListPendingAsks(Empty) returns (ListPendingAsksResponse);

  rpc SendMessage(SendMessageRequest) returns (AgentMessage);
  rpc ListMessages(ListMessagesRequest) returns (ListMessagesResponse);

  rpc DelegateTask(DelegateTaskRequest) returns (DelegateTaskResponse);
  rpc ReportTaskStatus(ReportTaskStatusRequest) returns (TaskReport);
}

message AskHumanRequest {
  string session_id = 1;
  string question = 2;
  repeated string suggested_options = 3;
  bool blocking = 4;
}

message AskRequest {
  string ask_id = 1;
  string cluster_id = 2;
  string session_id = 3;
  string question = 4;
  repeated string suggested_options = 5;
  int64 created_unix_ms = 6;
  bool resolved = 7;
}

message ResolveAskRequest {
  string ask_id = 1;
  string answer = 2;
  string resolved_by_client = 3;
}

message AskResolution {
  string ask_id = 1;
  string answer = 2;
  int64 resolved_unix_ms = 3;
}

message ListPendingAsksResponse {
  repeated AskRequest asks = 1;
}

message SendMessageRequest {
  string from_session_id = 1;
  string to_session_id = 2;
  string to_cluster_id = 3;
  string body = 4;
  repeated string artifact_paths = 5;
}

message AgentMessage {
  string message_id = 1;
  string from_cluster_id = 2;
  string from_session_id = 3;
  string to_cluster_id = 4;
  string to_session_id = 5;
  string body = 6;
  repeated string artifact_paths = 7;
  int64 unix_ms = 8;
}

message ListMessagesRequest {
  string session_id = 1;
  uint32 limit = 2;
}

message ListMessagesResponse {
  repeated AgentMessage messages = 1;
}

message DelegateTaskRequest {
  string parent_session_id = 1;
  string target_cluster_id = 2;
  AgentProvider provider = 3;
  string profile_id = 4;
  RuntimeKind runtime_kind = 5;
  string project_id = 6;
  string prompt = 7;
  bool create_worktree = 8;
}

message DelegateTaskResponse {
  string child_session_id = 1;
  string target_cluster_id = 2;
}

message ReportTaskStatusRequest {
  string session_id = 1;
  string state = 2;                // "progress", "done", "blocked", "failed"
  string summary = 3;
  repeated string artifact_paths = 4;
}

message TaskReport {
  string report_id = 1;
  string cluster_id = 2;
  string session_id = 3;
  string state = 4;
  string summary = 5;
  repeated string artifact_paths = 6;
  int64 unix_ms = 7;
}
```

### 5.6 `workspace.proto` & `pty.proto`

```protobuf
// workspace.proto — Project/Worktree management, File Explorer, Git Diff, gh PR/CI
syntax = "proto3";
package soramux.v1;

import "soramux/v1/common.proto";

service WorkspaceService {
  // Project & Worktree Management (Analyzer & Prune are primarily Agent CLI/MCP tools)
  rpc RegisterProject(RegisterProjectRequest) returns (Project);
  rpc ListProjects(Empty) returns (ListProjectsResponse);
  rpc AnalyzeWorktrees(AnalyzeWorktreesRequest) returns (AnalyzeWorktreesResponse);
  rpc PruneWorktrees(PruneWorktreesRequest) returns (PruneWorktreesResponse);

  // Read-Only File Explorer & Git/PR Inspection
  rpc ListDirectory(ListDirectoryRequest) returns (ListDirectoryResponse);
  rpc ReadFile(ReadFileRequest) returns (ReadFileResponse);
  rpc GetGitDiff(GetGitDiffRequest) returns (GetGitDiffResponse);
  rpc GetPrStatus(GetPrStatusRequest) returns (GetPrStatusResponse);
}

message Project {
  string project_id = 1;
  string cluster_id = 2;
  string name = 3;
  string repo_root = 4;            // Canonical path; worktrees live in <repo_root>/.worktree/
  RuntimeKind default_runtime = 5;
  bool share_rust_build_cache = 6; // Enables sccache / shared target cache
}

message RegisterProjectRequest {
  string name = 1;
  string repo_root = 2;
  RuntimeKind default_runtime = 3;
  bool share_rust_build_cache = 4;
}

message ListProjectsResponse {
  repeated Project projects = 1;
}

message WorktreeInfo {
  string path = 1;                 // <repo_root>/.worktree/<slug>
  string branch = 2;
  string bound_session_id = 3;     // Empty if orphaned
  uint64 disk_bytes = 4;
  bool is_dirty = 5;
  uint32 unmerged_commits = 6;
}

message AnalyzeWorktreesRequest {
  string project_id = 1;
}

message AnalyzeWorktreesResponse {
  repeated WorktreeInfo worktrees = 1;
  uint64 total_disk_bytes = 2;
  uint32 orphaned_count = 3;
}

message PruneWorktreesRequest {
  string project_id = 1;
  bool dry_run = 2;
  bool include_dirty = 3;          // Default false for safety
}

message PruneWorktreesResponse {
  repeated string removed_paths = 1;
  uint64 reclaimed_bytes = 2;
}

message ListDirectoryRequest {
  string session_id = 1;
  string relative_path = 2;
}

message DirEntry {
  string name = 1;
  bool is_dir = 2;
  uint64 size_bytes = 3;
  int64 modified_unix_ms = 4;
}

message ListDirectoryResponse {
  repeated DirEntry entries = 1;
}

message ReadFileRequest {
  string session_id = 1;
  string relative_path = 2;
  uint32 max_bytes = 3;
}

message ReadFileResponse {
  bytes content = 1;
  bool truncated = 2;
  bool is_binary = 3;
}

message GetGitDiffRequest {
  string session_id = 1;
  bool staged = 2;
}

message GetGitDiffResponse {
  string unified_diff = 1;
  uint32 files_changed = 2;
  uint32 insertions = 3;
  uint32 deletions = 4;
}

message GetPrStatusRequest {
  string session_id = 1;
}

message GetPrStatusResponse {
  bool has_pr = 1;
  uint32 pr_number = 2;
  string title = 3;
  string url = 4;
  string state = 5;
  string ci_status = 6;
}
```

```protobuf
// pty.proto — Binary WebSocket frames on GET /ws/pty?session_id=<id>&cluster_id=<id>
syntax = "proto3";
package soramux.v1;

message WsClientFrame {
  oneof payload {
    AuthHandshake auth = 1;
    bytes stdin_data = 2;
    PtyResize resize = 3;
    uint64 ping_nonce = 4;
  }
}

message WsServerFrame {
  oneof payload {
    AuthAck auth_ack = 1;
    bytes stdout_data = 2;
    PtyExit exited = 3;
    uint64 pong_nonce = 4;
    string error = 5;
  }
}

message AuthHandshake {
  string bearer_token = 1;
  bool replay_scrollback = 2;
}

message AuthAck {
  bool ok = 1;
  string message = 2;
}

message PtyResize {
  uint32 cols = 1;
  uint32 rows = 2;
}

message PtyExit {
  int32 exit_code = 1;
}
```

---

## 6. Security Model: Zero-Port Local IPC, `--web` Hardening & Agent Scoping

1. **Default Local Mode (Zero TCP Ports)**:
   - **Linux / macOS**: `$XDG_RUNTIME_DIR/soramux.sock` (`0600`), verified via `SO_PEERCRED` (`cred.uid() == getuid()`).
   - **Windows**: `\\.\pipe\soramux-<username>`, enforcing `first_pipe_instance(true)`, `reject_remote_clients(true)`, explicit SDDL DACL for current user SID + SYSTEM, and pre-created next `NamedPipeServer` instance loop.
2. **Hardened `--web` Loopback Bridge**:
   - Binds `127.0.0.1:0` and opens `http://127.0.0.1:<port>/#token=<CSPRNG>` (fragment `#` prevents log/Referer leakage).
   - Enforces **Host allowlist** (`127.0.0.1:<port>` / `localhost:<port>` / `[::1]:<port>`), **Origin exact match**, and **Bearer / WS `AuthHandshake` token** to block DNS Rebinding and CSWSH.
3. **Scoped Agent CLI / MCP Auth**:
   - Each spawned agent (host or container) receives `SORAMUX_SOCKET` and a short-lived HMAC-SHA256 `SORAMUX_SESSION_TOKEN` scoped strictly to `(cluster_id, session_id)` — permitting only `CoordinationService` and read-only/project-scoped `WorkspaceService` worktree tools, never admin RPCs.
4. **Multi-Account Isolation Guardrails (Host Mode)**:
   - **Claude Code**: `CLAUDE_CONFIG_DIR=<profile_dir>`, unset `ANTHROPIC_API_KEY` unless explicitly configured, set `CLAUDE_SECURESTORAGE_CONFIG_DIR=""` on macOS (`claude-code#92252`), and verify `.credentials.json` isolation on Linux/WSL2 (`claude-code#47661`).
   - **Codex CLI**: `CODEX_HOME=<profile_dir>` + `cli_auth_credentials_store = "file"` in `config.toml`.
   - **Container Mode (`OciDriver`)**: Eliminates host credential leakage entirely by bind-mounting `<profile_dir>` directly into the container's standard config path.

---

## 7. Unified Design Tokens & UI-Agnostic Client Architecture

- **Design Tokens (`packages/tokens/tokens.json`)**: Canonical [**W3C DTCG 2025.10**](https://www.designtokens.org/tr/2025.10/format/) JSON defining semantic surface, text, status (`running`, `waitingAsk`, `rateLimited`), spacing, and radius tokens.
  - Emits `dist/theme.css` (Tailwind v4 `@theme` for Pure WebUI and future RN/Uniwind) AND `dist/tokens-flat.json` (normalized semantic JSON consumable by any future native desktop/mobile toolkit without locking into GPUI or Expo).
- **Logic Consistency**:
  - `soramuxd` is the sole state machine.
  - WebUI uses generated `@connectrpc/connect-query` hooks (keyed by `[clusterId, ...]`) patched live by a single `EventStreamManager` running `for await (const ev of sessionClient.watchEvents({ afterSeq }))` with jittered exponential backoff.
  - Any future native client consumes either `soramux-sdk` (Rust) or `proto-ts` (TS) against the exact same `WatchEvents` stream and RPCs.

---

## 8. Phased Implementation Plan & Agent Verification Gates

### Phase 1: Workspace, `ractor` Daemon, Zero-Port IPC, Worktrees & CLI/MCP
- Initialize `soramux` repo with `AGENTS.md`, `CLAUDE.md -> AGENTS.md`, `docs/standards/`, `Cargo.toml` (`edition = "2024"`, Rust `1.100.1+`, `AGPL-3.0-or-later`), `buf.yaml`, `buf.gen.yaml`, and all 7 `.proto` files.
- Implement `soramux-storage` (SQLite WAL via `sqlx` + `redb` hot `events`/`pty_scrollback`/`quota_cache`).
- Implement `soramux-transport` (UDS `0600`/`SO_PEERCRED` + Windows Named Pipe SDDL).
- Implement `soramux-daemon` (`ractor` supervision tree, `connectrpc::Router` on `axum 0.8`, `/ws/pty`, `HostDriver`, `<repo>/.worktree/` manager + `.git/info/exclude`, multi-account env isolation) and `soramux-cli` (`soramux ask/msg/task/delegate/worktree/mcp`).
- **Verification Gates**: `buf lint`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, zero open TCP ports in default mode, E2E `soramux ask` → `ResolveAsk` test, multi-account isolation test, and `.worktree/` auto-exclude test.

### Phase 2: Pure WebUI, Hardened `--web` Bridge, Podman/Docker Driver & Quota Engine
- Implement `--web` loopback bridge with Host/Origin/Token negative security tests.
- Implement `OciDriver` via `bollard` (rootless Podman/Docker) with scoped per-session socket mount, `<repo>/.worktree/<slug>:/workspace`, isolated account volume, and shared `sccache`/`PNPM_STORE_DIR` cache.
- Build `packages/tokens` and minimalist `packages/web-ui` (Vite + TanStack Router/Query + `@connectrpc/connect-query` + Tailwind v4 + `xterm.js`): Sessions, Ask Inbox, Terminal, Read-Only File/Diff viewer, Quota/Token dashboard (with 5-min backoff cache against HTTP 429).
- **Verification Gates**: Negative security tests (`Host: evil.com` → 403, cross-origin WS → 403, missing token → 401), `pnpm typecheck && oxlint && knip && vitest`, Playwright E2E session/PTY/Ask flow, and rootless Podman container-agent E2E test.

### Phase 3: Multi-Cluster Federation & Platform-Native Sandboxes
- Implement `ClusterRouterLayer` (`x-cluster-id` ConnectRPC & `/ws/pty` transparent gateway forwarding over mTLS/Tailscale) + `soramux cluster pair` (Ed25519).
- Implement `AppleContainerDriver` (macOS 26+) and `WslDriver` (Windows) behind `RuntimeDriver`, plus `WorkspaceService.GetPrStatus` (`gh` CLI) and Agent `soramux worktree analyze` / `prune`.
- **Verification Gates**: Two-daemon federation E2E test (Cluster A delegates task to Cluster B, proxies Cluster B's `/ws/pty`, receives `TaskReport` in Cluster A).

### Phase 4: First-Class Native Desktop & Mobile Clients (Framework-Agnostic)
- Select the strongest native desktop and mobile frameworks available at Phase 4 kickoff and bind them directly to `soramux-sdk` / `proto-ts`, `packages/tokens`, and zero-port UDS/Named Pipe (desktop) or Tailscale HTTPS (mobile).
- Reserve `KubeDriver` (`kube-rs`) for optional cloud cluster federation.
