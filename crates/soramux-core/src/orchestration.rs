//! Pure policy for ADR 0011: session `RuntimeMode` permission decisions, subagent orchestration
//! limits, delegated-task state helpers, account short badges, model short names and quota
//! refresh throttling (docs/architecture/t3code-ux-and-orchestration.md).
//!
//! No I/O: the daemon applies these decisions; this module only computes them.

use crate::proto::{AgentProvider, RuntimeMode, TaskIsolation, TaskWorkState};

// ---------------------------------------------------------------------------------------------
// RuntimeMode
// ---------------------------------------------------------------------------------------------

/// Default runtime mode for host sessions when the request leaves it `UNSPECIFIED`.
pub const DEFAULT_HOST_RUNTIME_MODE: RuntimeMode = RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED;

/// Privilege rank of a runtime mode (`UNSPECIFIED` = 0, `FULL_ACCESS` = 4).
#[must_use]
pub const fn runtime_mode_rank(mode: RuntimeMode) -> u8 {
    match mode {
        RuntimeMode::RUNTIME_MODE_UNSPECIFIED => 0,
        RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED => 1,
        RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS => 2,
        RuntimeMode::RUNTIME_MODE_AUTO => 3,
        RuntimeMode::RUNTIME_MODE_FULL_ACCESS => 4,
    }
}

/// Resolves `UNSPECIFIED` to `default`; every other mode is returned unchanged.
#[must_use]
pub const fn resolve_runtime_mode(requested: RuntimeMode, default: RuntimeMode) -> RuntimeMode {
    match requested {
        RuntimeMode::RUNTIME_MODE_UNSPECIFIED => default,
        other => other,
    }
}

/// Resolves a child's requested mode against its parent's ceiling.
///
/// `UNSPECIFIED` inherits the parent. Returns `None` when the child asks for more privilege than
/// the parent holds (`child.runtime_mode <= parent.runtime_mode`, ADR 0011 §5).
#[must_use]
pub const fn resolve_child_runtime_mode(
    requested: RuntimeMode,
    parent: RuntimeMode,
) -> Option<RuntimeMode> {
    let parent = resolve_runtime_mode(parent, DEFAULT_HOST_RUNTIME_MODE);
    let child = resolve_runtime_mode(requested, parent);
    if runtime_mode_rank(child) <= runtime_mode_rank(parent) {
        Some(child)
    } else {
        None
    }
}

/// Modes a caller with `ceiling` may hand to a child, least privileged first.
#[must_use]
pub fn allowed_runtime_modes(ceiling: RuntimeMode) -> Vec<RuntimeMode> {
    let ceiling = resolve_runtime_mode(ceiling, DEFAULT_HOST_RUNTIME_MODE);
    [
        RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
        RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS,
        RuntimeMode::RUNTIME_MODE_AUTO,
        RuntimeMode::RUNTIME_MODE_FULL_ACCESS,
    ]
    .into_iter()
    .filter(|mode| runtime_mode_rank(*mode) <= runtime_mode_rank(ceiling))
    .collect()
}

/// Stable agent-facing slug (`"approval-required"`, `"auto-accept-edits"`, `"auto"`,
/// `"full-access"`); `UNSPECIFIED` maps to `"inherit"`.
#[must_use]
pub const fn runtime_mode_slug(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::RUNTIME_MODE_UNSPECIFIED => "inherit",
        RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED => "approval-required",
        RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS => "auto-accept-edits",
        RuntimeMode::RUNTIME_MODE_AUTO => "auto",
        RuntimeMode::RUNTIME_MODE_FULL_ACCESS => "full-access",
    }
}

/// Parses an agent-facing slug (see [`runtime_mode_slug`]); `""` / `"inherit"` map to
/// `UNSPECIFIED`. Returns `None` for unknown values.
#[must_use]
pub fn parse_runtime_mode_slug(slug: &str) -> Option<RuntimeMode> {
    match slug.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "" | "inherit" | "unspecified" => Some(RuntimeMode::RUNTIME_MODE_UNSPECIFIED),
        "approval-required" => Some(RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED),
        "auto-accept-edits" => Some(RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS),
        "auto" => Some(RuntimeMode::RUNTIME_MODE_AUTO),
        "full-access" => Some(RuntimeMode::RUNTIME_MODE_FULL_ACCESS),
        _ => None,
    }
}

