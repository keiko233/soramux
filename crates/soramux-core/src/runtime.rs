//! Runtime abstractions and pure multi-account environment isolation
//! (docs/architecture/runtime-isolation.md, docs/SPEC.md §6.4).
//!
//! Drivers decide *where* an agent runs (host, Podman, ...), the transport decides
//! *how* soramuxd talks to it (ACP over stdio pipes, or a PTY).

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};

use crate::proto::{AgentProvider, AgentTransport};

/// Terminal dimensions in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtySize {
    /// Columns (must be non-zero).
    pub cols: u16,
    /// Rows (must be non-zero).
    pub rows: u16,
}

impl Default for PtySize {
    fn default() -> Self {
        Self {
            cols: 120,
            rows: 40,
        }
    }
}

/// Everything a driver needs to start an agent or helper process. Pure data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    /// Program and arguments.
    pub argv: Vec<String>,
    /// Working directory (`<repo_root>/.worktree/<slug>` or the repo root).
    pub cwd: PathBuf,
    /// Fully sanitized environment (account isolation is applied before this point).
    pub env: BTreeMap<String, String>,
    /// ACP needs piped stdio; PTY needs a pseudo-terminal of the given size.
    pub transport: AgentTransport,
    /// Initial PTY size `(cols, rows)`; ignored for ACP.
    pub pty_size: (u16, u16),
}

/// Bounded output returned by a non-interactive helper command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperOutput {
    /// Process exit code (`-1` if terminated by signal).
    pub exit_code: i32,
    /// Captured standard output bytes (capped).
    pub stdout: Vec<u8>,
    /// Captured standard error bytes (capped).
    pub stderr: Vec<u8>,
    /// Whether output was truncated due to the output byte cap.
    pub truncated: bool,
}

/// Starts, inspects and tears down agent processes in one isolation environment.
pub trait RuntimeDriver: Send + Sync {
    /// Driver-specific handle to a running agent.
    type Process: Send;
    /// Driver-specific error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Prepares mounts/volumes/env for a session before spawn.
    fn prepare_env(&self, spec: &SpawnSpec)
    -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Spawns the agent described by `spec`.
    fn spawn_agent(
        &self,
        spec: SpawnSpec,
    ) -> impl Future<Output = Result<Self::Process, Self::Error>> + Send;

    /// Runs a helper command in the same isolation environment
    /// (backs ACP `terminal/create` and git helpers).
    fn exec_helper(
        &self,
        spec: SpawnSpec,
    ) -> impl Future<Output = Result<Self::Process, Self::Error>> + Send;

