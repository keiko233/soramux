//! `AgentCatalogActor`: sole writer of the versioned [`AgentCatalog`] snapshot
//! (docs/architecture/acp-provider-resolution-and-terminal-mode.md §3.2, §4.1, ADR 0010, ADR 0019).
//!
//! Serializes every catalog mutation (`Reload`, `SIGHUP`, `UpsertCustomAgent`,
//! `RemoveCustomAgent`, `AdapterInstalled`, `EnableCuratedPreset`, and background Cursor Tier 2
//! verification results) and publishes immutable `Arc<AgentCatalog>` snapshots through a
//! `tokio::sync::watch` channel read lock-free by `SharedCtx` consumers (`SessionSupervisor`,
//! `CapabilityRegistryActor`, `ClusterRpc`).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::agent::{
    AgentCatalog, AgentCatalogEntry, CustomAgentConfig, InstalledAdapterRecord, ProviderId,
    validate_identifier_segment,
};
use soramux_core::proto::{AgentProvider, AgentTransport};
use soramux_core::runtime::{AccountEnvSpec, EMPTY_ENV, SpawnSpec, build_sanitized_env};
use soramux_core::storage::AgentConfigStore as _;
use soramux_runtime::host::{HostDriver, find_on_path};
use soramux_runtime::resolver::fingerprint_file;
use soramux_storage::SqliteStore;
use tokio::sync::watch;

use crate::agent_config::{
    AgentsTomlConfig, build_agent_catalog, load_agents_toml, validate_env_var_name,
};
use crate::context::{SharedCtx, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Bounded deadline for background `cursor-agent --help` Tier 2 verification.
const CURSOR_VERIFY_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum captured stdout/stderr bytes for `cursor-agent --help`.
const CURSOR_VERIFY_MAX_BYTES: usize = 64 * 1024;

/// First-class catalog preset & detection descriptor for modern coding CLIs beyond the 5 core
/// built-in `AgentProvider` variants (ADR 0019 / Spec 04 §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CuratedCliPreset {
    /// Canonical lowercase slug (valid `registry:<slug>` and `custom:<slug>` identifier segment).
    pub slug: &'static str,
    /// Canonical registry `provider_id` (`"registry:<slug>"`).
    pub provider_id: &'static str,
    /// Human-readable brand display name.
    pub display_name: &'static str,
    /// Preferred transport (`AGENT_TRANSPORT_ACP` when an ACP stdio mode exists, else `TERMINAL`).
    pub default_transport: AgentTransport,
    /// Native ACP stdio command on `PATH`, when supported by the CLI.
    pub acp_command: Option<&'static [&'static str]>,
    /// Interactive TUI / primary CLI entrypoint on `PATH`.
    pub tui_command: &'static [&'static str],
    /// Optional environment variable isolating per-profile configuration state.
    pub config_dir_env: Option<&'static str>,
    /// Short install hint surfaced when neither ACP adapter nor host CLI binary is present.
    pub install_hint: &'static str,
}

/// Result of stat-only host `PATH` detection against [`CURATED_CLI_AGENT_PRESETS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedCuratedCliPreset {
    /// Matched preset descriptor.
    pub preset: &'static CuratedCliPreset,
    /// Resolved executable path on `PATH`, if installed.
    pub executable_path: Option<PathBuf>,
    /// Whether the native ACP command binary was found on `PATH`.
    pub acp_binary_present: bool,
    /// Whether the interactive TUI binary was found on `PATH`.
    pub tui_binary_present: bool,
}

