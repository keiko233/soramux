//! Read-only `<data_dir>/agents.toml` configuration parser and `AgentCatalog` builder
//! (docs/architecture/acp-provider-resolution-and-terminal-mode.md §3.2, §4.1, ADR 0010).
//!
//! `<data_dir>/agents.toml` is strictly read-only to `soramuxd` so daemon RPC mutations never
//! overwrite human comments or race reloads. Custom agents defined in `agents.toml` are marked
//! `from_config_file = true` and layer above SQLite `custom_agents`; RPC mutations targeting a
//! config-owned slug fail with `FAILED_PRECONDITION`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use soramux_core::agent::{
    AcpCatalogSettings, AdapterDistributionKind, AgentCatalog, AgentCatalogEntry,
    CustomAgentConfig, DEFAULT_ACP_REGISTRY_URL, InstalledAdapterRecord, IntegrationSettings,
    ProviderId, ProviderOverrideConfig, validate_identifier_segment, validate_skill_dir,
};
use soramux_core::integration::{parse_mcp_surface_slug, parse_tool_integration_mode_slug};
use soramux_core::proto::{AgentProvider, AgentTransport};
use soramux_runtime::resolver::is_valid_exact_pin_version;

/// File name under `<data_dir>` for user-managed agent configuration (read-only to the daemon).
pub const AGENTS_CONFIG_FILE: &str = "agents.toml";

/// Ensures `<data_dir>/cache/npm` and `<data_dir>/cache/npmrc` exist for isolated npm/npx runs
/// (ADR 0010 §3.3.2). Writes `registry=<url>\n` into `npmrc` when `[acp].npm_registry` is set,
/// otherwise writes an empty `npmrc` so host `~/.npmrc` credentials never leak.
///
/// # Errors
/// Returns an I/O error if the cache directory or `npmrc` file cannot be written.
pub fn ensure_isolated_npm_cache(
    data_dir: &Path,
    npm_registry: Option<&str>,
) -> std::io::Result<()> {
    let cache_root = data_dir.join("cache");
    std::fs::create_dir_all(cache_root.join("npm"))?;
    let npmrc_path = cache_root.join("npmrc");
    let contents = match npm_registry.map(str::trim).filter(|s| !s.is_empty()) {
        Some(url) => format!("registry={url}\n"),
        None => String::new(),
    };
    std::fs::write(npmrc_path, contents)?;
    Ok(())
}

