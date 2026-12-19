//! Four-tier ACP provider entrypoint resolver and binary fingerprinting
//! (docs/architecture/acp-provider-resolution-and-terminal-mode.md §3.2–§3.6, ADR 0010).
//!
//! Pure, stat-only resolution: never spawns subprocesses, never performs network I/O, and never
//! touches SQLite or daemon actors. Both `SessionSupervisor` and `CapabilityRegistryActor` consume
//! [`resolve_acp_entrypoint`] against the same [`soramux_core::agent::AgentCatalog`] snapshot so
//! session launches and capability probes always agree on the resolved entrypoint.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use soramux_core::agent::{
    AcpCatalogSettings, AcpResolution, AcpTransportFlavor, AdapterDistributionKind,
    AgentCatalogEntry, InstalledAdapterRecord, ProviderId, ResolvedAcpEntrypoint,
    TERMINAL_PROVIDER_ID, is_valid_identifier_segment,
};
use soramux_core::proto::{AgentProvider, AgentTransport, ResolutionSource, RuntimeKind};

/// Host filesystem and `PATH` inputs for [`resolve_acp_entrypoint`].
#[derive(Debug, Clone)]
pub struct ResolverEnv {
    /// Host `PATH` search list (searched after `[acp].node_bin_dir` when configured).
    pub path: OsString,
    /// Optional Windows `PATHEXT` list (defaults to `.COM;.EXE;.BAT;.CMD` on Windows).
    pub pathext: Option<OsString>,
    /// Daemon data directory (`<data_dir>/tools/`, `<data_dir>/cache/npm`, `<data_dir>/cache/uv`).
    pub data_dir: PathBuf,
    /// In-memory Tier 2 verification fingerprints (`provider_id` -> `<canonical_path>:<size>:<mtime_ns>`),
    /// populated by `AgentCatalogActor` (ADR 0010 §3.2).
    pub verified_tier2_binaries: BTreeMap<String, String>,
    /// Target OS mode for executable/runner resolution (defaults to `cfg!(windows)`; overridable
    /// in unit tests to verify Windows argv shapes on non-Windows hosts).
    pub is_windows: bool,
    /// Optional explicit path to `npm-cli.js` for Windows Tier 4 `node <npm-cli.js> exec` launches.
    pub npm_cli_js_override: Option<PathBuf>,
}

impl Default for ResolverEnv {
    fn default() -> Self {
        Self {
            path: OsString::new(),
            pathext: None,
            data_dir: PathBuf::new(),
            verified_tier2_binaries: BTreeMap::new(),
            is_windows: cfg!(windows),
            npm_cli_js_override: None,
        }
    }
}

impl ResolverEnv {
    /// Builds a [`ResolverEnv`] from the current process's `PATH` and `PATHEXT`.
    #[must_use]
    pub fn from_system(data_dir: PathBuf) -> Self {
        Self {
            path: std::env::var_os("PATH").unwrap_or_default(),
            pathext: std::env::var_os("PATHEXT"),
            data_dir,
            verified_tier2_binaries: BTreeMap::new(),
            is_windows: cfg!(windows),
            npm_cli_js_override: None,
        }
    }

    /// Builds a [`ResolverEnv`] with an explicit `PATH`, optional `PATHEXT`, and `data_dir`.
    #[must_use]
    pub fn with_path(
        path: impl Into<OsString>,
        pathext: Option<OsString>,
        data_dir: PathBuf,
    ) -> Self {
        Self {
            path: path.into(),
            pathext,
            data_dir,
            verified_tier2_binaries: BTreeMap::new(),
            is_windows: cfg!(windows),
            npm_cli_js_override: None,
        }
    }

    /// Attaches in-memory Tier 2 verification fingerprints (from `AgentCatalog::verified_tier2_binaries`).
    #[must_use]
    pub fn with_verified_tier2(mut self, verified: BTreeMap<String, String>) -> Self {
        self.verified_tier2_binaries = verified;
        self
    }
}

/// Runner ecosystem for a Tier 4 pinned runner coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunnerKind {
    Npx,
    Uvx,
}

/// Parsed, exact-pinned Tier 4 runner coordinate.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PinnedRunnerSpec<'a> {
    kind: RunnerKind,
    package: &'a str,
    version: &'a str,
}

/// Resolves the ACP entrypoint for `entry` through the strict four-tier chain (ADR 0010 §3.2,
/// §3.5):
///
/// 1. **Tier 1 (`USER_OVERRIDE`)**: explicit `override_command` (`agents.toml` / `custom_agents`).
/// 2. **Tier 2 (`NATIVE_PATH`)**: native `PATH` entrypoint (`agy acp`, `opencode acp`, global
///    `claude-agent-acp` / `codex-acp`; `cursor-agent acp` only when verified; never bare `agent`).
/// 3. **Tier 3 (`REGISTRY_CACHE`)**: verified install under `<data_dir>/tools/` matching the
///    expected version pin (when pinned).
/// 4. **Tier 4 (`RUNNER`)**: exact-pinned `npx` / `uvx` runner when `auto_runner_fallback` is
///    enabled and the runner binaries are available.
///
/// Non-host container/sandbox runtimes never use host Tier 3 caches or host `npx`/`uvx` (§3.5).
/// Performs only filesystem `stat` checks — zero subprocesses and zero network I/O.
#[must_use]
pub fn resolve_acp_entrypoint(
    entry: &AgentCatalogEntry,
    settings: &AcpCatalogSettings,
    runtime_kind: RuntimeKind,
    env: &ResolverEnv,
) -> AcpResolution {
    if entry.transport == AgentTransport::AGENT_TRANSPORT_TERMINAL
        || entry.provider_id == TERMINAL_PROVIDER_ID
    {
        return AcpResolution::Unavailable {
            install_hint: format!(
                "`{}` is configured for Terminal transport (not ACP)",
                entry.provider_id
            ),
            runner_available: false,
        };
    }

    if is_container_runtime(runtime_kind) {
        return resolve_container_entrypoint(entry);
    }

    // Tier 1: explicit override / custom command.
    if let Some(resolved) = resolve_tier1_host(entry, settings, env) {
        return AcpResolution::Resolved(resolved);
    }

    // Tier 2: native PATH entrypoint.
    if let Some(resolved) = resolve_tier2_host(entry, settings, env) {
        return AcpResolution::Resolved(resolved);
    }

    // Tier 2.5: built-in direct CLI protocol bridge (codex app-server / claude stream-json).
    // Takes precedence over Tier 3 REGISTRY_CACHE so locally installed CLIs work without
    // Node/npm even when an older adapter cache exists (ADR 0022).
    if let Some(resolved) = resolve_tier2_5_direct_cli_host(entry, settings, env) {
        return AcpResolution::Resolved(resolved);
    }

    // Tier 3: managed tool cache under <data_dir>/tools/.
    if let Some(resolved) = resolve_tier3_host(entry, settings, env) {
        return AcpResolution::Resolved(resolved);
    }

    // Tier 4: exact-pinned runner fallback (npx / uvx).
    let runner_available = is_runner_available(entry, settings, env);
    if settings.auto_runner_fallback
        && let Some(resolved) = resolve_tier4_host(entry, settings, env)
    {
        return AcpResolution::Resolved(resolved);
    }

    AcpResolution::Unavailable {
        install_hint: build_unavailable_hint(entry, settings, env, runner_available),
        runner_available,
    }
}

/// Extracts a probe-eligible [`ResolvedAcpEntrypoint`] from an [`AcpResolution`] (ADR 0010 §3.6.3,
/// ADR 0022 §3).
///
/// Tier 4 `RESOLUTION_SOURCE_RUNNER` entrypoints and direct `ClaudeStreamJson` entrypoints are
/// never cold-probed (background, warm-up, or forced).
#[must_use]
pub fn probe_entrypoint_for_resolution(
    resolution: &AcpResolution,
) -> Option<ResolvedAcpEntrypoint> {
    match resolution {
        AcpResolution::Resolved(ep)
            if ep.source != ResolutionSource::RESOLUTION_SOURCE_RUNNER
                && ep.flavor != AcpTransportFlavor::ClaudeStreamJson =>
        {
            Some(ep.clone())
        }
        AcpResolution::Resolved(_) | AcpResolution::Unavailable { .. } => None,
    }
}

/// Validates that `version` is an exact, non-floating adapter version pin (ADR 0010 §3.2, §4.2).
///
/// Rejects floating dist-tags (`latest`, `next`, `canary`, `beta`, `alpha`), semver range
/// operators (`^`, `~`, `*`, `>`, `<`, `=`), whitespace, and non-identifier characters.
#[must_use]
pub fn is_valid_exact_pin_version(version: &str) -> bool {
    if version.is_empty()
        || !is_valid_identifier_segment(version)
        || !version.as_bytes()[0].is_ascii_digit()
    {
        return false;
    }
    !matches!(
        version,
        "latest" | "next" | "canary" | "beta" | "alpha" | "dev" | "nightly"
    )
}

