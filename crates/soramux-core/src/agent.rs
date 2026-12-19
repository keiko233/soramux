//! Agent provider registry and transport resolution.
//!
//! soramux is **ACP-native** (docs/adr/0006-acp-native-agent-integration.md):
//! whenever a provider exposes an Agent Client Protocol entrypoint, soramuxd
//! drives it as an ACP client over stdio. The raw PTY/TUI transport is the
//! fallback for agents without ACP support and for custom commands.
//!
//! The defaults below are pure data; the daemon overlays user configuration and
//! detection results (`ClusterInfoResponse.detected_agents`) on top of them.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use crate::CoreError;
use crate::proto::{
    AgentProvider, AgentTransport, McpSurface, ResolutionSource, ToolIntegrationMode,
};

/// Default official ACP Registry URL (ADR 0010 §4.1).
pub const DEFAULT_ACP_REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

/// Compiled-in pinned npm package for the Claude Code ACP adapter (ADR 0010 §3.1).
pub const PINNED_CLAUDE_ADAPTER_PACKAGE: &str = "@agentclientprotocol/claude-agent-acp";
/// Compiled-in pinned version for the Claude Code ACP adapter (ADR 0010 §3.1).
pub const PINNED_CLAUDE_ADAPTER_VERSION: &str = "0.114.0";

/// Compiled-in pinned npm package for the Codex CLI ACP adapter (ADR 0010 §3.1).
pub const PINNED_CODEX_ADAPTER_PACKAGE: &str = "@agentclientprotocol/codex-acp";
/// Compiled-in pinned version for the Codex CLI ACP adapter (ADR 0010 §3.1).
pub const PINNED_CODEX_ADAPTER_VERSION: &str = "2.13.0";

/// Canonical `provider_id` for standalone operator Terminal sessions (ADR 0010 §3.1).
pub const TERMINAL_PROVIDER_ID: &str = "terminal";

/// Maximum length in bytes of a validated path/key identifier segment (ADR 0010 §4.2).
pub const MAX_IDENTIFIER_SEGMENT_LEN: usize = 64;

/// Returns the canonical string `provider_id` for a built-in [`AgentProvider`], or `None` for
/// `AGENT_PROVIDER_CUSTOM` and `AGENT_PROVIDER_UNSPECIFIED` (ADR 0010 §3.1).
#[must_use]
pub const fn builtin_provider_id(provider: AgentProvider) -> Option<&'static str> {
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => Some("claude_code"),
        AgentProvider::AGENT_PROVIDER_CODEX => Some("codex"),
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => Some("antigravity"),
        AgentProvider::AGENT_PROVIDER_OPENCODE => Some("opencode"),
        AgentProvider::AGENT_PROVIDER_CURSOR => Some("cursor"),
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => None,
    }
}

/// Maps a canonical built-in `provider_id` back to its [`AgentProvider`] enum variant.
#[must_use]
pub fn builtin_provider_from_id(id: &str) -> Option<AgentProvider> {
    match id {
        "claude_code" => Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE),
        "codex" => Some(AgentProvider::AGENT_PROVIDER_CODEX),
        "antigravity" => Some(AgentProvider::AGENT_PROVIDER_ANTIGRAVITY),
        "opencode" => Some(AgentProvider::AGENT_PROVIDER_OPENCODE),
        "cursor" => Some(AgentProvider::AGENT_PROVIDER_CURSOR),
        _ => None,
    }
}

/// Returns `true` when `id` is one of the five canonical built-in provider ids.
#[must_use]
pub fn is_builtin_provider_id(id: &str) -> bool {
    builtin_provider_from_id(id).is_some()
}

/// Validates a path- or key-forming identifier segment (registry `id`, `version`, binary `target`,
/// custom-agent `slug`, or derived `provider_slug`) against `^[a-z0-9][a-z0-9._-]{0,63}$`,
/// rejecting `.`, `..`, path separators, colons, uppercase characters, and empty or oversized
/// values (ADR 0010 §4.2).
#[must_use]
pub fn is_valid_identifier_segment(segment: &str) -> bool {
    if segment.is_empty()
        || segment.len() > MAX_IDENTIFIER_SEGMENT_LEN
        || segment == "."
        || segment == ".."
    {
        return false;
    }
    let bytes = segment.as_bytes();
    let first_ok = bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit();
    if !first_ok {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validates an identifier segment and returns a [`CoreError::InvalidId`] describing why it was
/// rejected (ADR 0010 §4.2).
///
/// # Errors
/// Returns [`CoreError::InvalidId`] if `segment` does not match `^[a-z0-9][a-z0-9._-]{0,63}$` or
/// equals `.`/`..`.
pub fn validate_identifier_segment(kind: &'static str, segment: &str) -> Result<(), CoreError> {
    let invalid = |reason| CoreError::InvalidId {
        kind,
        value: segment.to_owned(),
        reason,
    };
    if segment.is_empty() {
        return Err(invalid("must not be empty"));
    }
    if segment == "." || segment == ".." {
        return Err(invalid("must not be `.` or `..`"));
    }
    if segment.len() > MAX_IDENTIFIER_SEGMENT_LEN {
        return Err(invalid("longer than 64 bytes"));
    }
    let bytes = segment.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return Err(invalid("must start with [a-z0-9]"));
    }
    if !bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(invalid("contains characters outside [a-z0-9._-]"));
    }
    Ok(())
}

/// Parsed, validated canonical `provider_id` (ADR 0010 §3.1, §4.2).
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ProviderId {
    /// One of the five built-in providers (`claude_code`, `codex`, `antigravity`, `opencode`, `cursor`).
    Builtin(AgentProvider),
    /// An ACP Registry agent (`registry:<id>`).
    Registry(String),
    /// A user-defined custom agent (`custom:<slug>`).
    Custom(String),
    /// Standalone operator Terminal session (`terminal`).
    Terminal,
}

