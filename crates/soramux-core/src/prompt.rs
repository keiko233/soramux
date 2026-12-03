//! Canonical orchestrator prompt template renderer
//! (docs/standards/agent-prompt-template.md).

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

const HEADER: &str = "\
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

const FULL_TOOLS: &str = "\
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

const WORKER_TOOLS: &str = "\
4. You are a subagent. When you finish, call `soramux_report_task_status` with
   `state: done` (or `failed` / `blocked`) and a concise summary of what you
   did, what changed, and anything the parent must verify. Your parent is
   woken with that summary.
5. Use `soramux_send_message` only when the parent must know something before
   you finish. Do not spawn subagents or launch sessions unless the task
   explicitly asks you to.";

/// Renders the injected orchestrator prompt with all placeholders substituted. The tier is
/// chosen from `ctx.parent_session_id` ([`PromptTier::for_parent`]).
#[must_use]
pub fn render_orchestrator_prompt(ctx: &OrchestratorPromptContext<'_>) -> String {
    let tools = match PromptTier::for_parent(ctx.parent_session_id) {
        PromptTier::Full => FULL_TOOLS,
        PromptTier::Worker => WORKER_TOOLS,
    };
    let mut template = String::with_capacity(HEADER.len() + tools.len());
    template.push_str(HEADER);
    template.push_str(tools);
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

    #[test]
    fn substitutes_all_placeholders() {
        let rendered = render_orchestrator_prompt(&OrchestratorPromptContext {
            session_id: "0193-sess",
            cluster_id: "local",
            project_name: "soramux",
            repo_root: "/repo",
            worktree_path: "/repo/.worktree/feat",
            git_branch: "feat",
            parent_session_id: None,
            task_prompt: "Implement phase 1",
        });
        assert!(rendered.contains("Session ID: 0193-sess"));
        assert!(rendered.contains("Parent session: (none)"));
        assert!(rendered.contains("Implement phase 1"));
        assert!(!rendered.contains("{{"));
        assert!(rendered.contains("soramux_delegate_task"));
        assert!(rendered.contains("soramux_session_launch"));
    }

    #[test]
    fn subagents_get_the_worker_tier() {
        let rendered = render_orchestrator_prompt(&OrchestratorPromptContext {
            session_id: "0193-child",
            cluster_id: "local",
            project_name: "soramux",
            repo_root: "/repo",
            worktree_path: "/repo",
            git_branch: "main",
            parent_session_id: Some("0193-parent"),
            task_prompt: "Fix the bug",
        });
        assert!(rendered.contains("Parent session: 0193-parent"));
        assert!(rendered.contains("You are a subagent"));
        assert!(!rendered.contains("soramux_session_launch"));
        assert!(!rendered.contains("{{"));
    }
}