/// Builds the Windows Tier 4 argv that invokes `npm-cli.js` directly via `node.exe` instead of
/// spawning `npx.cmd` through `cmd.exe` (ADR 0010 §3.2, CVE-2024-24576).
#[must_use]
pub fn build_windows_npx_argv(node_bin: &Path, npm_cli_js: &Path, pinned_pkg: &str) -> Vec<String> {
    vec![
        node_bin.to_string_lossy().into_owned(),
        npm_cli_js.to_string_lossy().into_owned(),
        "exec".to_owned(),
        "--yes".to_owned(),
        "--prefer-offline".to_owned(),
        "--".to_owned(),
        pinned_pkg.to_owned(),
    ]
}

/// Builds the isolated npm environment variables injected for host Tier 4 `npx` launches
/// (ADR 0010 §3.2, §3.3.2).
#[must_use]
pub fn build_npm_runner_env(
    data_dir: &Path,
    npm_registry: Option<&str>,
) -> BTreeMap<String, String> {
    let cache_dir = data_dir.join("cache");
    let mut env = BTreeMap::new();
    env.insert(
        "npm_config_cache".to_owned(),
        cache_dir.join("npm").to_string_lossy().into_owned(),
    );
    env.insert(
        "npm_config_userconfig".to_owned(),
        cache_dir.join("npmrc").to_string_lossy().into_owned(),
    );
    env.insert("npm_config_loglevel".to_owned(), "error".to_owned());
    env.insert(
        "npm_config_foreground_scripts".to_owned(),
        "false".to_owned(),
    );
    env.insert("npm_config_update_notifier".to_owned(), "false".to_owned());
    env.insert("npm_config_audit".to_owned(), "false".to_owned());
    env.insert("npm_config_fund".to_owned(), "false".to_owned());
    env.insert("npm_config_yes".to_owned(), "true".to_owned());
    if let Some(registry) = npm_registry.map(str::trim).filter(|r| !r.is_empty()) {
        env.insert("npm_config_registry".to_owned(), registry.to_owned());
    }
    env
}

/// Builds the isolated `uv` environment variables injected for host Tier 4 `uvx` launches
/// (ADR 0010 §3.3.2).
#[must_use]
pub fn build_uv_runner_env(
    data_dir: &Path,
    agent_slug: &str,
    version: &str,
) -> BTreeMap<String, String> {
    let cache_dir = data_dir.join("cache");
    let tool_base = data_dir.join("tools").join(agent_slug).join(version);
    let mut env = BTreeMap::new();
    env.insert(
        "UV_CACHE_DIR".to_owned(),
        cache_dir.join("uv").to_string_lossy().into_owned(),
    );
    env.insert(
        "UV_PYTHON_INSTALL_DIR".to_owned(),
        cache_dir.join("uv-python").to_string_lossy().into_owned(),
    );
    env.insert(
        "UV_TOOL_DIR".to_owned(),
        tool_base.join("uv-tools").to_string_lossy().into_owned(),
    );
    env.insert(
        "UV_TOOL_BIN_DIR".to_owned(),
        tool_base.join("bin").to_string_lossy().into_owned(),
    );
    env
}

/// Returns the canonical lowercase tag for a [`ResolutionSource`] used in host binary fingerprints.
#[must_use]
pub const fn resolution_source_tag(source: ResolutionSource) -> &'static str {
    match source {
        ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE => "user_override",
        ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH => "native_path",
        ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE => "registry_cache",
        ResolutionSource::RESOLUTION_SOURCE_RUNNER => "runner",
        ResolutionSource::RESOLUTION_SOURCE_DIRECT_CLI => "direct_cli",
        ResolutionSource::RESOLUTION_SOURCE_UNAVAILABLE => "unavailable",
        ResolutionSource::RESOLUTION_SOURCE_UNSPECIFIED => "unspecified",
    }
}

/// Computes `<canonical_path>:<file_size>:<mtime_ns>` for a single file, or `None` if `stat` fails.
#[must_use]
pub fn fingerprint_file(path: &Path) -> Option<String> {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let meta = std::fs::metadata(&canonical).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| jiff::Timestamp::try_from(t).ok())
        .map_or(0, jiff::Timestamp::as_nanosecond);
    Some(format!("{}:{}:{mtime_ns}", canonical.display(), meta.len()))
}

/// Computes `<canonical_path>:<file_size>:<mtime_ns>` for each unique existing path in `paths`,
/// sorted deterministically and joined by `;`.
#[must_use]
pub fn fingerprint_paths(paths: &[PathBuf]) -> String {
    let mut parts = BTreeSet::new();
    for path in paths {
        if let Some(fp) = fingerprint_file(path) {
            parts.insert(fp);
        }
    }
    parts.into_iter().collect::<Vec<_>>().join(";")
}

/// Computes a 64-bit FNV-1a digest over `argv` and sorted `(key, value)` pairs of `override_env`
/// without exposing plaintext values (ADR 0010 §3.6.4).
#[must_use]
pub fn override_config_hash(argv: &[String], override_env: &BTreeMap<String, String>) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    let mut update = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(PRIME);
        }
    };
    for arg in argv {
        update(arg.as_bytes());
        update(&[0x00]);
    }
    update(&[0xfe]);
    for (k, v) in override_env {
        update(k.as_bytes());
        update(&[0x00]);
        update(v.as_bytes());
        update(&[0xff]);
    }
    hash
}

/// Computes the ADR 0010 §3.6.4 host `binary_fingerprint`:
///
/// `"{source}|{adapter_identity}|{fingerprint_paths(acp fingerprint_paths ∪ cli_binaries)}|cfg={override_hash:016x}"`
///
/// Plaintext `override_env` values are never stored in the returned string.
#[must_use]
pub fn compute_binary_fingerprint(
    resolution: &AcpResolution,
    cli_binaries: &[PathBuf],
    entry_override_env: &BTreeMap<String, String>,
) -> String {
    match resolution {
        AcpResolution::Resolved(ep) => {
            let mut combined = Vec::with_capacity(ep.fingerprint_paths.len() + cli_binaries.len());
            combined.extend(ep.fingerprint_paths.iter().cloned());
            combined.extend(cli_binaries.iter().cloned());
            let cfg_hash = override_config_hash(&ep.argv, &ep.override_env);
            format!(
                "{}|{}|{}|cfg={cfg_hash:016x}",
                resolution_source_tag(ep.source),
                ep.adapter_identity,
                fingerprint_paths(&combined),
            )
        }
        AcpResolution::Unavailable { .. } => {
            let cfg_hash = override_config_hash(&[], entry_override_env);
            format!(
                "{}||{}|cfg={cfg_hash:016x}",
                resolution_source_tag(ResolutionSource::RESOLUTION_SOURCE_UNAVAILABLE),
                fingerprint_paths(cli_binaries),
            )
        }
    }
}

/// Convenience wrapper around [`compute_binary_fingerprint`] that also resolves `entry`'s CLI
/// binary (`tui_command[0]`) on `env`'s search path.
#[must_use]
pub fn compute_entry_binary_fingerprint(
    entry: &AgentCatalogEntry,
    resolution: &AcpResolution,
    settings: &AcpCatalogSettings,
    env: &ResolverEnv,
) -> String {
    let cli_binaries: Vec<PathBuf> = resolve_cli_binary(entry, settings, env)
        .into_iter()
        .collect();
    compute_binary_fingerprint(resolution, &cli_binaries, &entry.override_env)
}

/// Returns `true` when `runtime_kind` is a container or sandbox runtime that must never receive
/// host Tier 3 tool paths or host `npx`/`uvx` runners (ADR 0010 §3.5).
#[must_use]
pub const fn is_container_runtime(runtime_kind: RuntimeKind) -> bool {
    !matches!(
        runtime_kind,
        RuntimeKind::RUNTIME_KIND_HOST | RuntimeKind::RUNTIME_KIND_UNSPECIFIED
    )
}

/// Checks whether a Tier 4 pinned runner is available on this host for `entry`.
#[must_use]
pub(crate) fn is_runner_available(
    entry: &AgentCatalogEntry,
    settings: &AcpCatalogSettings,
    env: &ResolverEnv,
) -> bool {
    let Some(spec) = parse_pinned_runner_spec(entry) else {
        return false;
    };
    let node_bin_dir = settings.node_bin_dir.as_deref();
    match spec.kind {
        RunnerKind::Npx => {
            let Some(node_bin) = find_executable_in_env("node", node_bin_dir, env) else {
                return false;
            };
            if env.is_windows {
                let npx_bin = find_executable_in_env("npx", node_bin_dir, env);
                find_npm_cli_js(&node_bin, npx_bin.as_deref(), env).is_some()
            } else {
                find_executable_in_env("npx", node_bin_dir, env).is_some()
            }
        }
        RunnerKind::Uvx => find_executable_in_env("uvx", node_bin_dir, env).is_some(),
    }
}

/// Resolves `entry.tui_command[0]` on the host search path (`node_bin_dir` then `PATH`).
#[must_use]
pub(crate) fn resolve_cli_binary(
    entry: &AgentCatalogEntry,
    settings: &AcpCatalogSettings,
    env: &ResolverEnv,
) -> Option<PathBuf> {
    let program = entry
        .tui_command
        .as_deref()
        .and_then(|cmd| cmd.first())
        .filter(|p| !p.is_empty())?;
    resolve_program_path(program, settings.node_bin_dir.as_deref(), env)
}