    /// Stops the process and releases driver resources.
    fn teardown(
        &self,
        process: Self::Process,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Scoped soramux IPC environment injected into every managed agent (docs/SPEC.md §6.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectedSessionEnv {
    /// Path to the daemon socket (or container proxy socket).
    pub socket_path: String,
    /// Short-lived HMAC-SHA256 token scoped to `(cluster_id, session_id)`.
    pub session_token: String,
    /// The agent's own session UUIDv7.
    pub session_id: String,
    /// The cluster hosting this session.
    pub cluster_id: String,
}

/// Shared empty environment map for callers without runner or override env layers.
pub static EMPTY_ENV: BTreeMap<String, String> = BTreeMap::new();

/// Inputs for computing a sanitized, account-isolated agent environment (ADR 0010 §3.3.5, §3.4.2,
/// §5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountEnvSpec<'a> {
    /// Agent provider being launched.
    pub provider: AgentProvider,
    /// Isolated per-profile configuration directory (`None` skips layer 3 config-dir isolation).
    pub isolated_config_dir: Option<&'a Path>,
    /// Resolver-owned runner vars (`NO_BROWSER`, `npm_config_*`, `UV_*`): layer 2.
    pub runner_env: &'a BTreeMap<String, String>,
    /// Tier 1 override env (`agents.toml` / `custom_agents.env`): layer 4.
    pub override_env: &'a BTreeMap<String, String>,
    /// Explicit per-profile environment overrides (`AccountProfile.extra_env`): layer 5.
    pub extra_env: &'a BTreeMap<String, String>,
    /// Optional soramux IPC coordination environment: layer 6 (always authoritative).
    pub soramux_env: Option<&'a InjectedSessionEnv>,
    /// Optional Node bin directory prepended to child `PATH` in layer 1 (§3.3.4).
    pub node_bin_dir: Option<&'a Path>,
    /// Optional `<data_dir>/bin` directory holding the `soramux` CLI shim, prepended to child
    /// `PATH` in layer 1 when an active integration mode uses the CLI (ADR 0015 §5.3). Never
    /// set for `DISABLED` mode.
    pub soramux_bin_dir: Option<&'a Path>,
    /// Validated `provider_slug` for non-built-in agents (`registry-*` / `custom-*`); isolates
    /// all four XDG roots under `<isolated_config_dir>/agents/<provider_slug>/` (§3.4.2).
    pub provider_slug: Option<&'a str>,
    /// Optional custom config-dir env var name for non-built-in agents (set to `<root>/home`
    /// in addition to the four XDG roots when distinct from `"XDG_CONFIG_HOME"`, §3.4.2).
    pub config_dir_env: Option<&'a str>,
    /// Whether the target host OS is macOS (applies `CLAUDE_SECURESTORAGE_CONFIG_DIR=""`).
    pub is_macos: bool,
}

/// Platform `PATH` entry separator.
const PATH_LIST_SEPARATOR: char = if cfg!(windows) { ';' } else { ':' };

/// Ambient environment variables allowed through to sanitized agent processes.
const BASE_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "COLORTERM",
    "TMPDIR",
    "TEMP",
    "TMP",
    "SYSTEMROOT",
    "COMSPEC",
    "PATHEXT",
    "WINDIR",
    "PNPM_STORE_DIR",
    "SCCACHE_DIR",
    "RUSTC_WRAPPER",
    "CARGO_TARGET_DIR",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
];

fn insert_xdg_roots(env: &mut BTreeMap<String, String>, root: &Path) {
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        root.to_string_lossy().into_owned(),
    );
    env.insert(
        "XDG_DATA_HOME".to_owned(),
        root.join("data").to_string_lossy().into_owned(),
    );
    env.insert(
        "XDG_STATE_HOME".to_owned(),
        root.join("state").to_string_lossy().into_owned(),
    );
    env.insert(
        "XDG_CACHE_HOME".to_owned(),
        root.join("cache").to_string_lossy().into_owned(),
    );
}

