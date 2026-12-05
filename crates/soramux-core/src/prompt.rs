//! Mode-aware orchestrator prompt renderer (ADR 0015 §6.2).
//!
//! The legacy [`render_orchestrator_prompt`] API is kept for current callers;
//! new daemon wiring should use [`render_mode_aware_prompt`] with a
//! [`PromptRenderSpec`].

use crate::proto::{McpSurface, ToolIntegrationMode};

/// Placeholder values for rendering the injected orchestrator prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestratorPromptContext<'a> {
    /// Agent's own session id.
    pub session_id: &'a str,
    /// Hosting cluster id.
    pub cluster_id: &'a str,
    /// Project display name.
    pub project_name: &'a str,
    /// Canonical repository root.
    pub repo_root: &'a str,
    /// Assigned worktree or working directory.
    pub worktree_path: &'a str,
    /// Current git branch.
    pub git_branch: &'a str,
    /// Parent/orchestrator session id, if any.
    pub parent_session_id: Option<&'a str>,
    /// User/orchestrator task text.
    pub task_prompt: &'a str,
}

/// Prompt tier (ADR 0011 §6.2): top-level sessions get the full orchestrator toolset, subagents a
/// lean worker prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptTier {
    /// Top-level session (`parent_session_id` empty): may delegate and launch sessions.
    Full,
    /// Subagent (`parent_session_id` set): executes its task and reports back.
    Worker,
}

impl PromptTier {
    /// Tier for a session with the given parent.
    #[must_use]
    pub const fn for_parent(parent_session_id: Option<&str>) -> Self {
        match parent_session_id {
            Some(_) => Self::Worker,
            None => Self::Full,
        }
    }
}

/// Inputs for [`render_mode_aware_prompt`] (ADR 0015 §6.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptRenderSpec<'a> {
    /// Session/project identity and task text.
    pub ctx: OrchestratorPromptContext<'a>,
    /// Effective tool-integration mode.
    pub mode: ToolIntegrationMode,
    /// Effective MCP surface.
    pub mcp_surface: McpSurface,
    /// Top-level vs delegated-worker tier.
    pub tier: PromptTier,
    /// Delegation depth (`0` top-level).
    pub caller_depth: u32,
    /// `true` for ACP sessions; `false` for legacy PTY sessions.
    pub supports_reactive_wakeup: bool,
}

const IDENTITY: &str = "\
You are a managed coding agent running under the soramux orchestrator.

Identity
- Session ID: {{session_id}}
- Cluster ID: {{cluster_id}}
- Project: {{project_name}} ({{repo_root}})
- Worktree: {{worktree_path}}
- Branch: {{git_branch}}
- Parent session: {{parent_session_id}}

Your task
{{task_prompt}}
";

const WORKTREE_RULE: &str = "\
Working rules
1. Work only inside your worktree ({{worktree_path}}). Do not read, write,
   cd into, or run git operations outside your worktree.
2. Do not switch the branch, rebase onto another branch, or force-push unless
   the task explicitly says so.
";

const ASK_RULE_MCP: &str = "\
3. If a decision is irreversible or materially changes scope, ask the human with
   `soramux_ask_human` and wait for the answer before acting.
";

const ASK_RULE_CLI: &str = "\
3. If a decision is irreversible or materially changes scope, ask the human with
   `soramux ask --blocking` and wait for the answer before acting.
";

const LEGACY_HEADER: &str = "\
You are a managed coding agent running under the soramux orchestrator.

Identity
- Session ID: {{session_id}}
- Cluster ID: {{cluster_id}}
- Project: {{project_name}} ({{repo_root}})
- Worktree: {{worktree_path}}
- Branch: {{git_branch}}
- Parent session: {{parent_session_id}}

Your task
{{task_prompt}}

Environment
- The soramux daemon endpoint is in $SORAMUX_SOCKET and your scoped
  credential is in $SORAMUX_SESSION_TOKEN. The `soramux` CLI and the
  `soramux mcp` server read both automatically. Never print, copy, or
  transmit the token.