fn resolve_container_entrypoint(entry: &AgentCatalogEntry) -> AcpResolution {
    let env_vars = container_provider_env(entry);
    if let Some(cmd) = non_empty_command(entry.container_acp_command.as_deref()) {
        return AcpResolution::Resolved(ResolvedAcpEntrypoint {
            provider_id: entry.provider_id.clone(),
            argv: cmd.to_vec(),
            env: env_vars,
            override_env: entry.override_env.clone(),
            config_dir_env: entry.config_dir_env.clone(),
            node_bin_dir: None,
            source: ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE,
            flavor: AcpTransportFlavor::NativeAcp,
            adapter_identity: "container-override".to_owned(),
            fingerprint_paths: Vec::new(),
        });
    }

    if let Some(cmd) = non_empty_command(entry.native_acp_command.as_deref())
        && entry.provider_id != "cursor"
    {
        return AcpResolution::Resolved(ResolvedAcpEntrypoint {
            provider_id: entry.provider_id.clone(),
            argv: cmd.to_vec(),
            env: env_vars,
            override_env: entry.override_env.clone(),
            config_dir_env: entry.config_dir_env.clone(),
            node_bin_dir: None,
            source: ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
            flavor: AcpTransportFlavor::NativeAcp,
            adapter_identity: "container-path".to_owned(),
            fingerprint_paths: Vec::new(),
        });
    }

    // Custom agents (`custom:<slug>`) have no `native_acp_command`; honor their explicit command.
    if entry.provider == AgentProvider::AGENT_PROVIDER_CUSTOM
        && let Some(cmd) = non_empty_command(entry.override_command.as_deref())
    {
        return AcpResolution::Resolved(ResolvedAcpEntrypoint {
            provider_id: entry.provider_id.clone(),
            argv: cmd.to_vec(),
            env: env_vars,
            override_env: entry.override_env.clone(),
            config_dir_env: entry.config_dir_env.clone(),
            node_bin_dir: None,
            source: ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE,
            flavor: AcpTransportFlavor::NativeAcp,
            adapter_identity: "container-override".to_owned(),
            fingerprint_paths: Vec::new(),
        });
    }

    AcpResolution::Unavailable {
        install_hint: format!(
            "Configure [providers.{}].container_acp_command in agents.toml for container runtimes",
            entry.provider_id
        ),
        runner_available: false,
    }
}

fn resolve_tier1_host(
    entry: &AgentCatalogEntry,
    settings: &AcpCatalogSettings,
    env: &ResolverEnv,
) -> Option<ResolvedAcpEntrypoint> {
    let cmd = non_empty_command(entry.override_command.as_deref())?;
    let program = &cmd[0];
    let mut fingerprint = Vec::new();
    if let Some(resolved_path) =
        resolve_program_path(program, settings.node_bin_dir.as_deref(), env)
    {
        fingerprint.push(resolved_path);
    } else if looks_like_path(program) {
        fingerprint.push(PathBuf::from(program));
    }

    Some(ResolvedAcpEntrypoint {
        provider_id: entry.provider_id.clone(),
        argv: cmd.to_vec(),
        env: host_provider_env(entry, settings, env),
        override_env: entry.override_env.clone(),
        config_dir_env: entry.config_dir_env.clone(),
        node_bin_dir: settings.node_bin_dir.clone(),
        source: ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE,
        flavor: AcpTransportFlavor::NativeAcp,
        adapter_identity: "override".to_owned(),
        fingerprint_paths: fingerprint,
    })
}

fn resolve_tier2_host(
    entry: &AgentCatalogEntry,
    settings: &AcpCatalogSettings,
    env: &ResolverEnv,
) -> Option<ResolvedAcpEntrypoint> {
    let node_bin_dir = settings.node_bin_dir.as_deref();

    // Cursor requires explicit in-memory Tier 2 verification keyed by stat fingerprint and
    // must never auto-detect bare `agent` (ADR 0010 §3.2).
    if entry.provider == AgentProvider::AGENT_PROVIDER_CURSOR || entry.provider_id == "cursor" {
        let cursor_bin = find_executable_in_env("cursor-agent", node_bin_dir, env)?;
        let current_fp = fingerprint_file(&cursor_bin)?;
        let verified_fp = env.verified_tier2_binaries.get(&entry.provider_id)?;
        if verified_fp.is_empty() || verified_fp != &current_fp {
            return None;
        }
        return Some(ResolvedAcpEntrypoint {
            provider_id: entry.provider_id.clone(),
            argv: vec![cursor_bin.to_string_lossy().into_owned(), "acp".to_owned()],
            env: host_provider_env(entry, settings, env),
            override_env: entry.override_env.clone(),
            config_dir_env: entry.config_dir_env.clone(),
            node_bin_dir: settings.node_bin_dir.clone(),
            source: ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
            flavor: AcpTransportFlavor::NativeAcp,
            adapter_identity: "path".to_owned(),
            fingerprint_paths: vec![cursor_bin],
        });
    }

    let cmd = non_empty_command(entry.native_acp_command.as_deref())?;
    // Never auto-detect bare `agent` (too generic, ADR 0009/0010 §3.2).
    if cmd[0] == "agent" {
        return None;
    }
    let resolved_bin = resolve_program_path(&cmd[0], node_bin_dir, env)?;
    let mut argv = Vec::with_capacity(cmd.len());
    argv.push(resolved_bin.to_string_lossy().into_owned());
    argv.extend(cmd[1..].iter().cloned());

    Some(ResolvedAcpEntrypoint {
        provider_id: entry.provider_id.clone(),
        argv,
        env: host_provider_env(entry, settings, env),
        override_env: entry.override_env.clone(),
        config_dir_env: entry.config_dir_env.clone(),
        node_bin_dir: settings.node_bin_dir.clone(),
        source: ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
        flavor: AcpTransportFlavor::NativeAcp,
        adapter_identity: "path".to_owned(),
        fingerprint_paths: vec![resolved_bin],
    })
}

fn resolve_tier2_5_direct_cli_host(
    entry: &AgentCatalogEntry,
    settings: &AcpCatalogSettings,
    env: &ResolverEnv,
) -> Option<ResolvedAcpEntrypoint> {
    if !entry.direct_cli_enabled {
        return None;
    }
    let flavor = entry.direct_cli_flavor?;
    if !flavor.is_direct_cli() {
        return None;
    }
    let resolved_bin = resolve_cli_binary(entry, settings, env)?;
    let bin_str = resolved_bin.to_string_lossy().into_owned();
    let (argv, adapter_identity) = match flavor {
        AcpTransportFlavor::CodexAppServer => (
            vec![
                bin_str,
                "app-server".to_owned(),
                "--listen".to_owned(),
                "stdio://".to_owned(),
            ],
            "direct-cli:codex-app-server".to_owned(),
        ),
        AcpTransportFlavor::ClaudeStreamJson => {
            // Startup flags (`-p --input-format stream-json ... --mcp-config --resume`) are
            // assembled per launch right before spawn in `SessionActor` via
            // `direct::claude::build_launch_args`.
            (vec![bin_str], "direct-cli:claude-stream-json".to_owned())
        }
        AcpTransportFlavor::NativeAcp => return None,
    };

    Some(ResolvedAcpEntrypoint {
        provider_id: entry.provider_id.clone(),
        argv,
        env: host_provider_env(entry, settings, env),
        override_env: entry.override_env.clone(),
        config_dir_env: entry.config_dir_env.clone(),
        node_bin_dir: settings.node_bin_dir.clone(),
        source: ResolutionSource::RESOLUTION_SOURCE_DIRECT_CLI,
        flavor,
        adapter_identity,
        fingerprint_paths: vec![resolved_bin],
    })
}

fn resolve_tier3_host(
    entry: &AgentCatalogEntry,
    settings: &AcpCatalogSettings,
    env: &ResolverEnv,
) -> Option<ResolvedAcpEntrypoint> {
    let installed = entry.installed_adapter.as_ref()?;

    // Built-ins (and any pinned entry) require installed.version == expected pin (ADR 0010 §4.2).
    if let Some(expected_version) = entry.adapter_version_pin.as_deref()
        && installed.version != expected_version
    {
        return None;
    }

    let tools_root = env.data_dir.join("tools");
    let entry_path = resolve_safe_tools_path(&tools_root, &installed.entry_rel_path)?;
    let node_bin_dir = settings.node_bin_dir.as_deref();

    let (argv, adapter_identity, fingerprint_paths) =
        build_tier3_launch(entry, installed, &entry_path, node_bin_dir, env)?;

    // Layer 2 env: registry manifest env, then soramux provider safety defaults (e.g. NO_BROWSER=1).
    let mut runner_env = installed.env.clone();
    for (k, v) in host_provider_env(entry, settings, env) {
        runner_env.insert(k, v);
    }

    Some(ResolvedAcpEntrypoint {
        provider_id: entry.provider_id.clone(),
        argv,
        env: runner_env,
        override_env: entry.override_env.clone(),
        config_dir_env: entry.config_dir_env.clone(),
        node_bin_dir: settings.node_bin_dir.clone(),
        source: ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE,
        flavor: AcpTransportFlavor::NativeAcp,
        adapter_identity,
        fingerprint_paths,
    })
}

