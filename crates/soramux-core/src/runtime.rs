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

/// Inputs for computing a sanitized, account-isolated agent environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountEnvSpec<'a> {
    /// Agent provider being launched.
    pub provider: AgentProvider,
    /// Isolated per-profile configuration directory.
    pub isolated_config_dir: &'a Path,
    /// Explicit per-profile environment overrides.
    pub extra_env: &'a BTreeMap<String, String>,
    /// Optional soramux IPC coordination environment.
    pub soramux_env: Option<&'a InjectedSessionEnv>,
    /// Whether the target host OS is macOS (applies `CLAUDE_SECURESTORAGE_CONFIG_DIR=""`).
    pub is_macos: bool,
}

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
];

/// Computes a deterministic, sanitized environment for an agent process (docs/SPEC.md §6.4).
///
/// Ambient host provider credentials (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `CLAUDE_CONFIG_DIR`,
/// `CODEX_HOME`, `XDG_CONFIG_HOME`, etc.) are never inherited unless explicitly present in
/// `spec.extra_env`.
#[must_use]
pub fn build_sanitized_env(
    spec: &AccountEnvSpec<'_>,
    host_env: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();

    for &key in BASE_ENV_ALLOWLIST {
        if let Some(val) = host_env(key) {
            env.insert(key.to_owned(), val);
        }
    }

    let config_dir = spec.isolated_config_dir.to_string_lossy().into_owned();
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
            env.insert("XDG_CONFIG_HOME".to_owned(), config_dir.clone());
            env.insert(
                "XDG_DATA_HOME".to_owned(),
                spec.isolated_config_dir
                    .join("data")
                    .to_string_lossy()
                    .into_owned(),
            );
            env.insert(
                "XDG_STATE_HOME".to_owned(),
                spec.isolated_config_dir
                    .join("state")
                    .to_string_lossy()
                    .into_owned(),
            );
            env.insert(
                "XDG_CACHE_HOME".to_owned(),
                spec.isolated_config_dir
                    .join("cache")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY
        | AgentProvider::AGENT_PROVIDER_CUSTOM
        | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => {}
    }

    // Apply explicit profile overrides last (before soramux IPC vars).
    for (k, v) in spec.extra_env {
        env.insert(k.clone(), v.clone());
    }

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

/// Returns the per-profile CLI flags required to isolate Google Antigravity (`agy`)
/// (docs/SPEC.md §6.4: `--gemini-dir` and `--app-data-dir`).
#[must_use]
pub fn antigravity_isolation_args(isolated_config_dir: &Path) -> Vec<String> {
    vec![
        "--gemini-dir".to_owned(),
        isolated_config_dir
            .join(".gemini")
            .to_string_lossy()
            .into_owned(),
        "--app-data-dir".to_owned(),
        isolated_config_dir
            .join("antigravity-cli")
            .to_string_lossy()
            .into_owned(),
    ]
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
            isolated_config_dir: Path::new("/data/profiles/work"),
            extra_env: &extra,
            soramux_env: None,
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
            isolated_config_dir: Path::new("/data/profiles/codex-a"),
            extra_env: &extra,
            soramux_env: Some(&smux),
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
                "/profiles/agy1/antigravity-cli",
            ]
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
                isolated_config_dir: Path::new("/data/profiles/work"),
                extra_env: &extra,
                soramux_env: None,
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
}