/// Validation or I/O error while reading or parsing `<data_dir>/agents.toml`.
#[derive(Debug, thiserror::Error)]
pub enum AgentConfigError {
    /// Reading the config file failed.
    #[error("reading `{path}`: {source}")]
    Io {
        /// Config file path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// TOML syntax or schema mismatch.
    #[error("parsing agents.toml: {0}")]
    Parse(#[from] toml::de::Error),
    /// Semantic / identifier validation error.
    #[error("invalid agents.toml: {0}")]
    Validation(String),
}

/// Validated, parsed representation of `<data_dir>/agents.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentsTomlConfig {
    /// Merged `[acp]` and `[terminal]` settings.
    pub acp: AcpCatalogSettings,
    /// `[integration]` defaults (ADR 0015 §7.5).
    pub integration: IntegrationSettings,
    /// Per-provider overrides from `[providers.<provider_id>]`.
    pub provider_overrides: BTreeMap<String, ProviderOverrideConfig>,
    /// Custom agents from `[custom_agents.<slug>]` (all marked `from_config_file = true`).
    pub custom_agents: BTreeMap<String, CustomAgentConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawAgentsToml {
    acp: RawAcpSection,
    terminal: RawTerminalSection,
    integration: RawIntegrationSection,
    providers: BTreeMap<String, RawProviderOverride>,
    custom_agents: BTreeMap<String, RawCustomAgent>,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawAcpSection {
    registry_url: String,
    auto_runner_fallback: bool,
    allow_pty_fallback: bool,
    node_bin_dir: Option<String>,
    npm_registry: Option<String>,
}

impl Default for RawAcpSection {
    fn default() -> Self {
        Self {
            registry_url: DEFAULT_ACP_REGISTRY_URL.to_owned(),
            auto_runner_fallback: true,
            allow_pty_fallback: false,
            node_bin_dir: None,
            npm_registry: None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawTerminalSection {
    source_rc_files: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawIntegrationSection {
    default_mode: Option<String>,
    mcp_surface: Option<String>,
    auto_install_profile_skills: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawProviderOverride {
    acp_command: Option<Vec<String>>,
    container_acp_command: Option<Vec<String>>,
    env: BTreeMap<String, String>,
    adapter_version: Option<String>,
    use_host_codex_binary: bool,
    direct_cli: Option<bool>,
    tool_integration_mode: Option<String>,
    mcp_surface: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCustomAgent {
    #[serde(default)]
    display_name: String,
    #[serde(default = "default_custom_transport")]
    transport: String,
    command: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    config_dir_env: Option<String>,
    #[serde(default)]
    tool_integration_mode: Option<String>,
    #[serde(default)]
    mcp_surface: Option<String>,
    #[serde(default)]
    skill_dir: Option<String>,
}

fn default_custom_transport() -> String {
    "acp".to_owned()
}

/// Validates an environment variable name (non-empty, ASCII `[A-Za-z_][A-Za-z0-9_]*`).
///
/// # Errors
/// Returns an error message if `name` is empty or does not match `[A-Za-z_][A-Za-z0-9_]*`.
pub fn validate_env_var_name(label: &str, name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    let bytes = name.as_bytes();
    let first_ok = bytes[0].is_ascii_alphabetic() || bytes[0] == b'_';
    let rest_ok = bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'_');
    if !first_ok || !rest_ok {
        return Err(format!(
            "{label} `{name}` must be a valid environment variable name ([A-Za-z_][A-Za-z0-9_]*)"
        ));
    }
    Ok(())
}

fn validate_env_map(section: &str, env: &BTreeMap<String, String>) -> Result<(), AgentConfigError> {
    for (k, v) in env {
        if k.is_empty() || k.contains('=') || k.contains('\0') {
            return Err(AgentConfigError::Validation(format!(
                "{section}.env contains invalid key `{k}`"
            )));
        }
        if v.contains('\0') {
            return Err(AgentConfigError::Validation(format!(
                "{section}.env.{k} contains NUL byte"
            )));
        }
    }
    Ok(())
}

fn validate_command(field: &str, argv: &[String]) -> Result<(), AgentConfigError> {
    match argv.first() {
        Some(program) if !program.trim().is_empty() => Ok(()),
        _ => Err(AgentConfigError::Validation(format!(
            "{field} must be a non-empty command array with a non-empty program"
        ))),
    }
}

fn validate_https_registry_url(raw: &str) -> Result<String, AgentConfigError> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("https://") {
        return Err(AgentConfigError::Validation(format!(
            "acp.registry_url `{trimmed}` must use https://"
        )));
    }
    let uri: http::Uri = trimmed.parse().map_err(|e| {
        AgentConfigError::Validation(format!(
            "acp.registry_url `{trimmed}` is not a valid URL: {e}"
        ))
    })?;
    if uri.host().is_none_or(str::is_empty) {
        return Err(AgentConfigError::Validation(format!(
            "acp.registry_url `{trimmed}` must include a host"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_npm_registry(raw: Option<String>) -> Result<Option<String>, AgentConfigError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(AgentConfigError::Validation(
            "acp.npm_registry must not contain whitespace or control characters".to_owned(),
        ));
    }
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(AgentConfigError::Validation(format!(
            "acp.npm_registry `{trimmed}` must start with https:// or http://"
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Parses and validates the contents of `agents.toml`.
///
/// # Errors
/// Returns [`AgentConfigError::Parse`] for TOML syntax/field errors or
/// [`AgentConfigError::Validation`] for invalid identifiers, URLs, commands, or transports.
#[expect(
    clippy::too_many_lines,
    reason = "validates all top-level agents.toml sections ([acp], [terminal], [providers.*], [custom_agents.*]) in one pass"
)]
pub fn parse_agents_toml(contents: &str) -> Result<AgentsTomlConfig, AgentConfigError> {
    let raw: RawAgentsToml = toml::from_str(contents)?;

    let registry_url = validate_https_registry_url(&raw.acp.registry_url)?;
    let node_bin_dir = raw
        .acp
        .node_bin_dir
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let npm_registry = validate_npm_registry(raw.acp.npm_registry)?;

    let acp = AcpCatalogSettings {
        registry_url,
        auto_runner_fallback: raw.acp.auto_runner_fallback,
        allow_pty_fallback: raw.acp.allow_pty_fallback,
        node_bin_dir,
        npm_registry,
        source_rc_files: raw.terminal.source_rc_files,
    };
    let integration = parse_integration_section(&raw.integration)?;

    let mut provider_overrides = BTreeMap::new();
    for (id, ovr) in raw.providers {
        let parsed = ProviderId::parse(&id)
            .map_err(|e| AgentConfigError::Validation(format!("providers.{id}: {e}")))?;
        if parsed.is_terminal() {
            return Err(AgentConfigError::Validation(
                "providers.terminal is not supported; use [terminal] instead".to_owned(),
            ));
        }
        if let Some(cmd) = &ovr.acp_command {
            validate_command(&format!("providers.{id}.acp_command"), cmd)?;
        }
        if let Some(cmd) = &ovr.container_acp_command {
            validate_command(&format!("providers.{id}.container_acp_command"), cmd)?;
        }
        validate_env_map(&format!("providers.{id}"), &ovr.env)?;
        let adapter_version = match ovr.adapter_version {
            Some(ver) => {
                let trimmed = ver.trim().to_owned();
                if !is_valid_exact_pin_version(&trimmed) {
                    return Err(AgentConfigError::Validation(format!(
                        "providers.{id}.adapter_version `{trimmed}` must be an exact version pin (never @latest or ranges)"
                    )));
                }
                Some(trimmed)
            }
            None => None,
        };
        provider_overrides.insert(
            parsed.as_canonical(),
            ProviderOverrideConfig {
                acp_command: ovr.acp_command,
                container_acp_command: ovr.container_acp_command,
                env: ovr.env,
                adapter_version,
                use_host_codex_binary: ovr.use_host_codex_binary,
                direct_cli: ovr.direct_cli,
                tool_integration_mode: ovr
                    .tool_integration_mode
                    .map(|raw| {
                        parse_mode_field(&format!("providers.{id}.tool_integration_mode"), &raw)
                    })
                    .transpose()?,
                mcp_surface: ovr
                    .mcp_surface
                    .map(|raw| parse_surface_field(&format!("providers.{id}.mcp_surface"), &raw))
                    .transpose()?,
            },
        );
    }

    let mut custom_agents = BTreeMap::new();
    for (slug, agent) in raw.custom_agents {
        validate_identifier_segment("custom agent", &slug)
            .map_err(|e| AgentConfigError::Validation(format!("custom_agents.{slug}: {e}")))?;
        let canonical = format!("custom:{slug}");
        ProviderId::parse(&canonical)
            .map_err(|e| AgentConfigError::Validation(format!("custom_agents.{slug}: {e}")))?;

        let transport = match agent.transport.trim().to_ascii_lowercase().as_str() {
            "acp" => AgentTransport::AGENT_TRANSPORT_ACP,
            "terminal" => AgentTransport::AGENT_TRANSPORT_TERMINAL,
            other => {
                return Err(AgentConfigError::Validation(format!(
                    "custom_agents.{slug}.transport `{other}` must be `acp` or `terminal`"
                )));
            }
        };
        validate_command(&format!("custom_agents.{slug}.command"), &agent.command)?;
        validate_env_map(&format!("custom_agents.{slug}"), &agent.env)?;
        let config_dir_env = match agent.config_dir_env {
            Some(raw_var) => {
                let trimmed = raw_var.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    validate_env_var_name(&format!("custom_agents.{slug}.config_dir_env"), trimmed)
                        .map_err(AgentConfigError::Validation)?;
                    Some(trimmed.to_owned())
                }
            }
            None => None,
        };
        let display_name = {
            let trimmed = agent.display_name.trim();
            if trimmed.is_empty() {
                slug.clone()
            } else {
                trimmed.to_owned()
            }
        };
        let tool_integration_mode = agent
            .tool_integration_mode
            .map(|raw| {
                parse_mode_field(&format!("custom_agents.{slug}.tool_integration_mode"), &raw)
            })
            .transpose()?;
        let mcp_surface = agent
            .mcp_surface
            .map(|raw| parse_surface_field(&format!("custom_agents.{slug}.mcp_surface"), &raw))
            .transpose()?;
        let skill_dir = match agent.skill_dir {
            Some(raw_skill_dir) => {
                let trimmed = raw_skill_dir.trim().to_owned();
                validate_skill_dir(&trimmed).map_err(|e| {
                    AgentConfigError::Validation(format!("custom_agents.{slug}.skill_dir: {e}"))
                })?;
                if transport == AgentTransport::AGENT_TRANSPORT_TERMINAL {
                    return Err(AgentConfigError::Validation(format!(
                        "custom_agents.{slug}.skill_dir is not applicable to Terminal transport"
                    )));
                }
                Some(trimmed)
            }
            None => None,
        };

        custom_agents.insert(
            slug.clone(),
            CustomAgentConfig {
                slug,
                display_name,
                transport,
                command: agent.command,
                env: agent.env,
                config_dir_env,
                from_config_file: true,
                tool_integration_mode,
                mcp_surface,
                skill_dir,
            },
        );
    }

    Ok(AgentsTomlConfig {
        acp,
        integration,
        provider_overrides,
        custom_agents,
    })
}

fn parse_mode_field(
    field: &str,
    raw: &str,
) -> Result<soramux_core::proto::ToolIntegrationMode, AgentConfigError> {
    let trimmed = raw.trim();
    parse_tool_integration_mode_slug(trimmed).ok_or_else(|| {
        AgentConfigError::Validation(format!(
            "`{field}` value `{trimmed}` must be auto, hybrid, mcp, skill-cli, prompt-cli or disabled"
        ))
    })
}

fn parse_surface_field(
    field: &str,
    raw: &str,
) -> Result<soramux_core::proto::McpSurface, AgentConfigError> {
    let trimmed = raw.trim();
    parse_mcp_surface_slug(trimmed).ok_or_else(|| {
        AgentConfigError::Validation(format!(
            "`{field}` value `{trimmed}` must be auto, all, core or deferred"
        ))
    })
}

fn parse_integration_section(
    raw: &RawIntegrationSection,
) -> Result<IntegrationSettings, AgentConfigError> {
    let default_mode = raw
        .default_mode
        .as_deref()
        .map(|mode| parse_mode_field("[integration].default_mode", mode))
        .transpose()?
        .filter(|mode| {
            !matches!(
                mode,
                soramux_core::proto::ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED
            )
        });
    let mcp_surface = raw
        .mcp_surface
        .as_deref()
        .map(|surface| parse_surface_field("[integration].mcp_surface", surface))
        .transpose()?
        .filter(|surface| {
            !matches!(
                surface,
                soramux_core::proto::McpSurface::MCP_SURFACE_UNSPECIFIED
            )
        });
    Ok(IntegrationSettings {
        default_mode,
        mcp_surface,
        auto_install_profile_skills: raw.auto_install_profile_skills.unwrap_or(true),
    })
}

/// Loads and parses `<data_dir>/agents.toml`, returning defaults if the file does not exist.
///
/// # Errors
/// Returns [`AgentConfigError`] if the file exists but cannot be read, parsed, or validated.
pub fn load_agents_toml(data_dir: &Path) -> Result<AgentsTomlConfig, AgentConfigError> {
    let path = data_dir.join(AGENTS_CONFIG_FILE);
    match std::fs::read_to_string(&path) {
        Ok(contents) => parse_agents_toml(&contents),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(AgentsTomlConfig::default()),
        Err(source) => Err(AgentConfigError::Io { path, source }),
    }
}

/// Canonical ACP Registry binary target identifier for the current host OS and CPU architecture.
#[must_use]
pub fn current_registry_target() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux-x86_64",
        ("linux", "aarch64") => "linux-aarch64",
        ("macos", "aarch64") => "darwin-aarch64",
        ("macos", "x86_64") => "darwin-x86_64",
        ("windows", "x86_64") => "windows-x86_64",
        ("windows", "aarch64") => "windows-aarch64",
        _ => "unknown",
    }
}

/// Merges built-in defaults, read-only `agents.toml`, SQLite `custom_agents`, SQLite
/// `installed_adapters`, and in-memory Tier 2 verification flags into an immutable
/// [`AgentCatalog`] snapshot (ADR 0010 §3.2, §4.1).
#[must_use]
pub fn build_agent_catalog(
    generation: u64,
    toml_cfg: &AgentsTomlConfig,
    sqlite_custom_agents: &[CustomAgentConfig],
    installed_adapters: &[InstalledAdapterRecord],
    verified_tier2_binaries: &BTreeMap<String, String>,
) -> AgentCatalog {
    build_agent_catalog_for_target(
        generation,
        toml_cfg,
        sqlite_custom_agents,
        installed_adapters,
        verified_tier2_binaries,
        current_registry_target(),
    )
}

/// Like [`build_agent_catalog`] with an explicit binary target string for deterministic testing.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "merges built-in defaults, agents.toml overrides, SQLite custom agents, and installed adapters into one immutable catalog snapshot"
)]
pub fn build_agent_catalog_for_target(
    generation: u64,
    toml_cfg: &AgentsTomlConfig,
    sqlite_custom_agents: &[CustomAgentConfig],
    installed_adapters: &[InstalledAdapterRecord],
    verified_tier2_binaries: &BTreeMap<String, String>,
    current_target: &str,
) -> AgentCatalog {
    let mut catalog = AgentCatalog::builtin_default();
    catalog.catalog_generation = generation;
    catalog.acp = toml_cfg.acp.clone();
    catalog.integration = toml_cfg.integration.clone();
    catalog.provider_overrides = toml_cfg.provider_overrides.clone();
    catalog.verified_tier2_binaries = verified_tier2_binaries.clone();

    // Layer 1: SQLite custom_agents underneath read-only agents.toml custom_agents.
    for cfg in sqlite_custom_agents {
        let mut owned = cfg.clone();
        owned.from_config_file = false;
        catalog.custom_agents.insert(owned.slug.clone(), owned);
    }
    for (slug, cfg) in &toml_cfg.custom_agents {
        let mut owned = cfg.clone();
        owned.from_config_file = true;
        catalog.custom_agents.insert(slug.clone(), owned);
    }
    for (slug, cfg) in &catalog.custom_agents {
        let provider_id = format!("custom:{slug}");
        let is_terminal = cfg.transport == AgentTransport::AGENT_TRANSPORT_TERMINAL;
        catalog.entries.insert(
            provider_id.clone(),
            AgentCatalogEntry {
                provider_id,
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                display_name: cfg.display_name.clone(),
                transport: cfg.transport,
                native_acp_command: None,
                tui_command: is_terminal.then(|| cfg.command.clone()),
                override_command: Some(cfg.command.clone()),
                container_acp_command: None,
                override_env: cfg.env.clone(),
                config_dir_env: cfg.config_dir_env.clone(),
                adapter_package: None,
                adapter_version_pin: None,
                use_host_codex_binary: false,
                direct_cli_flavor: None,
                direct_cli_enabled: false,
                installed_adapter: None,
                from_config_file: cfg.from_config_file,
            },
        );
    }

    // Apply `adapter_version` pins before selecting installed Tier 3 adapters so the pin match wins.
    for (provider_id, ovr) in &toml_cfg.provider_overrides {
        if let Some(pin) = &ovr.adapter_version
            && let Some(entry) = catalog.entries.get_mut(provider_id)
        {
            entry.adapter_version_pin = Some(pin.clone());
        }
    }

    // Layer 2: SQLite installed_adapters (creating `registry:<id>` entries as needed).
    let mut grouped: BTreeMap<&str, Vec<&InstalledAdapterRecord>> = BTreeMap::new();
    for rec in installed_adapters {
        grouped
            .entry(rec.provider_id.as_str())
            .or_default()
            .push(rec);
    }
    for (provider_id, records) in grouped {
        let expected_version: Option<String> = catalog
            .entries
            .get(provider_id)
            .and_then(|e| e.adapter_version_pin.clone())
            .or_else(|| {
                toml_cfg
                    .provider_overrides
                    .get(provider_id)
                    .and_then(|o| o.adapter_version.clone())
            });
        let Some(chosen) =
            select_installed_adapter(&records, expected_version.as_deref(), current_target)
        else {
            continue;
        };
        let chosen = chosen.clone();
        catalog
            .installed_adapters
            .insert(provider_id.to_owned(), chosen.clone());
        if let Some(entry) = catalog.entries.get_mut(provider_id) {
            entry.installed_adapter = Some(chosen);
        } else if ProviderId::parse(provider_id).is_ok_and(|p| p.is_registry()) {
            let display_name = if chosen.display_name.trim().is_empty() {
                chosen.agent_id.clone()
            } else {
                chosen.display_name.clone()
            };
            catalog.entries.insert(
                provider_id.to_owned(),
                AgentCatalogEntry {
                    provider_id: provider_id.to_owned(),
                    provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                    display_name,
                    transport: AgentTransport::AGENT_TRANSPORT_ACP,
                    native_acp_command: None,
                    tui_command: None,
                    override_command: None,
                    container_acp_command: None,
                    override_env: BTreeMap::new(),
                    config_dir_env: None,
                    adapter_package: None,
                    adapter_version_pin: expected_version,
                    use_host_codex_binary: false,
                    direct_cli_flavor: None,
                    direct_cli_enabled: false,
                    installed_adapter: Some(chosen),
                    from_config_file: false,
                },
            );
        }
    }

    // Layer 3: `[providers.<provider_id>]` overrides from `agents.toml`.
    for (provider_id, ovr) in &toml_cfg.provider_overrides {
        if !catalog.entries.contains_key(provider_id)
            && let Ok(ProviderId::Registry(id)) = ProviderId::parse(provider_id)
        {
            catalog.entries.insert(
                provider_id.clone(),
                AgentCatalogEntry {
                    provider_id: provider_id.clone(),
                    provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                    display_name: id,
                    transport: AgentTransport::AGENT_TRANSPORT_ACP,
                    native_acp_command: None,
                    tui_command: None,
                    override_command: None,
                    container_acp_command: None,
                    override_env: BTreeMap::new(),
                    config_dir_env: None,
                    adapter_package: None,
                    adapter_version_pin: ovr.adapter_version.clone(),
                    use_host_codex_binary: false,
                    direct_cli_flavor: None,
                    direct_cli_enabled: false,
                    installed_adapter: None,
                    from_config_file: false,
                },
            );
        }
        if let Some(entry) = catalog.entries.get_mut(provider_id) {
            if let Some(cmd) = &ovr.acp_command {
                entry.override_command = Some(cmd.clone());
            }
            if let Some(cmd) = &ovr.container_acp_command {
                entry.container_acp_command = Some(cmd.clone());
            }
            for (k, v) in &ovr.env {
                entry.override_env.insert(k.clone(), v.clone());
            }
            if let Some(pin) = &ovr.adapter_version {
                entry.adapter_version_pin = Some(pin.clone());
            }
            entry.use_host_codex_binary = ovr.use_host_codex_binary;
            if let Some(enabled) = ovr.direct_cli {
                entry.direct_cli_enabled = enabled && entry.direct_cli_flavor.is_some();
            }
        }
    }

    catalog
}

fn select_installed_adapter<'a>(
    records: &[&'a InstalledAdapterRecord],
    expected_version: Option<&str>,
    current_target: &str,
) -> Option<&'a InstalledAdapterRecord> {
    let eligible = |r: &&InstalledAdapterRecord| match r.distribution_kind {
        AdapterDistributionKind::Binary => r.target.is_empty() || r.target == current_target,
        AdapterDistributionKind::Npx | AdapterDistributionKind::Uvx => true,
    };
    let cmp_rec = |a: &&InstalledAdapterRecord, b: &&InstalledAdapterRecord| {
        a.installed_unix_ms
            .cmp(&b.installed_unix_ms)
            .then_with(|| a.version.cmp(&b.version))
    };

    if let Some(ver) = expected_version {
        return records
            .iter()
            .copied()
            .filter(|r| eligible(r) && r.version == ver)
            .max_by(cmp_rec);
    }
    records.iter().copied().filter(eligible).max_by(cmp_rec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_agents_toml_returns_milestone2_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = load_agents_toml(dir.path()).unwrap();
        assert_eq!(cfg.acp.registry_url, DEFAULT_ACP_REGISTRY_URL);
        assert!(cfg.acp.auto_runner_fallback);
        assert!(!cfg.acp.allow_pty_fallback);
        assert!(cfg.acp.node_bin_dir.is_none());
        assert!(cfg.acp.npm_registry.is_none());
        assert!(!cfg.acp.source_rc_files);
        assert!(cfg.provider_overrides.is_empty());
        assert!(cfg.custom_agents.is_empty());
        assert_eq!(cfg.integration, IntegrationSettings::default());
        assert!(cfg.integration.auto_install_profile_skills);
    }

    #[test]
    fn parses_integration_section_and_provider_custom_mode_fields() {
        let raw = r#"
[integration]
default_mode = "skill-cli"
mcp_surface = "deferred"
auto_install_profile_skills = false

[providers.claude_code]
tool_integration_mode = "hybrid"
mcp_surface = "core"

[custom_agents.helper]
command = ["/usr/local/bin/helper-acp"]
tool_integration_mode = "prompt-cli"
mcp_surface = "deferred"
skill_dir = "skills"
"#;
        let cfg = parse_agents_toml(raw).unwrap();
        assert_eq!(
            cfg.integration.default_mode,
            Some(soramux_core::proto::ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI)
        );
        assert_eq!(
            cfg.integration.mcp_surface,
            Some(soramux_core::proto::McpSurface::MCP_SURFACE_DEFERRED)
        );
        assert!(!cfg.integration.auto_install_profile_skills);

        let claude = cfg.provider_overrides.get("claude_code").unwrap();
        assert_eq!(
            claude.tool_integration_mode,
            Some(soramux_core::proto::ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID)
        );
        assert_eq!(
            claude.mcp_surface,
            Some(soramux_core::proto::McpSurface::MCP_SURFACE_CORE)
        );

        let helper = cfg.custom_agents.get("helper").unwrap();
        assert_eq!(
            helper.tool_integration_mode,
            Some(soramux_core::proto::ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI)
        );
        assert_eq!(
            helper.mcp_surface,
            Some(soramux_core::proto::McpSurface::MCP_SURFACE_DEFERRED)
        );
        assert_eq!(helper.skill_dir.as_deref(), Some("skills"));
    }

    #[test]
    fn rejects_invalid_tool_integration_fields_and_skill_dirs() {
        assert!(
            parse_agents_toml("[integration]\ndefault_mode = \"turbo\"").is_err(),
            "unknown mode slug"
        );
        assert!(
            parse_agents_toml("[integration]\nmcp_surface = \"tiny\"").is_err(),
            "unknown surface slug"
        );
        assert!(
            parse_agents_toml("[providers.codex]\ntool_integration_mode = \"all-in\"").is_err(),
            "unknown provider mode slug"
        );
        for bad_dir in ["../escape", "/abs/path", "a/../b", ".", "a\\b"] {
            let raw = format!(
                "[custom_agents.helper]\ncommand = [\"/bin/true\"]\nskill_dir = \"{bad_dir}\"\n"
            );
            assert!(
                parse_agents_toml(&raw).is_err(),
                "skill_dir `{bad_dir}` must be rejected"
            );
        }
        assert!(
            parse_agents_toml(
                "[custom_agents.helper]\ncommand = [\"/bin/true\"]\ntransport = \"terminal\"\nskill_dir = \"skills\"\n"
            )
            .is_err(),
            "skill_dir is meaningless for Terminal custom agents"
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "comprehensive fixture testing all agents.toml sections and catalog layering"
    )]
    fn parses_full_agents_toml_and_builds_merged_catalog() {
        let raw = r#"
[acp]
registry_url = "https://mirror.example.com/registry.json"
auto_runner_fallback = false
allow_pty_fallback = false
node_bin_dir = "/opt/nvm/v22/bin"
npm_registry = "https://registry.npmmirror.com"

[terminal]
source_rc_files = true

[providers.claude_code]
acp_command = ["/opt/bin/claude-agent-acp"]
env = { CLAUDE_AGENT_ACP_EXPERIMENTAL_V2 = "0" }

[providers.codex]
adapter_version = "2.14.0"
use_host_codex_binary = true

[custom_agents.my-internal]
display_name = "Internal ACP Agent"
transport = "acp"
command = ["/usr/local/bin/my-agent", "--acp"]
env = { FOO = "bar" }
config_dir_env = "MY_AGENT_HOME"

[custom_agents.my-shell]
display_name = "Ops Shell"
transport = "terminal"
command = ["/bin/zsh"]
"#;
        let cfg = parse_agents_toml(raw).unwrap();
        assert_eq!(
            cfg.acp.registry_url,
            "https://mirror.example.com/registry.json"
        );
        assert!(!cfg.acp.auto_runner_fallback);
        assert!(!cfg.acp.allow_pty_fallback);
        assert_eq!(
            cfg.acp.node_bin_dir,
            Some(PathBuf::from("/opt/nvm/v22/bin"))
        );
        assert_eq!(
            cfg.acp.npm_registry.as_deref(),
            Some("https://registry.npmmirror.com")
        );
        assert!(cfg.acp.source_rc_files);

        // SQLite custom agent with the same slug is overridden by agents.toml, while another survives.
        let sqlite_customs = vec![
            CustomAgentConfig {
                slug: "my-internal".to_owned(),
                display_name: "SQLite Shadowed".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_ACP,
                command: vec!["/old/bin".to_owned()],
                env: BTreeMap::new(),
                config_dir_env: None,
                from_config_file: false,
                tool_integration_mode: None,
                mcp_surface: None,
                skill_dir: None,
            },
            CustomAgentConfig {
                slug: "rpc-agent".to_owned(),
                display_name: "RPC Agent".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_ACP,
                command: vec!["/usr/bin/rpc-agent".to_owned()],
                env: BTreeMap::new(),
                config_dir_env: None,
                from_config_file: false,
                tool_integration_mode: None,
                mcp_surface: None,
                skill_dir: None,
            },
        ];
        let installed = vec![
            InstalledAdapterRecord {
                agent_id: "codex".to_owned(),
                provider_id: "codex".to_owned(),
                display_name: "Codex CLI".to_owned(),
                version: "2.14.0".to_owned(),
                distribution_kind: AdapterDistributionKind::Npx,
                target: "npm".to_owned(),
                entry_rel_path: "codex/2.14.0/npm/dist/index.js".to_owned(),
                args: Vec::new(),
                env: BTreeMap::new(),
                sha256: None,
                installed_unix_ms: 100,
            },
            InstalledAdapterRecord {
                agent_id: "goose".to_owned(),
                provider_id: "registry:goose".to_owned(),
                display_name: "Goose".to_owned(),
                version: "1.2.0".to_owned(),
                distribution_kind: AdapterDistributionKind::Binary,
                target: "linux-x86_64".to_owned(),
                entry_rel_path: "goose/1.2.0/linux-x86_64/goose".to_owned(),
                args: vec!["acp".to_owned()],
                env: BTreeMap::new(),
                sha256: Some("abc".to_owned()),
                installed_unix_ms: 200,
            },
        ];

        let catalog = build_agent_catalog_for_target(
            7,
            &cfg,
            &sqlite_customs,
            &installed,
            &BTreeMap::new(),
            "linux-x86_64",
        );
        assert_eq!(catalog.catalog_generation, 7);
        assert!(catalog.is_config_owned_custom_slug("my-internal"));
        assert!(!catalog.is_config_owned_custom_slug("rpc-agent"));

        let claude = catalog.get("claude_code").unwrap();
        assert_eq!(
            claude.override_command,
            Some(vec!["/opt/bin/claude-agent-acp".to_owned()])
        );
        assert_eq!(
            claude
                .override_env
                .get("CLAUDE_AGENT_ACP_EXPERIMENTAL_V2")
                .map(String::as_str),
            Some("0")
        );

        let codex = catalog.get("codex").unwrap();
        assert_eq!(codex.adapter_version_pin.as_deref(), Some("2.14.0"));
        assert!(codex.use_host_codex_binary);
        assert_eq!(
            codex.installed_adapter.as_ref().map(|r| r.version.as_str()),
            Some("2.14.0")
        );

        let custom = catalog.get("custom:my-internal").unwrap();
        assert_eq!(custom.display_name, "Internal ACP Agent");
        assert!(custom.from_config_file);
        assert_eq!(custom.config_dir_env.as_deref(), Some("MY_AGENT_HOME"));

        let shell = catalog.get("custom:my-shell").unwrap();
        assert_eq!(shell.transport, AgentTransport::AGENT_TRANSPORT_TERMINAL);

        let goose = catalog.get("registry:goose").unwrap();
        assert_eq!(goose.display_name, "Goose");
        assert_eq!(goose.provider, AgentProvider::AGENT_PROVIDER_CUSTOM);
    }

    #[test]
    fn rejects_invalid_identifiers_urls_versions_and_transports() {
        // Non-HTTPS registry URL
        assert!(
            parse_agents_toml("[acp]\nregistry_url = \"http://evil.example/reg.json\"").is_err()
        );
        // Floating adapter_version
        assert!(parse_agents_toml("[providers.codex]\nadapter_version = \"latest\"").is_err());
        assert!(parse_agents_toml("[providers.codex]\nadapter_version = \"^2.13.0\"").is_err());
        // Path traversal in custom slug
        assert!(
            parse_agents_toml("[custom_agents.\"../escape\"]\ncommand = [\"/bin/sh\"]").is_err()
        );
        // Colon in custom slug
        assert!(
            parse_agents_toml("[custom_agents.\"bad:slug\"]\ncommand = [\"/bin/sh\"]").is_err()
        );
        // Invalid transport
        assert!(
            parse_agents_toml("[custom_agents.good]\ntransport = \"pty\"\ncommand = [\"/bin/sh\"]")
                .is_err()
        );
        // Empty command
        assert!(parse_agents_toml("[custom_agents.good]\ncommand = []").is_err());
        // Invalid config_dir_env
        assert!(
            parse_agents_toml(
                "[custom_agents.good]\ncommand = [\"/bin/sh\"]\nconfig_dir_env = \"BAD=VAR\""
            )
            .is_err()
        );
        // Unknown top-level key
        assert!(parse_agents_toml("[unknown_section]\nfoo = 1").is_err());
    }
}