/// Classification of an ACP `session/request_permission` tool call, derived from the ACP
/// `ToolKind` (`read`, `edit`, `delete`, `move`, `search`, `execute`, `think`, `fetch`,
/// `switch_mode`, `other`) and whether every referenced path lies inside the session's
/// working directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionToolClass {
    /// Read-only inspection (`read`, `search`, `think`).
    Read,
    /// File creation / modification (`edit`, `move`).
    Edit,
    /// Destructive file operation (`delete`).
    Delete,
    /// Shell / command execution (`execute`).
    Execute,
    /// Network fetch (`fetch`).
    Fetch,
    /// Mode switch request (`switch_mode`).
    SwitchMode,
    /// Anything else / unknown kind.
    Other,
}

impl PermissionToolClass {
    /// Classifies an ACP `ToolKind` string (case-insensitive; unknown → [`Self::Other`]).
    #[must_use]
    pub fn from_acp_kind(kind: &str) -> Self {
        match kind.trim().to_ascii_lowercase().as_str() {
            "read" | "search" | "think" => Self::Read,
            "edit" | "move" => Self::Edit,
            "delete" => Self::Delete,
            "execute" => Self::Execute,
            "fetch" => Self::Fetch,
            "switch_mode" | "switchmode" => Self::SwitchMode,
            _ => Self::Other,
        }
    }
}

/// Outcome of applying a [`RuntimeMode`] to one permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    /// Select an ACP allow option without asking the human.
    AutoApprove,
    /// Surface an `ASK_KIND_PERMISSION` Ask to the human.
    AskHuman,
}

/// Applies `mode` to one ACP permission request (docs/architecture/t3code-ux-and-orchestration.md
/// §4.1). `inside_workdir` is `true` when every path the tool call references resolves inside
/// `Session.working_dir` (callers pass `true` when the tool call references no paths).
#[must_use]
pub const fn permission_decision(
    mode: RuntimeMode,
    class: PermissionToolClass,
    inside_workdir: bool,
) -> PermissionDecision {
    use PermissionDecision::{AskHuman, AutoApprove};
    use PermissionToolClass as C;
    match mode {
        RuntimeMode::RUNTIME_MODE_UNSPECIFIED | RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED => {
            AskHuman
        }
        RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS => match class {
            C::Read | C::Edit if inside_workdir => AutoApprove,
            _ => AskHuman,
        },
        RuntimeMode::RUNTIME_MODE_AUTO => match class {
            C::Read | C::Edit | C::Execute | C::SwitchMode if inside_workdir => AutoApprove,
            _ => AskHuman,
        },
        RuntimeMode::RUNTIME_MODE_FULL_ACCESS => AutoApprove,
    }
}

// ---------------------------------------------------------------------------------------------
// Subagent orchestration limits & task state
// ---------------------------------------------------------------------------------------------

/// Maximum delegation depth: a top-level session is depth 0, its subagents depth 1, theirs 2.
pub const MAX_DELEGATION_DEPTH: u32 = 2;
/// Maximum non-terminal subagents per parent session.
pub const MAX_CONCURRENT_CHILDREN: u32 = 8;
/// Upper bound for `DelegateTaskRequest.timeout_ms` in `DELEGATE_MODE_WAIT`.
pub const MAX_DELEGATE_WAIT_MS: u32 = 60_000;
/// Default wait when `DELEGATE_MODE_WAIT` leaves `timeout_ms = 0`.
pub const DEFAULT_DELEGATE_WAIT_MS: u32 = 30_000;
/// Default `ReadSession` transcript excerpt size.
pub const DEFAULT_READ_SESSION_CHARS: u32 = 4_000;

/// The complete 21-tool soramux MCP catalog, including the deferred dispatcher
/// (ADR 0015 §4.3).
pub const SORAMUX_MCP_TOOLS: &[&str] = &[
    "soramux_orchestrator_capabilities",
    "soramux_delegate_task",
    "soramux_task_status",
    "soramux_task_cancel",
    "soramux_list_subagents",
    "soramux_ask_human",
    "soramux_report_task_status",
    "soramux_send_message",
    "soramux_list_messages",
    "soramux_session_launch",
    "soramux_session_list",
    "soramux_session_read",
    "soramux_session_send",
    "soramux_session_cancel",
    "soramux_worktree_list",
    "soramux_worktree_analyze",
    "soramux_worktree_prune",
    "soramux_worktree_lock",
    "soramux_worktree_unlock",
    "soramux_tool_search",
    "soramux_tool_call",
];

/// Read-only / safe-coordination tools auto-approved under `AUTO_ACCEPT_EDITS`.
pub const SORAMUX_READ_TOOLS: &[&str] = &[
    "soramux_orchestrator_capabilities",
    "soramux_task_status",
    "soramux_list_subagents",
    "soramux_list_messages",
    "soramux_report_task_status",
    "soramux_ask_human",
    "soramux_session_list",
    "soramux_session_read",
    "soramux_worktree_list",
    "soramux_worktree_analyze",
    "soramux_tool_search",
];

