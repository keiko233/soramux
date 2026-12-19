# ADR 0006: ACP-Native Agent Integration

> Status: Accepted · Date: 2026-12-01 · Supersedes: the "optional `AcpBridgeActor`" design in SPEC rev. 2026-11-30 · Amended by: [0010](./0010-acp-provider-resolution-and-terminal-mode.md), [0022](./0022-direct-cli-protocol-adapters.md)

## Context

soramux orchestrates many coding agents (Claude Code, Codex, Antigravity, OpenCode, …). The original
spec drove every agent as an interactive TUI inside a PTY and treated the
[Agent Client Protocol](https://agentclientprotocol.com/) (ACP) as an optional side channel.

Since then ACP has become the industry standard between agents and their clients:

- Antigravity (`agy acp`, Google's successor to Gemini CLI) and OpenCode (`opencode acp`) speak it natively; Claude Code and Codex
  ship official adapters (`@agentclientprotocol/claude-agent-acp`, `@agentclientprotocol/codex-acp`);
  dozens more agents are listed in the ACP registry.
- Editors (Zed, JetBrains, Neovim, …) are ACP clients.
- The official Rust SDK (`agent-client-protocol` 5.6.x, stable protocol v1, v2 in Preview) and TS SDK
  (`@agentclientprotocol/sdk`) are maintained by the protocol authors.

Driving agents through a PTY forces soramux to infer state from terminal output (fragile,
provider-specific), cannot surface permission requests as structured data, and offers no typed
transcript for the Web UI or native clients.

## Decision

1. **ACP is the primary agent channel.** `soramuxd` is an ACP client. Every session resolves an
   `AgentTransport` at creation: `ACP` whenever the provider has an ACP entrypoint, otherwise `PTY`.
   The transport never changes during a session.
2. **Use the official SDKs only.** `agent-client-protocol` (Rust) in `soramux-runtime`,
   `@agentclientprotocol/sdk` (TS types) in `packages/web-ui`. No hand-rolled JSON-RPC.
3. **Relay, don't re-model.** ACP `session/update` payloads travel verbatim inside
   `soramux.v1.AcpUpdate.update_json`. soramux protobufs only model what soramux itself owns
   (sessions, asks, routing, accounts); the transcript schema stays ACP's. This keeps soramux
   forward-compatible with new ACP update kinds without proto changes.
4. **Human-in-the-loop unification.** ACP `session/request_permission` and `elicitation/create`
   become `AskRequest`s (`AskKind::PERMISSION` / `ELICITATION`, with `AskOption`s mirroring ACP
   `PermissionOptionKind`) in the same Needs Attention inbox used by `soramux ask`.
5. **soramuxd implements ACP client capabilities with sandboxing**: `fs/*` confined to the session
   worktree; `terminal/*` executed via the session's `RuntimeDriver` (same container / env isolation).
6. **Coordination tools are injected through ACP.** `session/new` passes the `soramux mcp` stdio
   server in `mcpServers`, so ACP agents get `ask_human`, `send_message`, `delegate_task`,
   `report_task_status` and worktree tools natively — prompt injection becomes a supplement.
7. **Northbound ACP.** `soramux acp` (Phase 2) makes soramux itself an ACP agent so ACP editors can
   drive soramux-managed sessions (worktrees, account isolation, containers, multi-cluster).
8. **Protocol versions.** Negotiate ACP v1 now; v2 support is added behind a cargo feature once it
   leaves Preview, without changing the soramux contract (the version is carried in
   `AcpUpdate.acp_protocol_version`).

## Contract changes (proto, pre-release so no compatibility break)

- `common.proto`: `AgentTransport`; `SessionStatus.SESSION_STATUS_IDLE`.
- `acp.proto` (new): `AcpUpdate`, `PromptTurnEnded`, `PromptStopReason`.
- `session.proto`: `Session.{transport, acp_session_id, current_mode_id, acp_init_json}`,
  `CreateSessionRequest.{transport, mode_id}`, `SendPromptRequest.{resource_paths, content_json}`,
  RPCs `CancelPrompt`, `SetSessionMode`, `GetTranscript`; `DaemonEvent.{acp_update, turn_ended}`.
- `coordination.proto`: `AskKind`, `PermissionOptionKind`, `AskOption`;
  `AskRequest.{kind, options, acp_tool_call_json, acp_schema_json}`,
  `ResolveAskRequest/AskResolution.{selected_option_id, cancelled}`.
- `cluster.proto`: `DetectedAgent`, `ClusterInfoResponse.detected_agents`.

## Alternatives considered

- **PTY-first with optional ACP side channel** (previous design): rejected — duplicate state
  machines, screen-scraping, no structured permissions.
- **Mirror the full ACP schema in protobuf**: rejected — large surface that drifts with every ACP
  release and duplicates the official SDK types.
- **Expose raw ACP JSON-RPC to the Web UI over WebSocket**: rejected — bypasses soramux's
  multi-cluster routing, auth scoping, persistence and cursor-resumable `WatchEvents`.
- **ACP-only (drop PTY)**: rejected for now — some agents/custom tools have no ACP entrypoint.

## Consequences

- Phase 1 must ship the ACP client (with a mock ACP agent E2E test) alongside the PTY fallback.
- The Web UI's main session view becomes an ACP transcript renderer; xterm.js is only for PTY sessions.
- Provider detection must check ACP entrypoints (adapters are npm packages that may be missing).
- Adapter quirks (auth flows, `loadSession` support, mode ids) vary per agent and are handled in the
  provider registry, not in the contract.