/// Curated 21-entry modern coding CLI catalog (combining with the 5 built-ins for 26 total first-class
/// agent descriptors, ADR 0019 §4).
pub const CURATED_CLI_AGENT_PRESETS: &[CuratedCliPreset] = &[
    CuratedCliPreset {
        slug: "aider",
        provider_id: "registry:aider",
        display_name: "Aider",
        default_transport: AgentTransport::AGENT_TRANSPORT_TERMINAL,
        acp_command: None,
        tui_command: &["aider"],
        config_dir_env: Some("AIDER_CONFIG_DIR"),
        install_hint: "uv tool install aider-chat",
    },
    CuratedCliPreset {
        slug: "goose",
        provider_id: "registry:goose",
        display_name: "Goose",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["goose", "acp"]),
        tui_command: &["goose"],
        config_dir_env: Some("GOOSE_CONFIG_DIR"),
        install_hint: "brew install block-goose-cli",
    },
    CuratedCliPreset {
        slug: "cline",
        provider_id: "registry:cline",
        display_name: "Cline",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["cline", "--acp"]),
        tui_command: &["cline"],
        config_dir_env: Some("CLINE_DIR"),
        install_hint: "npm install -g cline",
    },
    CuratedCliPreset {
        slug: "roo_code",
        provider_id: "registry:roo_code",
        display_name: "Roo Code",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["roo-code", "--acp"]),
        tui_command: &["roo-code"],
        config_dir_env: Some("ROO_CODE_HOME"),
        install_hint: "npm install -g @roocode/cli",
    },
    CuratedCliPreset {
        slug: "kilo_code",
        provider_id: "registry:kilo_code",
        display_name: "Kilo Code",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["kilocode", "--acp"]),
        tui_command: &["kilocode"],
        config_dir_env: Some("KILOCODE_HOME"),
        install_hint: "npm install -g @kilocode/cli",
    },
    CuratedCliPreset {
        slug: "crush",
        provider_id: "registry:crush",
        display_name: "Crush",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["crush", "acp"]),
        tui_command: &["crush"],
        config_dir_env: Some("CRUSH_CONFIG_DIR"),
        install_hint: "brew install charmbracelet/tap/crush",
    },
    CuratedCliPreset {
        slug: "qwen_code",
        provider_id: "registry:qwen_code",
        display_name: "Qwen Code",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["qwen", "--acp"]),
        tui_command: &["qwen"],
        config_dir_env: Some("QWEN_CODE_HOME"),
        install_hint: "npm install -g @qwen-code/qwen-code",
    },
    CuratedCliPreset {
        slug: "kimi_cli",
        provider_id: "registry:kimi_cli",
        display_name: "Kimi CLI",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["kimi", "--acp"]),
        tui_command: &["kimi"],
        config_dir_env: Some("KIMI_HOME"),
        install_hint: "uv tool install kimi-cli",
    },
    CuratedCliPreset {
        slug: "amp",
        provider_id: "registry:amp",
        display_name: "Amp",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["amp", "--acp"]),
        tui_command: &["amp"],
        config_dir_env: Some("AMP_CONFIG_DIR"),
        install_hint: "npm install -g @sourcegraph/amp",
    },
    CuratedCliPreset {
        slug: "droid",
        provider_id: "registry:droid",
        display_name: "Factory Droid",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["droid", "acp"]),
        tui_command: &["droid"],
        config_dir_env: Some("FACTORY_HOME"),
        install_hint: "curl -fsSL https://app.factory.ai/cli | sh",
    },
    CuratedCliPreset {
        slug: "auggie",
        provider_id: "registry:auggie",
        display_name: "Auggie",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["auggie", "--acp"]),
        tui_command: &["auggie"],
        config_dir_env: Some("AUGMENT_HOME"),
        install_hint: "npm install -g @augmentcode/auggie",
    },
    CuratedCliPreset {
        slug: "openhands",
        provider_id: "registry:openhands",
        display_name: "OpenHands",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["openhands", "--acp"]),
        tui_command: &["openhands"],
        config_dir_env: Some("OPENHANDS_CONFIG_DIR"),
        install_hint: "uv tool install openhands",
    },
    CuratedCliPreset {
        slug: "zed_acp",
        provider_id: "registry:zed_acp",
        display_name: "Zed ACP",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["zed-acp"]),
        tui_command: &["zed-acp"],
        config_dir_env: None,
        install_hint: "cargo install zed-acp",
    },
    CuratedCliPreset {
        slug: "plandex",
        provider_id: "registry:plandex",
        display_name: "Plandex",
        default_transport: AgentTransport::AGENT_TRANSPORT_TERMINAL,
        acp_command: None,
        tui_command: &["plandex"],
        config_dir_env: Some("PLANDEX_HOME"),
        install_hint: "curl -sL https://plandex.ai/install.sh | bash",
    },
    CuratedCliPreset {
        slug: "gemini_cli",
        provider_id: "registry:gemini_cli",
        display_name: "Gemini CLI",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["gemini", "--experimental-acp"]),
        tui_command: &["gemini"],
        config_dir_env: Some("GEMINI_CLI_HOME"),
        install_hint: "npm install -g @google/gemini-cli",
    },
    CuratedCliPreset {
        slug: "github_copilot",
        provider_id: "registry:github_copilot",
        display_name: "GitHub Copilot",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["copilot-agent-acp"]),
        tui_command: &["gh", "copilot"],
        config_dir_env: Some("GH_CONFIG_DIR"),
        install_hint: "gh extension install github/gh-copilot",
    },
    CuratedCliPreset {
        slug: "kiro",
        provider_id: "registry:kiro",
        display_name: "Kiro CLI",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["kiro-cli", "acp"]),
        tui_command: &["kiro-cli"],
        config_dir_env: Some("KIRO_CONFIG_DIR"),
        install_hint: "brew install kiro-cli",
    },
    CuratedCliPreset {
        slug: "deepseek",
        provider_id: "registry:deepseek",
        display_name: "DeepSeek CLI",
        default_transport: AgentTransport::AGENT_TRANSPORT_TERMINAL,
        acp_command: None,
        tui_command: &["deepseek"],
        config_dir_env: Some("DEEPSEEK_HOME"),
        install_hint: "npm install -g deepseek-cli",
    },
    CuratedCliPreset {
        slug: "mistral_vibe",
        provider_id: "registry:mistral_vibe",
        display_name: "Mistral Vibe",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["vibe", "--acp"]),
        tui_command: &["vibe"],
        config_dir_env: Some("MISTRAL_VIBE_HOME"),
        install_hint: "uv tool install mistral-vibe",
    },
    CuratedCliPreset {
        slug: "rovo_dev",
        provider_id: "registry:rovo_dev",
        display_name: "Rovo Dev",
        default_transport: AgentTransport::AGENT_TRANSPORT_TERMINAL,
        acp_command: None,
        tui_command: &["acli", "rovodev"],
        config_dir_env: None,
        install_hint: "brew install atlassian/tap/acli",
    },
    CuratedCliPreset {
        slug: "grok_build",
        provider_id: "registry:grok_build",
        display_name: "Grok Build",
        default_transport: AgentTransport::AGENT_TRANSPORT_ACP,
        acp_command: Some(&["grok", "--acp"]),
        tui_command: &["grok"],
        config_dir_env: Some("GROK_CONFIG_DIR"),
        install_hint: "npm install -g @xai/grok-cli",
    },
];

/// Returns the static table of curated modern coding CLI agent presets (20+ entries).
#[must_use]
pub const fn curated_cli_presets() -> &'static [CuratedCliPreset] {
    CURATED_CLI_AGENT_PRESETS
}

/// Looks up a curated CLI preset by slug (`"aider"`, `"roo-code"`, `"kimi_code"`) or prefixed
/// `provider_id` (`"registry:aider"`, `"custom:aider"`).
#[must_use]
pub fn lookup_curated_cli_preset(slug_or_provider_id: &str) -> Option<&'static CuratedCliPreset> {
    let trimmed = slug_or_provider_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed
        .strip_prefix("registry:")
        .or_else(|| trimmed.strip_prefix("custom:"))
        .unwrap_or(trimmed)
        .to_ascii_lowercase()
        .replace('-', "_");
    let alias = match normalized.as_str() {
        "factory_droid" => "droid",
        "kimi_code" => "kimi_cli",
        "roocode" => "roo_code",
        "kilocode" => "kilo_code",
        "copilot" => "github_copilot",
        other => other,
    };
    curated_cli_presets()
        .iter()
        .find(|preset| preset.slug == alias)
}