/// Mutating / side-effecting tools that ask outside `FULL_ACCESS`.
pub const SORAMUX_MUTATING_TOOLS: &[&str] = &[
    "soramux_delegate_task",
    "soramux_task_cancel",
    "soramux_send_message",
    "soramux_session_launch",
    "soramux_session_send",
    "soramux_session_cancel",
    "soramux_worktree_prune",
    "soramux_worktree_lock",
    "soramux_worktree_unlock",
];

/// Returns `true` when `name` is an exact canonical soramux MCP tool.
#[must_use]
pub fn is_soramux_mcp_tool_name(name: &str) -> bool {
    SORAMUX_MCP_TOOLS.contains(&name)
}

/// Extracts a canonical soramux MCP tool name from an ACP `ToolCallUpdate` JSON
/// payload (ADR 0015 §4.3).
///
/// Order:
/// 1. structured `_meta.mcpToolName` / `_meta.toolName` strings matching an exact
///    canonical name (optionally prefixed by `mcp__soramux__`);
/// 2. exact `title` when it is a single identifier and `kind` is absent or one
///    of `other|read|search|fetch`;
/// 3. exact membership in [`SORAMUX_MCP_TOOLS`].
///
/// Shell command strings are never inspected.
#[must_use]
pub fn extract_soramux_mcp_tool_name(tool_call_json: &serde_json::Value) -> Option<&str> {
    if let Some(meta) = tool_call_json
        .get("_meta")
        .and_then(serde_json::Value::as_object)
    {
        for key in ["mcpToolName", "toolName"] {
            if let Some(name) = meta.get(key).and_then(serde_json::Value::as_str)
                && let Some(canonical) = canonical_soramux_tool_name(name)
            {
                return Some(canonical);
            }
        }
    }

    let kind_allows_title = tool_call_json
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .is_none_or(|kind| {
            matches!(
                kind.trim().to_ascii_lowercase().as_str(),
                "other" | "read" | "search" | "fetch"
            )
        });
    if kind_allows_title
        && let Some(title) = tool_call_json
            .get("title")
            .and_then(serde_json::Value::as_str)
    {
        return canonical_soramux_tool_name(title);
    }
    None
}

fn canonical_soramux_tool_name(raw: &str) -> Option<&str> {
    let name = raw.strip_prefix("mcp__soramux__").unwrap_or(raw);
    if name.starts_with("soramux_")
        && name.bytes().all(|b| b.is_ascii_graphic())
        && !name.bytes().any(|b| {
            matches!(
                b,
                b' ' | b'\t'
                    | b'\n'
                    | b'\r'
                    | b';'
                    | b'|'
                    | b'&'
                    | b'$'
                    | b'`'
                    | b'('
                    | b')'
                    | b'<'
                    | b'>'
                    | b'{'
                    | b'}'
            )
        })
        && is_soramux_mcp_tool_name(name)
    {
        Some(name)
    } else {
        None
    }
}

/// Classifies an ACP permission request's tool call (ADR 0015 §4.3).
///
/// The ACP kind acts as a hard gate: `execute`, `edit`, `delete`, and `move`
/// are never downgraded to [`PermissionToolClass::Read`]. Unknown or
/// unrecognized MCP names are [`PermissionToolClass::Other`].
#[must_use]
pub fn classify_permission_tool(
    tool_kind: &str,
    tool_call_json: &serde_json::Value,
) -> PermissionToolClass {
    let class = PermissionToolClass::from_acp_kind(tool_kind);
    if matches!(
        class,
        PermissionToolClass::Execute | PermissionToolClass::Edit | PermissionToolClass::Delete
    ) {
        return class;
    }
    let Some(name) = extract_soramux_mcp_tool_name(tool_call_json) else {
        return class;
    };
    if name == "soramux_tool_call" {
        let dispatched = tool_call_json
            .get("rawInput")
            .or_else(|| tool_call_json.get("raw_input"))
            .and_then(|value| value.get("name"))
            .and_then(serde_json::Value::as_str);
        return dispatched
            .filter(|name| SORAMUX_READ_TOOLS.contains(name))
            .map_or(PermissionToolClass::Other, |_| PermissionToolClass::Read);
    }
    if SORAMUX_READ_TOOLS.contains(&name) {
        PermissionToolClass::Read
    } else {
        PermissionToolClass::Other
    }
}