impl ProviderId {
    /// Prefix for ACP Registry provider ids.
    pub const REGISTRY_PREFIX: &'static str = "registry:";
    /// Prefix for user-defined custom agent provider ids.
    pub const CUSTOM_PREFIX: &'static str = "custom:";

    /// Parses and validates a canonical `provider_id` string.
    ///
    /// Both the inner segment (`<id>` / `<slug>`) and the derived [`Self::provider_slug`] are
    /// validated against `^[a-z0-9][a-z0-9._-]{0,63}$` (ADR 0010 §4.2).
    ///
    /// # Errors
    /// Returns [`CoreError::InvalidId`] if `raw` is not a recognized canonical provider id or
    /// contains an invalid segment.
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        if let Some(provider) = builtin_provider_from_id(raw) {
            return Ok(Self::Builtin(provider));
        }
        if raw == TERMINAL_PROVIDER_ID {
            return Ok(Self::Terminal);
        }
        if let Some(id) = raw.strip_prefix(Self::REGISTRY_PREFIX) {
            validate_identifier_segment("registry agent", id)?;
            let parsed = Self::Registry(id.to_owned());
            validate_identifier_segment("provider slug", &parsed.provider_slug())?;
            return Ok(parsed);
        }
        if let Some(slug) = raw.strip_prefix(Self::CUSTOM_PREFIX) {
            validate_identifier_segment("custom agent", slug)?;
            let parsed = Self::Custom(slug.to_owned());
            validate_identifier_segment("provider slug", &parsed.provider_slug())?;
            return Ok(parsed);
        }
        Err(CoreError::InvalidId {
            kind: "provider",
            value: raw.to_owned(),
            reason: "expected built-in id, `registry:<id>`, `custom:<slug>`, or `terminal`",
        })
    }

    /// Wraps a built-in [`AgentProvider`], returning `None` for `CUSTOM` or `UNSPECIFIED`.
    #[must_use]
    pub const fn from_builtin(provider: AgentProvider) -> Option<Self> {
        if builtin_provider_id(provider).is_some() {
            Some(Self::Builtin(provider))
        } else {
            None
        }
    }

    /// Returns the wire [`AgentProvider`] enum variant for this id (`AGENT_PROVIDER_CUSTOM` for
    /// `registry:*`, `custom:*`, and `terminal`).
    #[must_use]
    pub const fn agent_provider(&self) -> AgentProvider {
        match self {
            Self::Builtin(provider) => *provider,
            Self::Registry(_) | Self::Custom(_) | Self::Terminal => {
                AgentProvider::AGENT_PROVIDER_CUSTOM
            }
        }
    }

    /// Returns `true` if this id refers to a built-in provider.
    #[must_use]
    pub const fn is_builtin(&self) -> bool {
        matches!(self, Self::Builtin(_))
    }

    /// Returns `true` if this id refers to an ACP Registry agent (`registry:<id>`).
    #[must_use]
    pub const fn is_registry(&self) -> bool {
        matches!(self, Self::Registry(_))
    }

    /// Returns `true` if this id refers to a custom agent (`custom:<slug>`).
    #[must_use]
    pub const fn is_custom(&self) -> bool {
        matches!(self, Self::Custom(_))
    }

    /// Returns `true` if this id is `"terminal"`.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Terminal)
    }

    /// Returns the canonical string form (`"claude_code"`, `"registry:<id>"`, `"custom:<slug>"`,
    /// or `"terminal"`).
    #[must_use]
    pub fn as_canonical(&self) -> String {
        self.to_string()
    }

    /// Returns the filesystem-safe slug derived from this id by replacing `:` with `-`
    /// (e.g. `"registry:goose"` -> `"registry-goose"`, `"custom:my-agent"` -> `"custom-my-agent"`).
    #[must_use]
    pub fn provider_slug(&self) -> String {
        match self {
            Self::Builtin(provider) => builtin_provider_id(*provider)
                .unwrap_or_default()
                .to_owned(),
            Self::Registry(id) => format!("registry-{id}"),
            Self::Custom(slug) => format!("custom-{slug}"),
            Self::Terminal => TERMINAL_PROVIDER_ID.to_owned(),
        }
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Builtin(provider) => {
                f.write_str(builtin_provider_id(*provider).unwrap_or_default())
            }
            Self::Registry(id) => write!(f, "{}{id}", Self::REGISTRY_PREFIX),
            Self::Custom(slug) => write!(f, "{}{slug}", Self::CUSTOM_PREFIX),
            Self::Terminal => f.write_str(TERMINAL_PROVIDER_ID),
        }
    }
}

/// Validates a canonical `provider_id` string and returns its filesystem-safe slug (`:` -> `-`).
///
/// # Errors
/// Returns [`CoreError::InvalidId`] if `provider_id` is not a valid [`ProviderId`].
pub fn provider_slug(provider_id: &str) -> Result<String, CoreError> {
    ProviderId::parse(provider_id).map(|id| id.provider_slug())
}

/// Distribution mechanism for an ACP Registry or built-in adapter (ADR 0010 §3.2, §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdapterDistributionKind {
    /// Prebuilt platform binary archive or raw executable.
    Binary,
    /// Node/npm package installed into `<data_dir>/tools/<id>/<version>/npm/`.
    Npx,
    /// Python `uv` tool/venv installed into `<data_dir>/tools/<id>/<version>/venv/`.
    Uvx,
}

impl AdapterDistributionKind {
    /// Canonical lowercase wire/storage representation (`"binary"`, `"npx"`, `"uvx"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Binary => "binary",
            Self::Npx => "npx",
            Self::Uvx => "uvx",
        }
    }

    /// Parses a lowercase distribution kind string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "binary" => Some(Self::Binary),
            "npx" => Some(Self::Npx),
            "uvx" => Some(Self::Uvx),
            _ => None,
        }
    }
}