/// Projects a [`CuratedCliPreset`] into an [`AgentCatalogEntry`] under its canonical
/// `registry:<slug>` provider identifier.
#[must_use]
pub fn curated_preset_to_catalog_entry(preset: &CuratedCliPreset) -> AgentCatalogEntry {
    AgentCatalogEntry {
        provider_id: preset.provider_id.to_owned(),
        provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
        display_name: preset.display_name.to_owned(),
        transport: preset.default_transport,
        native_acp_command: preset
            .acp_command
            .map(|cmd| cmd.iter().map(|s| (*s).to_owned()).collect()),
        tui_command: Some(preset.tui_command.iter().map(|s| (*s).to_owned()).collect()),
        override_command: None,
        container_acp_command: None,
        override_env: BTreeMap::new(),
        config_dir_env: preset.config_dir_env.map(str::to_owned),
        adapter_package: None,
        adapter_version_pin: None,
        use_host_codex_binary: false,
        direct_cli_flavor: None,
        direct_cli_enabled: false,
        installed_adapter: None,
        from_config_file: false,
    }
}

/// Projects a [`CuratedCliPreset`] into a ready-to-persist [`CustomAgentConfig`] (`custom:<slug>`).
#[must_use]
pub fn curated_preset_to_custom_config(preset: &CuratedCliPreset) -> CustomAgentConfig {
    let (transport, command) = match preset.acp_command {
        Some(acp_cmd) if preset.default_transport == AgentTransport::AGENT_TRANSPORT_ACP => (
            AgentTransport::AGENT_TRANSPORT_ACP,
            acp_cmd.iter().map(|s| (*s).to_owned()).collect(),
        ),
        _ => (
            AgentTransport::AGENT_TRANSPORT_TERMINAL,
            preset.tui_command.iter().map(|s| (*s).to_owned()).collect(),
        ),
    };
    CustomAgentConfig {
        slug: preset.slug.to_owned(),
        display_name: preset.display_name.to_owned(),
        transport,
        command,
        env: BTreeMap::new(),
        config_dir_env: preset.config_dir_env.map(str::to_owned),
        from_config_file: false,
        tool_integration_mode: None,
        mcp_surface: None,
        skill_dir: None,
    }
}

/// Stat-only scan of `search_path` for every curated CLI preset (zero subprocesses spawned).
#[must_use]
pub fn detect_curated_cli_presets(
    search_path: &OsStr,
    pathext: Option<&OsStr>,
) -> Vec<DetectedCuratedCliPreset> {
    curated_cli_presets()
        .iter()
        .map(|preset| {
            let acp_path = preset
                .acp_command
                .and_then(|cmd| cmd.first())
                .and_then(|bin| find_on_path(bin, search_path, pathext));
            let tui_path = preset
                .tui_command
                .first()
                .and_then(|bin| find_on_path(bin, search_path, pathext));
            DetectedCuratedCliPreset {
                preset,
                acp_binary_present: acp_path.is_some(),
                tui_binary_present: tui_path.is_some(),
                executable_path: acp_path.or(tui_path),
            }
        })
        .collect()
}

/// Enriches any `registry:<slug>` entries already present in `catalog` (from `agents.toml`
/// `[providers."registry:<slug>"]` or `installed_adapters`) with curated display names, TUI
/// fallbacks, and config-dir env vars without injecting unconfigured synthetic rows or shadowing
/// Tier 1 overrides / Tier 3 installed registry adapters.
pub fn enrich_catalog_with_curated_presets(catalog: &mut AgentCatalog) {
    for (provider_id, entry) in &mut catalog.entries {
        let Some(preset) = lookup_curated_cli_preset(provider_id) else {
            continue;
        };
        let template = curated_preset_to_catalog_entry(preset);
        if entry.display_name == preset.slug || entry.display_name.trim().is_empty() {
            entry.display_name = template.display_name;
        }
        if entry.tui_command.is_none() {
            entry.tui_command = template.tui_command;
        }
        if entry.config_dir_env.is_none() {
            entry.config_dir_env = template.config_dir_env;
        }
        if entry.native_acp_command.is_none()
            && entry.installed_adapter.is_none()
            && entry.override_command.is_none()
        {
            entry.native_acp_command = template.native_acp_command;
        }
    }
}

/// Loads `<data_dir>/agents.toml` + SQLite `custom_agents` / `installed_adapters` to build the
/// initial [`AgentCatalog`] snapshot during daemon startup, before `SharedCtx` and actors start
/// (ADR 0010 §3.2).
///
/// Bad `agents.toml` content is logged as an error and falls back to built-in defaults so a
/// syntax error in user config never bricks daemon startup.
pub async fn load_initial_catalog(
    data_dir: &Path,
    sqlite: &SqliteStore,
) -> (AgentsTomlConfig, AgentCatalog) {
    let dir = data_dir.to_path_buf();
    let toml_cfg = match tokio::task::spawn_blocking(move || load_agents_toml(&dir)).await {
        Ok(Ok(cfg)) => cfg,
        Ok(Err(error)) => {
            tracing::error!(
                %error,
                "failed to load agents.toml on startup; falling back to built-in defaults"
            );
            AgentsTomlConfig::default()
        }
        Err(error) => {
            tracing::error!(
                %error,
                "agents.toml loader task panicked on startup; falling back to built-in defaults"
            );
            AgentsTomlConfig::default()
        }
    };

    let custom_agents = match sqlite.list_custom_agents().await {
        Ok(list) => list,
        Err(error) => {
            tracing::error!(%error, "failed to load custom_agents from SQLite on startup");
            Vec::new()
        }
    };
    let installed_adapters = match sqlite.list_installed_adapters().await {
        Ok(list) => list,
        Err(error) => {
            tracing::error!(%error, "failed to load installed_adapters from SQLite on startup");
            Vec::new()
        }
    };

    let mut catalog = build_agent_catalog(
        1,
        &toml_cfg,
        &custom_agents,
        &installed_adapters,
        &BTreeMap::new(),
    );
    enrich_catalog_with_curated_presets(&mut catalog);
    (toml_cfg, catalog)
}