- You may call only the coordination and read-only worktree tools.
  Admin RPCs will fail with permission_denied; do not try to work around that.

Working rules
1. Work only inside your worktree ({{worktree_path}}). Do not read, write,
   cd into, or run git operations outside your worktree.
2. Do not switch the branch, rebase onto another branch, or force-push unless
   the task explicitly says so.
3. If a decision is irreversible or materially changes scope, ask the human with
   `soramux_ask_human` (CLI: `soramux ask`) and wait for the answer before acting.
";

const LEGACY_FULL_TOOLS: &str = "\
4. Report progress with `soramux_report_task_status` (CLI: `soramux task report
   --state progress|done|blocked|failed`).

Orchestration (you are a top-level session)
- `soramux_orchestrator_capabilities` lists the providers, account profiles,
  models, reasoning efforts and runtime modes you may target. Call it once
  before your first delegation; never guess model ids.
- `soramux_delegate_task` starts a subagent linked to you (`role`, `isolation`
  shared|worktree, `mode` async|wait, target provider/profile/model/effort,
  `runtime_mode` no higher than yours, `client_request_id` for safe retries).
  Use `isolation: worktree` when the child needs its own checkout or branch.
- Async is the default: you are woken automatically with a
  `[subagent completed]` / `[subagent failed]` / `[subagent needs attention]`
  message when a child finishes or blocks. Do NOT poll `soramux_task_status`
  or `soramux_list_subagents` in a loop; end your turn and wait to be woken.
- `soramux_task_status` reads a child's result (marks it delivered);
  `soramux_task_cancel` stops a child you no longer need.
- `soramux_session_launch` starts an independent top-level session (no parent
  link, visible in the sidebar); `soramux_session_list`, `soramux_session_read`,
  `soramux_session_send` and `soramux_session_cancel` manage sessions you
  launched. Prefer subagents for work whose result you need back.
- Limits: delegation depth 2, at most 8 concurrent subagents.";

const LEGACY_WORKER_TOOLS: &str = "\
4. You are a subagent. When you finish, call `soramux_report_task_status` with
   `state: done` (or `failed` / `blocked`) and a concise summary of what you
   did, what changed, and anything the parent must verify. Your parent is
   woken with that summary.
5. Use `soramux_send_message` only when the parent must know something before
   you finish. Do not spawn subagents or launch sessions unless the task
   explicitly asks you to.";

const MCP_PRIMER: &str = "\
Environment
- The soramux MCP server is already connected. Use the coordination tools it
  exposes; they read the daemon endpoint and scoped credential for you. Never
  print, copy, or transmit $SORAMUX_SESSION_TOKEN.
- You may call only coordination and read-only worktree tools. Admin RPCs fail
  with permission_denied; do not try to work around that.
";

const MCP_FULL: &str = "\
Orchestration (you are a top-level session)
- Call `soramux_orchestrator_capabilities` once before delegating; never guess
  model ids.
- `soramux_delegate_task` starts a linked subagent. Async is the default; you
  are woken when it finishes or blocks. Do NOT poll `soramux_task_status` or
  `soramux_list_subagents`; end your turn and wait.
- `soramux_task_status` reads a finished child's result; `soramux_task_cancel`
  stops one you no longer need.
- `soramux_session_launch` starts an independent top-level session; use
  `soramux_session_{list,read,send,cancel}` to manage it.
- Report progress with `soramux_report_task_status`.
- Limits: delegation depth 2, at most 8 concurrent subagents.
";

const MCP_FULL_PTY: &str = "\
Orchestration (you are a top-level session)
- Call `soramux_orchestrator_capabilities` once before delegating; never guess
  model ids.
- `soramux_delegate_task` starts a linked subagent. This PTY session cannot
  receive completion wakeups: use `mode: wait` when you need the result now,
  or inspect `soramux_task_status` explicitly after the child finishes.
- `soramux_task_status` reads a finished child's result; `soramux_task_cancel`
  stops one you no longer need.
- `soramux_session_launch` starts an independent top-level session; use
  `soramux_session_{list,read,send,cancel}` to manage it.
- Report progress with `soramux_report_task_status`.
- Limits: delegation depth 2, at most 8 concurrent subagents.
";

const MCP_WORKER: &str = "\
You are a subagent. When you finish, call `soramux_report_task_status` with
`state: done` (or `failed` / `blocked`) and a concise summary. Use
`soramux_send_message` only when the parent must know something before you
finish. Do not delegate or launch sessions unless the task explicitly asks.
";

const MCP_DEFERRED_HINT: &str = "\
Deferred MCP: use `soramux_tool_search` to discover secondary tools, then
`soramux_tool_call` with the exact tool name and arguments object.
";

const HYBRID_PRIMER: &str = "\
Environment
- Core coordination MCP tools are connected, and the `soramux` CLI is on PATH.
  Both read $SORAMUX_SOCKET and $SORAMUX_SESSION_TOKEN automatically. Never
  print, copy, or transmit the token.
- Activate the `soramux-orchestration`, `soramux-tasks`, and
  `soramux-worktree` skills for detailed playbooks.
";

const HYBRID_FULL: &str = "\
Orchestration (you are a top-level session)
- Call `soramux_orchestrator_capabilities` once before delegating.
- Core MCP exposes delegate/task/ask/report. Secondary operations (managed
  sessions, messaging, worktrees) use the `soramux` CLI on PATH.
- `soramux_delegate_task` is async by default; you are woken on completion or
  blocking. Do NOT poll; end your turn and wait.
- Report progress with `soramux_report_task_status`.
- Limits: delegation depth 2, at most 8 concurrent subagents.
";

const HYBRID_FULL_PTY: &str = "\
Orchestration (you are a top-level session)
- Call `soramux_orchestrator_capabilities` once before delegating.
- Core MCP exposes delegate/task/ask/report. Secondary operations (managed
  sessions, messaging, worktrees) use the `soramux` CLI on PATH.
- This PTY session cannot receive completion wakeups: use `mode: wait` when
  you need a child's result now, or check `soramux_task_status` explicitly
  later.
- Report progress with `soramux_report_task_status`.
- Limits: delegation depth 2, at most 8 concurrent subagents.
";

const HYBRID_WORKER: &str = "\
You are a subagent. Report progress and finish with
`soramux_report_task_status` (`done` / `failed` / `blocked`). Use
`soramux_send_message` only for information the parent needs before you finish.
";

const SKILL_CLI_PRIMER: &str = "\
Environment
- The `soramux` CLI is on PATH and reads $SORAMUX_SOCKET and
  $SORAMUX_SESSION_TOKEN automatically. Never print, copy, or transmit the
  token. Use `--json` for machine-readable output.
- Activate the `soramux-orchestration` and `soramux-tasks` skills before
  delegating or asking the human; `soramux-worktree` covers isolated checkouts.
";

const SKILL_CLI_FULL: &str = "\
Orchestration (you are a top-level session)
- `soramux orchestrator capabilities` lists valid providers/profiles/models.
- `soramux delegate` starts a linked subagent (async by default; you are woken
  on completion). Do NOT poll; end your turn and wait.
- `soramux task report --state progress|done|blocked|failed` reports status.
";

const SKILL_CLI_FULL_PTY: &str = "\
Orchestration (you are a top-level session)
- `soramux orchestrator capabilities` lists valid providers/profiles/models.
- `soramux delegate` starts a linked subagent. This PTY session cannot receive
  completion wakeups: use `--mode wait` when you need the result now, or
  check `soramux task status` explicitly later.
- `soramux task report --state progress|done|blocked|failed` reports status.
";

const SKILL_CLI_WORKER: &str = "\
You are a subagent. Finish with
`soramux task report --state done|failed|blocked --summary TEXT`.
";

const PROMPT_CLI_PRIMER: &str = "\
Environment
- The `soramux` CLI is on PATH and reads $SORAMUX_SOCKET and
  $SORAMUX_SESSION_TOKEN automatically. Never print, copy, or transmit the
  token. Use `--json` when parsing output.
";

const PROMPT_CLI_FULL: &str = "\
CLI cheat-sheet
- `soramux orchestrator capabilities` discovers valid targets.
- `soramux delegate --input-json -` starts a child from a JSON payload with
  fields `prompt`, `isolation`, `mode`, target provider/profile/model;
  you are woken on completion. Do NOT poll.
- `soramux task status ID`, `soramux task cancel ID`,
  `soramux task list [--include-finished]` manage children.
- `soramux task report --state progress|done|blocked|failed --summary TEXT`
  reports progress.
- `soramux msg send --to-session ID --body TEXT` and `soramux msg list` use the
  mailbox.
- `soramux orchestrator session launch PROMPT` starts an independent session;
  `list`, `read`, `send`, `cancel` manage it.
- `soramux worktree list|analyze|prune|lock|unlock` manage checkouts.
- `soramux ask --blocking --question TEXT` waits for a human answer.
- Exit codes: 0 success, 1 RPC error, 2 invalid usage, 3 unauthenticated,
  4 permission denied, 5 not found, 6 resource exhausted, 7 failed
  precondition, 8 out of range, 9 unavailable.
";

const PROMPT_CLI_FULL_PTY: &str = "\
CLI cheat-sheet
- `soramux orchestrator capabilities` discovers valid targets.
- `soramux delegate --input-json -` starts a child from a JSON payload. This
  PTY session cannot receive completion wakeups: use a `mode: wait` payload
  when you need the result now, or check `soramux task status ID` later.
- `soramux task status ID`, `soramux task cancel ID`,
  `soramux task list [--include-finished]` manage children.
- `soramux task report --state progress|done|blocked|failed --summary TEXT`
  reports progress.
- `soramux msg send --to-session ID --body TEXT` and `soramux msg list` use the
  mailbox.
- `soramux orchestrator session launch PROMPT` starts an independent session;
  `list`, `read`, `send`, `cancel` manage it.
- `soramux worktree list|analyze|prune|lock|unlock` manage checkouts.
- `soramux ask --blocking --question TEXT` waits for a human answer.
- Exit codes: 0 success, 1 RPC error, 2 invalid usage, 3 unauthenticated,
  4 permission denied, 5 not found, 6 resource exhausted, 7 failed
  precondition, 8 out of range, 9 unavailable.
";

const PROMPT_CLI_WORKER: &str = "\
You are a subagent. Finish with
`soramux task report --state done|failed|blocked --summary TEXT`; use
`soramux msg send` only for information the parent needs before you finish.
";

const REACTIVE_WAKEUP: &str = "\
- Async delegation and unblocked answers are delivered by a reactive wakeup
  turn. End your turn instead of polling.
";

/// Renders the legacy injected orchestrator prompt with all placeholders substituted. The tier is
/// chosen from `ctx.parent_session_id` ([`PromptTier::for_parent`]).
#[must_use]
pub fn render_orchestrator_prompt(ctx: &OrchestratorPromptContext<'_>) -> String {
    let tools = match PromptTier::for_parent(ctx.parent_session_id) {
        PromptTier::Full => LEGACY_FULL_TOOLS,
        PromptTier::Worker => LEGACY_WORKER_TOOLS,
    };
    let mut template = String::with_capacity(LEGACY_HEADER.len() + tools.len());
    template.push_str(LEGACY_HEADER);
    template.push_str(tools);
    substitute(&template, ctx)
}

/// Renders the compact mode-aware prompt. Returns `None` for `DISABLED`.
#[must_use]
pub fn render_mode_aware_prompt(spec: &PromptRenderSpec<'_>) -> Option<String> {
    if matches!(
        spec.mode,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED
            | ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
    ) {
        return None;
    }
    let ask_rule = match spec.mode {
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
        | ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP => ASK_RULE_MCP,
        _ => ASK_RULE_CLI,
    };
    let primer = match spec.mode {
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID => HYBRID_PRIMER,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP => MCP_PRIMER,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI => SKILL_CLI_PRIMER,
        _ => PROMPT_CLI_PRIMER,
    };
    let body = match (spec.mode, spec.tier, spec.supports_reactive_wakeup) {
        (ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID, PromptTier::Full, true) => HYBRID_FULL,
        (ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID, PromptTier::Full, false) => {
            HYBRID_FULL_PTY
        }
        (ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID, PromptTier::Worker, _) => HYBRID_WORKER,
        (ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP, PromptTier::Full, true) => MCP_FULL,
        (ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP, PromptTier::Full, false) => MCP_FULL_PTY,
        (ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP, PromptTier::Worker, _) => MCP_WORKER,
        (ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI, PromptTier::Full, true) => {
            SKILL_CLI_FULL
        }
        (ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI, PromptTier::Full, false) => {
            SKILL_CLI_FULL_PTY
        }
        (ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI, PromptTier::Worker, _) => {
            SKILL_CLI_WORKER
        }
        (ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI, PromptTier::Full, true) => {
            PROMPT_CLI_FULL
        }
        (ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI, PromptTier::Full, false) => {
            PROMPT_CLI_FULL_PTY
        }
        (_, PromptTier::Worker, _) => PROMPT_CLI_WORKER,
        _ => "",
    };

    let mut template = String::new();
    template.push_str(IDENTITY);
    template.push_str(WORKTREE_RULE);
    template.push_str(ask_rule);
    template.push_str(primer);
    template.push_str(body);
    if spec.supports_reactive_wakeup {
        template.push_str(REACTIVE_WAKEUP);
    }
    if matches!(spec.mode, ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP)
        && matches!(spec.mcp_surface, McpSurface::MCP_SURFACE_DEFERRED)
        && !(matches!(spec.tier, PromptTier::Worker) && spec.caller_depth >= 2)
    {
        template.push_str(MCP_DEFERRED_HINT);
    }
    Some(substitute(&template, &spec.ctx))
}

fn substitute(template: &str, ctx: &OrchestratorPromptContext<'_>) -> String {
    template
        .replace("{{session_id}}", ctx.session_id)
        .replace("{{cluster_id}}", ctx.cluster_id)
        .replace("{{project_name}}", ctx.project_name)
        .replace("{{repo_root}}", ctx.repo_root)
        .replace("{{worktree_path}}", ctx.worktree_path)
        .replace("{{git_branch}}", ctx.git_branch)
        .replace(
            "{{parent_session_id}}",
            ctx.parent_session_id.unwrap_or("(none)"),
        )
        .replace("{{task_prompt}}", ctx.task_prompt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> OrchestratorPromptContext<'static> {
        OrchestratorPromptContext {
            session_id: "0193-sess",
            cluster_id: "local",
            project_name: "soramux",
            repo_root: "/repo",
            worktree_path: "/repo/.worktree/feat",
            git_branch: "feat",
            parent_session_id: None,
            task_prompt: "Implement phase 1",
        }
    }

    #[test]
    fn legacy_prompt_still_substitutes_and_selects_tier() {
        let rendered = render_orchestrator_prompt(&context());
        assert!(rendered.contains("Session ID: 0193-sess"));
        assert!(rendered.contains("Parent session: (none)"));
        assert!(rendered.contains("Implement phase 1"));
        assert!(!rendered.contains("{{"));
        assert!(rendered.contains("soramux_delegate_task"));
        assert!(rendered.contains("soramux_session_launch"));

        let mut child = context();
        child.session_id = "0193-child";
        child.parent_session_id = Some("0193-parent");
        let rendered = render_orchestrator_prompt(&child);
        assert!(rendered.contains("Parent session: 0193-parent"));
        assert!(rendered.contains("You are a subagent"));
        assert!(!rendered.contains("soramux_session_launch"));
        assert!(!rendered.contains("{{"));
    }

    #[test]
    fn disabled_mode_renders_nothing() {
        let spec = PromptRenderSpec {
            ctx: context(),
            mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED,
            mcp_surface: McpSurface::MCP_SURFACE_UNSPECIFIED,
            tier: PromptTier::Full,
            caller_depth: 0,
            supports_reactive_wakeup: true,
        };
        assert_eq!(render_mode_aware_prompt(&spec), None);
    }

    #[test]
    fn each_mode_mentions_only_its_available_channel() {
        let cases = [
            (
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID,
                McpSurface::MCP_SURFACE_CORE,
            ),
            (
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP,
                McpSurface::MCP_SURFACE_DEFERRED,
            ),
            (
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI,
                McpSurface::MCP_SURFACE_UNSPECIFIED,
            ),
            (
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI,
                McpSurface::MCP_SURFACE_UNSPECIFIED,
            ),
        ];
        for (mode, surface) in cases {
            let spec = PromptRenderSpec {
                ctx: context(),
                mode,
                mcp_surface: surface,
                tier: PromptTier::Full,
                caller_depth: 0,
                supports_reactive_wakeup: true,
            };
            let rendered = render_mode_aware_prompt(&spec).expect("active mode renders");
            assert!(rendered.contains("soramux"));
            assert!(!rendered.contains("{{"));
            match mode {
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID => {
                    assert!(rendered.contains("soramux-orchestration"));
                    assert!(rendered.contains("`soramux` CLI"));
                }
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP => {
                    assert!(rendered.contains("soramux_tool_search"));
                    assert!(rendered.contains("soramux_tool_call"));
                }
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI => {
                    assert!(rendered.contains("soramux-orchestration"));
                }
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI => {
                    assert!(rendered.contains("Exit codes"));
                }
                _ => {}
            }
        }
    }

    #[test]
    fn pty_omits_reactive_wakeup_promises() {
        for mode in [
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI,
        ] {
            let spec = PromptRenderSpec {
                ctx: context(),
                mode,
                mcp_surface: McpSurface::MCP_SURFACE_UNSPECIFIED,
                tier: PromptTier::Full,
                caller_depth: 0,
                supports_reactive_wakeup: false,
            };
            let rendered = render_mode_aware_prompt(&spec).expect("PTY renders a CLI primer");
            assert!(
                !rendered.contains("woken"),
                "{mode:?} PTY prompt must not promise wakeups"
            );
            assert!(!rendered.contains("--timeout-secs"));
        }
    }

    #[test]
    fn worker_prompts_do_not_advertise_delegation() {
        for mode in [
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI,
        ] {
            let mut ctx = context();
            ctx.parent_session_id = Some("parent");
            let spec = PromptRenderSpec {
                ctx,
                mode,
                mcp_surface: McpSurface::MCP_SURFACE_UNSPECIFIED,
                tier: PromptTier::Worker,
                caller_depth: 1,
                supports_reactive_wakeup: true,
            };
            let rendered = render_mode_aware_prompt(&spec).expect("active mode renders");
            assert!(!rendered.contains("soramux_delegate_task"));
            assert!(!rendered.contains("soramux_session_launch"));
            assert!(!rendered.contains("{{"));
        }
    }

    #[test]
    fn deferred_hint_is_omitted_for_depth_two_workers() {
        for (tier, depth, expected) in [
            (PromptTier::Full, 0, true),
            (PromptTier::Worker, 1, true),
            (PromptTier::Worker, 2, false),
        ] {
            let mut ctx = context();
            if matches!(tier, PromptTier::Worker) {
                ctx.parent_session_id = Some("parent");
            }
            let spec = PromptRenderSpec {
                ctx,
                mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP,
                mcp_surface: McpSurface::MCP_SURFACE_DEFERRED,
                tier,
                caller_depth: depth,
                supports_reactive_wakeup: true,
            };
            let rendered = render_mode_aware_prompt(&spec).expect("MCP renders");
            assert_eq!(
                rendered.contains("soramux_tool_search"),
                expected,
                "{tier:?} depth {depth} deferred hint mismatch"
            );
        }
    }
}
