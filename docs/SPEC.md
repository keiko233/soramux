# Soramux — Distributed Multi-Agent Coding Orchestrator Specification (v1.0)

> **Project Name**: `soramux` (Daemon: `soramuxd`, CLI/MCP: `soramux` / `smux`)  
> **Positioning**: Distributed Multi-Agent Coding Orchestrator（多 Agent 编排工具）  
> **License**: `AGPL-3.0-or-later`  
> **Status**: Ready for Implementation (Coding-Agent Handoff Spec — 2026-11-30; rev. 2026-12-01: ACP-native agent integration, see ADR 0006)  
> **Repository**: <https://github.com/keiko233/soramux>  
> **Core Principles**:
> 1. **Community-First ("Buy Before Build")**: Always adopt mature community crates and frontend libraries unless they provably fail a hard requirement (requires an ADR before rolling custom code).
> 2. **Minimalist Human UX, Power-User Agent API**: Keep the human-facing UI radically clean and fast to onboard; expose heavy operational tools (worktree analyzer, manual worktree surgery, cross-cluster topology routing) primarily as CLI/MCP capabilities for agents and in a dedicated **Settings** window.
> 3. **Single-Cluster Default → Seamless Multi-Cluster Federation**: Zero distributed overhead on one machine; `ClusterId`-native protocol scales cleanly across Linux, macOS, Windows, containers, and future Kubernetes clusters.
> 4. **Zero-Port Local Security & UI-Agnostic Native First-Class Support**: Local mode opens zero TCP ports (UDS / Named Pipe); Pure WebUI ships first while keeping native desktop/mobile clients as first-class, framework-agnostic targets (never hard-locked to a single UI toolkit).
> 5. **ACP-Native Agent Integration**: The [Agent Client Protocol](https://agentclientprotocol.com/) is the industry standard between agents and their clients, so `soramuxd` is a first-class **ACP client**: every agent with an ACP entrypoint (native or via an official adapter) is driven over ACP — structured transcripts, tool calls, plans, permission requests and modes. Silent PTY downgrade is retired in favor of an explicit, operator-only **Terminal mode** (`AGENT_TRANSPORT_TERMINAL` and per-session `PTY_KIND_TERMINAL` shells), while `AGENT_TRANSPORT_PTY` remains a deprecated explicit opt-in. Northbound, `soramux acp` exposes soramux itself as an ACP agent so any ACP editor can drive managed sessions (§2.5, ADR 0006, ADR 0010).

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
├── buf.gen.yaml                     # Generates committed Rust (buffa + connect-rust) & TS (protobuf-es v2) code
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
│   │   ├── connectrpc-and-pty.md    # ConnectRPC, WatchEvents cursor semantics, /ws/pty framing
│   │   └── acp-integration.md       # ACP client (southbound) & `soramux acp` agent (northbound) mapping
│   └── adr/
│       ├── 0001-connectrpc-over-tonic.md
│       ├── 0002-ractor-actor-model.md
│       ├── 0003-sqlite-redb-hybrid.md
│       ├── 0004-worktree-dotdir-standard.md
│       ├── 0005-proto-codegen-pipeline.md
│       └── 0006-acp-native-agent-integration.md
├── proto/
│   └── soramux/
│       └── v1/
│           ├── common.proto         # ClusterRef, AgentProvider, AgentTransport, RuntimeKind, SessionStatus
│           ├── acp.proto            # AcpUpdate (verbatim ACP session/update), PromptTurnEnded
│           ├── cluster.proto        # ClusterService: info, peers, pairing, health
│           ├── account.proto        # AccountService: profiles, quota snapshots, token usage
│           ├── session.proto        # SessionService: lifecycle, WatchEvents server stream
│           ├── coordination.proto   # CoordinationService: AskHuman, SendMessage, DelegateTask, orchestration
│           ├── workspace.proto      # WorkspaceService: files, git diff, worktree ops, gh PR/CI
│           └── pty.proto            # Binary WebSocket PTY frames (WsClientFrame / WsServerFrame)
├── crates/
│   ├── soramux-proto/               # Generated buffa/connect-rust types & service traits
│   ├── soramux-core/                # Pure domain types, traits (Storage, PtyBackend, RuntimeDriver)
│   ├── soramux-storage/             # SQLite (sqlx WAL) relational store + redb hot KV/event store
│   ├── soramux-transport/           # UDS, Windows Named Pipe (SDDL), TokioIo, --web hardening, mTLS
│   ├── soramux-runtime/             # RuntimeDriver impls (Host, Bollard/Podman, AppleContainer, WSL/Sandbox), ACP client, PTY fallback, WorktreeManager
│   ├── soramux-daemon/              # Headless daemon (`soramuxd`): ractor supervision tree + axum + connectrpc
│   ├── soramux-sdk/                 # UI-agnostic typed Rust client SDK (CLI, future native clients, peer RPC)
│   └── soramux-cli/                 # Companion CLI (`soramux`) + stdio MCP server (`soramux mcp`) + ACP agent bridge (`soramux acp`)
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
- **Minimalist UX Constraint**: The primary workspace is chat-first: a **Home** composer, a collapsible **Project Sidebar** (project → session tree with running/attention status), the session **Transcript (ACP) / Terminal** (standalone Terminal sessions, per-session operator shell drawer/tab, and legacy explicit PTY opt-in), and a bottom-left utility bar for **Settings**, **Usage & Quota**, and cluster status. Ask/approval cards render inline in the transcript; the session inspector (Changes / Context / Terminal / Files) is confined to the session surface. Advanced worktree diagnostics, raw cluster peer debugging, account management, and storage compaction live strictly in the dedicated **Settings** window (`(settings)/` route group, hosted via same-origin iframe dialog on Web and native window on desktop) or agent CLI/MCP commands.

---

## 2. Core Backend Architecture: Actor Model, Storage, PTY & Containerization

### 2.1 Concurrency Architecture: `ractor` Supervision Tree
Instead of ad-hoc `Arc<RwLock<HashMap<...>>>` shared mutable state, `soramuxd` uses **[`ractor`](https://github.com/slawlor/ractor)** (`0.16.5+`, pure-Rust Erlang `gen_server` actor framework on `tokio`, with `ractor_actors` utilities) to isolate failure domains and cleanly manage child process lifecycles. *(Alternative evaluated: [`kameo`](https://github.com/tqwewe/kameo) `0.22.2`; `ractor` is selected for its explicit `SupervisionEvent` trees, `monitors` death-watch, and clean `&mut State` separation.)*

```text
RootSupervisor (OneForOne)
├── EventBusActor          # Assigns monotonic seq_id, persists to redb, fans out to WatchEvents streams
├── PeerRegistryActor      # Manages remote Cluster peers, Ed25519 auth, health pings & HTTP/2 pools
├── AccountQuotaActor      # Manages AccountProfiles, 5-min cached quota probes, 429 exponential backoff
├── AgentCatalogActor      # Single writer for immutable AgentCatalog snapshots (watch channel, ADR 0010)
├── CapabilityRegistryActor # Profile-scoped async model/effort discovery & redb cache (ADR 0009/0010)
├── UsageScannerActor      # Background incremental JSONL/SQLite log scanner → SQLite usage ledger
├── WorktreeManagerActor   # Serializes git worktree create/prune/analyze under <repo>/.worktree/
├── CoordinationActor      # Pending asks, inter-session messages, delegation, task reports
└── SessionSupervisor (OneForOne)
    ├── SessionActor [1 per session]
    │   ├── RuntimeDriver handle (Host process / Podman / Docker / Apple Container / WSL)
    │   ├── AcpClientActor   # PRIMARY channel: ACP client over the agent's stdio (agent-client-protocol 5.6.x, protocol v1)
    │   │   └── AcpTerminalActor [0..n]  # Backs ACP `terminal/*` requests via RuntimeDriver::exec_helper
    │   └── PtyIoActor       # PTY channel (standalone TERMINAL session or explicit legacy PTY opt-in): PTY master, /ws/pty frames
    └── OperatorTerminalActor [0..1 per ACP/PTY session]  # On-demand operator shell PTY (`PTY_KIND_TERMINAL`, hydrated from SQLite, idle timeout)
        └── PtyIoActor       # In-memory ring only (no redb scrollback), shell exit never affects SessionActor
```

- **Failure Isolation**: If an agent's PTY panics or its container OOM-kills, only that `SessionActor` receives `SupervisionEvent::ActorTerminated`, transitions the session to `SESSION_STATUS_FAILED`, emits a `DaemonEvent`, and leaves all other sessions and the daemon completely unaffected. An `OperatorTerminalActor` shell exit tears down only the terminal actor, never the session's agent channel.
- **One agent channel + optional operator shell PTY per session** (ADR 0010): `Session.transport` is resolved at creation (`AGENT_TRANSPORT_UNSPECIFIED` → catalog entry's `default_transport`: ACP for agents or `FAILED_PRECONDITION` with remediation hints; `TERMINAL` for `"terminal"` / terminal-transport `custom:<slug>` entries; explicit `AGENT_TRANSPORT_PTY` is a deprecated opt-in) and never changes for the lifetime of the session. Any `AGENT_TRANSPORT_ACP` or `AGENT_TRANSPORT_PTY` session may additionally open an on-demand, operator-only shell PTY via `OperatorTerminalActor` (`PTY_KIND_TERMINAL`); a live standalone `AGENT_TRANSPORT_TERMINAL` session serves `PTY_KIND_TERMINAL` directly from its own `PtyIoActor`.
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
  - `pty_scrollback`: `&str` (`session_id`) → bounded raw terminal bytes (256 KiB max) for instant reconnect replay on `PTY_KIND_AGENT` sessions. `PTY_KIND_TERMINAL` (standalone Terminal sessions and on-demand operator shells) is **never** written to `redb` `pty_scrollback` (in-memory ring only, discarded on exit, ADR 0010 §5.3.4).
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

### 2.5 ACP-Native Agent Integration (Agent Client Protocol)
Full mapping: `docs/protocols/acp-integration.md`; decision record: `docs/adr/0006-acp-native-agent-integration.md`.

**Southbound — `soramuxd` as ACP client (default for every capable agent)**
- **Library**: the official [`agent-client-protocol`](https://github.com/agentclientprotocol/rust-sdk) crate (`5.6.x`, stable protocol **v1**; v2 is Preview and stays opt-in behind a cargo feature until it stabilizes). Never hand-roll ACP JSON-RPC.
- **Launch**: the `RuntimeDriver` spawns the provider's ACP entrypoint with piped stdio inside the session's isolation (host env isolation / container), then `AcpClientActor` runs `initialize` → `session/new` (cwd = worktree, `mcpServers` = the injected `soramux mcp` coordination server) or `session/load` when resuming and the agent advertises `loadSession`.
- **Provider registry & four-tier ACP resolution** (ADR 0010, full design in `docs/architecture/acp-provider-resolution-and-terminal-mode.md`): built-in defaults (`soramux-core::agent`) are layered with read-only `<data_dir>/agents.toml` (reloaded via `ReloadAgentConfig` or Unix `SIGHUP`) and SQLite `custom_agents` / `installed_adapters` inside `AgentCatalogActor`. Both `SessionSupervisor` and `CapabilityRegistryActor` resolve entrypoints against the same snapshot in strict order: Tier 1 user override (`agents.toml` / `custom_agents`) → Tier 2 native `PATH` entrypoint → Tier 3 managed tool cache under `<data_dir>/tools/` populated by explicit operator `InstallAgentAdapter` (WebPKI HTTPS + SHA-256 verification; never runs automatically during detection or warm-up) → Tier 4 exact-pinned `npx`/`uvx` runner fallback (never `@latest`). `[acp].allow_pty_fallback` defaults to `false`: `AGENT_TRANSPORT_UNSPECIFIED` resolves to the catalog entry's `default_transport` — ACP for agents (else `FAILED_PRECONDITION` with `install_hint` and `runner_available`) and `AGENT_TRANSPORT_TERMINAL` for `"terminal"` / terminal-transport `custom:<slug>` entries:

| Provider (`provider_id`) | Native ACP on `PATH` | Pinned Official Adapter / Registry | Underlying CLI (Terminal / Explicit PTY opt-in) |
| :--- | :--- | :--- | :--- |
| Claude Code (`claude_code`) | `claude-agent-acp` | `@agentclientprotocol/claude-agent-acp@0.114.0` (Tier 3/4) | `claude` |
| Codex CLI (`codex`) | `codex-acp` | `@agentclientprotocol/codex-acp@2.13.0` (Tier 3/4; injects `NO_BROWSER=1`) | `codex` |
| Antigravity (`antigravity`) | `agy acp` (native) | Registry `antigravity-acp` | `agy` |
| OpenCode (`opencode`) | `opencode acp` (native) | `opencode acp` (binary) | `opencode` |
| Cursor (`cursor`) | `cursor-agent acp` (only after background `--help` verification) | Config override | `cursor-agent` |
| Registry / Custom (`registry:<id>`, `custom:<slug>`) | — | Tier 3 ACP Registry install (`SyncAcpRegistry` / `InstallAgentAdapter`) or `agents.toml` / `UpsertCustomAgent` | custom `acp` / `terminal` command |
| Standalone Terminal (`terminal`) | — | — | `$SHELL` / `%COMSPEC%` (or explicit `custom_command`, `AGENT_TRANSPORT_TERMINAL`) |

- **Client capabilities soramuxd implements** (always scoped to the session, §6.5):
  - `fs/read_text_file`, `fs/write_text_file` → confined to `Session.working_dir`; writes are visible in the Diff view.
  - `terminal/create|output|wait_for_exit|kill|release` → `AcpTerminalActor` executing via `RuntimeDriver::exec_helper` in the same container/host sandbox.
  - `session/request_permission` → an `AskRequest{kind: ASK_KIND_PERMISSION, options}` in the Needs Attention inbox; `ResolveAsk(selected_option_id)` answers the ACP request. A per-project policy may auto-answer (e.g. allow reads; allow everything inside an OCI container).
  - `elicitation/create` → `AskRequest{kind: ASK_KIND_ELICITATION}`.
- **Transcript**: every `session/update` (message/thought chunks, tool calls, plans, modes, usage, …) is relayed **verbatim** as `AcpUpdate.update_json` — soramux does not re-model the ACP schema; clients render it with the official ACP SDK types (`@agentclientprotocol/sdk` in TS). Chunks are coalesced (≈50 ms window) before persistence; `GetTranscript` pages the stored transcript, `WatchEvents` streams live `acp_update` / `turn_ended` events.
- **Controls**: `SendPrompt` → `session/prompt` (text + `resource_link` blocks or verbatim `content_json`), `CancelPrompt` → `session/cancel`, `SetSessionMode` → `session/set_mode`, `SetSessionModel` → `session/set_config_option` (`Model` and `ThoughtLevel` categories). Session status is derived from protocol state (`RUNNING` while a prompt turn is in flight, `IDLE` between turns, `WAITING_ASK` while a permission/elicitation is pending) — never from terminal screen-scraping.
- **Model selection** (dynamic agent capability discovery, ADR 0009 — full design in `docs/architecture/agent-capability-discovery.md`):
  - Model/effort catalogs are **discovered asynchronously per account profile**, not served from hard-coded tables: `ClusterService.GetProfileCapabilities{provider, profile_id}` reads the daemon's cached `AgentCapability` (never spawning a subprocess), and `ClusterService.RefreshAgentCapabilities{provider, profile_id, force}` enqueues background probes and returns immediately with `in_flight = true`. Completion arrives as the broadcast `DaemonEvent.capability_updated`.
  - Each `AgentCapability` carries `profile_id`, `fetched_unix_ms`, `auth_required`, `error_message`, `source_kind` (`CAPABILITY_SOURCE_NONE` / `LOCAL_CACHE` / `CLI_PROBE` / `ACP_PROBE` / `ACP_LIVE`), and `in_flight`; each `ModelOption` carries its own `supported_efforts` / `default_effort`. Sources merge field-by-field (a live ACP observation of one model's efforts does not erase a CLI-discovered model catalog).
  - The pre-session composer picker queries `GetProfileCapabilities` keyed by `(cluster, provider_id, profile)` and derives effort options from the selected model's `supported_efforts` (falling back to the agent-level `efforts` list only when no model is chosen). It keeps "Agent default" (`model_id = ""`), shows a refresh button with a spinner while `in_flight`, and an inline login hint when `auth_required`. A client-validated "Custom model ID…" input is shown **only for the UI-local custom command / legacy PTY path**.
  - The live in-session picker (`SessionModelPicker`) never reads the provider-wide cache: it parses the running session's own `session.acp_init_json.configOptions` (`model` + `thought_level` categories) so switching reflects exactly what that ACP session negotiated.
  - `ClusterService.ListAgentCapabilities` remains the legacy detection/availability surface: one row per catalog entry (built-ins plus each `registry:*` / `custom:*` entry), with no profile filtering; it is not one row per `AgentProvider`.
- **Usage & quota**: ACP `usage_update` notifications feed `UsageScannerActor` in addition to log scanning.

**Northbound — soramux as an ACP agent (`soramux acp`)**
- A stdio ACP agent bridge in `soramux-cli` that lets any ACP editor (Zed, JetBrains, Neovim, …) create/attach soramux-managed sessions — gaining worktree isolation, account switching, containers and multi-cluster placement — by translating ACP calls to `SessionService`/`CoordinationService` RPCs over the local socket. Phase 2.

**Operator Terminal mode & legacy PTY opt-in**: standalone `AGENT_TRANSPORT_TERMINAL` sessions (optional `profile_id`, no minted `SORAMUX_SESSION_TOKEN`, `SendPrompt`/`SwitchSessionAccount` rejected, exit → `STOPPED`) and per-session on-demand operator shells (`OperatorTerminalActor`, `PTY_KIND_TERMINAL`) provide interactive workspace/sandbox shell access without conflating it with agent orchestration (ADR 0010 §5). Explicit `AGENT_TRANSPORT_PTY` remains as a deprecated raw-TUI escape hatch (with `/ws/pty` `PTY_KIND_AGENT` and injected `soramux` CLI/MCP).

### 2.6 Explicit Multi-Mode Agent Tool Integration (ADR 0015)
Full design: `docs/architecture/agent-tool-integration.md`; decision record: `docs/adr/0015-agent-tool-integration-modes.md`.

How an agent receives soramux tooling is an explicit, inspectable, per-profile/session choice instead of unconditional MCP injection. Two orthogonal channels — **execution** (lean Core MCP, Deferred/Full MCP, `soramux` CLI on `PATH`) and **guidance** (managed Agent Skills `SKILL.md`, native ACP `SystemPrompt`, compact first-turn primer) — combine into five modes plus automatic resolution:

- `ToolIntegrationMode` (`common.proto`): `UNSPECIFIED` (`auto`, precedence chain) · `HYBRID` (Core MCP + profile skills + primer; recommended for Claude Code, Antigravity, OpenCode) · `MCP` (MCP only; recommended for Codex with `McpSurface::DEFERRED` and registry/custom ACP with `ALL`) · `SKILL_CLI` (managed skills + CLI) · `PROMPT_CLI` (CLI cheat-sheet primer + CLI; recommended for Cursor and legacy PTY) · `DISABLED` (verbatim prompt, no MCP/skills/CLI/token; always for standalone Terminal).
- `McpSurface` (`common.proto`): `UNSPECIFIED` (auto) · `CORE` (6 full / 3 worker eager tools) · `DEFERRED` (Core + `soramux_tool_search` / `soramux_tool_call`) · `ALL` (all allowed tools).
- Precedence: `CreateSessionRequest.tool_integration_mode` → `AccountProfile.tool_integration_mode`/`mcp_surface` → `agents.toml` provider/custom override → `[integration].default_mode`/`mcp_surface` → built-in provider recommendation. Transport/runtime infeasibility degrades explicitly with `integration_warnings` on the `Session` (never silently): WSL/OCI without a reachable `soramux` binary, PTY without `mcpServers`, host-home overlap refusing profile skill writes, Codex sandbox advisories. Delegated children resolve the **target** provider/profile (never the parent's provider-specific mode) and cannot stay `DISABLED`.
- Profile-level skills are copied into the profile's isolated skill directory (`soramux-orchestration`, `soramux-tasks`, `soramux-worktree`, atomic write + `.soramux-managed.json` ownership marker), merge-directory projected per provider (Claude/Codex `skills`, Antigravity `config/skills`, OpenCode `opencode/skills`, custom `skill_dir`), and **never auto-written when the profile overlaps the host provider home**. Host-scope installs (`scope = HOST`) write marker-owned skills under the account's host home (for built-ins, `$HOME` + `default_provider_home_rel_path` + `host_skill_subdir`, e.g. `~/.codex/skills`; custom providers have no host skill directory). Codex also scans `$HOME/.agents/skills`, which `CODEX_HOME` does not relocate, so that path stays manual. Host-scope MCP config editing is out of scope for v1.
- Managed agent environment (all non-Terminal sessions) sets `SORAMUX_MANAGED_AGENT=1` (non-secret); active plans add `SORAMUX_OUTPUT=json`, `SORAMUX_MCP_TIER` (`full` top-level / `worker` delegated), `SORAMUX_MCP_SURFACE` (`all`/`core`/`deferred`), `SORAMUX_CALLER_DEPTH` (`0..=2`), and optional `SORAMUX_MCP_BLOCK_TIMEOUT_SECS` (default 45 s; numeric values are clamped to 1–45, non-numeric values are rejected). `DISABLED` keeps only the marker and strips all other `SORAMUX_*` vars plus `<data_dir>/bin` from `PATH`. A managed agent (`SORAMUX_MANAGED_AGENT=1` or `SORAMUX_SESSION_ID` set) without a non-empty `SORAMUX_SESSION_TOKEN` fails closed with `unauthenticated` (exit code 3); on `RUNTIME_KIND_HOST` this is not an OS sandbox — untrusted work needs containers.
- Operator tooling: `AccountService.GetProviderIntegration` / `ApplyProviderIntegration` (`IntegrationAction` = `INSTALL_RECOMMENDED` / `APPLY_MODE` / `UNINSTALL`, `IntegrationScope` = `PROFILE` / `HOST`, `dry_run` previews `planned_actions`) plus `soramux integrate status|install|uninstall|doctor` (operator-only; denied to scoped agent tokens). `soramux integrate doctor` exits **7** when blocking/corrective findings exist and 0 with only advisory warnings. The Settings → Agent Providers **Tool Integration** card renders the recommended mode, mode/surface selectors, artifact health, warnings, and install/clean actions (ADR 0015 §8.2).
- Native ACP v1 `SystemPrompt` (`sessionCapabilities.systemPrompt`, applied as `Append` on `session/new` **and** `session/load`, never in probe-only sessions) delivers guidance without mutating the user prompt; otherwise `SessionActor` prepends the mode-aware primer exactly once on turn 1 (`sessions.primer_delivered`). Empty-`initial_prompt` sessions get the primer on the first `SendPrompt`.

---

## 3. Native Project & Git Worktree Management (`.worktree/` Standard)

Uncontrolled worktrees scattered across `/tmp` or sibling folders waste tens of gigabytes (especially Rust `target/` directories) and break container volume mounts.

### 3.1 Standardized Directory Convention
1. Every managed project registers its canonical root `<repo_root>`. Plain (non-git) folders are valid projects: sessions run in the folder itself and `Project.is_git_repo` (computed on read) is `false`. Only git repositories can host session worktrees; `CreateSession` with `create_worktree = true` on a plain folder fails with `FAILED_PRECONDITION`.
2. All `soramux`-created worktrees live strictly at:
   `<repo_root>/.worktree/<session-slug>/`
3. On first initialization of a git project (at registration, or before its first worktree if the folder was `git init`-ed later), `WorktreeManagerActor` automatically appends `.worktree/` to `<repo_root>/.git/info/exclude` (never dirtying the repo's tracked `.gitignore`).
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
- **RPC & Transport**: [`connectrpc/connect-rust`](https://github.com/connectrpc/connect-rust/blob/main/README.md) (`0.9.x`, `buffa`), `axum = "0.8.9"`, `tower`, `hyper-util = "0.1.21"`, `hyper-rustls = "0.27.10"` (`default-features = false`, `aws-lc-rs` + `webpki-tokio`) + `webpki-roots = "1.0.12"` (daemon ACP Registry WebPKI HTTPS client via the shared `webpki_crypto_provider()` with `X25519MLKEM768` preferred and classical fallback; ADR 0013), `tokio = "1.49+"`, `windows = "0.62"` (Windows SDDL Named Pipes).
- **Actors, Storage & Runtimes**: `ractor = "0.16.5+"`, `sqlx` (SQLite WAL), `redb`, `bollard` (Podman/Docker), `agent-client-protocol = "5.6.1+"` ([`rust-sdk`](https://github.com/agentclientprotocol/rust-sdk), ACP protocol v1 — the primary agent channel), `rmcp` (stdio MCP server for `soramux mcp`), `pty-process` + `conpty` (or `portable-pty-psmux` / `portable-pty = "0.8"`), `toml = "1.2.3"` (read-only daemon `agents.toml`), `tar` / `flate2` / `zip` (`default-features = false`, `deflate` only — safe Tier 3 archive extraction in `soramux-runtime`), `jiff`, `ahash`/`foldhash`, `mimalloc = "0.1.52"`, `thiserror = "2"`, `clap = "4"`, `tracing = "0.1"`.
- **Pure WebUI (`packages/web-ui`)**: `pnpm >= 9`, `oxlint`, `knip`, `vitest`, Vite, React 19, TypeScript, `@tanstack/react-router`, `@tanstack/react-query` v5, `@connectrpc/connect-web`, [`@connectrpc/connect-query`](https://github.com/connectrpc/connect-query-es), Tailwind CSS v4, Radix UI, `@agentclientprotocol/sdk` (types for rendering verbatim ACP transcript updates), `xterm.js` for standalone Terminal sessions and operator shells (or evaluate `libghostty`/WebGPU in future), `react-hook-form` + `zod`.
- **Future Native Clients (Framework-Agnostic)**: Core SDK (`soramux-sdk`), Protobuf contracts, and W3C DTCG 2025.10 tokens (`packages/tokens/tokens.json`) are strictly decoupled from any specific UI toolkit—allowing future desktop/mobile clients to adopt whichever native framework is strongest (`gpui-kit`, `nsh`, `Tauri 2`, `SwiftUI`/`Kotlin`, `Flutter`, `Expo`, etc.) without backend changes.

### 4.2 Explicit Prohibited List
1. **NO `portable-pty = "0.9"`** (headless Windows ConPTY DSR hang).
2. **NO `gxhash` + `+aes` rustflags** (drops non-AES ARM devices).
3. **NO `mimalloc3` (`v3.2`)** (>4 GiB upstream memory bug).
4. **NO `openapi-typescript`, `openapi-fetch`, `openapi-react-query`, or `rspc`** (unmaintained/paused).
5. **NO `chrono`** (use `jiff` uniformly).
6. **NO unstable nightly language features (`gen_blocks`, `ergonomic_rc`)** in workspace crates.
7. **NO 1-second JSON WebSocket polling** (causes `clash-nyanpasu#5819`-style heap fragmentation).
8. **NO hand-rolled ACP JSON-RPC or forked ACP schema types** — use the official `agent-client-protocol` crate / `@agentclientprotocol/sdk`; relay ACP payloads verbatim instead of re-modelling them in protobuf.
9. **NO PTY screen-scraping to infer agent state** when the agent is driven over ACP.

---

## 5. Canonical Protobuf Contract (`proto/soramux/v1/`)

The `.proto` files under [`proto/soramux/v1/`](../proto/soramux/v1/) are the **single source of truth** (they superseded the snippets embedded in earlier revisions of this spec). Every change goes through `buf lint`, `buf format`, `buf breaking` and regenerated, committed code (`pnpm proto:gen`, ADR 0005); contract changes after the first tagged release require an ADR.

All RPCs accept the `x-cluster-id` HTTP header (default `"local"`) for `ClusterRouterLayer` routing. All entity IDs are UUIDv7 strings; timestamps are `*_unix_ms` (int64).

| File | Contents |
| :--- | :--- |
| `common.proto` | `Empty`, `ClusterRef`, `AgentProvider`, `AgentTransport` (`ACP` / deprecated `PTY` / `TERMINAL` — standalone operator shell; `UNSPECIFIED` resolves to catalog `default_transport`), `ResolutionSource` (ADR 0010), `RuntimeKind`, `SessionStatus` (incl. `IDLE`), `RuntimeMode` (ADR 0011 permission policy), `ToolIntegrationMode` / `McpSurface` (ADR 0015 explicit tool integration) |
| `acp.proto` | `AcpUpdate` (verbatim ACP `session/update` JSON + per-session index), `PromptTurnEnded` / `PromptStopReason` |
| `cluster.proto` | `ClusterService`: `GetClusterInfo` (incl. catalog-driven `detected_agents` + resolution metadata), `ListAgentCapabilities` (one row per catalog entry, fields 19–25), `GetProfileCapabilities` / `RefreshAgentCapabilities` (profile- and `provider_id`-scoped async capability discovery, ADR 0009/0010), `ListPeers`, `RegisterPeer`, `RemovePeer`, `Ping`, plus ADR 0010 operator-only management RPCs (`SyncAcpRegistry`, `ListAcpRegistry`, `InstallAgentAdapter`, `UpsertCustomAgent`, `RemoveCustomAgent`, `ReloadAgentConfig`); `CapabilitySource`, `ModelOption.supported_efforts` / `default_effort`, `AdapterInstallState` / `AdapterInstallEvent` |
| `account.proto` | `AccountService`: profiles (incl. `short_badge`, `tool_integration_mode` / `mcp_surface` preferences), `UpdateAccountProfile`, `GetQuotaSnapshots`, `RefreshQuota` / `RefreshAllQuotas` (real provider probes; 60 s manual floor + 429 backoff, 5/10 min passive TTL, `next_allowed_probe_unix_ms`; ADR 0011), `GetUsageSummary`, plus ADR 0015 operator-only `GetProviderIntegration` / `ApplyProviderIntegration` with `IntegrationScope`, `IntegrationAction`, `IntegrationArtifactKind`, `IntegrationArtifactState`, `IntegrationArtifactStatus`, and `ProviderIntegrationStatus` (recommended/configured/effective mode+surface, supported modes, artifact health, `host_overlap`, warnings, dry-run `planned_actions`) |
| `session.proto` | `SessionService`: `CreateSession` (`provider_id`, `transport`, `mode_id`, `model_id`, `reasoning_effort`, `tool_integration_mode`; empty `project_id` uses `<data_dir>/scratch/<session_id>`), `ListSessions` (`include_archived`), `GetSession`, `StopSession`, `RenameSession`, `ArchiveSession`, `DeleteSession` (hard delete; stops a live session first), `SendPrompt`, `SwitchSessionAccount`, `CancelPrompt`, `SetSessionMode`, `SetSessionModel`, `SetSessionRuntimeMode`, `GetTranscript`, `WatchEvents` (server stream of `DaemonEvent`, incl. `acp_update` / `turn_ended` / `capability_updated` / `adapter_install_updated` / `delegated_task_updated`); `Session.provider_id`, `Session.runtime_mode` (ADR 0011), `Session.tool_integration_mode` / `effective_tool_integration_mode` / `integration_warnings` (ADR 0015) |
| `coordination.proto` | `CoordinationService`: `AskHuman` / `ResolveAsk` / `ListPendingAsks` (`AskKind` = question / ACP permission / ACP elicitation, `AskOption`), `SendMessage`, `ListMessages`, `DelegateTask` (incl. `provider_id`; ADR 0011 model/effort/role/isolation/mode/runtime_mode/idempotency, persisted `DelegatedTask` + reactive parent wakeup), `ReportTaskStatus`, `GetOrchestratorCapabilities`, `GetTaskStatus` / `CancelTask` / `ListSubagents`, top-level `LaunchSession` / `ListManagedSessions` / `ReadSession` / `SendToSession` / `CancelManagedSession` |
| `workspace.proto` | `WorkspaceService`: idempotent `RegisterProject`, `ListProjects` (`last_used_unix_ms`, `cluster_display_name`), `AnalyzeWorktrees`, `PruneWorktrees`, `LockWorktree` / `UnlockWorktree`, read-only `ListDirectory` / `ReadFile`, `GetGitDiff`, `GetGitStatus`, `GetPrStatus`, operator-only root-confined `BrowseHostDirectory` |
| `pty.proto` | Binary WebSocket frames on `GET /ws/pty?session_id=<id>&cluster_id=<id>` (`WsClientFrame` / `WsServerFrame`, `AuthHandshake.kind` / `PtyKind`: `PTY_KIND_AGENT` for `AGENT_TRANSPORT_PTY`, operator-only `PTY_KIND_TERMINAL` for standalone Terminal sessions and on-demand operator shells on ACP/PTY sessions, ADR 0010) |

Semantics (cursor replay, PTY framing, error codes) live in `docs/protocols/connectrpc-and-pty.md`; the ACP mapping lives in `docs/protocols/acp-integration.md`.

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
   - **Antigravity (`agy`)**: per-profile `--gemini-dir <profile_dir>/.gemini` (or `<profile_dir>` itself when it is already a `.gemini` directory, e.g. an imported host profile) and `--app-data-dir antigravity-cli` (flags, not env vars; `agy` rejects an absolute `--app-data-dir`, it is relative to `--gemini-dir`). The login lives in the OS keyring, so auth is probed via the CLI (`agy usage --json`), not by reading files; login via `agy acp --login`. Never pass `--dangerously-skip-permissions` outside an explicit container policy.
   - **Container Mode (`OciDriver`)**: Eliminates host credential leakage entirely by bind-mounting `<profile_dir>` directly into the container's standard config path.
5. **ACP Client Capability Sandboxing**:
   - `fs/*` paths are canonicalized and MUST resolve inside `Session.working_dir` (symlink escapes rejected); writes outside → JSON-RPC error, never silently redirected.
   - `terminal/*` commands run only through the session's `RuntimeDriver` (same container / sanitized host env), never in the daemon's own environment.
   - `session/request_permission` is never auto-approved unless an explicit project policy says so; the default is to surface an Ask.
6. **Host Directory Browsing Confinement (`WorkspaceService.BrowseHostDirectory`, ADR 0008)**:
   - Operator-only (denied to scoped agent tokens), read-only, directories-only (never returns files or file contents), confined to configurable `--browse-root` / `SORAMUXD_BROWSE_ROOTS` (default: user home directory), rejecting `..` traversals, escaping symlinks, and outside paths with `permission_denied`.
7. **Operator Terminal Authorization & Threat Caveat (ADR 0010 §5.3)**:
   - `PTY_KIND_TERMINAL` (standalone Terminal sessions and on-demand operator shells) is **operator-only**: scoped `SORAMUX_SESSION_TOKEN` callers are rejected (`auth_ack{ok=false}`, close `1008`) both on explicit `PTY_KIND_TERMINAL` and after `PTY_KIND_UNSPECIFIED` resolution. Terminal shells never receive `SORAMUX_SESSION_TOKEN`, skip user rc files by default when profile-bound (`[terminal] source_rc_files = false`), and never write to `redb` `pty_scrollback`.
   - **Threat-model caveat**: Rejecting `SORAMUX_SESSION_TOKEN` on `PTY_KIND_TERMINAL` is defense-in-depth. On `HostDriver` (where an agent runs under the same OS UID) or in containers exposing a non-restricted socket, a compromised agent could connect directly to the local UDS with an empty bearer token and pass `SO_PEERCRED` as an operator. Full OS-level isolation between agent and operator shell requires container/UID separation (`OciDriver` with the restricted per-session proxy socket).
8. **Federation mTLS & Post-Quantum Key Exchange (ADR 0013)**:
   - Peer federation is opt-in (`--peer-listen`) and remains TLS 1.3-only with Ed25519 certificate
     pinning and signed `x-soramux-peer-*` headers. The `aws-lc-rs` provider prefers hybrid
     post-quantum `X25519MLKEM768` with an `X25519` fallback (`--peer-pq-policy preferred`,
     default); `--peer-pq-policy required` / `SORAMUXD_PEER_PQ_POLICY=required` rejects
     classical-only peers. Public WebPKI HTTPS clients also prefer `X25519MLKEM768` ahead of
     classical `X25519` / `SECP256R1` / `SECP384R1`, all of which are always retained.

---

## 7. Unified Design Tokens & UI-Agnostic Client Architecture

- **Design Tokens (`packages/tokens/tokens.json`)**: Canonical [**W3C DTCG 2025.10**](https://www.designtokens.org/tr/2025.10/format/) JSON defining semantic surface, text, status (`running`, `waitingAsk`, `rateLimited`), spacing, and radius tokens.
  - Emits `dist/theme.css` (Tailwind v4 `@theme` for Pure WebUI and future RN/Uniwind) AND `dist/tokens-flat.json` (normalized semantic JSON consumable by any future native desktop/mobile toolkit without locking into GPUI or Expo).
- **Logic Consistency**:
  - `soramuxd` is the sole state machine.
  - WebUI uses generated `@connectrpc/connect-query` hooks (keyed by `[clusterId, ...]`) patched live by a single `EventStreamManager` running `for await (const ev of sessionClient.watchEvents({ afterSeq }))` with jittered exponential backoff.
  - Any future native client consumes either `soramux-sdk` (Rust) or `proto-ts` (TS) against the exact same `WatchEvents` stream and RPCs.
  - ACP transcript items are rendered from `AcpUpdate.update_json` using the official ACP SDK types, so every client shows tool calls, plans and diffs identically.

---

## 8. Phased Implementation Plan & Agent Verification Gates

### Phase 1: Workspace, `ractor` Daemon, Zero-Port IPC, Worktrees & CLI/MCP
- Initialize `soramux` repo with `AGENTS.md`, `CLAUDE.md -> AGENTS.md`, `docs/standards/`, `Cargo.toml` (`edition = "2024"`, Rust `1.100.1+`, `AGPL-3.0-or-later`), `buf.yaml`, `buf.gen.yaml`, and all 7 `.proto` files.
- Implement `soramux-storage` (SQLite WAL via `sqlx` + `redb` hot `events`/`pty_scrollback`/`quota_cache`).
- Implement `soramux-transport` (UDS `0600`/`SO_PEERCRED` + Windows Named Pipe SDDL).
- Implement `soramux-daemon` (`ractor` supervision tree, `connectrpc::Router` on `axum 0.8`, `HostDriver`, **ACP client (`AcpClientActor`, fs/terminal/permission capabilities)**, operator Terminal mode (`AGENT_TRANSPORT_TERMINAL`, `OperatorTerminalActor`, `PTY_KIND_TERMINAL`) + deprecated explicit `AGENT_TRANSPORT_PTY` opt-in over `/ws/pty`, `<repo>/.worktree/` manager + `.git/info/exclude`, multi-account env isolation) and `soramux-cli` (`soramux ask/msg/task/delegate/worktree/mcp`, the ADR 0015 `soramux integrate status|install|uninstall|doctor` operator surface, `--input-json` / `SORAMUX_OUTPUT=json`, tiered/deferred `soramux mcp`, plus the operator `soramux agents …` / `soramux session create|attach` surfaces and `--provider-id` on session create/delegate).
- **Verification Gates**: `buf lint`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo xtask ledger`, zero open TCP ports in default mode, E2E `soramux ask` → `ResolveAsk` test, **ACP E2E against a mock ACP agent (prompt → streamed `AcpUpdate`s → `session/request_permission` → Ask → `ResolveAsk` → agent receives the selected option; fs writes outside the worktree rejected)**, multi-account isolation test, and `.worktree/` auto-exclude test.

### Phase 2: Pure WebUI, Hardened `--web` Bridge, Podman/Docker Driver & Quota Engine
- Implement `--web` loopback bridge with Host/Origin/Token negative security tests.
- Implement `OciDriver` via `bollard` (rootless Podman/Docker) with scoped per-session socket mount, `<repo>/.worktree/<slug>:/workspace`, isolated account volume, and shared `sccache`/`PNPM_STORE_DIR` cache.
- Implement the northbound `soramux acp` agent bridge (ACP editors drive soramux sessions).
- Build `packages/tokens` and minimalist `packages/web-ui` (Vite + TanStack Router/Query + `@connectrpc/connect-query` + Tailwind v4 + `@agentclientprotocol/sdk` + `xterm.js`): Sessions, Ask Inbox (incl. ACP permission options), ACP Transcript, Terminal (standalone Terminal sessions, per-session operator shell, and legacy explicit PTY opt-in), Read-Only File/Diff viewer, Quota/Token dashboard (with 5-min backoff cache against HTTP 429), and the Settings → Agent Providers **Tool Integration** card (mode/surface, artifact health, host-scope dry-run preview; ADR 0015 §8.2).
- **Verification Gates**: Negative security tests (`Host: evil.com` → 403, cross-origin WS → 403, missing token → 401), `pnpm typecheck && oxlint && knip && vitest`, Playwright E2E session/PTY/Ask flow, and rootless Podman container-agent E2E test.

### Phase 3: Multi-Cluster Federation & Platform-Native Sandboxes
- Implement `ClusterRouterLayer` (`x-cluster-id` ConnectRPC & `/ws/pty` transparent gateway forwarding over TLS 1.3 mTLS with `X25519MLKEM768` preferred / Tailscale, ADR 0013) + `soramux cluster pair` (Ed25519).
- Implement `AppleContainerDriver` (macOS 26+) and `WslDriver` (Windows) behind `RuntimeDriver`, plus `WorkspaceService.GetPrStatus` (`gh` CLI) and Agent `soramux worktree analyze` / `prune`.
- **Verification Gates**: Two-daemon federation E2E test (Cluster A delegates task to Cluster B, proxies Cluster B's `/ws/pty`, receives `TaskReport` in Cluster A).

### Phase 4: First-Class Native Desktop & Mobile Clients (Framework-Agnostic)
- Select the strongest native desktop and mobile frameworks available at Phase 4 kickoff and bind them directly to `soramux-sdk` / `proto-ts`, `packages/tokens`, and zero-port UDS/Named Pipe (desktop) or Tailscale HTTPS (mobile).
- Reserve `KubeDriver` (`kube-rs`) for optional cloud cluster federation.