/// Messages accepted by [`AgentCatalogActor`].
#[derive(Debug)]
pub enum AgentCatalogMsg {
    /// Reload `<data_dir>/agents.toml` and SQLite rows, publishing a new snapshot on success.
    /// Invalid `agents.toml` is logged and rejected while keeping the previous catalog intact.
    Reload {
        /// Reply with the newly published snapshot.
        reply: RpcReplyPort<DaemonResult<Arc<AgentCatalog>>>,
    },
    /// Persist a custom agent in SQLite (`FAILED_PRECONDITION` if owned by `agents.toml`) and
    /// publish an updated catalog.
    UpsertCustomAgent {
        /// Custom agent definition (`from_config_file` is ignored; always stored in SQLite).
        config: CustomAgentConfig,
        /// Reply with the newly published snapshot.
        reply: RpcReplyPort<DaemonResult<Arc<AgentCatalog>>>,
    },
    /// Enable one of [`CURATED_CLI_AGENT_PRESETS`] by slug (persisting its preset definition in
    /// SQLite `custom_agents` and publishing an updated catalog snapshot).
    EnableCuratedPreset {
        /// Curated preset slug (e.g. `"aider"`, `"goose"`, `"cline"`, `"qwen_code"`).
        slug: String,
        /// Reply with the newly published snapshot.
        reply: RpcReplyPort<DaemonResult<Arc<AgentCatalog>>>,
    },
    /// Remove an RPC-managed custom agent from SQLite (`FAILED_PRECONDITION` if owned by
    /// `agents.toml`, `NOT_FOUND` if absent) and publish an updated catalog.
    RemoveCustomAgent {
        /// Custom agent slug (without the `custom:` prefix).
        slug: String,
        /// Reply with the newly published snapshot.
        reply: RpcReplyPort<DaemonResult<Arc<AgentCatalog>>>,
    },
    /// Persist a newly installed Tier 3 adapter in SQLite and publish an updated catalog.
    AdapterInstalled {
        /// Installed adapter record.
        record: InstalledAdapterRecord,
        /// Optional reply with the newly published snapshot.
        reply: Option<RpcReplyPort<DaemonResult<Arc<AgentCatalog>>>>,
    },
    /// Internal: record the outcome of background Tier 2 verification (e.g. `cursor-agent --help`).
    Tier2VerificationCompleted {
        /// Canonical provider id (e.g. `"cursor"`).
        provider_id: String,
        /// `<canonical_path>:<size>:<mtime_ns>` fingerprint of the verified binary.
        binary_fingerprint: String,
        /// Whether the binary advertised ACP support.
        supported: bool,
    },
}

/// Startup arguments for [`AgentCatalogActor`].
#[derive(Debug)]
pub struct AgentCatalogArgs {
    /// Shared daemon context.
    pub ctx: SharedCtx,
    /// Shared `watch::Sender` owned by `RootSupervisor` so restarts reuse the same channel.
    pub publisher: watch::Sender<Arc<AgentCatalog>>,
    /// Whether `pre_start` / `Reload` should spawn background `cursor-agent --help` verification.
    pub verify_cursor_on_start: bool,
}

/// The agent catalog actor.
#[derive(Debug, Default)]
pub struct AgentCatalogActor;

/// Private mutable state owned exclusively by [`AgentCatalogActor`].
pub struct AgentCatalogState {
    ctx: SharedCtx,
    publisher: watch::Sender<Arc<AgentCatalog>>,
    toml_cfg: AgentsTomlConfig,
    verified_tier2_binaries: BTreeMap<String, String>,
    checked_cursor_fp: Option<String>,
    generation: u64,
    verify_cursor: bool,
}

impl std::fmt::Debug for AgentCatalogState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentCatalogState")
            .field("generation", &self.generation)
            .field("verified_tier2", &self.verified_tier2_binaries.len())
            .finish_non_exhaustive()
    }
}

/// Returns `true` when `cursor-agent --help` output advertises an `acp` subcommand.
#[must_use]
pub fn help_advertises_acp(stdout: &[u8], stderr: &[u8]) -> bool {
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(stdout),
        String::from_utf8_lossy(stderr)
    );
    combined.lines().any(|line| {
        let trimmed = line.trim();
        // Match lines listing `acp` as a subcommand token (e.g. "  acp   Start ACP server" or
        // "cursor-agent acp ...").
        trimmed
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | ';' | '|' | '[' | ']'))
            .any(|tok| tok == "acp")
    })
}

fn validate_custom_agent_for_rpc(config: &mut CustomAgentConfig) -> DaemonResult<()> {
    let slug = config.slug.trim().to_owned();
    validate_identifier_segment("custom agent", &slug)?;
    ProviderId::parse(&format!("custom:{slug}"))?;
    config.slug = slug;

    if !matches!(
        config.transport,
        AgentTransport::AGENT_TRANSPORT_ACP | AgentTransport::AGENT_TRANSPORT_TERMINAL
    ) {
        return Err(DaemonError::invalid(
            "custom agent transport must be AGENT_TRANSPORT_ACP or AGENT_TRANSPORT_TERMINAL",
        ));
    }

    if config.command.is_empty() || config.command[0].trim().is_empty() {
        return Err(DaemonError::invalid(
            "custom agent command must contain at least a non-empty program",
        ));
    }

    for (k, v) in &config.env {
        if k.is_empty() || k.contains('=') || k.contains('\0') {
            return Err(DaemonError::invalid(format!("invalid env var name `{k}`")));
        }
        if v.contains('\0') {
            return Err(DaemonError::invalid(format!(
                "env var `{k}` value must not contain NUL bytes"
            )));
        }
    }

    config.config_dir_env = match config.config_dir_env.take() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                validate_env_var_name("config_dir_env", trimmed).map_err(DaemonError::invalid)?;
                Some(trimmed.to_owned())
            }
        }
        None => None,
    };

    let display = config.display_name.trim().to_owned();
    config.display_name = if display.is_empty() {
        config.slug.clone()
    } else {
        display
    };
    config.from_config_file = false;
    Ok(())
}