/// Accepted `DelegateTaskRequest.role` values (empty = `"general"`).
pub const DELEGATE_ROLES: &[&str] = &[
    "implementation",
    "research",
    "review",
    "design",
    "test",
    "general",
];

/// Normalizes a delegate role (empty → `"general"`); `None` for unknown roles.
#[must_use]
pub fn normalize_delegate_role(role: &str) -> Option<&'static str> {
    let role = role.trim().to_ascii_lowercase();
    if role.is_empty() {
        return Some("general");
    }
    DELEGATE_ROLES.iter().copied().find(|known| *known == role)
}

/// Clamps a `DELEGATE_MODE_WAIT` timeout to `(0, MAX_DELEGATE_WAIT_MS]`.
#[must_use]
pub const fn clamp_delegate_wait_ms(timeout_ms: u32) -> u32 {
    if timeout_ms == 0 {
        DEFAULT_DELEGATE_WAIT_MS
    } else if timeout_ms > MAX_DELEGATE_WAIT_MS {
        MAX_DELEGATE_WAIT_MS
    } else {
        timeout_ms
    }
}

/// Resolves `TaskIsolation::UNSPECIFIED`: legacy `create_worktree = true` means `WORKTREE`,
/// otherwise subagents share the parent's working directory.
#[must_use]
pub const fn resolve_task_isolation(
    requested: TaskIsolation,
    create_worktree: bool,
) -> TaskIsolation {
    match requested {
        TaskIsolation::TASK_ISOLATION_UNSPECIFIED if create_worktree => {
            TaskIsolation::TASK_ISOLATION_WORKTREE
        }
        TaskIsolation::TASK_ISOLATION_UNSPECIFIED => TaskIsolation::TASK_ISOLATION_SHARED,
        other => other,
    }
}

/// `true` for `RESULT_AVAILABLE`, `FAILED` and `CANCELLED`.
#[must_use]
pub const fn is_terminal_work_state(state: TaskWorkState) -> bool {
    matches!(
        state,
        TaskWorkState::TASK_WORK_STATE_RESULT_AVAILABLE
            | TaskWorkState::TASK_WORK_STATE_FAILED
            | TaskWorkState::TASK_WORK_STATE_CANCELLED
    )
}

/// `true` when the parent should be woken: terminal states and `WAITING_ASK`.
#[must_use]
pub const fn should_wake_parent(state: TaskWorkState) -> bool {
    is_terminal_work_state(state) || matches!(state, TaskWorkState::TASK_WORK_STATE_WAITING_ASK)
}

/// Maps a `ReportTaskStatusRequest.state` (`progress`, `done`, `blocked`, `failed`) to a
/// [`TaskWorkState`]. Unknown states map to `None`.
#[must_use]
pub fn work_state_from_report(state: &str) -> Option<TaskWorkState> {
    match state.trim().to_ascii_lowercase().as_str() {
        "progress" | "working" => Some(TaskWorkState::TASK_WORK_STATE_WORKING),
        "done" | "completed" => Some(TaskWorkState::TASK_WORK_STATE_RESULT_AVAILABLE),
        "blocked" => Some(TaskWorkState::TASK_WORK_STATE_WAITING_ASK),
        "failed" => Some(TaskWorkState::TASK_WORK_STATE_FAILED),
        _ => None,
    }
}

/// Agent-facing slug for a work state (`"working"`, `"result_available"`, …).
#[must_use]
pub const fn work_state_slug(state: TaskWorkState) -> &'static str {
    match state {
        TaskWorkState::TASK_WORK_STATE_UNSPECIFIED => "unspecified",
        TaskWorkState::TASK_WORK_STATE_WORKING => "working",
        TaskWorkState::TASK_WORK_STATE_WAITING_ASK => "waiting_ask",
        TaskWorkState::TASK_WORK_STATE_WAITING_FOR_CHILDREN => "waiting_for_children",
        TaskWorkState::TASK_WORK_STATE_RESULT_AVAILABLE => "result_available",
        TaskWorkState::TASK_WORK_STATE_FAILED => "failed",
        TaskWorkState::TASK_WORK_STATE_CANCELLED => "cancelled",
    }
}

/// Renders the structured notification injected into an idle parent when a subagent changes
/// state (reactive parent wakeup, §6.2).
#[must_use]
pub fn render_parent_wakeup(
    task_id: &str,
    child_session_id: &str,
    state: TaskWorkState,
    title: &str,
    summary: &str,
) -> String {
    let event = match state {
        TaskWorkState::TASK_WORK_STATE_WAITING_ASK => "subagent needs attention",
        TaskWorkState::TASK_WORK_STATE_FAILED => "subagent failed",
        TaskWorkState::TASK_WORK_STATE_CANCELLED => "subagent cancelled",
        _ => "subagent completed",
    };
    let summary = if summary.trim().is_empty() {
        "(no summary; call soramux_task_status for details)"
    } else {
        summary.trim()
    };
    format!(
        "[{event}] task_id={task_id} child_session_id={child_session_id} state={} title={title:?}\n\
         summary:\n{summary}",
        work_state_slug(state)
    )
}

