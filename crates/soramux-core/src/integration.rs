//! Pure ADR 0015 tool-integration policy, provider defaults and bundled skills.
//!
//! The daemon supplies profile/runtime facts and applies the resulting
//! [`ResolvedIntegrationPlan`]; this module performs no filesystem I/O.

use std::fmt;
use std::sync::OnceLock;

use sha2::{Digest as _, Sha256};

use crate::CoreError;
use crate::agent::{CustomAgentConfig, IntegrationSettings, ProviderOverrideConfig};
use crate::proto::{
    AgentProvider, AgentTransport, McpSurface, RuntimeKind, RuntimeMode, ToolIntegrationMode,
};

/// Warning emitted when WSL cannot expose a per-session socket proxy.
pub const WSL_DISABLED_WARNING: &str =
    "WSL runtime does not yet expose a per-session soramux socket proxy; tool integration disabled";
/// Warning emitted when a container lacks an in-image `soramux` executable.
pub const CONTAINER_DISABLED_WARNING: &str =
    "Configure SORAMUX_OCI_MCP_COMMAND to enable soramux tool integration inside containers";
/// Warning emitted when MCP/Hybrid had to fall back because no `soramux` binary was resolved.
pub const MCP_COMMAND_MISSING_WARNING: &str =
    "soramux binary was not resolved; MCP/Hybrid tool integration degraded";
/// Warning emitted when an ACP-less PTY session requested MCP/Hybrid.
pub const PTY_DEGRADED_WARNING: &str =
    "PTY transport has no ACP mcpServers channel; MCP/Hybrid tool integration degraded";
/// Warning emitted when a host-home profile cannot auto-install managed skills.
pub const HOST_OVERLAP_WARNING: &str = "Profile uses host provider directory directly; run 'soramux integrate install --scope host' to explicitly install skills";
/// Advisory emitted for Codex CLI-only modes on a sandboxed host runtime.
pub const CODEX_SANDBOX_WARNING: &str = "Codex shell sandbox may block Unix socket connect() to $SORAMUX_SOCKET; MCP (deferred) mode is recommended";
/// Warning emitted when a delegated child would have been disabled.
pub const DELEGATE_DISABLED_WARNING: &str =
    "Delegated subagent tool integration cannot be DISABLED; using the provider-recommended mode";

/// Where the finally selected mode/surface came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationSource {
    /// `CreateSessionRequest.tool_integration_mode`.
    SessionRequest,
    /// `AccountProfile.tool_integration_mode`.
    Profile,
    /// `agents.toml` `[providers.<id>]` / `[custom_agents.<slug>]`.
    ProviderOverride,
    /// `agents.toml` `[integration].default_mode` / `mcp_surface`.
    GlobalDefault,
    /// Compiled-in provider recommendation.
    ProviderRecommendation,
    /// Safety fallback (delegated-subagent safeguard or runtime degradation).
    Fallback,
}

/// Facts needed by the pure resolver. The daemon fills runtime-dependent fields
/// (`mcp_command_resolved`, `ambient_soramux_cli`, `profile_skills_available`,
/// `host_overlap`) without performing I/O in core.
#[expect(
    clippy::struct_excessive_bools,
    reason = "these are independent runtime capability facts supplied by the daemon"
)]
#[derive(Debug, Clone)]
pub struct ToolIntegrationRequest<'a> {
    /// Canonical provider id (`claude_code`, `codex`, `registry:<id>`, `custom:<slug>`, …).
    pub provider_id: &'a str,
    /// Wire provider enum, used when the id is empty.
    pub provider: AgentProvider,
    /// Resolved transport.
    pub transport: AgentTransport,
    /// Session runtime.
    pub runtime_kind: RuntimeKind,
    /// Effective runtime permission mode (for the Codex sandbox advisory).
    pub runtime_mode: RuntimeMode,
    /// Parent session id; non-empty means this is a delegated child.
    pub parent_session_id: &'a str,
    /// Session-level request.
    pub requested_mode: ToolIntegrationMode,
    /// Profile-level preference.
    pub profile_mode: ToolIntegrationMode,
    /// Profile-level MCP surface preference.
    pub profile_surface: McpSurface,
    /// `agents.toml` provider override.
    pub provider_override: Option<&'a ProviderOverrideConfig>,
    /// `agents.toml` custom-agent override (for `custom:<slug>` targets).
    pub custom_agent: Option<&'a CustomAgentConfig>,
    /// `agents.toml` global integration settings.
    pub settings: &'a IntegrationSettings,
    /// `true` when a usable `soramux` executable was resolved.
    pub mcp_command_resolved: bool,
    /// `true` when ambient `PATH` contains a usable `soramux` CLI.
    pub ambient_soramux_cli: bool,
    /// `true` when the target profile already has managed/available skills.
    pub profile_skills_available: bool,
    /// `true` when the profile directory overlaps a host provider home.
    pub host_overlap: bool,
    /// `true` when the operator explicitly installed managed skills in the host home.
    pub host_skills_installed: bool,
}