fn effective_search_path(node_bin_dir: Option<&Path>) -> OsString {
    let base = std::env::var_os("PATH").unwrap_or_default();
    let Some(dir) = node_bin_dir.filter(|d| !d.as_os_str().is_empty()) else {
        return base;
    };
    let mut dirs = Vec::new();
    dirs.push(dir.to_path_buf());
    dirs.extend(std::env::split_paths(&base));
    std::env::join_paths(dirs).unwrap_or(base)
}

impl AgentCatalogState {
    async fn rebuild_and_publish(&mut self) -> DaemonResult<Arc<AgentCatalog>> {
        let custom_agents = self.ctx.sqlite.list_custom_agents().await?;
        let installed_adapters = self.ctx.sqlite.list_installed_adapters().await?;
        self.generation = self.generation.saturating_add(1);
        let mut built = build_agent_catalog(
            self.generation,
            &self.toml_cfg,
            &custom_agents,
            &installed_adapters,
            &self.verified_tier2_binaries,
        );
        enrich_catalog_with_curated_presets(&mut built);
        let catalog = Arc::new(built);
        self.publisher.send_replace(Arc::clone(&catalog));
        Ok(catalog)
    }

    async fn reload(
        &mut self,
        myself: &ActorRef<AgentCatalogMsg>,
    ) -> DaemonResult<Arc<AgentCatalog>> {
        let data_dir = self.ctx.data_dir.clone();
        let parsed = tokio::task::spawn_blocking(move || load_agents_toml(&data_dir))
            .await
            .map_err(|e| DaemonError::Internal(format!("agents.toml reload task failed: {e}")))?;

        match parsed {
            Ok(toml_cfg) => {
                self.toml_cfg = toml_cfg;
                let catalog = self.rebuild_and_publish().await?;
                self.maybe_spawn_cursor_verification(myself);
                tracing::info!(
                    generation = catalog.catalog_generation,
                    entries = catalog.entries.len(),
                    "reloaded agent catalog"
                );
                Ok(catalog)
            }
            Err(error) => {
                tracing::error!(
                    %error,
                    "invalid agents.toml on reload; keeping previous agent catalog"
                );
                Err(DaemonError::invalid(error.to_string()))
            }
        }
    }

    async fn upsert_custom_agent(
        &mut self,
        mut config: CustomAgentConfig,
    ) -> DaemonResult<Arc<AgentCatalog>> {
        validate_custom_agent_for_rpc(&mut config)?;
        if self.toml_cfg.custom_agents.contains_key(&config.slug) {
            return Err(DaemonError::precondition(format!(
                "custom agent `{}` is defined in read-only agents.toml and cannot be edited via RPC",
                config.slug
            )));
        }
        self.ctx
            .sqlite
            .upsert_custom_agent(&config, now_ms())
            .await?;
        self.rebuild_and_publish().await
    }

    async fn enable_curated_preset(&mut self, raw_slug: &str) -> DaemonResult<Arc<AgentCatalog>> {
        let preset = lookup_curated_cli_preset(raw_slug).ok_or_else(|| {
            DaemonError::not_found(format!(
                "curated CLI preset `{}` not found",
                raw_slug.trim()
            ))
        })?;
        self.upsert_custom_agent(curated_preset_to_custom_config(preset))
            .await
    }

    async fn remove_custom_agent(&mut self, raw_slug: &str) -> DaemonResult<Arc<AgentCatalog>> {
        let slug = raw_slug.trim();
        validate_identifier_segment("custom agent", slug)?;
        if self.toml_cfg.custom_agents.contains_key(slug) {
            return Err(DaemonError::precondition(format!(
                "custom agent `{slug}` is defined in read-only agents.toml and cannot be removed via RPC"
            )));
        }
        let removed = self.ctx.sqlite.remove_custom_agent(slug).await?;
        if !removed {
            return Err(DaemonError::not_found(format!(
                "custom agent `{slug}` not found"
            )));
        }
        self.rebuild_and_publish().await
    }

    async fn record_adapter_installed(
        &mut self,
        record: InstalledAdapterRecord,
    ) -> DaemonResult<Arc<AgentCatalog>> {
        self.ctx.sqlite.upsert_installed_adapter(&record).await?;
        self.rebuild_and_publish().await
    }

    async fn record_tier2_verification(
        &mut self,
        provider_id: String,
        binary_fingerprint: String,
        supported: bool,
    ) {
        let changed = if supported {
            self.verified_tier2_binaries
                .insert(provider_id.clone(), binary_fingerprint.clone())
                .as_deref()
                != Some(binary_fingerprint.as_str())
        } else if self
            .verified_tier2_binaries
            .get(&provider_id)
            .map(String::as_str)
            == Some(binary_fingerprint.as_str())
        {
            self.verified_tier2_binaries.remove(&provider_id).is_some()
        } else {
            false
        };

        if changed {
            if let Err(error) = self.rebuild_and_publish().await {
                tracing::warn!(
                    %provider_id,
                    %error,
                    "failed to publish catalog after Tier 2 verification"
                );
            } else {
                tracing::info!(
                    %provider_id,
                    supported,
                    "updated in-memory Tier 2 ACP verification state"
                );
            }
        }
    }