/// Wire protocol spoken by a resolved ACP-compatible entrypoint (ADR 0006, ADR 0022).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum AcpTransportFlavor {
    /// Standard Agent Client Protocol v1 via the official `agent-client-protocol` SDK.
    #[default]
    NativeAcp,
    /// Built-in Rust bridge driving `codex app-server --listen stdio://` directly (ADR 0022).
    CodexAppServer,
    /// Built-in Rust bridge driving `claude -p --input-format stream-json --output-format stream-json`
    /// directly (ADR 0022).
    ClaudeStreamJson,
}

impl AcpTransportFlavor {
    /// Canonical lowercase identifier used in `adapter_identity` and logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NativeAcp => "native_acp",
            Self::CodexAppServer => "codex_app_server",
            Self::ClaudeStreamJson => "claude_stream_json",
        }
    }

    /// Returns `true` when this flavor is a built-in direct CLI protocol bridge (ADR 0022).
    #[must_use]
    pub const fn is_direct_cli(self) -> bool {
        !matches!(self, Self::NativeAcp)
    }
}

/// Concrete ACP launch plan produced by the resolver and shared between session launches and
/// capability probes (ADR 0010 §3.6.1, ADR 0022).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAcpEntrypoint {
    /// Canonical provider id (`"claude_code"`, `"registry:goose"`, `"custom:my-agent"`).
    pub provider_id: String,
    /// Profile-independent argv (e.g. `["node", "<tools>/.../dist/index.js"]`).
    pub argv: Vec<String>,
    /// Resolver-owned runner vars (`NO_BROWSER`, `npm_config_*`, `UV_*`): layer 2 of §3.3.5.
    pub env: BTreeMap<String, String>,
    /// Tier 1 override env (`agents.toml` / `custom_agents.env`): layer 4 of §3.3.5.
    pub override_env: BTreeMap<String, String>,
    /// Custom/registry agent config-dir env var name (§3.4.2).
    pub config_dir_env: Option<String>,
    /// From `[acp].node_bin_dir`; prepended to child `PATH` (§3.3.4).
    pub node_bin_dir: Option<PathBuf>,
    /// Resolution tier that produced this entrypoint.
    pub source: ResolutionSource,
    /// Wire protocol flavor (official ACP SDK vs built-in direct CLI bridge).
    pub flavor: AcpTransportFlavor,
    /// Stable adapter identity (e.g. `"npm:@agentclientprotocol/claude-agent-acp@0.114.0"`,
    /// `"direct-cli:codex-app-server"`, `"binary:goose@1.2.0"`, `"path"`).
    pub adapter_identity: String,
    /// Files whose `stat` metadata feeds `binary_fingerprint` (entry script, `node`, binary).
    pub fingerprint_paths: Vec<PathBuf>,
}

/// Outcome of resolving an ACP entrypoint for a catalog entry (ADR 0010 §3.6.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpResolution {
    /// A launchable ACP entrypoint was resolved.
    Resolved(ResolvedAcpEntrypoint),
    /// No ACP entrypoint could be resolved.
    Unavailable {
        /// Human-readable remediation hint surfaced on `DetectedAgent` / `AgentCapability`.
        install_hint: String,
        /// Whether a pinned Tier 4 runner (`npx` / `uvx`) is available on this host.
        runner_available: bool,
    },
}

/// Global `[acp]` and `[terminal]` settings loaded from `<data_dir>/agents.toml` (ADR 0010 §4.1,
/// §5.3.4).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AcpCatalogSettings {
    /// ACP Registry JSON endpoint URL.
    pub registry_url: String,
    /// Allow Tier 4 pinned `npx` / `uvx` runner fallback when Tier 3 cache is absent.
    pub auto_runner_fallback: bool,
    /// Allow `AGENT_TRANSPORT_UNSPECIFIED` to fall back to PTY (defaults to `false` in Milestone 2+).
    pub allow_pty_fallback: bool,
    /// Optional Node bin directory prepended to child `PATH` on `HostDriver`.
    pub node_bin_dir: Option<PathBuf>,
    /// Optional npm registry mirror URL written into soramux's isolated `npmrc`.
    pub npm_registry: Option<String>,
    /// Whether profile-bound operator/terminal shells source user rc files (`[terminal]`).
    pub source_rc_files: bool,
}

impl Default for AcpCatalogSettings {
    fn default() -> Self {
        Self {
            registry_url: DEFAULT_ACP_REGISTRY_URL.to_owned(),
            auto_runner_fallback: true,
            allow_pty_fallback: false,
            node_bin_dir: None,
            npm_registry: None,
            source_rc_files: false,
        }
    }
}

/// Per-provider override loaded from `[providers.<provider_id>]` in `agents.toml` (ADR 0010 §4.1).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ProviderOverrideConfig {
    /// Explicit Tier 1 ACP argv override on the host.
    pub acp_command: Option<Vec<String>>,
    /// Explicit ACP argv override inside container runtimes (§3.5).
    pub container_acp_command: Option<Vec<String>>,
    /// Extra Tier 1 env overrides (layer 4 of §3.3.5).
    pub env: BTreeMap<String, String>,
    /// Exact adapter version pin overriding the compiled-in default.
    pub adapter_version: Option<String>,
    /// Opt-in to pass host `CODEX_PATH` to `codex-acp` (§3.3.3).
    pub use_host_codex_binary: bool,
    /// Optional `[providers.<id>].direct_cli` toggle controlling the Tier 2.5 direct CLI bridge
    /// (ADR 0022; `None` keeps the built-in default: enabled for `codex` and `claude_code`).
    pub direct_cli: Option<bool>,
    /// Optional `[providers.<id>].tool_integration_mode` (`auto|hybrid|mcp|skill-cli|prompt-cli|disabled`).
    pub tool_integration_mode: Option<ToolIntegrationMode>,
    /// Optional `[providers.<id>].mcp_surface` (`auto|all|core|deferred`).
    pub mcp_surface: Option<McpSurface>,
}