/// Fully resolved tool-integration plan consumed by runtime/daemon slices.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag drives a different daemon/runtime behavior"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIntegrationPlan {
    /// Session-level requested mode (`UNSPECIFIED` when the request did not
    /// choose one and the mode came from the profile/override/default).
    pub requested_mode: ToolIntegrationMode,
    /// Effective mode after all hard gates and degradations.
    pub effective_mode: ToolIntegrationMode,
    /// Effective MCP surface (`UNSPECIFIED` when MCP is not used).
    pub mcp_surface: McpSurface,
    /// `true` when profile skills are part of the discovery channel.
    pub uses_skills: bool,
    /// `true` when the `soramux` CLI is part of the execution/discovery channel.
    pub uses_cli: bool,
    /// `true` when ACP `mcpServers` should be injected.
    pub uses_mcp: bool,
    /// `true` when a primer/system prompt should be delivered.
    pub uses_primer: bool,
    /// `true` when a scoped session token should be minted.
    pub mint_session_token: bool,
    /// Whether this plan targets a delegated worker (worker MCP tier).
    pub tier: IntegrationTier,
    /// Source of the selected mode.
    pub mode_source: IntegrationSource,
    /// Source of the selected surface.
    pub surface_source: IntegrationSource,
    /// Explicit degradation / advisory warnings in deterministic order.
    pub warnings: Vec<String>,
}

impl ResolvedIntegrationPlan {
    /// Replaces the effective mode after a daemon-side feasibility check (for example
    /// "profile skills could not be materialized") and recomputes the channel flags.
    pub fn set_effective_mode(&mut self, mode: ToolIntegrationMode) {
        self.effective_mode = mode;
        self.uses_skills = uses_skills(mode);
        self.uses_cli = uses_cli(mode);
        self.uses_mcp = uses_mcp(mode);
        self.uses_primer = uses_primer(mode);
        self.mint_session_token =
            !matches!(mode, ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED);
        if !self.uses_mcp {
            self.mcp_surface = McpSurface::MCP_SURFACE_UNSPECIFIED;
        }
    }

    /// Records one warning in deterministic append order.
    pub fn push_warning(&mut self, warning: impl Into<String>) {
        let warning = warning.into();
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }
}

/// MCP role tier (ADR 0015 §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationTier {
    /// Top-level session (`soramux mcp --tier full`).
    Full,
    /// Delegated subagent (`soramux mcp --tier worker`).
    Worker,
}

impl fmt::Display for IntegrationSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SessionRequest => "session request",
            Self::Profile => "account profile",
            Self::ProviderOverride => "agents.toml provider override",
            Self::GlobalDefault => "agents.toml [integration] default",
            Self::ProviderRecommendation => "provider recommendation",
            Self::Fallback => "safety fallback",
        })
    }
}

/// Stable configuration/CLI slug for a mode (`auto`, `hybrid`, `mcp`, `skill-cli`,
/// `prompt-cli`, `disabled`).
#[must_use]
pub const fn tool_integration_mode_slug(mode: ToolIntegrationMode) -> &'static str {
    match mode {
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED => "auto",
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID => "hybrid",
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP => "mcp",
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI => "skill-cli",
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI => "prompt-cli",
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED => "disabled",
    }
}

/// Parses a mode slug (`""`/`auto`/`unspecified` → `UNSPECIFIED`); `None` for unknown values.
#[must_use]
pub fn parse_tool_integration_mode_slug(slug: &str) -> Option<ToolIntegrationMode> {
    match slug.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "" | "auto" | "unspecified" => Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED),
        "hybrid" => Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID),
        "mcp" => Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP),
        "skill-cli" | "skill+cli" => Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI),
        "prompt-cli" | "prompt+cli" => Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI),
        "disabled" | "none" => Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED),
        _ => None,
    }
}

/// Stable MCP-surface slug (`auto`, `all`, `core`, `deferred`).
#[must_use]
pub const fn mcp_surface_slug(surface: McpSurface) -> &'static str {
    match surface {
        McpSurface::MCP_SURFACE_UNSPECIFIED => "auto",
        McpSurface::MCP_SURFACE_ALL => "all",
        McpSurface::MCP_SURFACE_CORE => "core",
        McpSurface::MCP_SURFACE_DEFERRED => "deferred",
    }
}

/// Parses a surface slug (`""`/`auto`/`unspecified` → `UNSPECIFIED`); `None` for unknown values.
#[must_use]
pub fn parse_mcp_surface_slug(slug: &str) -> Option<McpSurface> {
    match slug.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "" | "auto" | "unspecified" => Some(McpSurface::MCP_SURFACE_UNSPECIFIED),
        "all" => Some(McpSurface::MCP_SURFACE_ALL),
        "core" => Some(McpSurface::MCP_SURFACE_CORE),
        "deferred" => Some(McpSurface::MCP_SURFACE_DEFERRED),
        _ => None,
    }
}