    /// Spawns a bounded background `cursor-agent --help` check when `cursor-agent` is present on
    /// `PATH` and its binary fingerprint has not been checked yet (ADR 0010 §3.2).
    fn maybe_spawn_cursor_verification(&mut self, myself: &ActorRef<AgentCatalogMsg>) {
        if !self.verify_cursor || self.ctx.shutdown.is_cancelled() {
            return;
        }
        let node_bin_dir = self.toml_cfg.acp.node_bin_dir.clone();
        let search_path = effective_search_path(node_bin_dir.as_deref());
        let pathext = std::env::var_os("PATHEXT");
        let curated_found = detect_curated_cli_presets(&search_path, pathext.as_deref())
            .into_iter()
            .filter(|item| {
                (item.acp_binary_present || item.tui_binary_present)
                    && item.executable_path.is_some()
            })
            .map(|item| item.preset.slug)
            .collect::<Vec<_>>();
        tracing::debug!(?curated_found, "scanned curated coding CLI presets on PATH");
        let Some(cursor_bin) = find_on_path("cursor-agent", &search_path, pathext.as_deref())
        else {
            return;
        };
        let Some(fp) = fingerprint_file(&cursor_bin) else {
            return;
        };
        if self.checked_cursor_fp.as_deref() == Some(fp.as_str()) {
            return;
        }
        self.checked_cursor_fp = Some(fp.clone());

        let data_dir = self.ctx.data_dir.clone();
        let actor = myself.clone();
        let shutdown = self.ctx.shutdown.clone();
        tokio::spawn(async move {
            let env = build_sanitized_env(
                &AccountEnvSpec {
                    provider: AgentProvider::AGENT_PROVIDER_CURSOR,
                    isolated_config_dir: None,
                    runner_env: &EMPTY_ENV,
                    override_env: &EMPTY_ENV,
                    extra_env: &EMPTY_ENV,
                    soramux_env: None,
                    node_bin_dir: node_bin_dir.as_deref(),
                    soramux_bin_dir: None,
                    provider_slug: None,
                    config_dir_env: None,
                    is_macos: cfg!(target_os = "macos"),
                },
                |key| std::env::var(key).ok(),
            );
            let spec = SpawnSpec {
                argv: vec![
                    cursor_bin.to_string_lossy().into_owned(),
                    "--help".to_owned(),
                ],
                cwd: data_dir,
                env,
                transport: AgentTransport::AGENT_TRANSPORT_ACP,
                pty_size: (80, 24),
            };
            let driver = HostDriver::new();
            let supported = tokio::select! {
                () = shutdown.cancelled() => return,
                res = driver.run_helper_bounded(spec, CURSOR_VERIFY_TIMEOUT, CURSOR_VERIFY_MAX_BYTES) => {
                    match res {
                        Ok(out) => out.exit_code == 0 && help_advertises_acp(&out.stdout, &out.stderr),
                        Err(error) => {
                            tracing::debug!(%error, "cursor-agent --help verification failed");
                            false
                        }
                    }
                }
            };
            let _ = actor.cast(AgentCatalogMsg::Tier2VerificationCompleted {
                provider_id: "cursor".to_owned(),
                binary_fingerprint: fp,
                supported,
            });
        });
    }
}

impl Actor for AgentCatalogActor {
    type Msg = AgentCatalogMsg;
    type State = AgentCatalogState;
    type Arguments = AgentCatalogArgs;