/// User-defined custom agent from `[custom_agents.<slug>]` in `agents.toml` or SQLite
/// `custom_agents` (ADR 0010 §4.1, §5.1).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CustomAgentConfig {
    /// Validated custom-agent slug (produces `provider_id = "custom:<slug>"`).
    pub slug: String,
    /// Human-readable display label.
    pub display_name: String,
    /// Transport (`AGENT_TRANSPORT_ACP` or `AGENT_TRANSPORT_TERMINAL`).
    pub transport: AgentTransport,
    /// Command argv to launch.
    pub command: Vec<String>,
    /// Layer 4 environment overrides.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional custom config-dir env var name (defaults to `XDG_CONFIG_HOME`).
    #[serde(default)]
    pub config_dir_env: Option<String>,
    /// `true` when defined in read-only `agents.toml` (RPC mutations return `FAILED_PRECONDITION`).
    #[serde(default)]
    pub from_config_file: bool,
    /// Optional `[custom_agents.<slug>].tool_integration_mode`.
    #[serde(default)]
    pub tool_integration_mode: Option<ToolIntegrationMode>,
    /// Optional `[custom_agents.<slug>].mcp_surface`.
    #[serde(default)]
    pub mcp_surface: Option<McpSurface>,
    /// Optional skill subdirectory, relative to `<isolated_config_dir>/agents/<slug>/`.
    #[serde(default)]
    pub skill_dir: Option<String>,
}

/// `[integration]` section of `agents.toml` (ADR 0015 §7.5).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct IntegrationSettings {
    /// Global fallback when neither the session, profile nor provider override chooses a mode.
    pub default_mode: Option<ToolIntegrationMode>,
    /// Global fallback MCP surface when the effective mode uses MCP.
    pub mcp_surface: Option<McpSurface>,
    /// Materialize managed skills into isolated profile directories before spawning.
    pub auto_install_profile_skills: bool,
}

impl Default for IntegrationSettings {
    fn default() -> Self {
        Self {
            default_mode: None,
            mcp_surface: None,
            auto_install_profile_skills: true,
        }
    }
}

