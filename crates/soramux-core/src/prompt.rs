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

const TEMPLATE: &str = "\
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
   `soramux ask` and wait for the answer before acting.
4. Report progress with `soramux task report --state progress|done|blocked|failed`.
5. Use `soramux msg send` to reach sibling/parent sessions and `soramux delegate`
   only when the task explicitly calls for a parallel child.";

/// Renders the injected orchestrator prompt with all placeholders substituted.
#[must_use]
pub fn render_orchestrator_prompt(ctx: &OrchestratorPromptContext<'_>) -> String {
    TEMPLATE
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
    }
}
