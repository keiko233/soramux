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
}