fn build_tier3_launch(
    entry: &AgentCatalogEntry,
    installed: &InstalledAdapterRecord,
    entry_path: &Path,
    node_bin_dir: Option<&Path>,
    env: &ResolverEnv,
) -> Option<(Vec<String>, String, Vec<PathBuf>)> {
    match installed.distribution_kind {
        AdapterDistributionKind::Binary => {
            if !is_executable_for_env(entry_path, env.is_windows) {
                return None;
            }
            let mut argv = vec![entry_path.to_string_lossy().into_owned()];
            argv.extend(installed.args.iter().cloned());
            let identity = format!("binary:{}@{}", installed.agent_id, installed.version);
            Some((argv, identity, vec![entry_path.to_path_buf()]))
        }
        AdapterDistributionKind::Npx => {
            // JS entrypoint does not need +x; it is executed via `node <entry.js>`.
            if !entry_path.is_file() {
                return None;
            }
            let node_bin = find_executable_in_env("node", node_bin_dir, env)?;
            let mut argv = vec![
                node_bin.to_string_lossy().into_owned(),
                entry_path.to_string_lossy().into_owned(),
            ];
            argv.extend(installed.args.iter().cloned());
            let pkg_label =
                entry
                    .adapter_package
                    .as_deref()
                    .map_or(installed.agent_id.as_str(), |raw| {
                        raw.strip_prefix("npm:")
                            .or_else(|| raw.strip_prefix("npx:"))
                            .unwrap_or(raw)
                    });
            let identity = format!("npm:{pkg_label}@{}", installed.version);
            Some((argv, identity, vec![entry_path.to_path_buf(), node_bin]))
        }
        AdapterDistributionKind::Uvx => {
            if !is_executable_for_env(entry_path, env.is_windows) {
                return None;
            }
            let mut argv = vec![entry_path.to_string_lossy().into_owned()];
            argv.extend(installed.args.iter().cloned());
            let identity = format!("uvx:{}@{}", installed.agent_id, installed.version);
            Some((argv, identity, vec![entry_path.to_path_buf()]))
        }
    }
}

fn resolve_tier4_host(
    entry: &AgentCatalogEntry,
    settings: &AcpCatalogSettings,
    env: &ResolverEnv,
) -> Option<ResolvedAcpEntrypoint> {
    let spec = parse_pinned_runner_spec(entry)?;
    let node_bin_dir = settings.node_bin_dir.as_deref();

    match spec.kind {
        RunnerKind::Npx => {
            let node_bin = find_executable_in_env("node", node_bin_dir, env)?;
            let pinned_pkg = format!("{}@{}", spec.package, spec.version);
            let (argv, fingerprint_paths) = if env.is_windows {
                let npx_bin = find_executable_in_env("npx", node_bin_dir, env);
                let npm_cli_js = find_npm_cli_js(&node_bin, npx_bin.as_deref(), env)?;
                let argv = build_windows_npx_argv(&node_bin, &npm_cli_js, &pinned_pkg);
                (argv, vec![node_bin, npm_cli_js])
            } else {
                let npx_bin = find_executable_in_env("npx", node_bin_dir, env)?;
                let argv = vec![
                    npx_bin.to_string_lossy().into_owned(),
                    "--yes".to_owned(),
                    "--prefer-offline".to_owned(),
                    pinned_pkg,
                ];
                (argv, vec![npx_bin, node_bin])
            };

            let mut runner_env =
                build_npm_runner_env(&env.data_dir, settings.npm_registry.as_deref());
            for (k, v) in host_provider_env(entry, settings, env) {
                runner_env.insert(k, v);
            }

            Some(ResolvedAcpEntrypoint {
                provider_id: entry.provider_id.clone(),
                argv,
                env: runner_env,
                override_env: entry.override_env.clone(),
                config_dir_env: entry.config_dir_env.clone(),
                node_bin_dir: settings.node_bin_dir.clone(),
                source: ResolutionSource::RESOLUTION_SOURCE_RUNNER,
                flavor: AcpTransportFlavor::NativeAcp,
                adapter_identity: format!("npm:{}@{}", spec.package, spec.version),
                fingerprint_paths,
            })
        }
        RunnerKind::Uvx => {
            let uvx_bin = find_executable_in_env("uvx", node_bin_dir, env)?;
            let pinned_pkg = format!("{}=={}", spec.package, spec.version);
            let agent_slug = ProviderId::parse(&entry.provider_id).map_or_else(
                |_| entry.provider_id.replace(':', "-"),
                |p| p.provider_slug(),
            );
            let mut runner_env = build_uv_runner_env(&env.data_dir, &agent_slug, spec.version);
            for (k, v) in host_provider_env(entry, settings, env) {
                runner_env.insert(k, v);
            }

            Some(ResolvedAcpEntrypoint {
                provider_id: entry.provider_id.clone(),
                argv: vec![uvx_bin.to_string_lossy().into_owned(), pinned_pkg],
                env: runner_env,
                override_env: entry.override_env.clone(),
                config_dir_env: entry.config_dir_env.clone(),
                node_bin_dir: settings.node_bin_dir.clone(),
                source: ResolutionSource::RESOLUTION_SOURCE_RUNNER,
                flavor: AcpTransportFlavor::NativeAcp,
                adapter_identity: format!("uvx:{}@{}", spec.package, spec.version),
                fingerprint_paths: vec![uvx_bin],
            })
        }
    }
}

fn parse_pinned_runner_spec(entry: &AgentCatalogEntry) -> Option<PinnedRunnerSpec<'_>> {
    let raw_pkg = entry.adapter_package.as_deref()?.trim();
    let version = entry.adapter_version_pin.as_deref()?.trim();
    if raw_pkg.is_empty() || !is_valid_exact_pin_version(version) {
        return None;
    }

    let (kind, package) = if let Some(pkg) = raw_pkg.strip_prefix("uvx:") {
        (RunnerKind::Uvx, pkg)
    } else if let Some(pkg) = raw_pkg
        .strip_prefix("npm:")
        .or_else(|| raw_pkg.strip_prefix("npx:"))
    {
        (RunnerKind::Npx, pkg)
    } else {
        (RunnerKind::Npx, raw_pkg)
    };

    if package.is_empty()
        || package.chars().any(char::is_whitespace)
        || package.ends_with("@latest")
        || package.ends_with("@next")
    {
        return None;
    }

    // Reject an npm package string that already embeds an unpinned version suffix (keeping
    // scoped `@scope/name` intact).
    if kind == RunnerKind::Npx {
        let after_scope = package.strip_prefix('@').unwrap_or(package);
        if after_scope.contains('@') {
            return None;
        }
    } else if package.contains("==") || package.contains(">=") || package.contains("<=") {
        return None;
    }

    Some(PinnedRunnerSpec {
        kind,
        package,
        version,
    })
}

fn build_unavailable_hint(
    entry: &AgentCatalogEntry,
    settings: &AcpCatalogSettings,
    env: &ResolverEnv,
    runner_available: bool,
) -> String {
    if let Some(spec) = parse_pinned_runner_spec(entry) {
        if runner_available && !settings.auto_runner_fallback {
            return format!(
                "Run InstallAgentAdapter for `{}` or enable [acp].auto_runner_fallback",
                entry.provider_id
            );
        }
        return match spec.kind {
            RunnerKind::Npx => format!(
                "Install Node.js (node + npx) or run InstallAgentAdapter for {}@{}",
                spec.package, spec.version
            ),
            RunnerKind::Uvx => format!(
                "Install uv (uvx) or run InstallAgentAdapter for {}=={}",
                spec.package, spec.version
            ),
        };
    }

    if entry.provider == AgentProvider::AGENT_PROVIDER_CURSOR || entry.provider_id == "cursor" {
        if find_executable_in_env("cursor-agent", settings.node_bin_dir.as_deref(), env).is_some() {
            return "Cursor ACP subcommand is unverified; configure [providers.cursor].acp_command in agents.toml to override".to_owned();
        }
        return "Install `cursor-agent` or configure [providers.cursor].acp_command in agents.toml"
            .to_owned();
    }

    if let Some([program, ..]) = non_empty_command(entry.native_acp_command.as_deref()) {
        return format!(
            "Install `{program}` on PATH or configure [providers.{}].acp_command in agents.toml",
            entry.provider_id
        );
    }

    format!(
        "No ACP entrypoint configured for `{}`; add an override or install an adapter",
        entry.provider_id
    )
}

fn container_provider_env(entry: &AgentCatalogEntry) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if entry.provider == AgentProvider::AGENT_PROVIDER_CODEX || entry.provider_id == "codex" {
        env.insert("NO_BROWSER".to_owned(), "1".to_owned());
    }
    env
}

fn host_provider_env(
    entry: &AgentCatalogEntry,
    settings: &AcpCatalogSettings,
    env: &ResolverEnv,
) -> BTreeMap<String, String> {
    let mut out = container_provider_env(entry);
    if (entry.provider == AgentProvider::AGENT_PROVIDER_CODEX || entry.provider_id == "codex")
        && entry.use_host_codex_binary
        && let Some(codex_bin) =
            find_executable_in_env("codex", settings.node_bin_dir.as_deref(), env)
    {
        out.insert(
            "CODEX_PATH".to_owned(),
            codex_bin.to_string_lossy().into_owned(),
        );
    }
    out
}