/// Built-in recommended mode for a provider/transport pair (ADR 0015 §3.1).
#[must_use]
pub fn recommended_mode_for(provider_id: &str, transport: AgentTransport) -> ToolIntegrationMode {
    if matches!(transport, AgentTransport::AGENT_TRANSPORT_TERMINAL) {
        return ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED;
    }
    if provider_id == "terminal" {
        return ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED;
    }
    if matches!(transport, AgentTransport::AGENT_TRANSPORT_PTY) {
        return ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI;
    }
    match provider_id {
        "claude_code" | "antigravity" | "opencode" => {
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
        }
        "cursor" => ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI,
        // Codex, registry/custom ACP agents, and unknown ids all default to full/deferred MCP.
        _ => ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP,
    }
}

/// Built-in recommended MCP surface for a provider (ADR 0015 §3.1).
#[must_use]
pub fn recommended_surface_for(provider_id: &str) -> McpSurface {
    match provider_id {
        "claude_code" | "antigravity" | "opencode" | "cursor" => McpSurface::MCP_SURFACE_CORE,
        "codex" => McpSurface::MCP_SURFACE_DEFERRED,
        _ => McpSurface::MCP_SURFACE_ALL,
    }
}

/// Human-readable reason for a provider recommendation.
#[must_use]
pub fn recommendation_reason_for(provider_id: &str) -> &'static str {
    match provider_id {
        "claude_code" => {
            "Claude Code supports ACP MCP servers, profile skills and native system prompts"
        }
        "codex" => {
            "Codex shell sandboxes may block UDS connect(); deferred MCP stays outside the shell sandbox"
        }
        "antigravity" => "Antigravity supports MCP servers, managed config/skills and a primer",
        "opencode" => "OpenCode supports ACP MCP servers and XDG-isolated managed skills",
        "cursor" => {
            "Cursor has no verified ACP entrypoint; a CLI cheat-sheet is the honest baseline"
        }
        _ => "registry/custom ACP agents keep the full ACP MCP surface",
    }
}

/// Resolves the effective mode/surface and explicit degradations.
///
/// # Errors
/// Returns [`CoreError::InvalidArgument`] when a non-`UNSPECIFIED` mode is
/// requested for `AGENT_TRANSPORT_TERMINAL`.
#[expect(
    clippy::too_many_lines,
    reason = "the ADR 0015 §3.2 precedence and degradation table is intentionally readable in one function"
)]
pub fn resolve_tool_integration(
    request: &ToolIntegrationRequest<'_>,
) -> Result<ResolvedIntegrationPlan, CoreError> {
    let provider_id = effective_provider_id(request.provider_id, request.provider);
    let terminal = matches!(request.transport, AgentTransport::AGENT_TRANSPORT_TERMINAL);
    if terminal {
        if !matches!(
            request.requested_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED
                | ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
        ) {
            return Err(CoreError::InvalidArgument(format!(
                "tool integration mode `{}` cannot be used with AGENT_TRANSPORT_TERMINAL",
                tool_integration_mode_slug(request.requested_mode)
            )));
        }
        return Ok(terminal_plan(request.requested_mode));
    }

    let mut warnings = Vec::new();
    let (mut mode, mut mode_source) = select_mode(request, &provider_id);
    let (surface, surface_source) = select_surface(request, &provider_id);

    if !request.parent_session_id.is_empty()
        && matches!(mode, ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED)
    {
        mode = recommended_mode_for(&provider_id, request.transport);
        if matches!(
            mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED
                | ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
        ) {
            mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI;
        }
        warnings.push(DELEGATE_DISABLED_WARNING.to_owned());
        mode_source = IntegrationSource::Fallback;
    }

    if matches!(request.runtime_kind, RuntimeKind::RUNTIME_KIND_WSL) {
        mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED;
        mode_source = IntegrationSource::Fallback;
        warnings.push(WSL_DISABLED_WARNING.to_owned());
    } else if is_container_runtime(request.runtime_kind) && !request.mcp_command_resolved {
        mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED;
        mode_source = IntegrationSource::Fallback;
        warnings.push(CONTAINER_DISABLED_WARNING.to_owned());
    }

    if matches!(
        mode,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP
            | ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
    ) && matches!(request.runtime_kind, RuntimeKind::RUNTIME_KIND_HOST)
        && !request.mcp_command_resolved
    {
        if request.ambient_soramux_cli {
            mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI;
            warnings.push(MCP_COMMAND_MISSING_WARNING.to_owned());
        } else {
            mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED;
            warnings.push(MCP_COMMAND_MISSING_WARNING.to_owned());
        }
        mode_source = IntegrationSource::Fallback;
    }

    if matches!(request.transport, AgentTransport::AGENT_TRANSPORT_PTY) {
        match mode {
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID => {
                mode = if request.profile_skills_available {
                    ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI
                } else {
                    ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
                };
                mode_source = IntegrationSource::Fallback;
                warnings.push(PTY_DEGRADED_WARNING.to_owned());
            }
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP => {
                mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI;
                mode_source = IntegrationSource::Fallback;
                warnings.push(PTY_DEGRADED_WARNING.to_owned());
            }
            _ => {}
        }
    }

    if request.host_overlap && !request.host_skills_installed {
        match mode {
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID => {
                mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP;
                mode_source = IntegrationSource::Fallback;
                warnings.push(HOST_OVERLAP_WARNING.to_owned());
            }
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI => {
                mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI;
                mode_source = IntegrationSource::Fallback;
                warnings.push(HOST_OVERLAP_WARNING.to_owned());
            }
            _ => {}
        }
    }

    if provider_id == "codex"
        && matches!(
            mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI
                | ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        )
        && matches!(request.runtime_kind, RuntimeKind::RUNTIME_KIND_HOST)
        && !matches!(request.runtime_mode, RuntimeMode::RUNTIME_MODE_FULL_ACCESS)
    {
        warnings.push(CODEX_SANDBOX_WARNING.to_owned());
    }

    let (surface, surface_source) = if !uses_mcp(mode) {
        (
            McpSurface::MCP_SURFACE_UNSPECIFIED,
            IntegrationSource::Fallback,
        )
    } else if matches!(surface_source, IntegrationSource::ProviderRecommendation) {
        // HYBRID always runs the lean core surface (ADR 0015 §2.1) unless the caller
        // explicitly selected another surface.
        let recommended = if matches!(mode, ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID) {
            McpSurface::MCP_SURFACE_CORE
        } else {
            recommended_surface_for(&provider_id)
        };
        (recommended, IntegrationSource::ProviderRecommendation)
    } else {
        (surface, surface_source)
    };
    let tier = if request.parent_session_id.is_empty() {
        IntegrationTier::Full
    } else {
        IntegrationTier::Worker
    };

    Ok(ResolvedIntegrationPlan {
        requested_mode: request.requested_mode,
        effective_mode: mode,
        mcp_surface: surface,
        uses_skills: uses_skills(mode),
        uses_cli: uses_cli(mode),
        uses_mcp: uses_mcp(mode),
        uses_primer: uses_primer(mode),
        mint_session_token: !matches!(mode, ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED),
        tier,
        mode_source,
        surface_source,
        warnings,
    })
}