/// Validates a `[custom_agents.<slug>].skill_dir` value: a non-empty relative
/// path made of ordinary path components, with no `..`, root, or prefix.
///
/// # Errors
/// Returns [`CoreError::InvalidArgument`] describing the rejected component.
pub fn validate_skill_dir(skill_dir: &str) -> Result<(), CoreError> {
    let trimmed = skill_dir.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidArgument(
            "skill_dir must not be empty".to_owned(),
        ));
    }
    if trimmed.chars().any(|c| c == '\\' || c.is_control()) {
        return Err(CoreError::InvalidArgument(
            "skill_dir must be a printable forward-slash relative path".to_owned(),
        ));
    }
    let path = std::path::Path::new(trimmed);
    if path.is_absolute() {
        return Err(CoreError::InvalidArgument(
            "skill_dir must be relative".to_owned(),
        ));
    }
    for component in path.components() {
        match component {
            std::path::Component::Normal(_) => {}
            std::path::Component::CurDir => {
                return Err(CoreError::InvalidArgument(
                    "skill_dir must not contain `.` components".to_owned(),
                ));
            }
            std::path::Component::ParentDir => {
                return Err(CoreError::InvalidArgument(
                    "skill_dir must not contain `..` components".to_owned(),
                ));
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return Err(CoreError::InvalidArgument(
                    "skill_dir must be relative".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

/// Installed Tier 3 adapter metadata persisted in SQLite `installed_adapters` (ADR 0010 §3.2,
/// §4.2).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstalledAdapterRecord {
    /// Built-in id (`"claude_code"`, `"codex"`) or registry id (`"goose"`).
    pub agent_id: String,
    /// Canonical `provider_id` (`"claude_code"`, `"codex"`, or `"registry:<id>"`).
    pub provider_id: String,
    /// Human-readable display label.
    pub display_name: String,
    /// Exact installed version string.
    pub version: String,
    /// Distribution kind (`binary` | `npx` | `uvx`).
    pub distribution_kind: AdapterDistributionKind,
    /// Platform target for binary installs (or `"npm"` / `"uvx"` / empty).
    #[serde(default)]
    pub target: String,
    /// Entrypoint path relative to `<data_dir>/tools/`.
    pub entry_rel_path: String,
    /// Extra argv arguments defined by the registry manifest.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra env variables defined by the registry manifest.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Verified SHA-256 hex digest, when present.
    #[serde(default)]
    pub sha256: Option<String>,
    /// Installation timestamp in Unix milliseconds.
    pub installed_unix_ms: i64,
}

/// One merged agent entry inside an immutable [`AgentCatalog`] snapshot (ADR 0010 §3.2, §4.1,
/// §5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCatalogEntry {
    /// Canonical provider id (`"claude_code"`, `"registry:<id>"`, `"custom:<slug>"`).
    pub provider_id: String,
    /// Wire [`AgentProvider`] enum variant (`AGENT_PROVIDER_CUSTOM` for non-built-ins).
    pub provider: AgentProvider,
    /// Human-readable display name.
    pub display_name: String,
    /// Entry transport (`AGENT_TRANSPORT_ACP` or `AGENT_TRANSPORT_TERMINAL`).
    pub transport: AgentTransport,
    /// Tier 2 native ACP command on `PATH`, if any.
    pub native_acp_command: Option<Vec<String>>,
    /// Legacy interactive TUI / underlying CLI command, if any.
    pub tui_command: Option<Vec<String>>,
    /// Tier 1 override command (`agents.toml` `acp_command` or custom agent `command`).
    pub override_command: Option<Vec<String>>,
    /// Container ACP command override (`agents.toml` `container_acp_command`).
    pub container_acp_command: Option<Vec<String>>,
    /// Tier 1 environment overrides (layer 4 of §3.3.5).
    pub override_env: BTreeMap<String, String>,
    /// Custom config-dir env var name for non-built-in agents (§3.4.2).
    pub config_dir_env: Option<String>,
    /// Pinned adapter package coordinate for built-in Tier 4 runners (e.g. npm package name).
    pub adapter_package: Option<String>,
    /// Expected adapter version pin (compiled-in pin or `agents.toml` `adapter_version`).
    pub adapter_version_pin: Option<String>,
    /// Whether host `CODEX_PATH` opt-in is enabled (§3.3.3).
    pub use_host_codex_binary: bool,
    /// Tier 2.5 direct CLI bridge flavor (`codex app-server` / `claude stream-json`), if supported
    /// by this provider (ADR 0022).
    pub direct_cli_flavor: Option<AcpTransportFlavor>,
    /// Whether the Tier 2.5 direct CLI bridge is enabled (defaults to `true` when
    /// `direct_cli_flavor` is `Some`; overridable via `[providers.<id>].direct_cli`).
    pub direct_cli_enabled: bool,
    /// Installed Tier 3 adapter record associated with this entry, if present.
    pub installed_adapter: Option<InstalledAdapterRecord>,
    /// `true` when this custom-agent entry is owned by read-only `agents.toml`.
    pub from_config_file: bool,
}

/// Immutable, versioned snapshot of built-ins, `agents.toml` overrides, custom agents, installed
/// adapters, and Tier 2 verification state (ADR 0010 §3.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCatalog {
    /// Monotonically increasing generation bumped on every catalog rebuild.
    pub catalog_generation: u64,
    /// Global `[acp]` / `[terminal]` settings.
    pub acp: AcpCatalogSettings,
    /// `agents.toml` `[integration]` defaults (ADR 0015 §7.5).
    pub integration: IntegrationSettings,
    /// Merged catalog entries keyed by canonical `provider_id`.
    pub entries: BTreeMap<String, AgentCatalogEntry>,
    /// Raw per-provider overrides from `agents.toml`, keyed by canonical `provider_id`.
    pub provider_overrides: BTreeMap<String, ProviderOverrideConfig>,
    /// Merged custom agents keyed by `slug`.
    pub custom_agents: BTreeMap<String, CustomAgentConfig>,
    /// Installed Tier 3 adapters keyed by canonical `provider_id`.
    pub installed_adapters: BTreeMap<String, InstalledAdapterRecord>,
    /// In-memory Tier 2 verification fingerprints (`provider_id` -> `<canonical_path>:<size>:<mtime_ns>`).
    pub verified_tier2_binaries: BTreeMap<String, String>,
}

impl Default for AgentCatalog {
    fn default() -> Self {
        Self::builtin_default()
    }
}

impl AgentCatalog {
    /// Builds the baseline catalog containing only the five built-in providers and compiled-in
    /// adapter pins (`catalog_generation = 0`).
    #[must_use]
    pub fn builtin_default() -> Self {
        let mut entries = BTreeMap::new();
        for spec in DEFAULT_AGENTS {
            let Some(provider_id) = builtin_provider_id(spec.provider) else {
                continue;
            };
            let (adapter_package, adapter_version_pin, direct_cli_flavor) = match spec.provider {
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => (
                    Some(PINNED_CLAUDE_ADAPTER_PACKAGE.to_owned()),
                    Some(PINNED_CLAUDE_ADAPTER_VERSION.to_owned()),
                    Some(AcpTransportFlavor::ClaudeStreamJson),
                ),
                AgentProvider::AGENT_PROVIDER_CODEX => (
                    Some(PINNED_CODEX_ADAPTER_PACKAGE.to_owned()),
                    Some(PINNED_CODEX_ADAPTER_VERSION.to_owned()),
                    Some(AcpTransportFlavor::CodexAppServer),
                ),
                _ => (None, None, None),
            };
            let direct_cli_enabled = direct_cli_flavor.is_some();
            entries.insert(
                provider_id.to_owned(),
                AgentCatalogEntry {
                    provider_id: provider_id.to_owned(),
                    provider: spec.provider,
                    display_name: spec.display_name.to_owned(),
                    transport: AgentTransport::AGENT_TRANSPORT_ACP,
                    native_acp_command: spec
                        .acp_command
                        .map(|cmd| cmd.iter().map(|s| (*s).to_owned()).collect()),
                    tui_command: spec
                        .tui_command
                        .map(|cmd| cmd.iter().map(|s| (*s).to_owned()).collect()),
                    override_command: None,
                    container_acp_command: None,
                    override_env: BTreeMap::new(),
                    config_dir_env: None,
                    adapter_package,
                    adapter_version_pin,
                    use_host_codex_binary: false,
                    direct_cli_flavor,
                    direct_cli_enabled,
                    installed_adapter: None,
                    from_config_file: false,
                },
            );
        }
        Self {
            catalog_generation: 0,
            acp: AcpCatalogSettings::default(),
            integration: IntegrationSettings::default(),
            entries,
            provider_overrides: BTreeMap::new(),
            custom_agents: BTreeMap::new(),
            installed_adapters: BTreeMap::new(),
            verified_tier2_binaries: BTreeMap::new(),
        }
    }

    /// Looks up a catalog entry by canonical `provider_id`.
    #[must_use]
    pub fn get(&self, provider_id: &str) -> Option<&AgentCatalogEntry> {
        self.entries.get(provider_id)
    }

    /// Returns `true` if `slug` is defined in read-only `agents.toml` (ADR 0010 §4.1).
    #[must_use]
    pub fn is_config_owned_custom_slug(&self, slug: &str) -> bool {
        self.custom_agents
            .get(slug)
            .is_some_and(|cfg| cfg.from_config_file)
    }
}

/// How to launch a provider over each transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentLaunchSpec {
    /// Provider this spec belongs to.
    pub provider: AgentProvider,
    /// Human-readable name.
    pub display_name: &'static str,
    /// ACP entrypoint (program + args), if the provider speaks ACP natively or via an adapter.
    pub acp_command: Option<&'static [&'static str]>,
    /// Interactive TUI entrypoint for the PTY fallback.
    pub tui_command: Option<&'static [&'static str]>,
}