fn non_empty_command(cmd: Option<&[String]>) -> Option<&[String]> {
    cmd.filter(|argv| argv.first().is_some_and(|program| !program.is_empty()))
}

fn looks_like_path(program: &str) -> bool {
    program.contains('/') || program.contains('\\') || Path::new(program).is_absolute()
}

fn resolve_program_path(
    program: &str,
    node_bin_dir: Option<&Path>,
    env: &ResolverEnv,
) -> Option<PathBuf> {
    if looks_like_path(program) {
        let p = PathBuf::from(program);
        return is_executable_for_env(&p, env.is_windows).then_some(p);
    }
    find_executable_in_env(program, node_bin_dir, env)
}

fn find_executable_in_env(
    program: &str,
    node_bin_dir: Option<&Path>,
    env: &ResolverEnv,
) -> Option<PathBuf> {
    let exts: Vec<String> = if env.is_windows {
        let raw = env.pathext.as_deref().map_or_else(
            || ".COM;.EXE;.BAT;.CMD".to_owned(),
            |p| p.to_string_lossy().into_owned(),
        );
        std::iter::once(String::new())
            .chain(raw.split(';').filter(|e| !e.is_empty()).map(str::to_owned))
            .chain(
                raw.split(';')
                    .filter(|e| !e.is_empty())
                    .map(str::to_ascii_lowercase),
            )
            .collect()
    } else {
        vec![String::new()]
    };

    let dirs = node_bin_dir
        .map(Path::to_path_buf)
        .into_iter()
        .chain(split_search_path(&env.path, env.is_windows))
        .filter(|dir| !dir.as_os_str().is_empty());

    for dir in dirs {
        for ext in &exts {
            let candidate = dir.join(format!("{program}{ext}"));
            if is_executable_for_env(&candidate, env.is_windows) {
                return Some(candidate);
            }
        }
    }
    None
}

fn split_search_path(path: &OsStr, is_windows: bool) -> Vec<PathBuf> {
    if is_windows == cfg!(windows) {
        std::env::split_paths(path).collect()
    } else if is_windows {
        path.to_string_lossy()
            .split(';')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect()
    } else {
        path.to_string_lossy()
            .split(':')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect()
    }
}