fn effective_provider_id(provider_id: &str, provider: AgentProvider) -> String {
    if !provider_id.trim().is_empty() {
        return provider_id.trim().to_owned();
    }
    crate::agent::builtin_provider_id(provider)
        .unwrap_or_default()
        .to_owned()
}

fn terminal_plan(requested_mode: ToolIntegrationMode) -> ResolvedIntegrationPlan {
    ResolvedIntegrationPlan {
        requested_mode,
        effective_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED,
        mcp_surface: McpSurface::MCP_SURFACE_UNSPECIFIED,
        uses_skills: false,
        uses_cli: false,
        uses_mcp: false,
        uses_primer: false,
        mint_session_token: false,
        tier: IntegrationTier::Full,
        mode_source: IntegrationSource::Fallback,
        surface_source: IntegrationSource::Fallback,
        warnings: Vec::new(),
    }
}

fn select_mode(
    request: &ToolIntegrationRequest<'_>,
    provider_id: &str,
) -> (ToolIntegrationMode, IntegrationSource) {
    if !matches!(
        request.requested_mode,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED
    ) {
        return (request.requested_mode, IntegrationSource::SessionRequest);
    }
    if !matches!(
        request.profile_mode,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED
    ) {
        return (request.profile_mode, IntegrationSource::Profile);
    }
    let override_mode = request
        .custom_agent
        .and_then(|agent| agent.tool_integration_mode)
        .or_else(|| {
            request
                .provider_override
                .and_then(|provider| provider.tool_integration_mode)
        })
        .filter(|mode| !matches!(mode, ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED));
    if let Some(mode) = override_mode {
        return (mode, IntegrationSource::ProviderOverride);
    }
    if let Some(mode) = request
        .settings
        .default_mode
        .filter(|mode| !matches!(mode, ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED))
    {
        return (mode, IntegrationSource::GlobalDefault);
    }
    (
        recommended_mode_for(provider_id, request.transport),
        IntegrationSource::ProviderRecommendation,
    )
}

fn select_surface(
    request: &ToolIntegrationRequest<'_>,
    provider_id: &str,
) -> (McpSurface, IntegrationSource) {
    if !matches!(request.profile_surface, McpSurface::MCP_SURFACE_UNSPECIFIED) {
        return (request.profile_surface, IntegrationSource::Profile);
    }
    let override_surface = request
        .custom_agent
        .and_then(|agent| agent.mcp_surface)
        .or_else(|| {
            request
                .provider_override
                .and_then(|provider| provider.mcp_surface)
        })
        .filter(|surface| !matches!(surface, McpSurface::MCP_SURFACE_UNSPECIFIED));
    if let Some(surface) = override_surface {
        return (surface, IntegrationSource::ProviderOverride);
    }
    if let Some(surface) = request
        .settings
        .mcp_surface
        .filter(|surface| !matches!(surface, McpSurface::MCP_SURFACE_UNSPECIFIED))
    {
        return (surface, IntegrationSource::GlobalDefault);
    }
    (
        recommended_surface_for(provider_id),
        IntegrationSource::ProviderRecommendation,
    )
}