    async fn pre_start(
        &self,
        myself: ActorRef<Self::Msg>,
        args: AgentCatalogArgs,
    ) -> Result<Self::State, ActorProcessingErr> {
        let data_dir = args.ctx.data_dir.clone();
        let toml_cfg = match tokio::task::spawn_blocking(move || load_agents_toml(&data_dir)).await
        {
            Ok(Ok(cfg)) => cfg,
            Ok(Err(error)) => {
                tracing::error!(
                    %error,
                    "invalid agents.toml while starting AgentCatalogActor; using defaults"
                );
                AgentsTomlConfig::default()
            }
            Err(error) => {
                tracing::error!(%error, "agents.toml load task failed; using defaults");
                AgentsTomlConfig::default()
            }
        };

        let current = args.publisher.borrow().clone();
        let mut state = AgentCatalogState {
            ctx: args.ctx,
            publisher: args.publisher,
            toml_cfg,
            verified_tier2_binaries: current.verified_tier2_binaries.clone(),
            checked_cursor_fp: None,
            generation: current.catalog_generation,
            verify_cursor: args.verify_cursor_on_start,
        };
        state.maybe_spawn_cursor_verification(&myself);
        Ok(state)
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            AgentCatalogMsg::Reload { reply: port } => {
                let res = state.reload(&myself).await;
                reply(port, res);
            }
            AgentCatalogMsg::UpsertCustomAgent {
                config,
                reply: port,
            } => {
                let res = state.upsert_custom_agent(config).await;
                reply(port, res);
            }
            AgentCatalogMsg::EnableCuratedPreset { slug, reply: port } => {
                let res = state.enable_curated_preset(&slug).await;
                reply(port, res);
            }
            AgentCatalogMsg::RemoveCustomAgent { slug, reply: port } => {
                let res = state.remove_custom_agent(&slug).await;
                reply(port, res);
            }
            AgentCatalogMsg::AdapterInstalled {
                record,
                reply: port,
            } => {
                let res = state.record_adapter_installed(record).await;
                if let Some(port) = port {
                    reply(port, res);
                } else if let Err(error) = res {
                    tracing::error!(%error, "failed to record installed adapter in catalog");
                }
            }
            AgentCatalogMsg::Tier2VerificationCompleted {
                provider_id,
                binary_fingerprint,
                supported,
            } => {
                state
                    .record_tier2_verification(provider_id, binary_fingerprint, supported)
                    .await;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_config::AGENTS_CONFIG_FILE;
    use crate::context::call;
    use crate::context::{ActorKind, Ctx, Federation, OciSettings, Tunables};
    use soramux_core::proto::ClusterRef;
    use soramux_core::storage::{ClusterRecord, ClusterStore as _};
    use soramux_storage::HotStore;
    use soramux_transport::{LocalEndpoint, PeerIdentity, SessionTokenAuthority};
    use std::collections::HashMap;
    use tokio_util::sync::CancellationToken;

    async fn build_rig(
        initial_toml: Option<&str>,
    ) -> (
        tempfile::TempDir,
        SharedCtx,
        ActorRef<AgentCatalogMsg>,
        watch::Receiver<Arc<AgentCatalog>>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        if let Some(raw) = initial_toml {
            std::fs::write(dir.path().join(AGENTS_CONFIG_FILE), raw).unwrap();
        }
        let sqlite = SqliteStore::open(&dir.path().join("soramux.db"))
            .await
            .unwrap();
        sqlite
            .upsert_cluster(&ClusterRecord {
                cluster_ref: ClusterRef {
                    cluster_id: "local".to_owned(),
                    ..Default::default()
                },
                daemon_version: None,
                created_unix_ms: 0,
                updated_unix_ms: 0,
            })
            .await
            .unwrap();
        let hot = HotStore::open(&dir.path().join("hot.redb")).unwrap();
        let identity = Arc::new(PeerIdentity::load_or_create(dir.path()).unwrap());
        let (_toml_cfg, initial_catalog) = load_initial_catalog(dir.path(), &sqlite).await;
        let (catalog_tx, catalog_rx) = watch::channel(Arc::new(initial_catalog));
        let sub_rx = catalog_rx.clone();

        let ctx: SharedCtx = Arc::new(Ctx {
            ns: soramux_core::ids::SessionId::new().to_string(),
            cluster: ClusterRef {
                cluster_id: "local".to_owned(),
                ..Default::default()
            },
            data_dir: dir.path().to_path_buf(),
            browse_roots: Vec::new(),
            home_dir: None,
            endpoint: LocalEndpoint::Unix(dir.path().join("test.sock")),
            sqlite,
            hot,
            tokens: SessionTokenAuthority::new().unwrap(),
            web_token: None,
            web_no_auth: false,
            driver: HostDriver::new(),
            oci: OciSettings::default(),
            shutdown: CancellationToken::new(),
            tunables: Tunables {
                session_token_ttl: Duration::from_secs(3600),
                agent_start_timeout: Duration::from_secs(10),
                mcp_command: None,
                shutdown_grace: Duration::from_secs(5),
            },
            federation: Federation {
                identity,
                pq_policy: soramux_transport::PeerPqPolicy::default(),
                advertise_url: None,
                pairing_token: None,
                probe_interval: Duration::from_secs(30),
            },
            catalog_rx,
            adapter_installer: Arc::new(crate::adapter_installer::AdapterInstaller::new(Arc::new(
                crate::registry::WebPkiRegistryFetcher::with_extra_roots(None).unwrap(),
            ))),
            profile_fs_locks: std::sync::Mutex::new(HashMap::new()),
        });

        let (actor, _join) = Actor::spawn(
            Some(ctx.actor_name(ActorKind::AgentCatalog)),
            AgentCatalogActor,
            AgentCatalogArgs {
                ctx: Arc::clone(&ctx),
                publisher: catalog_tx,
                verify_cursor_on_start: false,
            },
        )
        .await
        .unwrap();

        (dir, ctx, actor, sub_rx)
    }

    #[tokio::test]
    async fn reload_keeps_previous_snapshot_on_bad_config() {
        let valid = r#"
[providers.claude_code]
acp_command = ["/opt/bin/claude-agent-acp"]
"#;
        let (dir, ctx, actor, _rx) = build_rig(Some(valid)).await;
        assert_eq!(ctx.catalog().catalog_generation, 1);
        assert_eq!(
            ctx.catalog().get("claude_code").unwrap().override_command,
            Some(vec!["/opt/bin/claude-agent-acp".to_owned()])
        );

        // Corrupt agents.toml and attempt reload.
        std::fs::write(
            dir.path().join(AGENTS_CONFIG_FILE),
            "[acp]\nregistry_url = \"http://insecure.example/reg.json\"\n",
        )
        .unwrap();
        let err = call(&actor, |reply| AgentCatalogMsg::Reload { reply }, None)
            .await
            .unwrap_err();
        assert!(matches!(err, DaemonError::InvalidArgument(_)), "{err}");

        // Previous snapshot must remain untouched.
        assert_eq!(ctx.catalog().catalog_generation, 1);
        assert_eq!(
            ctx.catalog().get("claude_code").unwrap().override_command,
            Some(vec!["/opt/bin/claude-agent-acp".to_owned()])
        );

        // Fix agents.toml and reload -> generation advances.
        std::fs::write(
            dir.path().join(AGENTS_CONFIG_FILE),
            "[providers.claude_code]\nacp_command = [\"/opt/v2/claude-agent-acp\"]\n",
        )
        .unwrap();
        let updated = call(&actor, |reply| AgentCatalogMsg::Reload { reply }, None)
            .await
            .unwrap();
        assert_eq!(updated.catalog_generation, 2);
        assert_eq!(
            ctx.catalog().get("claude_code").unwrap().override_command,
            Some(vec!["/opt/v2/claude-agent-acp".to_owned()])
        );
        actor.stop(None);
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises TOML precedence, SQLite persistence, removal, and concurrent serialization"
    )]
    async fn custom_agent_rpc_mutations_respect_toml_precedence_and_serialize() {
        let toml = r#"
[custom_agents.toml-owned]
display_name = "From TOML"
transport = "acp"
command = ["/opt/toml-agent"]
"#;
        let (_dir, ctx, actor, mut rx) = build_rig(Some(toml)).await;
        assert!(ctx.catalog().is_config_owned_custom_slug("toml-owned"));

        // Upsert & Remove targeting a TOML-owned slug must fail with FAILED_PRECONDITION.
        let err = call(
            &actor,
            |reply| AgentCatalogMsg::UpsertCustomAgent {
                config: CustomAgentConfig {
                    slug: "toml-owned".to_owned(),
                    display_name: "Override Attempt".to_owned(),
                    transport: AgentTransport::AGENT_TRANSPORT_ACP,
                    command: vec!["/opt/other".to_owned()],
                    env: BTreeMap::new(),
                    config_dir_env: None,
                    from_config_file: false,
                    tool_integration_mode: None,
                    mcp_surface: None,
                    skill_dir: None,
                },
                reply,
            },
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DaemonError::FailedPrecondition(_)), "{err}");

        let err = call(
            &actor,
            |reply| AgentCatalogMsg::RemoveCustomAgent {
                slug: "toml-owned".to_owned(),
                reply,
            },
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DaemonError::FailedPrecondition(_)), "{err}");