// ---------------------------------------------------------------------------------------------
// Account short badges & model short names
// ---------------------------------------------------------------------------------------------

/// Maximum stored length of `AccountProfile.short_badge`.
pub const SHORT_BADGE_MAX_CHARS: usize = 4;

/// Normalizes a user-provided badge: keeps ASCII alphanumerics, uppercases, truncates to
/// [`SHORT_BADGE_MAX_CHARS`]. Returns an empty string when nothing usable remains.
#[must_use]
pub fn normalize_short_badge(badge: &str) -> String {
    badge
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .take(SHORT_BADGE_MAX_CHARS)
        .collect()
}

/// Effective 2-char Icon Rail badge: the normalized stored badge when set, else the first two
/// ASCII alphanumerics of `profile_name`, uppercased.
#[must_use]
pub fn effective_short_badge(stored: &str, profile_name: &str) -> String {
    let stored = normalize_short_badge(stored);
    if !stored.is_empty() {
        return stored;
    }
    profile_name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .take(2)
        .collect()
}

/// Vendor prefixes stripped when deriving a model short name.
const MODEL_NAME_PREFIXES: &[&str] = &["Gemini ", "Claude ", "GPT-", "OpenAI ", "Google "];

/// Derives a compact model label for the Thinking Level header (`"Gemini 4 Neon"` → `"4 Neon"`,
/// `"Claude Opus 5.5"` → `"Opus 5.5"`). Returns `name` unchanged when no prefix applies or the
/// remainder would be empty.
#[must_use]
pub fn derive_model_short_name(name: &str) -> String {
    let trimmed = name.trim();
    for prefix in MODEL_NAME_PREFIXES {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let rest = rest.trim();
            if !rest.is_empty() {
                return rest.to_owned();
            }
        }
    }
    trimmed.to_owned()
}

// ---------------------------------------------------------------------------------------------
// Quota refresh throttling
// ---------------------------------------------------------------------------------------------

/// What caused a quota refresh (§3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaRefreshTrigger {
    /// User clicked Refresh / CLI `--force` (`force = true`).
    Manual,
    /// `QuotaDialog` opened (`RefreshAllQuotas { force: false }`).
    PanelOpen,
    /// A prompt turn ended on a session using the profile.
    PostTurn,
    /// Background actor timer.
    Background,
}

/// Hard floor between two active probes of one profile, whatever the trigger.
pub const QUOTA_PROBE_FLOOR_MS: i64 = 60_000;
/// Base of the exponential 429 backoff.
pub const QUOTA_BACKOFF_BASE_MS: i64 = 60_000;
/// Cap of the exponential 429 backoff.
pub const QUOTA_BACKOFF_MAX_MS: i64 = 30 * 60_000;

/// Minimum snapshot age before `trigger` may re-probe a profile of `provider`.
#[must_use]
pub const fn quota_refresh_ttl_ms(provider: AgentProvider, trigger: QuotaRefreshTrigger) -> i64 {
    let claude = matches!(provider, AgentProvider::AGENT_PROVIDER_CLAUDE_CODE);
    match trigger {
        QuotaRefreshTrigger::Manual => QUOTA_PROBE_FLOOR_MS,
        QuotaRefreshTrigger::PanelOpen | QuotaRefreshTrigger::PostTurn => {
            if claude {
                600_000
            } else {
                300_000
            }
        }
        QuotaRefreshTrigger::Background => {
            if claude {
                1_800_000
            } else {
                1_200_000
            }
        }
    }
}

/// Backoff after `failure_count` consecutive rate-limited probes (1 → base, doubling, capped).
/// A server `Retry-After` larger than the computed backoff wins.
#[must_use]
pub fn quota_backoff_ms(failure_count: u32, retry_after_ms: Option<i64>) -> i64 {
    let exponent = failure_count.saturating_sub(1).min(16);
    let computed = QUOTA_BACKOFF_BASE_MS
        .saturating_mul(1_i64 << exponent)
        .min(QUOTA_BACKOFF_MAX_MS);
    retry_after_ms.map_or(computed, |retry| {
        computed.max(retry.min(QUOTA_BACKOFF_MAX_MS))
    })
}