/// `true` for modes that inject ACP `mcpServers`.
#[must_use]
pub const fn uses_mcp(mode: ToolIntegrationMode) -> bool {
    matches!(
        mode,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
            | ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP
    )
}

/// `true` for modes that expose the `soramux` CLI.
#[must_use]
pub const fn uses_cli(mode: ToolIntegrationMode) -> bool {
    matches!(
        mode,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
            | ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI
            | ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
    )
}

/// `true` for modes that rely on managed profile skills.
#[must_use]
pub const fn uses_skills(mode: ToolIntegrationMode) -> bool {
    matches!(
        mode,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
            | ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI
    )
}

/// `true` for modes that inject a system prompt / first-turn primer.
#[must_use]
pub const fn uses_primer(mode: ToolIntegrationMode) -> bool {
    !matches!(
        mode,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED
            | ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
    )
}

const fn is_container_runtime(runtime_kind: RuntimeKind) -> bool {
    matches!(
        runtime_kind,
        RuntimeKind::RUNTIME_KIND_PODMAN
            | RuntimeKind::RUNTIME_KIND_DOCKER
            | RuntimeKind::RUNTIME_KIND_APPLE_CONTAINER
    )
}

/// One bundled Agent Skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundledSkill {
    /// Directory name (e.g. `soramux-orchestration`).
    pub name: &'static str,
    /// Primary `SKILL.md` contents.
    pub skill_md: &'static str,
    /// Optional reference files as `(relative path, contents)`.
    pub references: &'static [(&'static str, &'static str)],
}

/// The three managed skills, compiled into `soramux-core`.
pub const BUNDLED_SKILLS: &[BundledSkill] = &[
    BundledSkill {
        name: "soramux-orchestration",
        skill_md: include_str!("../assets/skills/soramux-orchestration/SKILL.md"),
        references: &[(
            "references/cli-and-mcp-reference.md",
            include_str!(
                "../assets/skills/soramux-orchestration/references/cli-and-mcp-reference.md"
            ),
        )],
    },
    BundledSkill {
        name: "soramux-tasks",
        skill_md: include_str!("../assets/skills/soramux-tasks/SKILL.md"),
        references: &[],
    },
    BundledSkill {
        name: "soramux-worktree",
        skill_md: include_str!("../assets/skills/soramux-worktree/SKILL.md"),
        references: &[],
    },
];

/// Deterministic SHA-256 over every bundled skill path and byte.
pub const SKILL_BUNDLE_HASH: &str =
    "2594dfb55f0aa4077107af7a7dcfdbd1d9da3c7d86af8d1baef399ac532bd736";