/// Computes a deterministic, sanitized environment for an agent process (docs/SPEC.md §6.4,
/// ADR 0010 §3.3.5).
///
/// Layers are applied in strict order (later layers override earlier ones):
/// 1. `BASE_ENV_ALLOWLIST` passthrough (with `node_bin_dir` prepended to `PATH` when set);
/// 2. `runner_env` (resolver-owned `NO_BROWSER`, `npm_config_*`, `UV_*`);
/// 3. Config-dir isolation (when `isolated_config_dir` is `Some`: built-in provider roots or
///    per-agent `<isolated_config_dir>/agents/<provider_slug>/` XDG + `config_dir_env` roots);
/// 4. `override_env` (Tier 1 `agents.toml` / `custom_agents.env`);
/// 5. `extra_env` (`AccountProfile.extra_env`);
/// 6. `soramux_env` (`SORAMUX_*` IPC vars — always authoritative).
///
/// Ambient host provider credentials (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `CLAUDE_CONFIG_DIR`,
/// `CODEX_HOME`, `XDG_CONFIG_HOME`, etc.) are never inherited unless explicitly present in
/// `spec.override_env` or `spec.extra_env`.
#[must_use]
pub fn build_sanitized_env(
    spec: &AccountEnvSpec<'_>,
    host_env: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();

    // Layer 1: BASE_ENV_ALLOWLIST passthrough + node_bin_dir / soramux_bin_dir prepended to PATH.
    for &key in BASE_ENV_ALLOWLIST {
        if let Some(val) = host_env(key) {
            env.insert(key.to_owned(), val);
        }
    }
    if let Some(node_bin_dir) = spec.node_bin_dir {
        let dir_str = node_bin_dir.to_string_lossy();
        let next_path = match env.get("PATH").filter(|p| !p.is_empty()) {
            Some(existing) => format!("{dir_str}{PATH_LIST_SEPARATOR}{existing}"),
            None => dir_str.into_owned(),
        };
        env.insert("PATH".to_owned(), next_path);
    }
    if let Some(soramux_bin_dir) = spec.soramux_bin_dir {
        let dir_str = soramux_bin_dir.to_string_lossy();
        let next_path = match env.get("PATH").filter(|p| !p.is_empty()) {
            Some(existing) => format!("{dir_str}{PATH_LIST_SEPARATOR}{existing}"),
            None => dir_str.into_owned(),
        };
        env.insert("PATH".to_owned(), next_path);
    }

    // Layer 2: resolver-owned runner vars.
    for (k, v) in spec.runner_env {
        env.insert(k.clone(), v.clone());
    }

    // Layer 3: provider / custom-agent config-dir isolation (skipped when isolated_config_dir is None).
    if let Some(isolated_dir) = spec.isolated_config_dir {
        if let Some(slug) = spec.provider_slug.filter(|s| !s.is_empty()) {
            let root = isolated_dir.join("agents").join(slug);
            insert_xdg_roots(&mut env, &root);
            if let Some(var) = spec
                .config_dir_env
                .filter(|v| !v.is_empty() && *v != "XDG_CONFIG_HOME")
            {
                env.insert(
                    var.to_owned(),
                    root.join("home").to_string_lossy().into_owned(),
                );
            }
        } else {
            let config_dir = isolated_dir.to_string_lossy().into_owned();
            match spec.provider {
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => {
                    env.insert("CLAUDE_CONFIG_DIR".to_owned(), config_dir);
                    if spec.is_macos {
                        env.insert("CLAUDE_SECURESTORAGE_CONFIG_DIR".to_owned(), String::new());
                    }
                }
                AgentProvider::AGENT_PROVIDER_CODEX => {
                    env.insert("CODEX_HOME".to_owned(), config_dir);
                }
                AgentProvider::AGENT_PROVIDER_OPENCODE | AgentProvider::AGENT_PROVIDER_CURSOR => {
                    insert_xdg_roots(&mut env, isolated_dir);
                }
                AgentProvider::AGENT_PROVIDER_ANTIGRAVITY
                | AgentProvider::AGENT_PROVIDER_CUSTOM
                | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => {}
            }
        }
    }

    // Layer 4: Tier 1 override env.
    for (k, v) in spec.override_env {
        env.insert(k.clone(), v.clone());
    }

    // Layer 5: profile AccountProfile.extra_env.
    for (k, v) in spec.extra_env {
        env.insert(k.clone(), v.clone());
    }

    // Layer 6: soramux IPC vars (always authoritative).
    if let Some(smux) = spec.soramux_env {
        env.insert("SORAMUX_SOCKET".to_owned(), smux.socket_path.clone());
        env.insert(
            "SORAMUX_SESSION_TOKEN".to_owned(),
            smux.session_token.clone(),
        );
        env.insert("SORAMUX_SESSION_ID".to_owned(), smux.session_id.clone());
        env.insert("SORAMUX_CLUSTER_ID".to_owned(), smux.cluster_id.clone());
    }

    env
}

/// Returns the `.gemini` directory Antigravity should use for `isolated_config_dir`.
///
/// A profile imported from the host points straight at the host's `~/.gemini`; nesting another
/// `.gemini` inside it would hide the host login, so that directory is used as-is. Isolated
/// profiles keep `<profile>/.gemini`.
#[must_use]
pub fn antigravity_gemini_dir(isolated_config_dir: &Path) -> PathBuf {
    if isolated_config_dir.file_name() == Some(std::ffi::OsStr::new(".gemini")) {
        isolated_config_dir.to_path_buf()
    } else {
        isolated_config_dir.join(".gemini")
    }
}

/// Returns the `HOME` for which `<HOME>/.gemini` equals [`antigravity_gemini_dir`].
#[must_use]
pub fn antigravity_home_dir(isolated_config_dir: &Path) -> PathBuf {
    if isolated_config_dir.file_name() == Some(std::ffi::OsStr::new(".gemini")) {
        isolated_config_dir
            .parent()
            .unwrap_or(isolated_config_dir)
            .to_path_buf()
    } else {
        isolated_config_dir.to_path_buf()
    }
}

/// Returns the per-profile CLI flags required to isolate Google Antigravity (`agy`)
/// (docs/SPEC.md §6.4: `--gemini-dir` and `--app-data-dir`).
///
/// `agy` rejects an absolute `--app-data-dir` (`language server failed to start: must not be
/// absolute`); it is a directory name relative to `--gemini-dir`.
#[must_use]
pub fn antigravity_isolation_args(isolated_config_dir: &Path) -> Vec<String> {
    let gemini_dir = antigravity_gemini_dir(isolated_config_dir);
    vec![
        "--gemini-dir".to_owned(),
        gemini_dir.to_string_lossy().into_owned(),
        "--app-data-dir".to_owned(),
        "antigravity-cli".to_owned(),
    ]
}