/// Whether a probe may run now for a profile whose last snapshot was fetched at
/// `fetched_unix_ms` (0 = never) and whose backoff ends at `next_allowed_probe_unix_ms`.
#[must_use]
pub const fn quota_probe_due(
    provider: AgentProvider,
    trigger: QuotaRefreshTrigger,
    now_unix_ms: i64,
    fetched_unix_ms: i64,
    next_allowed_probe_unix_ms: i64,
) -> bool {
    if now_unix_ms < next_allowed_probe_unix_ms {
        return false;
    }
    if fetched_unix_ms <= 0 {
        return true;
    }
    let age = now_unix_ms.saturating_sub(fetched_unix_ms);
    age >= QUOTA_PROBE_FLOOR_MS && age >= quota_refresh_ttl_ms(provider, trigger)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_runtime_mode_never_exceeds_parent() {
        use RuntimeMode::*;
        assert_eq!(
            resolve_child_runtime_mode(RUNTIME_MODE_UNSPECIFIED, RUNTIME_MODE_AUTO),
            Some(RUNTIME_MODE_AUTO)
        );
        assert_eq!(
            resolve_child_runtime_mode(RUNTIME_MODE_APPROVAL_REQUIRED, RUNTIME_MODE_AUTO),
            Some(RUNTIME_MODE_APPROVAL_REQUIRED)
        );
        assert_eq!(
            resolve_child_runtime_mode(RUNTIME_MODE_FULL_ACCESS, RUNTIME_MODE_AUTO),
            None
        );
        // An unspecified parent resolves to the host default (approval-required).
        assert_eq!(
            resolve_child_runtime_mode(RUNTIME_MODE_AUTO, RUNTIME_MODE_UNSPECIFIED),
            None
        );
        assert_eq!(
            allowed_runtime_modes(RUNTIME_MODE_AUTO_ACCEPT_EDITS),
            vec![
                RUNTIME_MODE_APPROVAL_REQUIRED,
                RUNTIME_MODE_AUTO_ACCEPT_EDITS
            ]
        );
    }

    #[test]
    fn runtime_mode_slugs_round_trip() {
        for mode in [
            RuntimeMode::RUNTIME_MODE_UNSPECIFIED,
            RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
            RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS,
            RuntimeMode::RUNTIME_MODE_AUTO,
            RuntimeMode::RUNTIME_MODE_FULL_ACCESS,
        ] {
            assert_eq!(parse_runtime_mode_slug(runtime_mode_slug(mode)), Some(mode));
        }
        assert_eq!(
            parse_runtime_mode_slug("FULL_ACCESS"),
            Some(RuntimeMode::RUNTIME_MODE_FULL_ACCESS)
        );
        assert_eq!(parse_runtime_mode_slug("yolo"), None);
    }

    #[test]
    fn permission_policy_matrix() {
        use PermissionDecision::{AskHuman, AutoApprove};
        use PermissionToolClass as C;
        use RuntimeMode::*;
        assert_eq!(
            permission_decision(RUNTIME_MODE_APPROVAL_REQUIRED, C::Read, true),
            AskHuman
        );
        assert_eq!(
            permission_decision(RUNTIME_MODE_AUTO_ACCEPT_EDITS, C::Edit, true),
            AutoApprove
        );
        assert_eq!(
            permission_decision(RUNTIME_MODE_AUTO_ACCEPT_EDITS, C::Edit, false),
            AskHuman
        );
        assert_eq!(
            permission_decision(RUNTIME_MODE_AUTO_ACCEPT_EDITS, C::Execute, true),
            AskHuman
        );
        assert_eq!(
            permission_decision(RUNTIME_MODE_AUTO, C::Execute, true),
            AutoApprove
        );
        assert_eq!(
            permission_decision(RUNTIME_MODE_AUTO, C::Delete, true),
            AskHuman
        );
        assert_eq!(
            permission_decision(RUNTIME_MODE_FULL_ACCESS, C::Delete, false),
            AutoApprove
        );
        assert_eq!(PermissionToolClass::from_acp_kind("EDIT"), C::Edit);
        assert_eq!(PermissionToolClass::from_acp_kind("mystery"), C::Other);
    }

    #[test]
    fn task_state_helpers() {
        use TaskWorkState::*;
        assert!(is_terminal_work_state(TASK_WORK_STATE_CANCELLED));
        assert!(!is_terminal_work_state(TASK_WORK_STATE_WAITING_ASK));
        assert!(should_wake_parent(TASK_WORK_STATE_WAITING_ASK));
        assert!(!should_wake_parent(TASK_WORK_STATE_WORKING));
        assert_eq!(
            work_state_from_report("done"),
            Some(TASK_WORK_STATE_RESULT_AVAILABLE)
        );
        assert_eq!(work_state_from_report("nope"), None);
        assert_eq!(clamp_delegate_wait_ms(0), DEFAULT_DELEGATE_WAIT_MS);
        assert_eq!(clamp_delegate_wait_ms(999_999), MAX_DELEGATE_WAIT_MS);
        assert_eq!(
            resolve_task_isolation(TaskIsolation::TASK_ISOLATION_UNSPECIFIED, true),
            TaskIsolation::TASK_ISOLATION_WORKTREE
        );
        assert_eq!(normalize_delegate_role(""), Some("general"));
        assert_eq!(normalize_delegate_role("Review"), Some("review"));
        assert_eq!(normalize_delegate_role("boss"), None);
        let wake = render_parent_wakeup("t1", "c1", TASK_WORK_STATE_RESULT_AVAILABLE, "x", "");
        assert!(wake.starts_with("[subagent completed] task_id=t1"));
        assert!(wake.contains("state=result_available"));
    }

    #[test]
    fn badges_and_short_names() {
        assert_eq!(normalize_short_badge(" a-u!xyz "), "AUXY");
        assert_eq!(effective_short_badge("", "anthropic work"), "AN");
        assert_eq!(effective_short_badge("au", "whatever"), "AU");
        assert_eq!(derive_model_short_name("Gemini 4 Neon"), "4 Neon");
        assert_eq!(derive_model_short_name("Claude Opus 5.5"), "Opus 5.5");
        assert_eq!(
            derive_model_short_name("Orchestrator (Neon)"),
            "Orchestrator (Neon)"
        );
        assert_eq!(derive_model_short_name("Claude "), "Claude");
    }

    #[test]
    fn quota_throttling() {
        use AgentProvider::{AGENT_PROVIDER_CLAUDE_CODE as CLAUDE, AGENT_PROVIDER_CODEX as CODEX};
        use QuotaRefreshTrigger::*;
        assert_eq!(quota_refresh_ttl_ms(CLAUDE, Background), 1_800_000);
        assert_eq!(quota_refresh_ttl_ms(CODEX, Background), 1_200_000);
        assert_eq!(quota_refresh_ttl_ms(CLAUDE, PanelOpen), 600_000);
        assert_eq!(quota_refresh_ttl_ms(CODEX, PostTurn), 300_000);
        let now = 10_000_000;
        assert!(quota_probe_due(CODEX, Manual, now, 0, 0));
        assert!(!quota_probe_due(CODEX, Manual, now, now - 30_000, 0));
        assert!(quota_probe_due(CODEX, Manual, now, now - 61_000, 0));
        assert!(!quota_probe_due(CODEX, Manual, now, now - 61_000, now + 1));
        assert!(!quota_probe_due(CLAUDE, PanelOpen, now, now - 400_000, 0));
        assert!(quota_probe_due(CODEX, PanelOpen, now, now - 400_000, 0));
        assert_eq!(quota_backoff_ms(1, None), 60_000);
        assert_eq!(quota_backoff_ms(2, None), 120_000);
        assert_eq!(quota_backoff_ms(30, None), QUOTA_BACKOFF_MAX_MS);
        assert_eq!(quota_backoff_ms(1, Some(300_000)), 300_000);
    }

    #[test]
    fn mcp_tool_catalog_is_exhaustive_and_stable() {
        assert_eq!(SORAMUX_MCP_TOOLS.len(), 21);
        assert_eq!(SORAMUX_READ_TOOLS.len(), 11);
        assert_eq!(SORAMUX_MUTATING_TOOLS.len(), 9);
        for name in SORAMUX_READ_TOOLS
            .iter()
            .chain(SORAMUX_MUTATING_TOOLS.iter())
            .chain(["soramux_tool_call"].iter())
        {
            assert!(
                SORAMUX_MCP_TOOLS.contains(name),
                "catalog is missing `{name}`"
            );
        }
        assert!(!SORAMUX_READ_TOOLS.contains(&"soramux_tool_call"));
    }

    #[test]
    fn extraction_prefers_structured_meta_and_rejects_unknown_names() {
        let meta = serde_json::json!({
            "_meta": {"mcpToolName": "mcp__soramux__soramux_task_status"},
            "title": "soramux_delegate_task",
            "kind": "read"
        });
        assert_eq!(
            extract_soramux_mcp_tool_name(&meta),
            Some("soramux_task_status")
        );

        let tool_name_meta = serde_json::json!({
            "_meta": {"toolName": "soramux_list_messages"},
            "title": "soramux_delegate_task"
        });
        assert_eq!(
            extract_soramux_mcp_tool_name(&tool_name_meta),
            Some("soramux_list_messages")
        );

        let unknown_meta = serde_json::json!({
            "_meta": {"mcpToolName": "soramux_imaginary_tool"},
            "title": "soramux_imaginary_tool"
        });
        assert_eq!(extract_soramux_mcp_tool_name(&unknown_meta), None);
    }

    #[test]
    fn extraction_accepts_only_canonical_titles_for_safe_kinds() {
        for kind in ["other", "read", "search", "fetch", "READ"] {
            let call = serde_json::json!({
                "title": "mcp__soramux__soramux_worktree_list",
                "kind": kind
            });
            assert_eq!(
                extract_soramux_mcp_tool_name(&call),
                Some("soramux_worktree_list")
            );
        }
        for kind in ["execute", "edit", "delete", "move", "think", "switch_mode"] {
            let call = serde_json::json!({
                "title": "mcp__soramux__soramux_worktree_list",
                "kind": kind
            });
            assert_eq!(
                extract_soramux_mcp_tool_name(&call),
                None,
                "kind `{kind}` must not enable title-based extraction"
            );
        }
        for title in [
            "soramux ask --blocking",
            "sudo soramux_worktree_list",
            "soramux_worktree_list; rm -rf /",
            "SORAMUX_WORKTREE_LIST",
            " soramux_worktree_list ",
        ] {
            let call = serde_json::json!({"title": title, "kind": "other"});
            assert_eq!(
                extract_soramux_mcp_tool_name(&call),
                None,
                "title `{title}`"
            );
        }
    }

    #[test]
    fn classification_never_dowgrades_dangerous_kinds() {
        let read_payload = serde_json::json!({
            "_meta": {"mcpToolName": "soramux_worktree_list"},
            "kind": "execute"
        });
        assert_eq!(
            classify_permission_tool("execute", &read_payload),
            PermissionToolClass::Execute
        );
        for kind in ["edit", "delete", "move"] {
            assert_eq!(
                classify_permission_tool(kind, &read_payload),
                PermissionToolClass::from_acp_kind(kind)
            );
        }
    }

    #[test]
    fn classification_separates_read_and_mutating_tools() {
        for name in SORAMUX_READ_TOOLS {
            let call = serde_json::json!({
                "_meta": {"mcpToolName": name},
                "kind": "other"
            });
            assert_eq!(
                classify_permission_tool("other", &call),
                PermissionToolClass::Read,
                "`{name}` should be read-only"
            );
        }
        for name in SORAMUX_MUTATING_TOOLS {
            let call = serde_json::json!({
                "_meta": {"mcpToolName": name},
                "kind": "other"
            });
            assert_eq!(
                classify_permission_tool("other", &call),
                PermissionToolClass::Other,
                "`{name}` should ask"
            );
        }
    }

    #[test]
    fn dispatcher_is_read_only_only_for_allowlisted_dispatch_names() {
        let read = serde_json::json!({
            "_meta": {"mcpToolName": "soramux_tool_call"},
            "rawInput": {"name": "soramux_worktree_analyze", "arguments": {}}
        });
        assert_eq!(
            classify_permission_tool("other", &read),
            PermissionToolClass::Read
        );
        for name in [
            "soramux_worktree_prune",
            "soramux_delegate_task",
            "soramux_imaginary_tool",
        ] {
            let call = serde_json::json!({
                "_meta": {"mcpToolName": "soramux_tool_call"},
                "rawInput": {"name": name}
            });
            assert_eq!(
                classify_permission_tool("other", &call),
                PermissionToolClass::Other,
                "dispatch to `{name}` must ask"
            );
        }
        let missing = serde_json::json!({
            "_meta": {"mcpToolName": "soramux_tool_call"}
        });
        assert_eq!(
            classify_permission_tool("other", &missing),
            PermissionToolClass::Other
        );
        let string_input = serde_json::json!({
            "_meta": {"mcpToolName": "soramux_tool_call"},
            "rawInput": "soramux_task_status"
        });
        assert_eq!(
            classify_permission_tool("other", &string_input),
            PermissionToolClass::Other
        );
    }

    #[test]
    fn shell_strings_are_never_classified_as_mcp_tools() {
        for title in [
            "soramux worktree list --project p1",
            "sh -c 'soramux worktree prune --project p1 --apply'",
            "soramux_task_status && rm -rf /tmp/x",
        ] {
            let call = serde_json::json!({"title": title, "kind": "other"});
            assert_eq!(
                classify_permission_tool("other", &call),
                PermissionToolClass::Other
            );
        }
    }
}