/// Built-in launch specs. Every entry is overridable in daemon config.
pub const DEFAULT_AGENTS: &[AgentLaunchSpec] = &[
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
        display_name: "Claude Code",
        // Adapter: npm `@agentclientprotocol/claude-agent-acp`.
        acp_command: Some(&["claude-agent-acp"]),
        tui_command: Some(&["claude"]),
    },
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_CODEX,
        display_name: "Codex CLI",
        // Adapter: npm `@agentclientprotocol/codex-acp`.
        acp_command: Some(&["codex-acp"]),
        tui_command: Some(&["codex"]),
    },
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
        display_name: "Antigravity",
        // Native ACP stdio server (`agy acp`); Google's agent CLI, superseding Gemini CLI.
        acp_command: Some(&["agy", "acp"]),
        tui_command: Some(&["agy"]),
    },
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_OPENCODE,
        display_name: "OpenCode",
        acp_command: Some(&["opencode", "acp"]),
        tui_command: Some(&["opencode"]),
    },
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_CURSOR,
        display_name: "Cursor Agent",
        // ACP entrypoint unverified; configure explicitly until detection confirms it.
        acp_command: None,
        tui_command: Some(&["cursor-agent"]),
    },
];

/// Result of mapping `model_id` / `reasoning_effort` onto PTY CLI arguments for a built-in
/// provider.
///
/// Only used for the PTY fallback where soramux builds argv directly. ACP sessions apply
/// model and effort through ACP `session/set_config_option` instead.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PtyModelArgs {
    /// Additional CLI arguments to append to the provider's TUI command.
    pub args: Vec<String>,
    /// Whether `model_id` was non-empty and mapped onto a CLI flag.
    pub model_applied: bool,
    /// Whether `reasoning_effort` was non-empty and mapped onto a CLI flag.
    pub effort_applied: bool,
}

/// Validates a model id or reasoning-effort value supplied over RPC.
///
/// Empty values are valid (meaning "agent default"). Non-empty values must not contain ASCII
/// whitespace or control characters (including NUL/newlines) and must not start with `-`
/// (preventing flag injection on the PTY fallback path).
#[must_use]
pub fn is_valid_option_value(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    !value.starts_with('-')
        && !value
            .chars()
            .any(|ch| ch.is_ascii_whitespace() || ch.is_control())
}

/// Maps `model_id` and `reasoning_effort` to CLI flags for built-in PTY providers.
///
/// Custom / unknown providers always return empty args (`model_applied = false`,
/// `effort_applied = false`); callers log a warning when a requested value is unmapped.
#[must_use]
pub fn pty_model_effort_args(
    provider: AgentProvider,
    model_id: &str,
    reasoning_effort: &str,
) -> PtyModelArgs {
    let mut out = PtyModelArgs::default();
    let model = model_id.trim();
    let effort = reasoning_effort.trim();
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE | AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => {
            if !model.is_empty() {
                out.args.push("--model".to_owned());
                out.args.push(model.to_owned());
                out.model_applied = true;
            }
            if !effort.is_empty() {
                out.args.push("--effort".to_owned());
                out.args.push(effort.to_owned());
                out.effort_applied = true;
            }
        }
        AgentProvider::AGENT_PROVIDER_CODEX => {
            if !model.is_empty() {
                out.args.push("--model".to_owned());
                out.args.push(model.to_owned());
                out.model_applied = true;
            }
            if !effort.is_empty() {
                out.args.push("-c".to_owned());
                out.args.push(format!("model_reasoning_effort={effort}"));
                out.effort_applied = true;
            }
        }
        AgentProvider::AGENT_PROVIDER_OPENCODE | AgentProvider::AGENT_PROVIDER_CURSOR => {
            if !model.is_empty() {
                out.args.push("--model".to_owned());
                out.args.push(model.to_owned());
                out.model_applied = true;
            }
        }
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => {}
    }
    out
}