/// Computes the deterministic SHA-256 over every bundled skill path and byte.
pub fn skill_bundle_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| {
        let mut hasher = Sha256::new();
        for skill in BUNDLED_SKILLS {
            hasher.update(skill.name.as_bytes());
            hasher.update(b"\0");
            hasher.update(skill.skill_md.as_bytes());
            for (path, contents) in skill.references {
                hasher.update(path.as_bytes());
                hasher.update(b"\0");
                hasher.update(contents.as_bytes());
            }
        }
        hex_lower(&hasher.finalize())
    })
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        out.push(char::from_digit(u32::from(*byte) >> 4, 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(*byte) & 0x0f, 16).unwrap_or('0'));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_request<'a>(
        settings: &'a IntegrationSettings,
        provider_override: Option<&'a ProviderOverrideConfig>,
    ) -> ToolIntegrationRequest<'a> {
        ToolIntegrationRequest {
            provider_id: "claude_code",
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            transport: AgentTransport::AGENT_TRANSPORT_ACP,
            runtime_kind: RuntimeKind::RUNTIME_KIND_HOST,
            runtime_mode: RuntimeMode::RUNTIME_MODE_AUTO,
            parent_session_id: "",
            requested_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED,
            profile_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED,
            profile_surface: McpSurface::MCP_SURFACE_UNSPECIFIED,
            provider_override,
            custom_agent: None,
            settings,
            mcp_command_resolved: true,
            ambient_soramux_cli: true,
            profile_skills_available: true,
            host_overlap: false,
            host_skills_installed: false,
        }
    }

    #[test]
    fn slugs_roundtrip() {
        for mode in [
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED,
        ] {
            assert_eq!(
                parse_tool_integration_mode_slug(tool_integration_mode_slug(mode)),
                Some(mode)
            );
        }
        for surface in [
            McpSurface::MCP_SURFACE_UNSPECIFIED,
            McpSurface::MCP_SURFACE_ALL,
            McpSurface::MCP_SURFACE_CORE,
            McpSurface::MCP_SURFACE_DEFERRED,
        ] {
            assert_eq!(
                parse_mcp_surface_slug(mcp_surface_slug(surface)),
                Some(surface)
            );
        }
        assert_eq!(
            parse_tool_integration_mode_slug("none"),
            Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED)
        );
        assert_eq!(parse_tool_integration_mode_slug("bogus"), None);
    }

    #[test]
    fn provider_recommendations_match_adr() {
        let acp = AgentTransport::AGENT_TRANSPORT_ACP;
        assert_eq!(
            recommended_mode_for("claude_code", acp),
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
        );
        assert_eq!(
            recommended_mode_for("codex", acp),
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP
        );
        assert_eq!(
            recommended_mode_for("antigravity", acp),
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
        );
        assert_eq!(
            recommended_mode_for("opencode", acp),
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
        );
        assert_eq!(
            recommended_mode_for("cursor", acp),
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        );
        assert_eq!(
            recommended_mode_for("registry:goose", acp),
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP
        );
        assert_eq!(
            recommended_surface_for("claude_code"),
            McpSurface::MCP_SURFACE_CORE
        );
        assert_eq!(
            recommended_surface_for("codex"),
            McpSurface::MCP_SURFACE_DEFERRED
        );
        assert_eq!(
            recommended_surface_for("registry:goose"),
            McpSurface::MCP_SURFACE_ALL
        );
        assert_eq!(
            recommended_mode_for("codex", AgentTransport::AGENT_TRANSPORT_PTY),
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        );
        assert_eq!(
            recommended_mode_for("codex", AgentTransport::AGENT_TRANSPORT_TERMINAL),
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
        );
    }

    #[test]
    fn precedence_is_session_then_profile_then_override_then_default_then_recommendation() {
        let settings = IntegrationSettings {
            default_mode: Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI),
            ..Default::default()
        };
        let override_cfg = ProviderOverrideConfig {
            tool_integration_mode: Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP),
            mcp_surface: Some(McpSurface::MCP_SURFACE_ALL),
            ..Default::default()
        };
        let mut request = base_request(&settings, Some(&override_cfg));
        request.requested_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
        );
        assert_eq!(plan.mode_source, IntegrationSource::SessionRequest);

        let mut request = base_request(&settings, Some(&override_cfg));
        request.profile_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        );
        assert_eq!(plan.mode_source, IntegrationSource::Profile);

        let request = base_request(&settings, Some(&override_cfg));
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP
        );
        assert_eq!(plan.mode_source, IntegrationSource::ProviderOverride);
        assert_eq!(plan.mcp_surface, McpSurface::MCP_SURFACE_ALL);
        assert_eq!(plan.surface_source, IntegrationSource::ProviderOverride);

        let request = base_request(&settings, None);
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI
        );
        assert_eq!(plan.mode_source, IntegrationSource::GlobalDefault);

        let settings = IntegrationSettings::default();
        let request = base_request(&settings, None);
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
        );
        assert_eq!(plan.mode_source, IntegrationSource::ProviderRecommendation);
        assert_eq!(plan.mcp_surface, McpSurface::MCP_SURFACE_CORE);
        assert_eq!(
            plan.surface_source,
            IntegrationSource::ProviderRecommendation
        );

        // A non-MCP mode clears the surface even when an override was set.
        let mut request = base_request(&settings, Some(&override_cfg));
        request.profile_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(plan.mcp_surface, McpSurface::MCP_SURFACE_UNSPECIFIED);
        assert!(!plan.uses_mcp);
        assert!(plan.uses_cli);
        assert!(plan.uses_primer);
    }

    #[test]
    fn custom_agent_override_participates_in_mode_and_surface_precedence() {
        let settings = IntegrationSettings {
            default_mode: Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI),
            mcp_surface: Some(McpSurface::MCP_SURFACE_CORE),
            ..Default::default()
        };
        let custom = CustomAgentConfig {
            slug: "acme".to_owned(),
            display_name: "Acme".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_ACP,
            command: vec!["acme-agent".to_owned()],
            env: std::collections::BTreeMap::new(),
            config_dir_env: None,
            from_config_file: true,
            tool_integration_mode: Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP),
            mcp_surface: Some(McpSurface::MCP_SURFACE_DEFERRED),
            skill_dir: None,
        };
        let mut request = base_request(&settings, None);
        request.provider_id = "custom:acme";
        request.provider = AgentProvider::AGENT_PROVIDER_CUSTOM;
        request.custom_agent = Some(&custom);
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP
        );
        assert_eq!(plan.mode_source, IntegrationSource::ProviderOverride);
        assert_eq!(plan.mcp_surface, McpSurface::MCP_SURFACE_DEFERRED);
        assert_eq!(plan.surface_source, IntegrationSource::ProviderOverride);

        // Profile and session still outrank the custom-agent override.
        let mut request = base_request(&settings, None);
        request.provider_id = "custom:acme";
        request.provider = AgentProvider::AGENT_PROVIDER_CUSTOM;
        request.custom_agent = Some(&custom);
        request.profile_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        );
        assert_eq!(plan.mode_source, IntegrationSource::Profile);
    }

    #[test]
    fn terminal_and_pty_gates_are_explicit() {
        let settings = IntegrationSettings::default();
        let mut request = base_request(&settings, None);
        request.requested_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP;
        request.transport = AgentTransport::AGENT_TRANSPORT_TERMINAL;
        assert!(resolve_tool_integration(&request).is_err());

        let mut request = base_request(&settings, None);
        request.requested_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED;
        request.transport = AgentTransport::AGENT_TRANSPORT_TERMINAL;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
        );

        let mut request = base_request(&settings, None);
        request.transport = AgentTransport::AGENT_TRANSPORT_TERMINAL;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
        );
        assert!(!plan.mint_session_token);

        let mut request = base_request(&settings, None);
        request.transport = AgentTransport::AGENT_TRANSPORT_PTY;
        request.provider_id = "codex";
        request.provider = AgentProvider::AGENT_PROVIDER_CODEX;
        request.profile_skills_available = true;
        request.runtime_mode = RuntimeMode::RUNTIME_MODE_FULL_ACCESS;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        );
        // PTY already recommends PROMPT_CLI, so no degradation warning is needed.
        assert_eq!(plan.warnings, Vec::<String>::new());

        let mut request = base_request(&settings, None);
        request.transport = AgentTransport::AGENT_TRANSPORT_PTY;
        request.requested_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        );
        assert_eq!(plan.warnings, vec![PTY_DEGRADED_WARNING.to_owned()]);

        let mut request = base_request(&settings, None);
        request.transport = AgentTransport::AGENT_TRANSPORT_PTY;
        request.requested_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID;
        request.profile_skills_available = false;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        );
        assert_eq!(plan.warnings, vec![PTY_DEGRADED_WARNING.to_owned()]);

        let mut request = base_request(&settings, None);
        request.transport = AgentTransport::AGENT_TRANSPORT_PTY;
        request.requested_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI
        );
        assert_eq!(plan.warnings, vec![PTY_DEGRADED_WARNING.to_owned()]);
    }

    #[test]
    fn surface_precedence_and_mode_capability_matrix() {
        let settings = IntegrationSettings {
            default_mode: Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP),
            mcp_surface: Some(McpSurface::MCP_SURFACE_ALL),
            ..Default::default()
        };
        let override_cfg = ProviderOverrideConfig {
            mcp_surface: Some(McpSurface::MCP_SURFACE_DEFERRED),
            ..Default::default()
        };
        let mut request = base_request(&settings, Some(&override_cfg));
        request.profile_surface = McpSurface::MCP_SURFACE_CORE;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(plan.mcp_surface, McpSurface::MCP_SURFACE_CORE);
        assert_eq!(plan.surface_source, IntegrationSource::Profile);

        let request = base_request(&settings, Some(&override_cfg));
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(plan.mcp_surface, McpSurface::MCP_SURFACE_DEFERRED);
        assert_eq!(plan.surface_source, IntegrationSource::ProviderOverride);

        let request = base_request(&settings, None);
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(plan.mcp_surface, McpSurface::MCP_SURFACE_ALL);
        assert_eq!(plan.surface_source, IntegrationSource::GlobalDefault);

        // HYBRID on a provider whose default surface is `all` still runs the lean core
        // surface unless the caller explicitly picked one (ADR 0015 §2.1).
        let default_settings = IntegrationSettings::default();
        let mut request = base_request(&default_settings, None);
        request.provider_id = "registry:goose";
        request.provider = AgentProvider::AGENT_PROVIDER_CUSTOM;
        request.profile_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(plan.mcp_surface, McpSurface::MCP_SURFACE_CORE);
        assert_eq!(
            plan.surface_source,
            IntegrationSource::ProviderRecommendation
        );

        let settings = IntegrationSettings::default();
        for (mode, mcp, skills, cli, primer, token) in [
            (
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID,
                true,
                true,
                true,
                true,
                true,
            ),
            (
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP,
                true,
                false,
                false,
                true,
                true,
            ),
            (
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI,
                false,
                true,
                true,
                true,
                true,
            ),
            (
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI,
                false,
                false,
                true,
                true,
                true,
            ),
            (
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED,
                false,
                false,
                false,
                false,
                false,
            ),
        ] {
            let mut request = base_request(&settings, None);
            request.profile_mode = mode;
            let plan = resolve_tool_integration(&request).unwrap();
            assert_eq!(plan.uses_mcp, mcp, "uses_mcp for {mode:?}");
            assert_eq!(plan.uses_skills, skills, "uses_skills for {mode:?}");
            assert_eq!(plan.uses_cli, cli, "uses_cli for {mode:?}");
            assert_eq!(plan.uses_primer, primer, "uses_primer for {mode:?}");
            assert_eq!(plan.mint_session_token, token, "token for {mode:?}");
            assert_eq!(
                plan.mcp_surface,
                if mcp {
                    recommended_surface_for("claude_code")
                } else {
                    McpSurface::MCP_SURFACE_UNSPECIFIED
                }
            );
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one table-driven test covers every ADR 0015 §3.2 runtime degradation"
    )]
    fn runtime_degradations_are_explicit_and_ordered() {
        let settings = IntegrationSettings::default();
        let mut request = base_request(&settings, None);
        request.provider_id = "codex";
        request.provider = AgentProvider::AGENT_PROVIDER_CODEX;
        request.runtime_kind = RuntimeKind::RUNTIME_KIND_WSL;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
        );
        assert_eq!(plan.warnings, vec![WSL_DISABLED_WARNING.to_owned()]);

        let mut request = base_request(&settings, None);
        request.runtime_kind = RuntimeKind::RUNTIME_KIND_PODMAN;
        request.mcp_command_resolved = false;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
        );
        assert_eq!(plan.warnings, vec![CONTAINER_DISABLED_WARNING.to_owned()]);

        let mut request = base_request(&settings, None);
        request.runtime_kind = RuntimeKind::RUNTIME_KIND_DOCKER;
        request.mcp_command_resolved = true;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
        );
        assert_eq!(plan.warnings, Vec::<String>::new());

        let mut request = base_request(&settings, None);
        request.mcp_command_resolved = false;
        request.ambient_soramux_cli = false;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
        );

        let mut request = base_request(&settings, None);
        request.mcp_command_resolved = false;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        );

        let mut request = base_request(&settings, None);
        request.host_overlap = true;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP
        );
        assert!(plan.warnings.contains(&HOST_OVERLAP_WARNING.to_owned()));

        let mut request = base_request(&settings, None);
        request.host_overlap = true;
        request.host_skills_installed = true;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
        );
        assert!(!plan.warnings.contains(&HOST_OVERLAP_WARNING.to_owned()));

        let mut request = base_request(&settings, None);
        request.provider_id = "cursor";
        request.provider = AgentProvider::AGENT_PROVIDER_CURSOR;
        request.profile_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI;
        request.host_overlap = true;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        );
        assert!(plan.warnings.contains(&HOST_OVERLAP_WARNING.to_owned()));

        let mut request = base_request(&settings, None);
        request.provider_id = "cursor";
        request.provider = AgentProvider::AGENT_PROVIDER_CURSOR;
        request.profile_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI;
        request.host_overlap = true;
        request.host_skills_installed = true;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI
        );
        assert!(!plan.warnings.contains(&HOST_OVERLAP_WARNING.to_owned()));

        let mut request = base_request(&settings, None);
        request.provider_id = "codex";
        request.provider = AgentProvider::AGENT_PROVIDER_CODEX;
        request.profile_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI;
        request.runtime_mode = RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        );
        assert!(plan.warnings.contains(&CODEX_SANDBOX_WARNING.to_owned()));

        // FULL_ACCESS removes the advisory but keeps the explicitly requested mode.
        request.runtime_mode = RuntimeMode::RUNTIME_MODE_FULL_ACCESS;
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        );
        assert!(!plan.warnings.contains(&CODEX_SANDBOX_WARNING.to_owned()));
    }

    #[test]
    fn delegated_child_disabled_gets_provider_recommendation() {
        let settings = IntegrationSettings {
            default_mode: Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED),
            ..Default::default()
        };
        let mut request = base_request(&settings, None);
        request.parent_session_id = "parent";
        let plan = resolve_tool_integration(&request).unwrap();
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
        );
        assert_eq!(plan.mode_source, IntegrationSource::Fallback);
        assert_eq!(plan.tier, IntegrationTier::Worker);
        assert!(
            plan.warnings
                .contains(&DELEGATE_DISABLED_WARNING.to_owned())
        );
    }

    #[test]
    fn bundled_skill_hash_is_deterministic_and_skills_fit_budget() {
        let first = skill_bundle_hash();
        assert_eq!(first.len(), 64);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(first, SKILL_BUNDLE_HASH);
        assert_eq!(first, skill_bundle_hash());
        let total: usize = BUNDLED_SKILLS
            .iter()
            .map(|skill| {
                skill.skill_md.len()
                    + skill
                        .references
                        .iter()
                        .map(|(path, contents)| path.len() + contents.len())
                        .sum::<usize>()
            })
            .sum();
        assert!(
            (14_000..=17_000).contains(&total),
            "bundle total was {total}"
        );
    }

    #[test]
    fn skills_mention_only_real_agent_tool_names() {
        let allowed = [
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
        for skill in BUNDLED_SKILLS {
            for text in std::iter::once(skill.skill_md)
                .chain(skill.references.iter().map(|(_, contents)| *contents))
            {
                for (index, _) in text.match_indices("soramux_") {
                    let tail = &text[index..];
                    let name = tail
                        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .next()
                        .unwrap_or_default();
                    assert!(
                        allowed.contains(&name),
                        "skill mentions unknown tool name `{name}`"
                    );
                }
            }
        }
    }
}