        // RPC-managed custom agent succeeds, publishes via watch, and persists in SQLite.
        let updated = call(
            &actor,
            |reply| AgentCatalogMsg::UpsertCustomAgent {
                config: CustomAgentConfig {
                    slug: "rpc-agent".to_owned(),
                    display_name: "RPC Agent".to_owned(),
                    transport: AgentTransport::AGENT_TRANSPORT_ACP,
                    command: vec!["/usr/local/bin/rpc-agent".to_owned(), "--acp".to_owned()],
                    env: BTreeMap::new(),
                    config_dir_env: Some("RPC_AGENT_HOME".to_owned()),
                    from_config_file: false,
                    tool_integration_mode: None,
                    mcp_surface: None,
                    skill_dir: None,
                },
                reply,
            },
            None,
        )
        .await
        .unwrap();
        assert!(updated.get("custom:rpc-agent").is_some());
        rx.changed().await.unwrap();
        assert_eq!(rx.borrow().catalog_generation, updated.catalog_generation);

        // Concurrent mutations serialize cleanly without dropping Tier 2 verification flags.
        actor
            .cast(AgentCatalogMsg::Tier2VerificationCompleted {
                provider_id: "cursor".to_owned(),
                binary_fingerprint: "/usr/bin/cursor-agent:123:456".to_owned(),
                supported: true,
            })
            .unwrap();
        let after_second = call(
            &actor,
            |reply| AgentCatalogMsg::UpsertCustomAgent {
                config: CustomAgentConfig {
                    slug: "rpc-agent-2".to_owned(),
                    display_name: "RPC Agent 2".to_owned(),
                    transport: AgentTransport::AGENT_TRANSPORT_ACP,
                    command: vec!["/usr/local/bin/rpc-agent-2".to_owned()],
                    env: BTreeMap::new(),
                    config_dir_env: None,
                    from_config_file: false,
                    tool_integration_mode: None,
                    mcp_surface: None,
                    skill_dir: None,
                },
                reply,
            },
            None,
        )
        .await
        .unwrap();
        assert!(after_second.get("custom:rpc-agent").is_some());
        assert!(after_second.get("custom:rpc-agent-2").is_some());
        assert_eq!(
            after_second
                .verified_tier2_binaries
                .get("cursor")
                .map(String::as_str),
            Some("/usr/bin/cursor-agent:123:456")
        );

        // Remove RPC-managed custom agent succeeds; second remove returns NotFound.
        let after_remove = call(
            &actor,
            |reply| AgentCatalogMsg::RemoveCustomAgent {
                slug: "rpc-agent".to_owned(),
                reply,
            },
            None,
        )
        .await
        .unwrap();
        assert!(after_remove.get("custom:rpc-agent").is_none());

        let err = call(
            &actor,
            |reply| AgentCatalogMsg::RemoveCustomAgent {
                slug: "rpc-agent".to_owned(),
                reply,
            },
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DaemonError::NotFound(_)), "{err}");

        actor.stop(None);
    }

    #[test]
    fn curated_cli_presets_validate_identifiers_and_detect_on_path() {
        assert!(curated_cli_presets().len() >= 20);
        for preset in curated_cli_presets() {
            validate_identifier_segment("preset slug", preset.slug).unwrap();
            let parsed = ProviderId::parse(preset.provider_id).unwrap();
            assert!(parsed.is_registry());
            let entry = curated_preset_to_catalog_entry(preset);
            assert_eq!(entry.provider_id, preset.provider_id);
            assert_eq!(entry.display_name, preset.display_name);
        }

        // Verify requested coding CLIs resolve by slug, registry id, and common aliases.
        for slug in [
            "aider",
            "goose",
            "cline",
            "roo_code",
            "kilo_code",
            "crush",
            "qwen_code",
            "kimi_cli",
            "amp",
            "droid",
            "auggie",
            "openhands",
            "zed_acp",
            "plandex",
        ] {
            assert!(
                lookup_curated_cli_preset(slug).is_some(),
                "missing preset `{slug}`"
            );
            assert!(
                lookup_curated_cli_preset(&format!("registry:{slug}")).is_some(),
                "missing registry lookup for `{slug}`"
            );
        }

        let bin_dir = tempfile::tempdir().unwrap();
        let fake_aider = bin_dir.path().join("aider");
        std::fs::write(&fake_aider, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&fake_aider, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let detected = detect_curated_cli_presets(bin_dir.path().as_os_str(), None);
        let aider_det = detected
            .iter()
            .find(|d| d.preset.slug == "aider")
            .expect("aider detection row");
        assert!(aider_det.tui_binary_present);
        assert!(aider_det.executable_path.is_some());
    }

    #[tokio::test]
    async fn enable_curated_preset_and_enrich_toml_registry_entries() {
        let toml = r#"
[providers."registry:qwen_code"]
env = { QWEN_REGION = "intl" }
"#;
        let (_dir, ctx, actor, _rx) = build_rig(Some(toml)).await;
        let snapshot = ctx.catalog();
        let qwen = snapshot
            .get("registry:qwen_code")
            .expect("enriched registry:qwen_code");
        assert_eq!(qwen.display_name, "Qwen Code");
        assert_eq!(
            qwen.native_acp_command,
            Some(vec!["qwen".to_owned(), "--acp".to_owned()])
        );
        assert_eq!(qwen.config_dir_env.as_deref(), Some("QWEN_CODE_HOME"));

        let updated = call(
            &actor,
            |reply| AgentCatalogMsg::EnableCuratedPreset {
                slug: "aider".to_owned(),
                reply,
            },
            None,
        )
        .await
        .unwrap();
        let aider = updated.get("custom:aider").expect("enabled custom:aider");
        assert_eq!(aider.display_name, "Aider");
        assert_eq!(aider.transport, AgentTransport::AGENT_TRANSPORT_TERMINAL);

        actor.stop(None);
    }

    #[test]
    fn help_advertises_acp_matches_subcommand_tokens_only() {
        assert!(help_advertises_acp(
            b"Commands:\n  acp   Start ACP server\n",
            b""
        ));
        assert!(help_advertises_acp(
            b"",
            b"Usage: cursor-agent acp [OPTIONS]\n"
        ));
        assert!(!help_advertises_acp(
            b"Commands:\n  chat  Interactive chat\n  backup\n",
            b""
        ));
    }
}