/// Default host-relative home directory for a built-in provider (ADR 0012).
#[must_use]
pub const fn default_provider_home_rel_path(provider: AgentProvider) -> Option<&'static str> {
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => Some(".claude"),
        AgentProvider::AGENT_PROVIDER_CODEX => Some(".codex"),
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => Some(".gemini"),
        AgentProvider::AGENT_PROVIDER_OPENCODE => Some(".config/opencode"),
        AgentProvider::AGENT_PROVIDER_CURSOR => Some(".cursor"),
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => None,
    }
}

/// Top-level entry names inside `provider_home_dir` that hold credentials or account-scoped state
/// and MUST NOT be symlinked into `isolated_config_dir` (ADR 0012 §4.1).
#[must_use]
pub const fn provider_isolated_entry_names(provider: AgentProvider) -> &'static [&'static str] {
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => &[
            ".credentials.json",
            "credentials.json",
            ".claude.json",
            "projects",
            ".soramux-rate-limit.json",
        ],
        AgentProvider::AGENT_PROVIDER_CODEX => &[
            "auth.json",
            "sessions",
            "history.jsonl",
            ".soramux-rate-limit.json",
        ],
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => &[
            "oauth_creds.json",
            "google_accounts.json",
            "antigravity-cli",
            ".soramux-rate-limit.json",
        ],
        AgentProvider::AGENT_PROVIDER_OPENCODE => &["auth.json", ".soramux-rate-limit.json"],
        AgentProvider::AGENT_PROVIDER_CURSOR => {
            &["auth.json", ".cursor", ".soramux-rate-limit.json"]
        }
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => &[
            "auth.json",
            ".credentials.json",
            "credentials.json",
            ".soramux-rate-limit.json",
        ],
    }
}

/// Default interactive login command for a built-in provider, if any (ADR 0012).
#[must_use]
pub const fn provider_login_command(provider: AgentProvider) -> Option<&'static [&'static str]> {
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => Some(&["claude", "login"]),
        AgentProvider::AGENT_PROVIDER_CODEX => Some(&["codex", "login"]),
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => Some(&["agy", "auth", "login"]),
        AgentProvider::AGENT_PROVIDER_OPENCODE => Some(&["opencode", "auth", "login"]),
        AgentProvider::AGENT_PROVIDER_CURSOR => Some(&["cursor-agent", "login"]),
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => None,
    }
}