fn is_executable_for_env(path: &Path, is_windows: bool) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if is_windows {
        return meta.is_file();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn find_npm_cli_js(node_bin: &Path, npx_bin: Option<&Path>, env: &ResolverEnv) -> Option<PathBuf> {
    if let Some(override_path) = &env.npm_cli_js_override
        && override_path.is_file()
    {
        return Some(override_path.clone());
    }

    let mut roots = Vec::new();
    if let Some(dir) = node_bin.parent() {
        roots.push(dir.to_path_buf());
    }
    if let Some(dir) = npx_bin.and_then(Path::parent)
        && !roots.iter().any(|r| r == dir)
    {
        roots.push(dir.to_path_buf());
    }

    for dir in roots {
        let direct = dir
            .join("node_modules")
            .join("npm")
            .join("bin")
            .join("npm-cli.js");
        if direct.is_file() {
            return Some(direct);
        }
        if let Some(parent) = dir.parent() {
            let unix_layout = parent
                .join("lib")
                .join("node_modules")
                .join("npm")
                .join("bin")
                .join("npm-cli.js");
            if unix_layout.is_file() {
                return Some(unix_layout);
            }
        }
    }
    None
}

/// Resolves `entry_rel_path` strictly inside `tools_root`, rejecting absolute paths, parent
/// traversal (`..`), and symlink escapes outside `tools_root`.
fn resolve_safe_tools_path(tools_root: &Path, entry_rel_path: &str) -> Option<PathBuf> {
    if entry_rel_path.is_empty() || entry_rel_path.contains('\0') {
        return None;
    }
    let rel = Path::new(entry_rel_path);
    if rel.is_absolute() {
        return None;
    }
    let mut clean = PathBuf::new();
    for component in rel.components() {
        match component {
            Component::Normal(part) => {
                let s = part.to_string_lossy();
                if s.contains('\\') || s.contains('/') || s == ".." {
                    return None;
                }
                clean.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        return None;
    }

    let candidate = tools_root.join(&clean);
    let canon_root = std::fs::canonicalize(tools_root).ok()?;
    let canon_entry = std::fs::canonicalize(&candidate).ok()?;
    if !canon_entry.starts_with(&canon_root) {
        return None;
    }
    Some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use soramux_core::agent::{
        AgentCatalog, PINNED_CLAUDE_ADAPTER_PACKAGE, PINNED_CLAUDE_ADAPTER_VERSION,
    };
    #[cfg(unix)]
    use soramux_core::agent::{PINNED_CODEX_ADAPTER_PACKAGE, PINNED_CODEX_ADAPTER_VERSION};

    #[cfg(unix)]
    fn make_exec(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn make_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    #[cfg(unix)]
    fn installed_npm_record(
        agent_id: &str,
        provider_id: &str,
        version: &str,
        entry_rel_path: &str,
    ) -> InstalledAdapterRecord {
        InstalledAdapterRecord {
            agent_id: agent_id.to_owned(),
            provider_id: provider_id.to_owned(),
            display_name: "Adapter".to_owned(),
            version: version.to_owned(),
            distribution_kind: AdapterDistributionKind::Npx,
            target: "npm".to_owned(),
            entry_rel_path: entry_rel_path.to_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
            sha256: None,
            installed_unix_ms: 1_700_000_000_000,
        }
    }

    #[cfg(unix)]
    fn resolve_host(
        entry: &AgentCatalogEntry,
        settings: &AcpCatalogSettings,
        env: &ResolverEnv,
    ) -> ResolvedAcpEntrypoint {
        let res = resolve_acp_entrypoint(entry, settings, RuntimeKind::RUNTIME_KIND_HOST, env);
        let AcpResolution::Resolved(ep) = res else {
            panic!("expected Resolved, got {res:?}");
        };
        ep
    }

    #[cfg(unix)]
    #[test]
    fn four_tier_precedence_override_gt_native_gt_cache_gt_runner_gt_unavailable() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        let tools_entry_rel = format!(
            "claude_code/{PINNED_CLAUDE_ADAPTER_VERSION}/npm/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js"
        );
        make_file(&data_dir.join("tools").join(&tools_entry_rel), "// entry");
        let override_bin = make_exec(tmp.path(), "my-claude-override");
        let native_bin = make_exec(&bin_dir, "claude-agent-acp");
        let node_bin = make_exec(&bin_dir, "node");
        let npx_bin = make_exec(&bin_dir, "npx");

        let settings = AcpCatalogSettings::default();
        let env = ResolverEnv::with_path(bin_dir.as_os_str(), None, data_dir.clone());
        let mut entry = AgentCatalog::builtin_default()
            .get("claude_code")
            .unwrap()
            .clone();
        entry.override_command = Some(vec![
            override_bin.to_string_lossy().into_owned(),
            "--stdio".to_owned(),
        ]);
        entry.installed_adapter = Some(installed_npm_record(
            "claude_code",
            "claude_code",
            PINNED_CLAUDE_ADAPTER_VERSION,
            &tools_entry_rel,
        ));

        // All four tiers present -> Tier 1 (USER_OVERRIDE) wins.
        let ep1 = resolve_host(&entry, &settings, &env);
        assert_eq!(
            ep1.source,
            ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE
        );
        assert_eq!(
            ep1.argv,
            [override_bin.to_string_lossy().as_ref(), "--stdio"]
        );
        assert_eq!(ep1.fingerprint_paths, vec![override_bin]);

        // Drop override -> Tier 2 (NATIVE_PATH) wins over Tier 3 & Tier 4.
        entry.override_command = None;
        let ep2 = resolve_host(&entry, &settings, &env);
        assert_eq!(ep2.source, ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH);
        assert_eq!(ep2.argv, [native_bin.to_string_lossy().as_ref()]);
        assert_eq!(ep2.adapter_identity, "path");
        assert_eq!(ep2.fingerprint_paths, vec![native_bin.clone()]);

        // Remove native binary -> Tier 3 (REGISTRY_CACHE) wins over Tier 4.
        std::fs::remove_file(&native_bin).unwrap();
        let ep3 = resolve_host(&entry, &settings, &env);
        assert_eq!(
            ep3.source,
            ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE
        );
        assert_eq!(
            ep3.argv,
            [
                node_bin.to_string_lossy().into_owned(),
                data_dir
                    .join("tools")
                    .join(&tools_entry_rel)
                    .to_string_lossy()
                    .into_owned(),
            ]
        );
        assert_eq!(
            ep3.adapter_identity,
            format!("npm:{PINNED_CLAUDE_ADAPTER_PACKAGE}@{PINNED_CLAUDE_ADAPTER_VERSION}")
        );
        assert_eq!(ep3.fingerprint_paths.len(), 2);

        // Remove Tier 3 install -> Tier 4 (RUNNER) wins.
        entry.installed_adapter = None;
        let ep4 = resolve_host(&entry, &settings, &env);
        assert_eq!(ep4.source, ResolutionSource::RESOLUTION_SOURCE_RUNNER);
        assert_eq!(
            ep4.argv,
            [
                npx_bin.to_string_lossy().into_owned(),
                "--yes".to_owned(),
                "--prefer-offline".to_owned(),
                format!("{PINNED_CLAUDE_ADAPTER_PACKAGE}@{PINNED_CLAUDE_ADAPTER_VERSION}"),
            ]
        );
        assert!(probe_entrypoint_for_resolution(&AcpResolution::Resolved(ep4)).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn tier2_5_direct_cli_beats_tier3_cache_and_respects_opt_out() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        let codex_rel = format!(
            "codex/{PINNED_CODEX_ADAPTER_VERSION}/npm/node_modules/@agentclientprotocol/codex-acp/dist/index.js"
        );
        make_file(&data_dir.join("tools").join(&codex_rel), "// entry");
        let codex_bin = make_exec(&bin_dir, "codex");
        let claude_bin = make_exec(&bin_dir, "claude");
        let _node_bin = make_exec(&bin_dir, "node");

        let settings = AcpCatalogSettings::default();
        let env = ResolverEnv::with_path(bin_dir.as_os_str(), None, data_dir);

        let mut codex = AgentCatalog::builtin_default()
            .get("codex")
            .unwrap()
            .clone();
        codex.installed_adapter = Some(installed_npm_record(
            "codex",
            "codex",
            PINNED_CODEX_ADAPTER_VERSION,
            &codex_rel,
        ));

        // Direct CLI wins ahead of Tier 3 REGISTRY_CACHE.
        let ep = resolve_host(&codex, &settings, &env);
        assert_eq!(ep.source, ResolutionSource::RESOLUTION_SOURCE_DIRECT_CLI);
        assert_eq!(ep.flavor, AcpTransportFlavor::CodexAppServer);
        assert_eq!(
            ep.argv,
            vec![
                codex_bin.to_string_lossy().into_owned(),
                "app-server".to_owned(),
                "--listen".to_owned(),
                "stdio://".to_owned(),
            ]
        );
        assert_eq!(ep.adapter_identity, "direct-cli:codex-app-server");
        assert_eq!(ep.fingerprint_paths, vec![codex_bin]);
        assert!(probe_entrypoint_for_resolution(&AcpResolution::Resolved(ep)).is_some());

        // Opting out falls back to Tier 3 REGISTRY_CACHE.
        codex.direct_cli_enabled = false;
        let ep_cache = resolve_host(&codex, &settings, &env);
        assert_eq!(
            ep_cache.source,
            ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE
        );
        assert_eq!(ep_cache.flavor, AcpTransportFlavor::NativeAcp);

        // Claude direct CLI resolves without npm/npx and is excluded from cold probing.
        let claude = AgentCatalog::builtin_default()
            .get("claude_code")
            .unwrap()
            .clone();
        let claude_ep = resolve_host(&claude, &settings, &env);
        assert_eq!(
            claude_ep.source,
            ResolutionSource::RESOLUTION_SOURCE_DIRECT_CLI
        );
        assert_eq!(claude_ep.flavor, AcpTransportFlavor::ClaudeStreamJson);
        assert_eq!(
            claude_ep.argv,
            vec![claude_bin.to_string_lossy().into_owned()]
        );
        assert!(probe_entrypoint_for_resolution(&AcpResolution::Resolved(claude_ep)).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn runner_unavailable_without_npx_or_when_auto_runner_disabled() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        make_exec(&bin_dir, "node");
        let npx_bin = make_exec(&bin_dir, "npx");
        let env = ResolverEnv::with_path(bin_dir.as_os_str(), None, data_dir);
        let entry = AgentCatalog::builtin_default()
            .get("claude_code")
            .unwrap()
            .clone();

        // Disable auto_runner_fallback -> Unavailable with runner_available = true.
        let no_runner_settings = AcpCatalogSettings {
            auto_runner_fallback: false,
            ..Default::default()
        };
        let r_disabled = resolve_acp_entrypoint(
            &entry,
            &no_runner_settings,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
        );
        assert!(
            matches!(r_disabled, AcpResolution::Unavailable { runner_available: true, ref install_hint } if !install_hint.is_empty()),
            "expected Unavailable(runner_available=true), got {r_disabled:?}"
        );

        // Remove npx -> Unavailable with runner_available = false even when auto_runner_fallback = true.
        std::fs::remove_file(&npx_bin).unwrap();
        let r_missing_npx = resolve_acp_entrypoint(
            &entry,
            &AcpCatalogSettings::default(),
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
        );
        assert!(
            matches!(
                r_missing_npx,
                AcpResolution::Unavailable {
                    runner_available: false,
                    ..
                }
            ),
            "expected Unavailable(runner_available=false), got {r_missing_npx:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn exact_pin_enforcement_never_allows_latest_or_ranges() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        make_exec(&bin_dir, "node");
        make_exec(&bin_dir, "npx");
        let env = ResolverEnv::with_path(bin_dir.as_os_str(), None, data_dir);
        let settings = AcpCatalogSettings::default();
        let catalog = AgentCatalog::builtin_default();

        for bad_ver in [
            "",
            "latest",
            "next",
            "^0.114.0",
            "~0.114.0",
            "*",
            ">=1.0.0",
            "1.0.0 foo",
        ] {
            assert!(
                !is_valid_exact_pin_version(bad_ver),
                "expected `{bad_ver}` to be rejected"
            );
            let mut entry = catalog.get("claude_code").unwrap().clone();
            entry.adapter_version_pin = Some(bad_ver.to_owned());
            let res =
                resolve_acp_entrypoint(&entry, &settings, RuntimeKind::RUNTIME_KIND_HOST, &env);
            assert!(
                matches!(
                    res,
                    AcpResolution::Unavailable {
                        runner_available: false,
                        ..
                    }
                ),
                "unpinned version `{bad_ver}` must not resolve to runner: {res:?}"
            );
        }

        // Package string embedding `@latest` is also rejected.
        let mut entry = catalog.get("claude_code").unwrap().clone();
        entry.adapter_package = Some("@agentclientprotocol/claude-agent-acp@latest".to_owned());
        let res = resolve_acp_entrypoint(&entry, &settings, RuntimeKind::RUNTIME_KIND_HOST, &env);
        assert!(matches!(res, AcpResolution::Unavailable { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn tier3_version_mismatch_skips_stale_install() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        make_exec(&bin_dir, "node");
        let stale_rel = "claude_code/0.113.0/npm/dist/index.js";
        make_file(&data_dir.join("tools").join(stale_rel), "// stale");

        let catalog = AgentCatalog::builtin_default();
        let mut entry = catalog.get("claude_code").unwrap().clone();
        entry.installed_adapter = Some(installed_npm_record(
            "claude_code",
            "claude_code",
            "0.113.0",
            stale_rel,
        ));
        let env = ResolverEnv::with_path(bin_dir.as_os_str(), None, data_dir);
        let settings = AcpCatalogSettings::default();

        // Stale 0.113.0 must NOT resolve when expected pin is 0.114.0 (and no npx present).
        let res = resolve_acp_entrypoint(&entry, &settings, RuntimeKind::RUNTIME_KIND_HOST, &env);
        assert!(
            matches!(res, AcpResolution::Unavailable { .. }),
            "stale Tier 3 version must be skipped, got {res:?}"
        );

        // If operator explicitly pins adapter_version = 0.113.0, it resolves at Tier 3.
        entry.adapter_version_pin = Some("0.113.0".to_owned());
        let res_matched =
            resolve_acp_entrypoint(&entry, &settings, RuntimeKind::RUNTIME_KIND_HOST, &env);
        assert!(matches!(
            res_matched,
            AcpResolution::Resolved(ep) if ep.source == ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE
        ));
    }

    #[cfg(unix)]
    #[test]
    fn tier3_uses_node_bin_dir_for_npm_adapter() {
        let tmp = tempfile::tempdir().unwrap();
        let nvm_dir = tmp.path().join("nvm-bin");
        let data_dir = tmp.path().join("data");
        let nvm_node = make_exec(&nvm_dir, "node");
        let npm_rel = "claude_code/0.114.0/npm/dist/index.js";
        make_file(&data_dir.join("tools").join(npm_rel), "// js");

        let mut claude = AgentCatalog::builtin_default()
            .get("claude_code")
            .unwrap()
            .clone();
        claude.installed_adapter = Some(installed_npm_record(
            "claude_code",
            "claude_code",
            PINNED_CLAUDE_ADAPTER_VERSION,
            npm_rel,
        ));
        let settings = AcpCatalogSettings {
            node_bin_dir: Some(nvm_dir.clone()),
            ..Default::default()
        };
        let empty_env = ResolverEnv::with_path("", None, data_dir);
        let ep = resolve_host(&claude, &settings, &empty_env);
        assert_eq!(ep.argv[0], nvm_node.to_string_lossy());
        assert_eq!(ep.node_bin_dir.as_deref(), Some(nvm_dir.as_path()));
    }

    #[cfg(unix)]
    #[test]
    fn tier3_supports_binary_and_uvx_distributions() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let settings = AcpCatalogSettings::default();
        let empty_env = ResolverEnv::with_path("", None, data_dir.clone());

        let bin_rel = "goose/1.2.0/linux-x86_64/goose";
        let bin_path = data_dir.join("tools").join(bin_rel);
        make_exec(bin_path.parent().unwrap(), "goose");
        let mut goose = AgentCatalogEntry {
            provider_id: "registry:goose".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
            display_name: "Goose".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_ACP,
            native_acp_command: None,
            tui_command: None,
            override_command: None,
            container_acp_command: None,
            override_env: BTreeMap::new(),
            config_dir_env: None,
            adapter_package: None,
            adapter_version_pin: None,
            use_host_codex_binary: false,
            direct_cli_flavor: None,
            direct_cli_enabled: false,
            installed_adapter: Some(InstalledAdapterRecord {
                agent_id: "goose".to_owned(),
                provider_id: "registry:goose".to_owned(),
                display_name: "Goose".to_owned(),
                version: "1.2.0".to_owned(),
                distribution_kind: AdapterDistributionKind::Binary,
                target: "linux-x86_64".to_owned(),
                entry_rel_path: bin_rel.to_owned(),
                args: vec!["acp".to_owned()],
                env: BTreeMap::from([("GOOSE_MODE".to_owned(), "acp".to_owned())]),
                sha256: Some("abc".to_owned()),
                installed_unix_ms: 1,
            }),
            from_config_file: false,
        };
        let ep_bin = resolve_host(&goose, &settings, &empty_env);
        assert_eq!(
            ep_bin.source,
            ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE
        );
        assert_eq!(ep_bin.argv, [bin_path.to_string_lossy().as_ref(), "acp"]);
        assert_eq!(ep_bin.adapter_identity, "binary:goose@1.2.0");
        assert_eq!(
            ep_bin.env.get("GOOSE_MODE").map(String::as_str),
            Some("acp")
        );

        let uvx_rel = "pyagent/0.5.0/venv/bin/pyagent";
        let uvx_bin = data_dir.join("tools").join(uvx_rel);
        make_exec(uvx_bin.parent().unwrap(), "pyagent");
        goose.installed_adapter = Some(InstalledAdapterRecord {
            agent_id: "pyagent".to_owned(),
            provider_id: "registry:pyagent".to_owned(),
            display_name: "PyAgent".to_owned(),
            version: "0.5.0".to_owned(),
            distribution_kind: AdapterDistributionKind::Uvx,
            target: "uvx".to_owned(),
            entry_rel_path: uvx_rel.to_owned(),
            args: vec!["--stdio".to_owned()],
            env: BTreeMap::new(),
            sha256: None,
            installed_unix_ms: 1,
        });
        let ep_uvx = resolve_host(&goose, &settings, &empty_env);
        assert_eq!(ep_uvx.adapter_identity, "uvx:pyagent@0.5.0");
        assert_eq!(ep_uvx.argv, [uvx_bin.to_string_lossy().as_ref(), "--stdio"]);
    }

    #[cfg(unix)]
    #[test]
    fn npm_and_uv_env_isolation_and_codex_no_browser() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        make_exec(&bin_dir, "node");
        make_exec(&bin_dir, "npx");
        make_exec(&bin_dir, "uvx");
        let host_codex = make_exec(&bin_dir, "codex");

        let env = ResolverEnv::with_path(bin_dir.as_os_str(), None, data_dir.clone());
        let settings = AcpCatalogSettings {
            npm_registry: Some("https://registry.npmmirror.com".to_owned()),
            ..Default::default()
        };

        let mut codex = AgentCatalog::builtin_default()
            .get("codex")
            .unwrap()
            .clone();
        codex.use_host_codex_binary = true;
        // Disable Tier 2.5 direct CLI to exercise the Tier 4 npx runner path with CODEX_PATH.
        codex.direct_cli_enabled = false;
        let AcpResolution::Resolved(ep) =
            resolve_acp_entrypoint(&codex, &settings, RuntimeKind::RUNTIME_KIND_HOST, &env)
        else {
            panic!("expected Codex Tier 4 runner");
        };
        assert_eq!(ep.source, ResolutionSource::RESOLUTION_SOURCE_RUNNER);
        assert_eq!(
            ep.adapter_identity,
            format!("npm:{PINNED_CODEX_ADAPTER_PACKAGE}@{PINNED_CODEX_ADAPTER_VERSION}")
        );
        assert_eq!(
            ep.env.get("npm_config_cache").map(String::as_str),
            Some(data_dir.join("cache/npm").to_string_lossy().as_ref())
        );
        assert_eq!(
            ep.env.get("npm_config_userconfig").map(String::as_str),
            Some(data_dir.join("cache/npmrc").to_string_lossy().as_ref())
        );
        assert_eq!(
            ep.env.get("npm_config_loglevel").map(String::as_str),
            Some("error")
        );
        assert_eq!(
            ep.env
                .get("npm_config_foreground_scripts")
                .map(String::as_str),
            Some("false")
        );
        assert_eq!(
            ep.env.get("npm_config_update_notifier").map(String::as_str),
            Some("false")
        );
        assert_eq!(
            ep.env.get("npm_config_audit").map(String::as_str),
            Some("false")
        );
        assert_eq!(
            ep.env.get("npm_config_fund").map(String::as_str),
            Some("false")
        );
        assert_eq!(
            ep.env.get("npm_config_yes").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            ep.env.get("npm_config_registry").map(String::as_str),
            Some("https://registry.npmmirror.com")
        );
        assert_eq!(ep.env.get("NO_BROWSER").map(String::as_str), Some("1"));
        assert_eq!(
            ep.env.get("CODEX_PATH").map(String::as_str),
            Some(host_codex.to_string_lossy().as_ref())
        );
    }

    #[cfg(unix)]
    #[test]
    fn uvx_runner_env_isolation() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        make_exec(&bin_dir, "uvx");
        let env = ResolverEnv::with_path(bin_dir.as_os_str(), None, data_dir.clone());
        let settings = AcpCatalogSettings::default();

        // uvx Tier 4 runner isolation.
        let uv_entry = AgentCatalogEntry {
            provider_id: "registry:py-agent".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
            display_name: "Py Agent".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_ACP,
            native_acp_command: None,
            tui_command: None,
            override_command: None,
            container_acp_command: None,
            override_env: BTreeMap::new(),
            config_dir_env: None,
            adapter_package: Some("uvx:py-agent".to_owned()),
            adapter_version_pin: Some("1.4.2".to_owned()),
            use_host_codex_binary: false,
            direct_cli_flavor: None,
            direct_cli_enabled: false,
            installed_adapter: None,
            from_config_file: false,
        };
        let AcpResolution::Resolved(uv_ep) =
            resolve_acp_entrypoint(&uv_entry, &settings, RuntimeKind::RUNTIME_KIND_HOST, &env)
        else {
            panic!("expected uvx Tier 4 runner");
        };
        assert_eq!(uv_ep.source, ResolutionSource::RESOLUTION_SOURCE_RUNNER);
        assert_eq!(uv_ep.argv[1], "py-agent==1.4.2");
        assert_eq!(
            uv_ep.env.get("UV_CACHE_DIR").map(String::as_str),
            Some(data_dir.join("cache/uv").to_string_lossy().as_ref())
        );
        assert_eq!(
            uv_ep.env.get("UV_PYTHON_INSTALL_DIR").map(String::as_str),
            Some(data_dir.join("cache/uv-python").to_string_lossy().as_ref())
        );
        assert_eq!(
            uv_ep.env.get("UV_TOOL_DIR").map(String::as_str),
            Some(
                data_dir
                    .join("tools/registry-py-agent/1.4.2/uv-tools")
                    .to_string_lossy()
                    .as_ref()
            )
        );
        assert_eq!(
            uv_ep.env.get("UV_TOOL_BIN_DIR").map(String::as_str),
            Some(
                data_dir
                    .join("tools/registry-py-agent/1.4.2/bin")
                    .to_string_lossy()
                    .as_ref()
            )
        );
    }

    #[test]
    fn windows_npx_argv_uses_node_npm_cli_js_never_npx_cmd() {
        // Pure cfg-independent builder check.
        let argv = build_windows_npx_argv(
            Path::new(r"C:\Program Files\nodejs\node.exe"),
            Path::new(r"C:\Program Files\nodejs\node_modules\npm\bin\npm-cli.js"),
            "@agentclientprotocol/codex-acp@2.13.0",
        );
        assert_eq!(
            argv,
            vec![
                r"C:\Program Files\nodejs\node.exe",
                r"C:\Program Files\nodejs\node_modules\npm\bin\npm-cli.js",
                "exec",
                "--yes",
                "--prefer-offline",
                "--",
                "@agentclientprotocol/codex-acp@2.13.0",
            ]
        );
        assert!(!argv.iter().any(|arg| arg.contains("npx.cmd")));

        // End-to-end Windows mode resolution on any host OS.
        let tmp = tempfile::tempdir().unwrap();
        let node_dir = tmp.path().join("nodejs");
        let node_exe = node_dir.join("node.exe");
        let npm_cli = node_dir
            .join("node_modules")
            .join("npm")
            .join("bin")
            .join("npm-cli.js");
        make_file(&node_exe, "");
        make_file(&npm_cli, "// npm cli");
        // Even if npx.cmd exists alongside node.exe, it must never be selected.
        make_file(&node_dir.join("npx.cmd"), "@echo off\r\n");

        let mut env = ResolverEnv::with_path(node_dir.as_os_str(), None, tmp.path().join("data"));
        env.is_windows = true;
        let settings = AcpCatalogSettings::default();
        let claude = AgentCatalog::builtin_default()
            .get("claude_code")
            .unwrap()
            .clone();

        let AcpResolution::Resolved(ep) =
            resolve_acp_entrypoint(&claude, &settings, RuntimeKind::RUNTIME_KIND_HOST, &env)
        else {
            panic!("expected Windows Tier 4 resolution");
        };
        assert_eq!(ep.source, ResolutionSource::RESOLUTION_SOURCE_RUNNER);
        assert_eq!(
            ep.argv,
            vec![
                node_exe.to_string_lossy().into_owned(),
                npm_cli.to_string_lossy().into_owned(),
                "exec".to_owned(),
                "--yes".to_owned(),
                "--prefer-offline".to_owned(),
                "--".to_owned(),
                format!("{PINNED_CLAUDE_ADAPTER_PACKAGE}@{PINNED_CLAUDE_ADAPTER_VERSION}"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn cursor_requires_tier2_verification_and_never_uses_bare_agent() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        make_exec(&bin_dir, "agent");
        let cursor_bin = make_exec(&bin_dir, "cursor-agent");

        let catalog = AgentCatalog::builtin_default();
        let cursor = catalog.get("cursor").unwrap();
        let settings = AcpCatalogSettings::default();
        let env = ResolverEnv::with_path(bin_dir.as_os_str(), None, data_dir.clone());

        // Unverified cursor-agent -> Unavailable (never falls back to bare `agent`).
        let unverified =
            resolve_acp_entrypoint(cursor, &settings, RuntimeKind::RUNTIME_KIND_HOST, &env);
        assert!(matches!(
            unverified,
            AcpResolution::Unavailable {
                runner_available: false,
                ..
            }
        ));

        // Stale verification fingerprint -> still Unavailable.
        let stale_env = env.clone().with_verified_tier2(BTreeMap::from([(
            "cursor".to_owned(),
            "stale:0:0".to_owned(),
        )]));
        assert!(matches!(
            resolve_acp_entrypoint(
                cursor,
                &settings,
                RuntimeKind::RUNTIME_KIND_HOST,
                &stale_env
            ),
            AcpResolution::Unavailable { .. }
        ));

        // Matching stat fingerprint -> Tier 2 NATIVE_PATH `cursor-agent acp`.
        let fp = fingerprint_file(&cursor_bin).unwrap();
        let verified_env = env.with_verified_tier2(BTreeMap::from([("cursor".to_owned(), fp)]));
        let AcpResolution::Resolved(ep) = resolve_acp_entrypoint(
            cursor,
            &settings,
            RuntimeKind::RUNTIME_KIND_HOST,
            &verified_env,
        ) else {
            panic!("expected verified cursor-agent Tier 2 resolution");
        };
        assert_eq!(ep.source, ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH);
        assert_eq!(
            ep.argv,
            vec![cursor_bin.to_string_lossy().into_owned(), "acp".to_owned()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn container_runtime_never_uses_host_npx_or_tier3_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        make_exec(&bin_dir, "node");
        make_exec(&bin_dir, "npx");
        let tools_rel = format!("codex/{PINNED_CODEX_ADAPTER_VERSION}/npm/dist/index.js");
        make_file(&data_dir.join("tools").join(&tools_rel), "// host tier3");

        let mut codex = AgentCatalog::builtin_default()
            .get("codex")
            .unwrap()
            .clone();
        codex.installed_adapter = Some(installed_npm_record(
            "codex",
            "codex",
            PINNED_CODEX_ADAPTER_VERSION,
            &tools_rel,
        ));
        let settings = AcpCatalogSettings {
            node_bin_dir: Some(bin_dir.clone()),
            ..Default::default()
        };
        let env = ResolverEnv::with_path(bin_dir.as_os_str(), None, data_dir);

        for runtime in [
            RuntimeKind::RUNTIME_KIND_PODMAN,
            RuntimeKind::RUNTIME_KIND_DOCKER,
            RuntimeKind::RUNTIME_KIND_APPLE_CONTAINER,
            RuntimeKind::RUNTIME_KIND_WSL,
        ] {
            let AcpResolution::Resolved(ep) =
                resolve_acp_entrypoint(&codex, &settings, runtime, &env)
            else {
                panic!("expected container built-in entrypoint for {runtime:?}");
            };
            assert_eq!(ep.source, ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH);
            assert_eq!(ep.argv, vec!["codex-acp".to_owned()]);
            assert!(ep.node_bin_dir.is_none());
            assert_eq!(ep.fingerprint_paths, Vec::<PathBuf>::new());
            assert!(!ep.env.contains_key("npm_config_cache"));
            assert_eq!(ep.env.get("NO_BROWSER").map(String::as_str), Some("1"));

            // With container_acp_command override -> Tier 1 container override.
            let mut overridden = codex.clone();
            overridden.container_acp_command = Some(vec![
                "/usr/local/bin/codex-acp".to_owned(),
                "--stdio".to_owned(),
            ]);
            let AcpResolution::Resolved(ep_ov) =
                resolve_acp_entrypoint(&overridden, &settings, runtime, &env)
            else {
                panic!("expected container override");
            };
            assert_eq!(
                ep_ov.source,
                ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE
            );
            assert_eq!(
                ep_ov.argv,
                vec!["/usr/local/bin/codex-acp".to_owned(), "--stdio".to_owned()]
            );
            assert!(ep_ov.node_bin_dir.is_none());
        }

        // Cursor in a container without container_acp_command -> Unavailable (never host runner).
        let cursor = AgentCatalog::builtin_default()
            .get("cursor")
            .unwrap()
            .clone();
        assert!(matches!(
            resolve_acp_entrypoint(&cursor, &settings, RuntimeKind::RUNTIME_KIND_PODMAN, &env),
            AcpResolution::Unavailable {
                runner_available: false,
                ..
            }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn binary_fingerprint_changes_with_tier_version_and_override_env_without_leaking_values() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_a = make_exec(tmp.path(), "adapter-a");
        let cli = make_exec(tmp.path(), "claude");
        let empty = BTreeMap::new();

        let make_ep =
            |source: ResolutionSource, identity: &str, override_env: BTreeMap<String, String>| {
                AcpResolution::Resolved(ResolvedAcpEntrypoint {
                    provider_id: "claude_code".to_owned(),
                    argv: vec![bin_a.to_string_lossy().into_owned()],
                    env: BTreeMap::new(),
                    override_env,
                    config_dir_env: None,
                    node_bin_dir: None,
                    source,
                    flavor: AcpTransportFlavor::NativeAcp,
                    adapter_identity: identity.to_owned(),
                    fingerprint_paths: vec![bin_a.clone()],
                })
            };

        let fp_native = compute_binary_fingerprint(
            &make_ep(
                ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
                "path",
                BTreeMap::new(),
            ),
            std::slice::from_ref(&cli),
            &empty,
        );
        let fp_cache_v1 = compute_binary_fingerprint(
            &make_ep(
                ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE,
                "npm:@agentclientprotocol/claude-agent-acp@0.114.0",
                BTreeMap::new(),
            ),
            std::slice::from_ref(&cli),
            &empty,
        );
        let fp_cache_v2 = compute_binary_fingerprint(
            &make_ep(
                ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE,
                "npm:@agentclientprotocol/claude-agent-acp@0.115.0",
                BTreeMap::new(),
            ),
            std::slice::from_ref(&cli),
            &empty,
        );

        assert_ne!(fp_native, fp_cache_v1);
        assert_ne!(fp_cache_v1, fp_cache_v2);
        assert!(fp_native.starts_with("native_path|path|"));
        assert!(
            fp_cache_v1
                .starts_with("registry_cache|npm:@agentclientprotocol/claude-agent-acp@0.114.0|")
        );

        // Changing override_env value changes cfg= hash and never stores the plaintext value.
        let secret_a = "super-secret-value-alpha";
        let secret_b = "super-secret-value-beta";
        let fp_env_a = compute_binary_fingerprint(
            &make_ep(
                ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE,
                "override",
                BTreeMap::from([("ANTHROPIC_BASE_URL".to_owned(), secret_a.to_owned())]),
            ),
            std::slice::from_ref(&cli),
            &empty,
        );
        let fp_env_b = compute_binary_fingerprint(
            &make_ep(
                ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE,
                "override",
                BTreeMap::from([("ANTHROPIC_BASE_URL".to_owned(), secret_b.to_owned())]),
            ),
            std::slice::from_ref(&cli),
            &empty,
        );
        assert_ne!(fp_env_a, fp_env_b);
        assert!(!fp_env_a.contains(secret_a));
        assert!(!fp_env_b.contains(secret_b));
        assert!(fp_env_a.contains("|cfg="));
    }
}
