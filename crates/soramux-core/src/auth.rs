//! Scoped agent session token claims and RPC authorization rules
//! (docs/SPEC.md §6.3, docs/standards/agent-prompt-template.md).
//!
//! Pure data and policy only; cryptographic signing/verification lives in `soramux-transport`.

/// Claims carried inside a short-lived `SORAMUX_SESSION_TOKEN`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTokenClaims {
    /// Cluster hosting the session.
    pub cluster_id: String,
    /// Session UUIDv7 this token is scoped to.
    pub session_id: String,
    /// Optional project id the session belongs to (scopes worktree RPCs).
    pub project_id: Option<String>,
    /// Expiration timestamp in Unix milliseconds.
    pub expires_unix_ms: i64,
}

/// ConnectRPC procedures allowed for a scoped agent token (docs/standards/agent-prompt-template.md).
const AGENT_ALLOWED_PROCEDURES: &[&str] = &[
    "/soramux.v1.CoordinationService/AskHuman",
    "/soramux.v1.CoordinationService/SendMessage",
    "/soramux.v1.CoordinationService/ListMessages",
    "/soramux.v1.CoordinationService/DelegateTask",
    "/soramux.v1.CoordinationService/ReportTaskStatus",
    // ADR 0011 orchestration (scoped to the caller's own children / launched sessions).
    "/soramux.v1.CoordinationService/GetOrchestratorCapabilities",
    "/soramux.v1.CoordinationService/GetTaskStatus",
    "/soramux.v1.CoordinationService/CancelTask",
    "/soramux.v1.CoordinationService/ListSubagents",
    "/soramux.v1.CoordinationService/LaunchSession",
    "/soramux.v1.CoordinationService/ListManagedSessions",
    "/soramux.v1.CoordinationService/ReadSession",
    "/soramux.v1.CoordinationService/SendToSession",
    "/soramux.v1.CoordinationService/CancelManagedSession",
    "/soramux.v1.WorkspaceService/AnalyzeWorktrees",
    "/soramux.v1.WorkspaceService/PruneWorktrees",
    "/soramux.v1.WorkspaceService/LockWorktree",
    "/soramux.v1.WorkspaceService/UnlockWorktree",
    "/soramux.v1.WorkspaceService/ListDirectory",
    "/soramux.v1.WorkspaceService/ReadFile",
    "/soramux.v1.WorkspaceService/GetGitDiff",
    "/soramux.v1.WorkspaceService/GetGitStatus",
    "/soramux.v1.WorkspaceService/GetPrStatus",
    "/soramux.v1.WorkspaceService/SearchWorkspaceFiles",
];

/// Returns `true` if `procedure_path` (e.g. `"/soramux.v1.CoordinationService/AskHuman"`)
/// may be invoked using a scoped agent session token.
#[must_use]
pub fn is_procedure_allowed_for_agent(procedure_path: &str) -> bool {
    AGENT_ALLOWED_PROCEDURES.contains(&procedure_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_coordination_and_scoped_workspace_only() {
        assert!(is_procedure_allowed_for_agent(
            "/soramux.v1.CoordinationService/AskHuman"
        ));
        assert!(is_procedure_allowed_for_agent(
            "/soramux.v1.WorkspaceService/AnalyzeWorktrees"
        ));
        assert!(is_procedure_allowed_for_agent(
            "/soramux.v1.WorkspaceService/SearchWorkspaceFiles"
        ));
        assert!(is_procedure_allowed_for_agent(
            "/soramux.v1.CoordinationService/GetOrchestratorCapabilities"
        ));
        assert!(is_procedure_allowed_for_agent(
            "/soramux.v1.CoordinationService/LaunchSession"
        ));
        // Human-only and admin RPCs must be denied.
        assert!(!is_procedure_allowed_for_agent(
            "/soramux.v1.CoordinationService/ResolveAsk"
        ));
        assert!(!is_procedure_allowed_for_agent(
            "/soramux.v1.CoordinationService/ListPendingAsks"
        ));
        assert!(!is_procedure_allowed_for_agent(
            "/soramux.v1.WorkspaceService/RegisterProject"
        ));
        assert!(!is_procedure_allowed_for_agent(
            "/soramux.v1.WorkspaceService/BrowseHostDirectory"
        ));
        assert!(!is_procedure_allowed_for_agent(
            "/soramux.v1.ClusterService/RegisterPeer"
        ));
        assert!(!is_procedure_allowed_for_agent(
            "/soramux.v1.ClusterService/ListAgentCapabilities"
        ));
        assert!(!is_procedure_allowed_for_agent(
            "/soramux.v1.ClusterService/GetProfileCapabilities"
        ));
        assert!(!is_procedure_allowed_for_agent(
            "/soramux.v1.ClusterService/RefreshAgentCapabilities"
        ));
        // ADR 0010 operator-only management RPCs must never be granted to agent tokens.
        for procedure in [
            "/soramux.v1.ClusterService/SyncAcpRegistry",
            "/soramux.v1.ClusterService/ListAcpRegistry",
            "/soramux.v1.ClusterService/InstallAgentAdapter",
            "/soramux.v1.ClusterService/UpsertCustomAgent",
            "/soramux.v1.ClusterService/RemoveCustomAgent",
            "/soramux.v1.ClusterService/ReloadAgentConfig",
        ] {
            assert!(
                !is_procedure_allowed_for_agent(procedure),
                "agent token must be refused for operator RPC {procedure}"
            );
        }
        for procedure in [
            "/soramux.v1.AccountService/DeleteAccountProfile",
            "/soramux.v1.AccountService/UpdateAccountProfile",
            "/soramux.v1.AccountService/CreateAccountProfile",
            "/soramux.v1.AccountService/CheckAccountStatus",
            "/soramux.v1.AccountService/CheckAllAccountStatuses",
            "/soramux.v1.AccountService/ImportLocalProviders",
            "/soramux.v1.AccountService/GetProviderIntegration",
            "/soramux.v1.AccountService/ApplyProviderIntegration",
        ] {
            assert!(
                !is_procedure_allowed_for_agent(procedure),
                "agent token must be refused for operator RPC {procedure}"
            );
        }
        assert!(!is_procedure_allowed_for_agent(
            "/soramux.v1.SessionService/StopSession"
        ));
        assert!(!is_procedure_allowed_for_agent(
            "/soramux.v1.SessionService/SetSessionModel"
        ));
        for procedure in [
            "/soramux.v1.SessionService/RenameSession",
            "/soramux.v1.SessionService/ArchiveSession",
            "/soramux.v1.SessionService/DeleteSession",
        ] {
            assert!(
                !is_procedure_allowed_for_agent(procedure),
                "agent token must be refused for operator RPC {procedure}"
            );
        }
        // ADR 0014 daemon-synced workspace layouts are operator-only.
        for procedure in [
            "/soramux.v1.WorkspaceService/ListWorkspaceLayouts",
            "/soramux.v1.WorkspaceService/SaveWorkspaceLayout",
            "/soramux.v1.WorkspaceService/DeleteWorkspaceLayout",
        ] {
            assert!(
                !is_procedure_allowed_for_agent(procedure),
                "agent token must be refused for operator RPC {procedure}"
            );
        }
    }
}