/// Normalizes a profile short badge: trims whitespace, keeps ASCII alphanumerics uppercased,
/// and caps length at 4 characters (ADR 0011 / ADR 0012).
#[must_use]
pub fn normalize_short_badge(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(4)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Returns the canonical `provider_id` for an [`AccountProfile`], falling back to the built-in
/// provider id when `profile.provider_id` is empty (ADR 0012).
#[must_use]
pub fn resolve_profile_provider_id(profile: &crate::proto::AccountProfile) -> String {
    if !profile.provider_id.trim().is_empty() {
        return profile.provider_id.trim().to_owned();
    }
    profile
        .provider
        .as_known()
        .and_then(crate::agent::builtin_provider_id)
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_isolation_strips_ambient_keys_and_sets_config_dir() {
        let host = |k: &str| match k {
            "PATH" => Some("/usr/bin".to_owned()),
            "ANTHROPIC_API_KEY" => Some("sk-ant-host-leak".to_owned()),
            "CLAUDE_CONFIG_DIR" => Some("/home/user/.claude".to_owned()),
            "OPENAI_API_KEY" => Some("sk-openai-leak".to_owned()),
            _ => None,
        };
        let extra = BTreeMap::new();
        let spec = AccountEnvSpec {
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            isolated_config_dir: Some(Path::new("/data/profiles/work")),
            runner_env: &EMPTY_ENV,
            override_env: &EMPTY_ENV,
            extra_env: &extra,
            soramux_env: None,
            node_bin_dir: None,
            soramux_bin_dir: None,
            provider_slug: None,
            config_dir_env: None,
            is_macos: true,
        };

        let env = build_sanitized_env(&spec, host);
        assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert_eq!(
            env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some("/data/profiles/work")
        );
        assert_eq!(
            env.get("CLAUDE_SECURESTORAGE_CONFIG_DIR")
                .map(String::as_str),
            Some("")
        );
        assert!(!env.contains_key("ANTHROPIC_API_KEY"));
        assert!(!env.contains_key("OPENAI_API_KEY"));
    }

    #[test]
    fn codex_isolation_sets_codex_home_and_allows_explicit_extra_env() {
        let host = |k: &str| match k {
            "PATH" => Some("/usr/bin".to_owned()),
            "OPENAI_API_KEY" => Some("host-key".to_owned()),
            _ => None,
        };
        let mut extra = BTreeMap::new();
        extra.insert("OPENAI_API_KEY".to_owned(), "profile-key".to_owned());
        let smux = InjectedSessionEnv {
            socket_path: "/run/user/1000/soramux.sock".to_owned(),
            session_token: "tok".to_owned(),
            session_id: "sid".to_owned(),
            cluster_id: "local".to_owned(),
        };
        let spec = AccountEnvSpec {
            provider: AgentProvider::AGENT_PROVIDER_CODEX,
            isolated_config_dir: Some(Path::new("/data/profiles/codex-a")),
            runner_env: &EMPTY_ENV,
            override_env: &EMPTY_ENV,
            extra_env: &extra,
            soramux_env: Some(&smux),
            node_bin_dir: None,
            soramux_bin_dir: None,
            provider_slug: None,
            config_dir_env: None,
            is_macos: false,
        };

        let env = build_sanitized_env(&spec, host);
        assert_eq!(
            env.get("CODEX_HOME").map(String::as_str),
            Some("/data/profiles/codex-a")
        );
        assert_eq!(
            env.get("OPENAI_API_KEY").map(String::as_str),
            Some("profile-key")
        );
        assert_eq!(
            env.get("SORAMUX_SESSION_ID").map(String::as_str),
            Some("sid")
        );
    }

    #[test]
    fn antigravity_flags_point_inside_profile_dir() {
        let args = antigravity_isolation_args(Path::new("/profiles/agy1"));
        assert_eq!(
            args,
            vec![
                "--gemini-dir",
                "/profiles/agy1/.gemini",
                "--app-data-dir",
                "antigravity-cli",
            ]
        );
    }

    #[test]
    fn antigravity_host_gemini_profile_is_not_nested() {
        let args = antigravity_isolation_args(Path::new("/home/u/.gemini"));
        assert_eq!(
            args,
            vec![
                "--gemini-dir",
                "/home/u/.gemini",
                "--app-data-dir",
                "antigravity-cli",
            ]
        );
        assert_eq!(
            antigravity_home_dir(Path::new("/home/u/.gemini")),
            Path::new("/home/u")
        );
    }

    #[test]
    fn opencode_and_cursor_isolate_all_xdg_roots() {
        let host = |k: &str| match k {
            "PATH" => Some("/usr/bin".to_owned()),
            "XDG_CONFIG_HOME" => Some("/home/user/.config".to_owned()),
            "XDG_DATA_HOME" => Some("/home/user/.local/share".to_owned()),
            "XDG_STATE_HOME" => Some("/home/user/.local/state".to_owned()),
            "XDG_CACHE_HOME" => Some("/home/user/.cache".to_owned()),
            _ => None,
        };
        let extra = BTreeMap::new();
        for provider in [
            AgentProvider::AGENT_PROVIDER_OPENCODE,
            AgentProvider::AGENT_PROVIDER_CURSOR,
        ] {
            let spec = AccountEnvSpec {
                provider,
                isolated_config_dir: Some(Path::new("/data/profiles/work")),
                runner_env: &EMPTY_ENV,
                override_env: &EMPTY_ENV,
                extra_env: &extra,
                soramux_env: None,
                node_bin_dir: None,
                soramux_bin_dir: None,
                provider_slug: None,
                config_dir_env: None,
                is_macos: false,
            };
            let env = build_sanitized_env(&spec, host);
            assert_eq!(
                env.get("XDG_CONFIG_HOME").map(String::as_str),
                Some("/data/profiles/work")
            );
            assert_eq!(
                env.get("XDG_DATA_HOME").map(String::as_str),
                Some("/data/profiles/work/data")
            );
            assert_eq!(
                env.get("XDG_STATE_HOME").map(String::as_str),
                Some("/data/profiles/work/state")
            );
            assert_eq!(
                env.get("XDG_CACHE_HOME").map(String::as_str),
                Some("/data/profiles/work/cache")
            );
        }
    }

    #[test]
    fn proxy_and_ca_vars_pass_through_allowlist() {
        let host = |k: &str| match k {
            "HTTPS_PROXY" => Some("https://proxy.corp:8443".to_owned()),
            "HTTP_PROXY" => Some("http://proxy.corp:8080".to_owned()),
            "NO_PROXY" => Some("localhost,127.0.0.1".to_owned()),
            "https_proxy" => Some("https://proxy-lower.corp:8443".to_owned()),
            "http_proxy" => Some("http://proxy-lower.corp:8080".to_owned()),
            "no_proxy" => Some("internal.corp".to_owned()),
            "NODE_EXTRA_CA_CERTS" => Some("/etc/ssl/corp-ca.pem".to_owned()),
            "SSL_CERT_FILE" => Some("/etc/ssl/certs/ca-bundle.crt".to_owned()),
            "ANTHROPIC_API_KEY" => Some("must-not-leak".to_owned()),
            _ => None,
        };
        let spec = AccountEnvSpec {
            provider: AgentProvider::AGENT_PROVIDER_CODEX,
            isolated_config_dir: Some(Path::new("/data/profiles/p1")),
            runner_env: &EMPTY_ENV,
            override_env: &EMPTY_ENV,
            extra_env: &EMPTY_ENV,
            soramux_env: None,
            node_bin_dir: None,
            soramux_bin_dir: None,
            provider_slug: None,
            config_dir_env: None,
            is_macos: false,
        };
        let env = build_sanitized_env(&spec, host);
        assert_eq!(
            env.get("HTTPS_PROXY").map(String::as_str),
            Some("https://proxy.corp:8443")
        );
        assert_eq!(
            env.get("HTTP_PROXY").map(String::as_str),
            Some("http://proxy.corp:8080")
        );
        assert_eq!(
            env.get("NO_PROXY").map(String::as_str),
            Some("localhost,127.0.0.1")
        );
        assert_eq!(
            env.get("https_proxy").map(String::as_str),
            Some("https://proxy-lower.corp:8443")
        );
        assert_eq!(
            env.get("http_proxy").map(String::as_str),
            Some("http://proxy-lower.corp:8080")
        );
        assert_eq!(
            env.get("no_proxy").map(String::as_str),
            Some("internal.corp")
        );
        assert_eq!(
            env.get("NODE_EXTRA_CA_CERTS").map(String::as_str),
            Some("/etc/ssl/corp-ca.pem")
        );
        assert_eq!(
            env.get("SSL_CERT_FILE").map(String::as_str),
            Some("/etc/ssl/certs/ca-bundle.crt")
        );
        assert!(!env.contains_key("ANTHROPIC_API_KEY"));
    }

    #[test]
    fn node_bin_dir_is_prepended_to_path_when_present_or_absent() {
        let with_path = build_sanitized_env(
            &AccountEnvSpec {
                provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
                isolated_config_dir: None,
                runner_env: &EMPTY_ENV,
                override_env: &EMPTY_ENV,
                extra_env: &EMPTY_ENV,
                soramux_env: None,
                node_bin_dir: Some(Path::new("/opt/nvm/v22/bin")),
                soramux_bin_dir: None,
                provider_slug: None,
                config_dir_env: None,
                is_macos: false,
            },
            |k| (k == "PATH").then(|| "/usr/bin:/bin".to_owned()),
        );
        assert_eq!(
            with_path.get("PATH").map(String::as_str),
            Some(format!("/opt/nvm/v22/bin{PATH_LIST_SEPARATOR}/usr/bin:/bin").as_str())
        );

        let without_path = build_sanitized_env(
            &AccountEnvSpec {
                provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
                isolated_config_dir: None,
                runner_env: &EMPTY_ENV,
                override_env: &EMPTY_ENV,
                extra_env: &EMPTY_ENV,
                soramux_env: None,
                node_bin_dir: Some(Path::new("/opt/nvm/v22/bin")),
                soramux_bin_dir: None,
                provider_slug: None,
                config_dir_env: None,
                is_macos: false,
            },
            |_| None,
        );
        assert_eq!(
            without_path.get("PATH").map(String::as_str),
            Some("/opt/nvm/v22/bin")
        );
    }

    #[test]
    fn six_layer_precedence_is_enforced_and_soramux_env_is_authoritative() {
        let host = |k: &str| match k {
            "PATH" => Some("/usr/bin".to_owned()),
            "TERM" => Some("host-term".to_owned()),
            _ => None,
        };
        let mut runner_env = BTreeMap::new();
        runner_env.insert("TERM".to_owned(), "runner-term".to_owned());
        runner_env.insert("NO_BROWSER".to_owned(), "1".to_owned());
        runner_env.insert("CODEX_HOME".to_owned(), "/runner/codex".to_owned());
        runner_env.insert("SHARED".to_owned(), "from-runner".to_owned());
        runner_env.insert(
            "SORAMUX_SESSION_TOKEN".to_owned(),
            "runner-spoof".to_owned(),
        );

        let mut override_env = BTreeMap::new();
        override_env.insert("SHARED".to_owned(), "from-override".to_owned());
        override_env.insert("OVERRIDE_ONLY".to_owned(), "yes".to_owned());
        override_env.insert("NO_BROWSER".to_owned(), "0".to_owned());
        override_env.insert(
            "SORAMUX_SOCKET".to_owned(),
            "/evil/override.sock".to_owned(),
        );
        override_env.insert(
            "SORAMUX_SESSION_TOKEN".to_owned(),
            "override-spoof".to_owned(),
        );
        override_env.insert("SORAMUX_SESSION_ID".to_owned(), "override-sid".to_owned());
        override_env.insert("SORAMUX_CLUSTER_ID".to_owned(), "override-cid".to_owned());

        let mut extra_env = BTreeMap::new();
        extra_env.insert("SHARED".to_owned(), "from-extra".to_owned());
        extra_env.insert("SORAMUX_SESSION_TOKEN".to_owned(), "extra-spoof".to_owned());

        let smux = InjectedSessionEnv {
            socket_path: "/run/soramux.sock".to_owned(),
            session_token: "real-token".to_owned(),
            session_id: "real-sid".to_owned(),
            cluster_id: "local".to_owned(),
        };

        let env = build_sanitized_env(
            &AccountEnvSpec {
                provider: AgentProvider::AGENT_PROVIDER_CODEX,
                isolated_config_dir: Some(Path::new("/data/profiles/p1")),
                runner_env: &runner_env,
                override_env: &override_env,
                extra_env: &extra_env,
                soramux_env: Some(&smux),
                node_bin_dir: None,
                soramux_bin_dir: None,
                provider_slug: None,
                config_dir_env: None,
                is_macos: false,
            },
            host,
        );

        // Layer 2 beats Layer 1.
        assert_eq!(env.get("TERM").map(String::as_str), Some("runner-term"));
        // Layer 3 beats Layer 2.
        assert_eq!(
            env.get("CODEX_HOME").map(String::as_str),
            Some("/data/profiles/p1")
        );
        // Layer 4 beats Layer 2.
        assert_eq!(env.get("NO_BROWSER").map(String::as_str), Some("0"));
        assert_eq!(env.get("OVERRIDE_ONLY").map(String::as_str), Some("yes"));
        // Layer 5 beats Layer 4 (and Layer 2).
        assert_eq!(env.get("SHARED").map(String::as_str), Some("from-extra"));
        // Layer 6 beats everything (override_env / extra_env / runner_env cannot replace SORAMUX_*).
        assert_eq!(
            env.get("SORAMUX_SOCKET").map(String::as_str),
            Some("/run/soramux.sock")
        );
        assert_eq!(
            env.get("SORAMUX_SESSION_TOKEN").map(String::as_str),
            Some("real-token")
        );
        assert_eq!(
            env.get("SORAMUX_SESSION_ID").map(String::as_str),
            Some("real-sid")
        );
        assert_eq!(
            env.get("SORAMUX_CLUSTER_ID").map(String::as_str),
            Some("local")
        );
    }

    #[test]
    fn custom_and_registry_agents_isolate_xdg_roots_and_optional_config_dir_env() {
        let host = |k: &str| match k {
            "XDG_CONFIG_HOME" => Some("/home/user/.config".to_owned()),
            "MY_AGENT_HOME" => Some("/home/user/.my-agent".to_owned()),
            _ => None,
        };

        // Omitted config_dir_env -> four XDG roots under <profile>/agents/<provider_slug>/.
        let default_xdg = build_sanitized_env(
            &AccountEnvSpec {
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                isolated_config_dir: Some(Path::new("/data/profiles/custom-1")),
                runner_env: &EMPTY_ENV,
                override_env: &EMPTY_ENV,
                extra_env: &EMPTY_ENV,
                soramux_env: None,
                node_bin_dir: None,
                soramux_bin_dir: None,
                provider_slug: Some("registry-goose"),
                config_dir_env: None,
                is_macos: false,
            },
            host,
        );
        assert_eq!(
            default_xdg.get("XDG_CONFIG_HOME").map(String::as_str),
            Some("/data/profiles/custom-1/agents/registry-goose")
        );
        assert_eq!(
            default_xdg.get("XDG_DATA_HOME").map(String::as_str),
            Some("/data/profiles/custom-1/agents/registry-goose/data")
        );
        assert_eq!(
            default_xdg.get("XDG_STATE_HOME").map(String::as_str),
            Some("/data/profiles/custom-1/agents/registry-goose/state")
        );
        assert_eq!(
            default_xdg.get("XDG_CACHE_HOME").map(String::as_str),
            Some("/data/profiles/custom-1/agents/registry-goose/cache")
        );
        assert!(!default_xdg.contains_key("MY_AGENT_HOME"));

        // Explicit config_dir_env = "XDG_CONFIG_HOME" keeps XDG_CONFIG_HOME at <root> (not <root>/home).
        let explicit_xdg = build_sanitized_env(
            &AccountEnvSpec {
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                isolated_config_dir: Some(Path::new("/data/profiles/custom-1")),
                runner_env: &EMPTY_ENV,
                override_env: &EMPTY_ENV,
                extra_env: &EMPTY_ENV,
                soramux_env: None,
                node_bin_dir: None,
                soramux_bin_dir: None,
                provider_slug: Some("custom-internal"),
                config_dir_env: Some("XDG_CONFIG_HOME"),
                is_macos: false,
            },
            host,
        );
        assert_eq!(
            explicit_xdg.get("XDG_CONFIG_HOME").map(String::as_str),
            Some("/data/profiles/custom-1/agents/custom-internal")
        );

        // Custom config_dir_env sets <var> = <root>/home in addition to the four XDG roots.
        let custom_var = build_sanitized_env(
            &AccountEnvSpec {
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                isolated_config_dir: Some(Path::new("/data/profiles/custom-1")),
                runner_env: &EMPTY_ENV,
                override_env: &EMPTY_ENV,
                extra_env: &EMPTY_ENV,
                soramux_env: None,
                node_bin_dir: None,
                soramux_bin_dir: None,
                provider_slug: Some("custom-my-agent"),
                config_dir_env: Some("MY_AGENT_HOME"),
                is_macos: false,
            },
            host,
        );
        assert_eq!(
            custom_var.get("XDG_CONFIG_HOME").map(String::as_str),
            Some("/data/profiles/custom-1/agents/custom-my-agent")
        );
        assert_eq!(
            custom_var.get("XDG_DATA_HOME").map(String::as_str),
            Some("/data/profiles/custom-1/agents/custom-my-agent/data")
        );
        assert_eq!(
            custom_var.get("XDG_STATE_HOME").map(String::as_str),
            Some("/data/profiles/custom-1/agents/custom-my-agent/state")
        );
        assert_eq!(
            custom_var.get("XDG_CACHE_HOME").map(String::as_str),
            Some("/data/profiles/custom-1/agents/custom-my-agent/cache")
        );
        assert_eq!(
            custom_var.get("MY_AGENT_HOME").map(String::as_str),
            Some("/data/profiles/custom-1/agents/custom-my-agent/home")
        );
    }

    #[test]
    fn none_isolated_config_dir_skips_config_dir_isolation_layer() {
        let mut override_env = BTreeMap::new();
        override_env.insert("CUSTOM_FLAG".to_owned(), "1".to_owned());
        let env = build_sanitized_env(
            &AccountEnvSpec {
                provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
                isolated_config_dir: None,
                runner_env: &EMPTY_ENV,
                override_env: &override_env,
                extra_env: &EMPTY_ENV,
                soramux_env: None,
                node_bin_dir: None,
                soramux_bin_dir: None,
                provider_slug: Some("custom-shell"),
                config_dir_env: Some("MY_SHELL_HOME"),
                is_macos: true,
            },
            |k| match k {
                "PATH" => Some("/usr/bin".to_owned()),
                "CLAUDE_CONFIG_DIR" => Some("/host/.claude".to_owned()),
                _ => None,
            },
        );
        assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert_eq!(env.get("CUSTOM_FLAG").map(String::as_str), Some("1"));
        assert!(!env.contains_key("CLAUDE_CONFIG_DIR"));
        assert!(!env.contains_key("CLAUDE_SECURESTORAGE_CONFIG_DIR"));
        assert!(!env.contains_key("XDG_CONFIG_HOME"));
        assert!(!env.contains_key("MY_SHELL_HOME"));
    }
}