/// Looks up the built-in launch spec for `provider`.
#[must_use]
pub fn default_spec(provider: AgentProvider) -> Option<&'static AgentLaunchSpec> {
    DEFAULT_AGENTS.iter().find(|s| s.provider == provider)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_dir_validation_rejects_escapes_and_absolute_paths() {
        for valid in ["skills", "skills/nested", "a/b/c"] {
            assert!(
                validate_skill_dir(valid).is_ok(),
                "`{valid}` should be valid"
            );
        }
        for invalid in [
            "",
            " ",
            "/abs",
            "..",
            "../escape",
            "skills/../../escape",
            "./skills",
            "a\\b",
            "a\u{8}b",
        ] {
            assert!(
                validate_skill_dir(invalid).is_err(),
                "`{invalid}` should be rejected"
            );
        }
    }

    #[test]
    fn every_builtin_provider_has_canonical_id_and_cli_spec() {
        for spec in DEFAULT_AGENTS {
            assert!(
                builtin_provider_id(spec.provider).is_some(),
                "{} missing canonical provider_id",
                spec.display_name
            );
            assert!(
                spec.tui_command.is_some_and(|cmd| !cmd.is_empty()),
                "{} missing tui_command",
                spec.display_name
            );
        }
        // Cursor starts without an unverified native ACP command; all other built-ins declare one.
        let cursor = default_spec(AgentProvider::AGENT_PROVIDER_CURSOR).unwrap();
        assert_eq!(cursor.acp_command, None);
        assert_eq!(cursor.tui_command, Some(&["cursor-agent"][..]));
        for provider in [
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            AgentProvider::AGENT_PROVIDER_CODEX,
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            AgentProvider::AGENT_PROVIDER_OPENCODE,
        ] {
            let spec = default_spec(provider).unwrap();
            assert!(
                spec.acp_command.is_some_and(|cmd| !cmd.is_empty()),
                "{} should declare a default acp_command",
                spec.display_name
            );
        }
    }

    #[test]
    fn pty_model_effort_args_maps_builtin_providers_and_skips_custom() {
        let claude =
            pty_model_effort_args(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE, "opus", "max");
        assert_eq!(claude.args, ["--model", "opus", "--effort", "max"]);
        assert!(claude.model_applied && claude.effort_applied);

        let codex =
            pty_model_effort_args(AgentProvider::AGENT_PROVIDER_CODEX, "gpt-5-codex", "high");
        assert_eq!(
            codex.args,
            [
                "--model",
                "gpt-5-codex",
                "-c",
                "model_reasoning_effort=high"
            ]
        );
        assert!(codex.model_applied && codex.effort_applied);

        let agy = pty_model_effort_args(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            "gemini-2.5-pro",
            "medium",
        );
        assert_eq!(
            agy.args,
            ["--model", "gemini-2.5-pro", "--effort", "medium"]
        );
        assert!(agy.model_applied && agy.effort_applied);

        let cursor = pty_model_effort_args(AgentProvider::AGENT_PROVIDER_CURSOR, "auto", "high");
        assert_eq!(cursor.args, ["--model", "auto"]);
        assert!(cursor.model_applied && !cursor.effort_applied);

        let custom = pty_model_effort_args(AgentProvider::AGENT_PROVIDER_CUSTOM, "opus", "high");
        assert_eq!(custom.args, Vec::<String>::new());
        assert!(!custom.model_applied && !custom.effort_applied);
    }

    #[test]
    fn option_value_validation_rejects_flag_injection_and_control_chars() {
        assert!(is_valid_option_value(""));
        assert!(is_valid_option_value("claude-opus-4-5"));
        assert!(is_valid_option_value("openrouter/anthropic/claude-sonnet"));
        assert!(is_valid_option_value("gpt-5.1-codex"));
        assert!(is_valid_option_value("anthropic/claude-sonnet-4"));
        assert!(!is_valid_option_value("--dangerously-skip-permissions"));
        assert!(!is_valid_option_value("-m"));
        assert!(!is_valid_option_value("opus --evil"));
        assert!(!is_valid_option_value("opus\t--evil"));
        assert!(!is_valid_option_value("opus\n--evil"));
        assert!(!is_valid_option_value("opus\r--evil"));
        assert!(!is_valid_option_value("opus\0"));
    }

    #[test]
    fn builtin_provider_id_round_trips() {
        let cases = [
            (AgentProvider::AGENT_PROVIDER_CLAUDE_CODE, "claude_code"),
            (AgentProvider::AGENT_PROVIDER_CODEX, "codex"),
            (AgentProvider::AGENT_PROVIDER_ANTIGRAVITY, "antigravity"),
            (AgentProvider::AGENT_PROVIDER_OPENCODE, "opencode"),
            (AgentProvider::AGENT_PROVIDER_CURSOR, "cursor"),
        ];
        for (provider, expected_id) in cases {
            assert_eq!(builtin_provider_id(provider), Some(expected_id));
            assert_eq!(builtin_provider_from_id(expected_id), Some(provider));
            assert!(is_builtin_provider_id(expected_id));

            let parsed = ProviderId::parse(expected_id).unwrap();
            assert_eq!(parsed, ProviderId::Builtin(provider));
            assert_eq!(ProviderId::from_builtin(provider), Some(parsed.clone()));
            assert!(parsed.is_builtin());
            assert!(!parsed.is_registry());
            assert!(!parsed.is_custom());
            assert!(!parsed.is_terminal());
            assert_eq!(parsed.agent_provider(), provider);
            assert_eq!(parsed.as_canonical(), expected_id);
            assert_eq!(parsed.provider_slug(), expected_id);
            assert_eq!(provider_slug(expected_id).unwrap(), expected_id);
        }

        assert_eq!(
            builtin_provider_id(AgentProvider::AGENT_PROVIDER_CUSTOM),
            None
        );
        assert_eq!(
            builtin_provider_id(AgentProvider::AGENT_PROVIDER_UNSPECIFIED),
            None
        );
        assert_eq!(
            ProviderId::from_builtin(AgentProvider::AGENT_PROVIDER_CUSTOM),
            None
        );
        assert_eq!(
            ProviderId::from_builtin(AgentProvider::AGENT_PROVIDER_UNSPECIFIED),
            None
        );
        assert_eq!(builtin_provider_from_id("custom:foo"), None);
        assert_eq!(builtin_provider_from_id("registry:goose"), None);
        assert_eq!(builtin_provider_from_id("terminal"), None);
        assert_eq!(builtin_provider_from_id(""), None);
        assert!(!is_builtin_provider_id("custom:foo"));
    }

    #[test]
    fn identifier_segment_validation_matches_spec_4_2() {
        // Valid segments: single char, digits, dots, underscores, hyphens, max 64 bytes.
        assert!(is_valid_identifier_segment("a"));
        assert!(is_valid_identifier_segment("0"));
        assert!(is_valid_identifier_segment("goose"));
        assert!(is_valid_identifier_segment("my-agent_v1.2.3"));
        assert!(is_valid_identifier_segment("x86_64-unknown-linux-gnu"));
        assert!(is_valid_identifier_segment("0.114.0"));
        let max_len = "a".repeat(MAX_IDENTIFIER_SEGMENT_LEN);
        assert!(is_valid_identifier_segment(&max_len));
        assert!(validate_identifier_segment("slug", &max_len).is_ok());

        // Invalid segments: empty, `.`, `..`, >64 bytes, leading punctuation, uppercase,
        // path separators, colons, whitespace, control chars.
        let too_long = "a".repeat(MAX_IDENTIFIER_SEGMENT_LEN + 1);
        for bad in [
            "",
            ".",
            "..",
            ".hidden",
            "-leading-dash",
            "_leading_underscore",
            "UpperCase",
            "has/slash",
            "has\\backslash",
            "has:colon",
            "has space",
            "a\tb",
            "a\nb",
            "a\0b",
            "../escape",
            "foo/../bar",
            &too_long,
        ] {
            assert!(
                !is_valid_identifier_segment(bad),
                "expected `{bad:?}` to be rejected"
            );
            assert!(
                matches!(
                    validate_identifier_segment("segment", bad),
                    Err(CoreError::InvalidId {
                        kind: "segment",
                        ..
                    })
                ),
                "expected InvalidId for `{bad:?}`"
            );
        }
    }

    #[test]
    fn provider_id_parsing_classification_and_slugs() {
        let reg = ProviderId::parse("registry:goose").unwrap();
        assert_eq!(reg, ProviderId::Registry("goose".to_owned()));
        assert!(reg.is_registry());
        assert!(!reg.is_builtin());
        assert_eq!(reg.agent_provider(), AgentProvider::AGENT_PROVIDER_CUSTOM);
        assert_eq!(reg.as_canonical(), "registry:goose");
        assert_eq!(reg.provider_slug(), "registry-goose");
        assert_eq!(provider_slug("registry:goose").unwrap(), "registry-goose");

        let custom = ProviderId::parse("custom:my-agent_1.0").unwrap();
        assert_eq!(custom, ProviderId::Custom("my-agent_1.0".to_owned()));
        assert!(custom.is_custom());
        assert_eq!(
            custom.agent_provider(),
            AgentProvider::AGENT_PROVIDER_CUSTOM
        );
        assert_eq!(custom.as_canonical(), "custom:my-agent_1.0");
        assert_eq!(custom.provider_slug(), "custom-my-agent_1.0");
        assert_eq!(
            provider_slug("custom:my-agent_1.0").unwrap(),
            "custom-my-agent_1.0"
        );

        let term = ProviderId::parse("terminal").unwrap();
        assert_eq!(term, ProviderId::Terminal);
        assert!(term.is_terminal());
        assert_eq!(term.agent_provider(), AgentProvider::AGENT_PROVIDER_CUSTOM);
        assert_eq!(term.as_canonical(), "terminal");
        assert_eq!(term.provider_slug(), "terminal");

        // Boundary lengths for derived provider_slug (must stay <= 64 bytes per §4.2).
        let ok_reg = format!("registry:{}", "a".repeat(55));
        assert_eq!(
            ProviderId::parse(&ok_reg).unwrap().provider_slug().len(),
            64
        );
        let too_long_reg = format!("registry:{}", "a".repeat(56));
        assert!(ProviderId::parse(&too_long_reg).is_err());

        let ok_custom = format!("custom:{}", "b".repeat(57));
        assert_eq!(
            ProviderId::parse(&ok_custom).unwrap().provider_slug().len(),
            64
        );
        let too_long_custom = format!("custom:{}", "b".repeat(58));
        assert!(ProviderId::parse(&too_long_custom).is_err());

        for bad in [
            "",
            "unknown",
            "CLAUDE_CODE",
            "registry:",
            "custom:",
            "registry:..",
            "registry:.",
            "registry:a/b",
            "registry:a:b",
            "registry:Upper",
            "custom:..",
            "custom:../escape",
            "custom:a\\b",
            "custom:a:b",
            "terminal:extra",
        ] {
            assert!(
                ProviderId::parse(bad).is_err(),
                "expected ProviderId::parse({bad:?}) to fail"
            );
            assert!(provider_slug(bad).is_err());
        }
    }

    #[test]
    fn builtin_default_catalog_contains_all_five_providers_and_pins() {
        let catalog = AgentCatalog::builtin_default();
        assert_eq!(catalog.catalog_generation, 0);
        assert!(catalog.acp.auto_runner_fallback);
        assert!(!catalog.acp.allow_pty_fallback);
        assert!(!catalog.acp.source_rc_files);
        assert_eq!(catalog.entries.len(), 5);

        let claude = catalog.get("claude_code").unwrap();
        assert_eq!(claude.provider, AgentProvider::AGENT_PROVIDER_CLAUDE_CODE);
        assert_eq!(claude.transport, AgentTransport::AGENT_TRANSPORT_ACP);
        assert_eq!(
            claude.adapter_package.as_deref(),
            Some(PINNED_CLAUDE_ADAPTER_PACKAGE)
        );
        assert_eq!(
            claude.adapter_version_pin.as_deref(),
            Some(PINNED_CLAUDE_ADAPTER_VERSION)
        );

        let codex = catalog.get("codex").unwrap();
        assert_eq!(codex.provider, AgentProvider::AGENT_PROVIDER_CODEX);
        assert_eq!(
            codex.adapter_package.as_deref(),
            Some(PINNED_CODEX_ADAPTER_PACKAGE)
        );
        assert_eq!(
            codex.adapter_version_pin.as_deref(),
            Some(PINNED_CODEX_ADAPTER_VERSION)
        );

        let cursor = catalog.get("cursor").unwrap();
        assert_eq!(cursor.native_acp_command, None);
        assert_eq!(cursor.tui_command, Some(vec!["cursor-agent".to_owned()]));
        assert!(!catalog.is_config_owned_custom_slug("my-agent"));
    }
}
