//! Live provider-instance account and binary status probing (ADR 0012 §5).
//!
//! Probes authentication artifacts and identities without ever returning, logging, or embedding
//! raw tokens. Binary versions are read through a bounded helper process
//! ([`HostDriver::run_helper_bounded`]) and a missing/timed-out binary never fails the whole probe.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use serde_json::Value;
use soramux_core::agent::{
    AgentCatalog, DEFAULT_AGENTS, builtin_provider_from_id, builtin_provider_id,
};
use soramux_core::proto::{
    AccountAuthState, AccountProfile, AccountStatus, AgentProvider, AgentTransport,
};
use soramux_core::runtime::{
    RuntimeDriver as _, antigravity_home_dir, antigravity_isolation_args,
    default_provider_home_rel_path, resolve_profile_provider_id,
};

use crate::RuntimeError;
use crate::acp::AcpSessionHandle;
use crate::host::{HostDriver, HostProcess, read_capped};
use crate::resolver::{ResolverEnv, resolve_cli_binary};

/// Deadline for the `--version` helper command (ADR 0012 §5).
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Deadline for CLI-based auth probes (`agy usage` performs a network round trip).
const AUTH_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Output cap for the `--version` helper command (ADR 0012 §5).
const VERSION_PROBE_OUTPUT_CAP: usize = 64 * 1024;

const CODEX_PLAN_CLAIM: &str = "https://api.openai.com/auth.chatgpt_plan_type";
const CODEX_AUTH_CLAIM: &str = "https://api.openai.com/auth";

const CODEX_API_KEY_ENV: &[&str] = &["OPENAI_API_KEY", "CODEX_API_KEY"];
const CLAUDE_API_KEY_ENV: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];
const ANTIGRAVITY_API_KEY_ENV: &[&str] = &["GEMINI_API_KEY", "GOOGLE_API_KEY"];
const OPENCODE_API_KEY_ENV: &[&str] = &["OPENCODE_API_KEY"];
const CURSOR_API_KEY_ENV: &[&str] = &["CURSOR_API_KEY"];

/// A locally detected built-in provider that can be imported as a profile (ADR 0012 §6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredLocalProvider {
    /// Wire provider enum.
    pub provider: AgentProvider,
    /// Canonical `provider_id` (`claude_code`, `codex`, ...).
    pub provider_id: String,
    /// Friendly display name for a newly created profile.
    pub display_name: String,
    /// Detected host provider home directory, when it exists on disk.
    pub provider_home_dir: Option<PathBuf>,
    /// Whether the provider CLI was found on `PATH`.
    pub binary_found: bool,
}

/// Probes authentication identity, subscription tier, and binary version for one profile.
///
/// Disabled profiles return [`AccountAuthState::ACCOUNT_AUTH_STATE_DISABLED`] immediately without
/// spawning subprocesses. Unreadable or malformed auth artifacts degrade to
/// `authenticated`/`unauthenticated` without identity or tier instead of failing the probe.
pub async fn probe_account_status(profile: &AccountProfile, now_unix_ms: i64) -> AccountStatus {
    if !profile.enabled {
        return AccountStatus {
            profile_id: profile.profile_id.clone(),
            auth_state: AccountAuthState::ACCOUNT_AUTH_STATE_DISABLED.into(),
            last_checked_unix_ms: now_unix_ms,
            ..AccountStatus::default()
        };
    }

    let provider = resolve_profile_provider(profile);
    let auth = probe_auth(provider, profile).await;
    let binary_version = probe_binary_version(profile, provider).await;

    AccountStatus {
        profile_id: profile.profile_id.clone(),
        auth_state: auth.auth_state.into(),
        identity_label: auth.identity_label,
        subscription_tier: auth.subscription_tier,
        auth_source: auth.auth_source,
        binary_version,
        last_checked_unix_ms: now_unix_ms,
        ..AccountStatus::default()
    }
}

/// Scans the five built-in providers for a CLI binary on `PATH` or an existing default host
/// config directory (ADR 0012 §6).
#[must_use]
pub fn discover_local_providers() -> Vec<DiscoveredLocalProvider> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = host_home();
    discover_local_providers_in(&path, home.as_deref())
}

fn discover_local_providers_in(path: &OsStr, home: Option<&OsStr>) -> Vec<DiscoveredLocalProvider> {
    let env = ResolverEnv::with_path(
        path.to_os_string(),
        std::env::var_os("PATHEXT"),
        PathBuf::new(),
    );
    let catalog = AgentCatalog::builtin_default();
    let mut discovered = Vec::new();

    for spec in DEFAULT_AGENTS {
        let Some(provider_id) = builtin_provider_id(spec.provider) else {
            continue;
        };
        let Some(entry) = catalog.get(provider_id) else {
            continue;
        };
        let binary_found = resolve_cli_binary(entry, &catalog.acp, &env).is_some();
        let provider_home_dir = default_provider_home_rel_path(spec.provider)
            .and_then(|rel| home.map(|home| PathBuf::from(home).join(rel)))
            .filter(|dir| dir.is_dir());

        if binary_found || provider_home_dir.is_some() {
            discovered.push(DiscoveredLocalProvider {
                provider: spec.provider,
                provider_id: provider_id.to_owned(),
                display_name: friendly_provider_name(spec.provider).to_owned(),
                provider_home_dir,
                binary_found,
            });
        }
    }

    discovered
}

fn friendly_provider_name(provider: AgentProvider) -> &'static str {
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => "Claude",
        AgentProvider::AGENT_PROVIDER_CODEX => "Codex",
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => "Antigravity",
        AgentProvider::AGENT_PROVIDER_OPENCODE => "OpenCode",
        AgentProvider::AGENT_PROVIDER_CURSOR => "Cursor",
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => "Agent",
    }
}

fn host_home() -> Option<std::ffi::OsString> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
}

/// Resolves the effective provider from the enum, falling back to the canonical `provider_id`.
fn resolve_profile_provider(profile: &AccountProfile) -> AgentProvider {
    if let Some(provider) = profile
        .provider
        .as_known()
        .filter(|p| *p != AgentProvider::AGENT_PROVIDER_UNSPECIFIED)
    {
        return provider;
    }
    let provider_id = resolve_profile_provider_id(profile);
    builtin_provider_from_id(&provider_id).unwrap_or(AgentProvider::AGENT_PROVIDER_CUSTOM)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuthInfo {
    auth_state: AccountAuthState,
    identity_label: String,
    subscription_tier: String,
    auth_source: String,
}

impl AuthInfo {
    fn authenticated(identity_label: String, subscription_tier: String, auth_source: &str) -> Self {
        Self {
            auth_state: AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED,
            identity_label,
            subscription_tier,
            auth_source: auth_source.to_owned(),
        }
    }

    fn api_key() -> Self {
        Self::authenticated(String::new(), "API Key".to_owned(), "api_key")
    }

    fn unauthenticated() -> Self {
        Self {
            auth_state: AccountAuthState::ACCOUNT_AUTH_STATE_UNAUTHENTICATED,
            identity_label: String::new(),
            subscription_tier: String::new(),
            auth_source: "none".to_owned(),
        }
    }
}

async fn probe_auth(provider: AgentProvider, profile: &AccountProfile) -> AuthInfo {
    match provider {
        AgentProvider::AGENT_PROVIDER_CODEX => probe_codex_auth(profile).await,
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => probe_claude_auth(profile).await,
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => probe_antigravity_auth(profile).await,
        AgentProvider::AGENT_PROVIDER_OPENCODE => {
            probe_generic_auth(profile, "auth.json", OPENCODE_API_KEY_ENV).await
        }
        AgentProvider::AGENT_PROVIDER_CURSOR => {
            probe_generic_auth(profile, "auth.json", CURSOR_API_KEY_ENV).await
        }
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => {
            probe_custom_auth(profile).await
        }
    }
}

async fn probe_codex_auth(profile: &AccountProfile) -> AuthInfo {
    if let Some(dir) = profile_dir(profile) {
        let auth_path = dir.join("auth.json");
        let auth_exists = file_exists(&auth_path).await;
        let auth_json = read_json(&auth_path).await;

        if let Some(claims) = auth_json.as_ref().and_then(codex_jwt_claims) {
            let identity = claims
                .get("email")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|email| !email.is_empty())
                .unwrap_or_default()
                .to_owned();
            let plan = codex_plan_type(&claims).map_or_else(String::new, format_chatgpt_plan);
            return AuthInfo::authenticated(identity, plan, "oauth");
        }

        if auth_json.as_ref().is_some_and(codex_json_has_api_key) {
            return AuthInfo::api_key();
        }

        if auth_exists {
            return AuthInfo::authenticated(String::new(), String::new(), "oauth");
        }
    }

    if find_env(profile.extra_env.iter(), CODEX_API_KEY_ENV).is_some() {
        return AuthInfo::api_key();
    }

    AuthInfo::unauthenticated()
}

fn codex_jwt_claims(auth_json: &Value) -> Option<Value> {
    let token = auth_json
        .pointer("/tokens/id_token")
        .and_then(Value::as_str)
        .or_else(|| auth_json.get("id_token").and_then(Value::as_str))?;
    jwt_payload_claims(token)
}

fn codex_json_has_api_key(auth_json: &Value) -> bool {
    auth_json
        .get("OPENAI_API_KEY")
        .and_then(Value::as_str)
        .is_some_and(|key| !key.trim().is_empty())
}

fn codex_plan_type(claims: &Value) -> Option<&str> {
    claims
        .get(CODEX_PLAN_CLAIM)
        .and_then(Value::as_str)
        .or_else(|| {
            claims
                .get(CODEX_AUTH_CLAIM)
                .and_then(|auth| auth.get("chatgpt_plan_type"))
                .and_then(Value::as_str)
        })
        .or_else(|| claims.get("chatgpt_plan_type").and_then(Value::as_str))
        .map(str::trim)
        .filter(|plan| !plan.is_empty())
}

fn format_chatgpt_plan(raw: &str) -> String {
    let normalized = raw
        .trim()
        .replace(['_', '-'], " ")
        .trim_start_matches("chatgpt")
        .trim()
        .to_owned();
    let title = title_case_words(&normalized);
    if title.is_empty() {
        return String::new();
    }
    format!("ChatGPT {title} Subscription")
}

async fn probe_claude_auth(profile: &AccountProfile) -> AuthInfo {
    let Some(dir) = profile_dir(profile) else {
        return if find_env(profile.extra_env.iter(), CLAUDE_API_KEY_ENV).is_some() {
            AuthInfo::api_key()
        } else {
            AuthInfo::unauthenticated()
        };
    };
    let credentials_path = dir.join(".credentials.json");
    let claude_json_path = dir.join(".claude.json");
    let credentials_exists = file_exists(&credentials_path).await;
    let claude_json_exists = file_exists(&claude_json_path).await;
    let credentials = read_json(&credentials_path).await;
    let claude_json = read_json(&claude_json_path).await;

    if credentials_exists || claude_json_exists {
        let identity = claude_json
            .as_ref()
            .and_then(|json| {
                json.pointer("/oauthAccount/emailAddress")
                    .or_else(|| json.pointer("/oauthAccount/email"))
            })
            .or_else(|| {
                credentials.as_ref().and_then(|json| {
                    json.pointer("/oauthAccount/emailAddress")
                        .or_else(|| json.pointer("/oauthAccount/email"))
                })
            })
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|email| !email.is_empty())
            .unwrap_or_default()
            .to_owned();
        let tier = credentials
            .as_ref()
            .and_then(|json| {
                json.pointer("/claudeAiOauth/subscriptionType")
                    .or_else(|| json.pointer("/claudeAiOauth/rateLimitTier"))
            })
            .or_else(|| {
                claude_json.as_ref().and_then(|json| {
                    json.pointer("/claudeAiOauth/subscriptionType")
                        .or_else(|| json.pointer("/claudeAiOauth/rateLimitTier"))
                })
            })
            .and_then(Value::as_str)
            .map_or_else(String::new, format_claude_subscription);
        return AuthInfo::authenticated(identity, tier, "oauth");
    }

    if find_env(profile.extra_env.iter(), CLAUDE_API_KEY_ENV).is_some() {
        return AuthInfo::api_key();
    }

    AuthInfo::unauthenticated()
}

fn format_claude_subscription(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return String::new();
    }
    let tier = if lower.contains("max") {
        "Max".to_owned()
    } else if lower.contains("pro") {
        "Pro".to_owned()
    } else if lower.contains("free") {
        "Free".to_owned()
    } else if lower.contains("team") {
        "Team".to_owned()
    } else if lower.contains("enterprise") {
        "Enterprise".to_owned()
    } else {
        title_case_words(&lower.replace(['_', '-'], " "))
    };
    format!("Claude {tier} Subscription")
}

/// Antigravity keeps its login in the OS keyring, so no file under the profile directory is
/// authoritative. Ask the CLI (`agy usage --json`) and only fall back to the on-disk heuristics
/// when the CLI cannot give a definite answer (missing binary, timeout, unexpected output).
async fn probe_antigravity_auth(profile: &AccountProfile) -> AuthInfo {
    let files = probe_antigravity_auth_files(profile).await;
    match probe_antigravity_cli_auth(profile).await {
        Some(cli) if cli.logged_in => {
            let identity = if cli.email.is_empty() {
                files.identity_label
            } else {
                cli.email
            };
            let tier = probe_antigravity_tier(profile)
                .await
                .unwrap_or_else(|| "Google account".to_owned());
            AuthInfo::authenticated(identity, tier, "cli")
        }
        Some(_) if files.auth_source == "api_key" => files,
        Some(_) => AuthInfo::unauthenticated(),
        None => files,
    }
}

/// Runs `<program> <args>` as a bounded auth probe with a minimal environment.
///
/// `home` becomes `HOME` (falling back to the host home) and `extra_env` is added on top. Returns
/// `None` when the binary is missing, times out, or cannot be spawned.
async fn run_auth_cli(
    profile: &AccountProfile,
    default_program: &str,
    cli_args: &[&str],
    home: Option<PathBuf>,
    extra_env: &[(&str, String)],
) -> Option<(String, String)> {
    let program = profile.executable_path.trim();
    let program = if program.is_empty() {
        default_program
    } else {
        program
    };
    if program.contains('\0') {
        return None;
    }
    let mut env = BTreeMap::new();
    if let Some(path) = std::env::var("PATH").ok().filter(|path| !path.is_empty()) {
        env.insert("PATH".to_owned(), path);
    }
    if let Some(home) = home.or_else(|| host_home().map(PathBuf::from)) {
        env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
    }
    for (key, value) in extra_env {
        env.insert((*key).to_owned(), value.clone());
    }
    let configured_dir = Path::new(profile.isolated_config_dir.trim());
    let cwd = if configured_dir.is_dir() {
        configured_dir.to_path_buf()
    } else {
        std::env::temp_dir()
    };
    let mut command = vec![program.to_owned()];
    command.extend(cli_args.iter().map(|arg| (*arg).to_owned()));
    let spec = soramux_core::runtime::SpawnSpec {
        argv: command,
        cwd,
        env,
        transport: AgentTransport::AGENT_TRANSPORT_ACP,
        pty_size: (80, 24),
    };
    let output = HostDriver::new()
        .run_helper_bounded(spec, AUTH_PROBE_TIMEOUT, VERSION_PROBE_OUTPUT_CAP)
        .await
        .ok()?;
    Some((
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

/// Login state reported by `agy usage --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityCliAuth {
    /// `true` when the CLI is logged in.
    pub logged_in: bool,
    /// Account email, parsed from the CLI's own startup log (empty when not reported).
    pub email: String,
}

/// Runs `agy usage --json` and classifies the result; `None` when inconclusive.
///
/// agy exposes the account email nowhere but its startup log (`OAuth: authenticated
/// successfully as <email>`), so the probe points `--log-file` at a private temp file, reads that
/// line, and removes the file again.
pub async fn probe_antigravity_cli_auth(profile: &AccountProfile) -> Option<AntigravityCliAuth> {
    let dir = profile.isolated_config_dir.trim();
    let home = (!dir.is_empty()).then(|| antigravity_home_dir(Path::new(dir)));
    let log_path =
        std::env::temp_dir().join(format!("soramux-agy-auth-{}.log", uuid::Uuid::now_v7()));
    let log_arg = log_path.to_string_lossy().into_owned();
    let output = run_auth_cli(
        profile,
        "agy",
        &["--log-file", &log_arg, "usage", "--json"],
        home,
        &[],
    )
    .await;
    let log = tokio::fs::read_to_string(&log_path)
        .await
        .unwrap_or_default();
    // Best effort: a leftover temp log is harmless, so a failed removal is not an error.
    drop(tokio::fs::remove_file(&log_path).await);
    let (stdout, stderr) = output?;
    let logged_in = classify_antigravity_usage(&stdout, &stderr)?;
    Some(AntigravityCliAuth {
        logged_in,
        email: if logged_in {
            parse_antigravity_log_email(&log)
        } else {
            String::new()
        },
    })
}

/// Runs `agy usage --json` and returns its raw stdout (the per-group quota buckets), or `None`
/// when the CLI is missing, fails, or prints nothing.
pub async fn probe_antigravity_usage_json(profile: &AccountProfile) -> Option<String> {
    let dir = profile.isolated_config_dir.trim();
    let home = (!dir.is_empty()).then(|| antigravity_home_dir(Path::new(dir)));
    let (stdout, _stderr) = run_auth_cli(profile, "agy", &["usage", "--json"], home, &[]).await?;
    (!stdout.trim().is_empty()).then_some(stdout)
}

/// Deadline for the ACP handshake used to read the Antigravity subscription tier.
const TIER_PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// Reads the Antigravity subscription name (for example `Google AI Pro`) from the `_meta` of an
/// `agy acp` `session/new` response, driven through the ACP SDK (never hand-rolled JSON-RPC).
///
/// Returns `None` when the CLI is missing, not logged in, times out, or reports no tier.
pub async fn probe_antigravity_tier(profile: &AccountProfile) -> Option<String> {
    let program = profile.executable_path.trim();
    let program = if program.is_empty() { "agy" } else { program };
    if program.contains('\0') {
        return None;
    }
    let dir = profile.isolated_config_dir.trim();
    let mut env = BTreeMap::new();
    if let Some(path) = std::env::var("PATH").ok().filter(|path| !path.is_empty()) {
        env.insert("PATH".to_owned(), path);
    }
    let home = if dir.is_empty() {
        host_home().map(PathBuf::from)
    } else {
        Some(antigravity_home_dir(Path::new(dir)))
    };
    if let Some(home) = home {
        env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
    }
    let mut argv = vec![program.to_owned(), "acp".to_owned()];
    if !dir.is_empty() {
        argv.extend(antigravity_isolation_args(Path::new(dir)));
    }

    let scratch = std::env::temp_dir().join(format!("soramux-agy-tier-{}", uuid::Uuid::now_v7()));
    tokio::fs::create_dir(&scratch).await.ok()?;
    let spec = soramux_core::runtime::SpawnSpec {
        argv,
        cwd: scratch.clone(),
        env,
        transport: AgentTransport::AGENT_TRANSPORT_ACP,
        pty_size: (80, 24),
    };
    let driver = HostDriver::new();
    let tier = match driver.spawn_agent(spec).await {
        Ok(HostProcess::Acp(mut piped)) => {
            let tier = match (piped.stdin.take(), piped.stdout.take()) {
                (Some(stdin), Some(stdout)) => {
                    // Drain stderr so the child can never block on a full pipe.
                    let drain = tokio::spawn(read_capped(piped.stderr.take(), 64 * 1024));
                    let report = tokio::time::timeout(
                        TIER_PROBE_TIMEOUT,
                        AcpSessionHandle::probe(stdin, stdout, scratch.clone()),
                    )
                    .await;
                    drain.abort();
                    report
                        .ok()
                        .and_then(Result::ok)
                        .and_then(|report| report.init_info)
                        .and_then(|info| info.session_meta_json)
                        .and_then(|meta| parse_antigravity_tier(&meta))
                }
                _ => None,
            };
            if let Err(error) = driver.teardown(HostProcess::Acp(piped)).await {
                tracing::debug!(%error, "antigravity tier probe teardown failed");
            }
            tier
        }
        Ok(other) => {
            drop(driver.teardown(other).await);
            None
        }
        Err(_) => None,
    };
    drop(tokio::fs::remove_dir_all(&scratch).await);
    tier
}

/// Extracts `antigravity.tier.name` from a `session/new` `_meta` object.
fn parse_antigravity_tier(meta_json: &str) -> Option<String> {
    serde_json::from_str::<Value>(meta_json)
        .ok()?
        .pointer("/antigravity/tier/name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

/// Extracts the email from `OAuth: authenticated successfully as <email>` in an agy log.
fn parse_antigravity_log_email(log: &str) -> String {
    const MARKER: &str = "authenticated successfully as ";
    log.lines()
        .filter_map(|line| line.split_once(MARKER))
        .map(|(_, rest)| rest.trim())
        .find(|email| email.contains('@') && !email.contains(char::is_whitespace))
        .unwrap_or_default()
        .to_owned()
}

/// Login state reported by `claude auth status --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeCliAuth {
    /// Whether the CLI reports an active login.
    pub logged_in: bool,
    /// Account email (empty when not reported).
    pub email: String,
    /// Raw subscription type such as `pro` or `max` (empty when not reported).
    pub subscription_type: String,
}

/// Runs `claude auth status --json`; `None` when the CLI is missing or prints no status JSON.
pub async fn probe_claude_cli_auth(profile: &AccountProfile) -> Option<ClaudeCliAuth> {
    let dir = profile.isolated_config_dir.trim();
    // The host's default `~/.claude` must be addressed by *not* setting `CLAUDE_CONFIG_DIR`:
    // with it set, claude reads `<dir>/.claude.json` instead of `~/.claude.json` and loses the
    // account email.
    let is_host_default =
        host_home().is_some_and(|home| Path::new(&home).join(".claude") == Path::new(dir));
    let extra = if dir.is_empty() || is_host_default {
        Vec::new()
    } else {
        vec![("CLAUDE_CONFIG_DIR", dir.to_owned())]
    };
    let (stdout, _stderr) = run_auth_cli(
        profile,
        "claude",
        &["auth", "status", "--json"],
        None,
        &extra,
    )
    .await?;
    parse_claude_auth_status(&stdout)
}

fn parse_claude_auth_status(stdout: &str) -> Option<ClaudeCliAuth> {
    let json: Value = serde_json::from_str(stdout.trim()).ok()?;
    let text = |key: &str| {
        json.get(key)
            .and_then(Value::as_str)
            .map_or_default(str::trim)
            .to_owned()
    };
    Some(ClaudeCliAuth {
        logged_in: json.get("loggedIn").and_then(Value::as_bool)?,
        email: text("email"),
        subscription_type: text("subscriptionType"),
    })
}

/// Interprets `agy usage --json` output without depending on the quota payload shape.
fn classify_antigravity_usage(stdout: &str, stderr: &str) -> Option<bool> {
    let status = serde_json::from_str::<Value>(stdout.trim())
        .ok()
        .and_then(|json| {
            json.get("status")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    if status.as_deref() == Some("SUCCESS") {
        return Some(true);
    }
    let text = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    (text.contains("not logged in") || text.contains("not signed in")).then_some(false)
}

async fn probe_antigravity_auth_files(profile: &AccountProfile) -> AuthInfo {
    if let Some(dir) = profile_dir(profile) {
        let gemini_dir = if dir.file_name() == Some(OsStr::new(".gemini")) {
            dir.clone()
        } else {
            dir.join(".gemini")
        };
        let accounts_path = gemini_dir.join("google_accounts.json");
        let oauth_path = gemini_dir.join("oauth_creds.json");
        let accounts = read_json(&accounts_path).await;
        let accounts_exists = file_exists(&accounts_path).await;
        let oauth_exists = file_exists(&oauth_path).await;
        let cli_exists = file_exists(&dir.join("antigravity-cli")).await;

        if accounts_exists || oauth_exists || cli_exists {
            let identity = accounts
                .as_ref()
                .and_then(|json| {
                    json.get("active")
                        .or_else(|| json.get("activeAccount"))
                        .or_else(|| json.get("account"))
                })
                .and_then(|active| {
                    active
                        .as_str()
                        .or_else(|| active.get("email").and_then(Value::as_str))
                })
                .map(str::trim)
                .filter(|email| !email.is_empty())
                .unwrap_or_default()
                .to_owned();
            let source = if oauth_exists || accounts_exists {
                "oauth"
            } else {
                "cli_auth"
            };
            return AuthInfo::authenticated(identity, "Google account".to_owned(), source);
        }
    }

    if find_env(profile.extra_env.iter(), ANTIGRAVITY_API_KEY_ENV).is_some() {
        return AuthInfo::api_key();
    }

    AuthInfo::unauthenticated()
}

async fn probe_generic_auth(
    profile: &AccountProfile,
    auth_file: &str,
    api_key_env: &[&str],
) -> AuthInfo {
    if let Some(dir) = profile_dir(profile)
        && file_exists(&dir.join(auth_file)).await
    {
        return AuthInfo::authenticated(String::new(), String::new(), "oauth");
    }
    if find_env(profile.extra_env.iter(), api_key_env).is_some() {
        return AuthInfo::api_key();
    }
    AuthInfo::unauthenticated()
}

async fn probe_custom_auth(profile: &AccountProfile) -> AuthInfo {
    if let Some(dir) = profile_dir(profile) {
        for name in ["auth.json", ".credentials.json", "credentials.json"] {
            if file_exists(&dir.join(name)).await {
                return AuthInfo::authenticated(String::new(), String::new(), "oauth");
            }
        }
    }
    if profile.extra_env.iter().any(|(key, value)| {
        !value.trim().is_empty() && (key.ends_with("_API_KEY") || key.ends_with("_AUTH_TOKEN"))
    }) {
        return AuthInfo::api_key();
    }
    AuthInfo::unauthenticated()
}

async fn file_exists(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    tokio::fs::metadata(path).await.is_ok()
}

/// Returns the trimmed isolated config directory, or `None` when unset (never the cwd).
fn profile_dir(profile: &AccountProfile) -> Option<PathBuf> {
    let trimmed = profile.isolated_config_dir.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

async fn read_json(path: &Path) -> Option<Value> {
    if path.as_os_str().is_empty() {
        return None;
    }
    let bytes = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Returns the first non-empty value among `keys` in the profile's `extra_env`.
fn find_env<'a>(
    extra_env: impl Iterator<Item = (&'a String, &'a String)>,
    keys: &[&str],
) -> Option<&'a str> {
    extra_env
        .filter(|(_, value)| !value.trim().is_empty())
        .find(|(key, _)| keys.contains(&key.as_str()))
        .map(|(_, value)| value.as_str())
}

/// Decodes a JWT payload segment without verifying its signature (non-secret claim read only).
fn jwt_payload_claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload))
        .ok()?;
    serde_json::from_slice(&decoded).ok()
}

fn title_case_words(raw: &str) -> String {
    raw.split_whitespace()
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_ascii_uppercase().to_string() + &chars.as_str().to_ascii_lowercase()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Probes `<executable or default binary> --version` with a bounded deadline and output cap.
///
/// Returns a normalized version (leading `v` stripped) or an empty string when the binary is
/// missing, times out, or prints nothing version-like.
async fn probe_binary_version(profile: &AccountProfile, provider: AgentProvider) -> String {
    let program = profile.executable_path.trim();
    let program = if program.is_empty() {
        default_binary_name(provider)
    } else {
        program
    };
    if program.is_empty() || program.contains('\0') {
        return String::new();
    }

    let mut env = BTreeMap::new();
    if let Some(path) = std::env::var("PATH").ok().filter(|path| !path.is_empty()) {
        env.insert("PATH".to_owned(), path);
    }
    if let Some(home) = host_home() {
        env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
    }

    let configured_dir = Path::new(profile.isolated_config_dir.trim());
    let cwd = if configured_dir.is_dir() {
        configured_dir.to_path_buf()
    } else {
        std::env::temp_dir()
    };

    let spec = soramux_core::runtime::SpawnSpec {
        argv: vec![program.to_owned(), "--version".to_owned()],
        cwd,
        env,
        transport: AgentTransport::AGENT_TRANSPORT_ACP,
        pty_size: (80, 24),
    };
    match HostDriver::new()
        .run_helper_bounded(spec, VERSION_PROBE_TIMEOUT, VERSION_PROBE_OUTPUT_CAP)
        .await
    {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            extract_version_token(&stdout)
                .or_else(|| extract_version_token(&String::from_utf8_lossy(&output.stderr)))
                .unwrap_or_default()
        }
        Err(RuntimeError::Timeout(_) | RuntimeError::NotFound(_) | RuntimeError::Io { .. }) => {
            String::new()
        }
        Err(_) => String::new(),
    }
}

fn default_binary_name(provider: AgentProvider) -> &'static str {
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => "claude",
        AgentProvider::AGENT_PROVIDER_CODEX => "codex",
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => "agy",
        AgentProvider::AGENT_PROVIDER_OPENCODE => "opencode",
        AgentProvider::AGENT_PROVIDER_CURSOR => "cursor-agent",
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => "",
    }
}

/// Extracts the first `major.minor.patch` token from `text`, stripping a leading `v`.
fn extract_version_token(text: &str) -> Option<String> {
    for raw_token in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':' | '=' | '\'' | '"' | '/' | '\\'
            )
    }) {
        if let Some(version) = semver_prefix(raw_token)
            && is_semver_like(version)
        {
            return Some(version.to_owned());
        }
    }
    None
}

/// Strips an optional leading `v` and keeps the leading `digits.digits.digits` prefix.
fn semver_prefix(token: &str) -> Option<&str> {
    let token = token.trim_start_matches(['v', 'V']);
    let end = token
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(token.len());
    let candidate = token.get(..end)?;
    (!candidate.is_empty()).then_some(candidate)
}

fn is_semver_like(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() >= 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use soramux_core::proto::AccountAuthState;

    fn profile(provider: AgentProvider, dir: &Path) -> AccountProfile {
        AccountProfile {
            profile_id: "profile-1".to_owned(),
            provider: provider.into(),
            provider_id: builtin_provider_id(provider).unwrap_or_default().to_owned(),
            isolated_config_dir: dir.to_string_lossy().into_owned(),
            enabled: true,
            ..AccountProfile::default()
        }
    }

    fn jwt(claims: &Value) -> String {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"alg":"none","typ":"JWT"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        format!("{header}.{payload}.signature")
    }

    #[tokio::test]
    async fn codex_config_toml_alone_is_unauthenticated() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("config.toml"), "model = \"o3\"\n").unwrap();
        let profile = profile(AgentProvider::AGENT_PROVIDER_CODEX, tmp.path());

        let status = probe_account_status(&profile, 42).await;

        assert_eq!(
            status.auth_state.as_known(),
            Some(AccountAuthState::ACCOUNT_AUTH_STATE_UNAUTHENTICATED)
        );
        assert_eq!(status.last_checked_unix_ms, 42);
        assert_eq!(status.identity_label, "");
    }

    #[tokio::test]
    async fn codex_auth_json_jwt_extracts_identity_and_plan_without_token() {
        let tmp = tempfile::tempdir().unwrap();
        let token = jwt(&serde_json::json!({
            "email": "dev@example.com",
            CODEX_PLAN_CLAIM: "free"
        }));
        std::fs::write(
            tmp.path().join("auth.json"),
            serde_json::json!({ "tokens": { "id_token": token } }).to_string(),
        )
        .unwrap();
        let profile = profile(AgentProvider::AGENT_PROVIDER_CODEX, tmp.path());

        let status = probe_account_status(&profile, 7).await;

        assert_eq!(
            status.auth_state.as_known(),
            Some(AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED)
        );
        assert_eq!(status.identity_label, "dev@example.com");
        assert_eq!(status.subscription_tier, "ChatGPT Free Subscription");
        assert_eq!(status.auth_source, "oauth");
        let serialized = serde_json::to_string(&status).unwrap();
        assert!(!serialized.contains(&token));
        assert!(!serialized.contains("signature"));
    }

    #[tokio::test]
    async fn codex_plan_in_nested_auth_claim_is_supported() {
        let tmp = tempfile::tempdir().unwrap();
        let token = jwt(&serde_json::json!({
            "email": "plus@example.com",
            CODEX_AUTH_CLAIM: { "chatgpt_plan_type": "plus" }
        }));
        std::fs::write(
            tmp.path().join("auth.json"),
            serde_json::json!({ "tokens": { "id_token": token } }).to_string(),
        )
        .unwrap();
        let profile = profile(AgentProvider::AGENT_PROVIDER_CODEX, tmp.path());

        let status = probe_account_status(&profile, 7).await;
        assert_eq!(status.subscription_tier, "ChatGPT Plus Subscription");
    }

    #[tokio::test]
    async fn codex_top_level_id_token_and_api_key_in_auth_json_are_supported() {
        let tmp = tempfile::tempdir().unwrap();
        let token = jwt(&serde_json::json!({
            "email": "pro@example.com",
            CODEX_PLAN_CLAIM: "pro"
        }));
        std::fs::write(
            tmp.path().join("auth.json"),
            serde_json::json!({ "id_token": token }).to_string(),
        )
        .unwrap();
        let oauth_profile = profile(AgentProvider::AGENT_PROVIDER_CODEX, tmp.path());
        let oauth_status = probe_account_status(&oauth_profile, 1).await;
        assert_eq!(oauth_status.identity_label, "pro@example.com");
        assert_eq!(oauth_status.subscription_tier, "ChatGPT Pro Subscription");

        let api_tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            api_tmp.path().join("auth.json"),
            serde_json::json!({ "OPENAI_API_KEY": "sk-in-file" }).to_string(),
        )
        .unwrap();
        let api_profile = profile(AgentProvider::AGENT_PROVIDER_CODEX, api_tmp.path());
        let api_status = probe_account_status(&api_profile, 1).await;
        assert_eq!(api_status.auth_source, "api_key");
        assert_eq!(api_status.subscription_tier, "API Key");
        assert!(
            !serde_json::to_string(&api_status)
                .unwrap()
                .contains("sk-in-file")
        );
    }

    #[tokio::test]
    async fn broken_auth_symlink_counts_as_unauthenticated() {
        #[cfg(unix)]
        {
            let tmp = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(
                tmp.path().join("missing-target"),
                tmp.path().join("auth.json"),
            )
            .unwrap();
            let profile = profile(AgentProvider::AGENT_PROVIDER_CODEX, tmp.path());
            let status = probe_account_status(&profile, 1).await;
            assert_eq!(
                status.auth_state.as_known(),
                Some(AccountAuthState::ACCOUNT_AUTH_STATE_UNAUTHENTICATED)
            );
        }
    }

    #[tokio::test]
    async fn claude_json_only_authenticates_without_identity() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(".claude.json"), "{\"projects\":{}}").unwrap();
        let profile = profile(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE, tmp.path());

        let status = probe_account_status(&profile, 3).await;
        assert_eq!(
            status.auth_state.as_known(),
            Some(AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED)
        );
        assert_eq!(status.auth_source, "oauth");
        assert_eq!(status.identity_label, "");
        assert_eq!(status.subscription_tier, "");
    }

    #[tokio::test]
    async fn custom_profile_uses_api_key_env() {
        let tmp = tempfile::tempdir().unwrap();
        let mut profile = profile(AgentProvider::AGENT_PROVIDER_CUSTOM, tmp.path());
        profile.provider_id = "custom:my-agent".to_owned();
        profile
            .extra_env
            .insert("MY_AGENT_API_KEY".to_owned(), "secret".to_owned());

        let status = probe_account_status(&profile, 3).await;
        assert_eq!(
            status.auth_state.as_known(),
            Some(AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED)
        );
        assert_eq!(status.auth_source, "api_key");
    }

    #[tokio::test]
    async fn empty_isolated_dir_never_reads_the_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("auth.json"), "{}").unwrap();
        let mut profile = profile(AgentProvider::AGENT_PROVIDER_CODEX, tmp.path());
        profile.isolated_config_dir = String::from("  ");

        let status = probe_account_status(&profile, 3).await;
        assert_eq!(
            status.auth_state.as_known(),
            Some(AccountAuthState::ACCOUNT_AUTH_STATE_UNAUTHENTICATED)
        );
    }

    #[tokio::test]
    async fn codex_api_key_env_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let mut profile = profile(AgentProvider::AGENT_PROVIDER_CODEX, tmp.path());
        profile
            .extra_env
            .insert("OPENAI_API_KEY".to_owned(), "sk-test-secret".to_owned());

        let status = probe_account_status(&profile, 7).await;

        assert_eq!(
            status.auth_state.as_known(),
            Some(AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED)
        );
        assert_eq!(status.auth_source, "api_key");
        assert_eq!(status.subscription_tier, "API Key");
        assert!(
            !serde_json::to_string(&status)
                .unwrap()
                .contains("sk-test-secret")
        );
    }

    #[tokio::test]
    async fn claude_credentials_extract_identity_and_subscription() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".credentials.json"),
            serde_json::json!({ "claudeAiOauth": { "subscriptionType": "pro" } }).to_string(),
        )
        .unwrap();
        std::fs::write(
            tmp.path().join(".claude.json"),
            serde_json::json!({
                "oauthAccount": { "emailAddress": "claude@example.com" }
            })
            .to_string(),
        )
        .unwrap();
        let profile = profile(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE, tmp.path());

        let status = probe_account_status(&profile, 11).await;

        assert_eq!(
            status.auth_state.as_known(),
            Some(AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED)
        );
        assert_eq!(status.identity_label, "claude@example.com");
        assert_eq!(status.subscription_tier, "Claude Pro Subscription");
        assert_eq!(status.auth_source, "oauth");
    }

    #[tokio::test]
    async fn claude_rate_limit_tier_max_is_formatted() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".credentials.json"),
            serde_json::json!({
                "claudeAiOauth": { "rateLimitTier": "default_claude_max_20x" }
            })
            .to_string(),
        )
        .unwrap();
        let profile = profile(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE, tmp.path());

        let status = probe_account_status(&profile, 11).await;
        assert_eq!(status.subscription_tier, "Claude Max Subscription");
    }

    #[tokio::test]
    async fn claude_api_key_env_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let mut profile = profile(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE, tmp.path());
        profile
            .extra_env
            .insert("ANTHROPIC_AUTH_TOKEN".to_owned(), "ant-secret".to_owned());

        let status = probe_account_status(&profile, 11).await;
        assert_eq!(status.auth_source, "api_key");
        assert_eq!(status.subscription_tier, "API Key");
        assert!(
            !serde_json::to_string(&status)
                .unwrap()
                .contains("ant-secret")
        );
    }

    #[tokio::test]
    async fn antigravity_google_accounts_extracts_active_identity() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".gemini")).unwrap();
        std::fs::write(
            tmp.path().join(".gemini").join("google_accounts.json"),
            serde_json::json!({
                "active": "google@example.com",
                "accounts": ["google@example.com"]
            })
            .to_string(),
        )
        .unwrap();
        let mut profile = profile(AgentProvider::AGENT_PROVIDER_ANTIGRAVITY, tmp.path());
        // A missing binary keeps the CLI probe inconclusive so the file fallback is exercised.
        profile.executable_path = "/nonexistent/agy".to_owned();

        let status = probe_account_status(&profile, 13).await;

        assert_eq!(
            status.auth_state.as_known(),
            Some(AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED)
        );
        assert_eq!(status.identity_label, "google@example.com");
        assert_eq!(status.subscription_tier, "Google account");
        assert_eq!(status.auth_source, "oauth");
    }

    #[test]
    fn claude_auth_status_json_is_parsed() {
        let parsed = parse_claude_auth_status(
            r#"{"loggedIn":true,"email":"a@b.c","subscriptionType":"pro"}"#,
        )
        .unwrap();
        assert!(parsed.logged_in);
        assert_eq!(parsed.email, "a@b.c");
        assert_eq!(parsed.subscription_type, "pro");
        assert!(parse_claude_auth_status("{\"loggedIn\":false}").is_some_and(|a| !a.logged_in));
        assert!(parse_claude_auth_status("not json").is_none());
    }

    #[test]
    fn antigravity_tier_is_parsed_from_session_meta() {
        let meta = r#"{"antigravity":{"tier":{"name":"Google AI Pro","id":"g1-pro-tier"}}}"#;
        assert_eq!(
            parse_antigravity_tier(meta).as_deref(),
            Some("Google AI Pro")
        );
        assert_eq!(parse_antigravity_tier("{}"), None);
    }

    #[test]
    fn antigravity_log_email_is_parsed() {
        let log = "I1 server_oauth.go:221] applyAuthResult: email=x@y.z, authMethod=consumer\n\
                   I1 server_oauth.go:226] OAuth: authenticated successfully as x@y.z\n";
        assert_eq!(parse_antigravity_log_email(log), "x@y.z");
        assert_eq!(parse_antigravity_log_email("nothing here"), "");
    }

    #[test]
    fn antigravity_usage_output_is_classified() {
        assert_eq!(
            classify_antigravity_usage(r#"{"status":"SUCCESS","response":""}"#, ""),
            Some(true)
        );
        assert_eq!(
            classify_antigravity_usage("", "You are not logged into Antigravity."),
            Some(false)
        );
        assert_eq!(classify_antigravity_usage("", "dial tcp: timeout"), None);
    }

    #[tokio::test]
    async fn antigravity_api_key_env_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let mut profile = profile(AgentProvider::AGENT_PROVIDER_ANTIGRAVITY, tmp.path());
        profile.executable_path = "/nonexistent/agy".to_owned();
        profile
            .extra_env
            .insert("GEMINI_API_KEY".to_owned(), "gemini-secret".to_owned());

        let status = probe_account_status(&profile, 13).await;
        assert_eq!(status.auth_source, "api_key");
        assert_eq!(status.subscription_tier, "API Key");
    }

    #[tokio::test]
    async fn opencode_and_cursor_env_keys_authenticate() {
        let tmp = tempfile::tempdir().unwrap();
        let mut opencode = profile(AgentProvider::AGENT_PROVIDER_OPENCODE, tmp.path());
        opencode
            .extra_env
            .insert("OPENCODE_API_KEY".to_owned(), "op-secret".to_owned());
        let mut cursor = profile(AgentProvider::AGENT_PROVIDER_CURSOR, tmp.path());
        cursor
            .extra_env
            .insert("CURSOR_API_KEY".to_owned(), "cur-secret".to_owned());

        let opencode_status = probe_account_status(&opencode, 1).await;
        let cursor_status = probe_account_status(&cursor, 1).await;
        assert_eq!(opencode_status.auth_source, "api_key");
        assert_eq!(cursor_status.auth_source, "api_key");
    }

    #[tokio::test]
    async fn disabled_profile_skips_subprocesses() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("spawned");
        let script = tmp.path().join("fake-agent");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\necho 9.9.9\n", marker.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut profile = profile(AgentProvider::AGENT_PROVIDER_CODEX, tmp.path());
        profile.enabled = false;
        profile.executable_path = script.to_string_lossy().into_owned();

        let status = probe_account_status(&profile, 99).await;

        assert_eq!(
            status.auth_state.as_known(),
            Some(AccountAuthState::ACCOUNT_AUTH_STATE_DISABLED)
        );
        assert_eq!(status.last_checked_unix_ms, 99);
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn missing_binary_does_not_fail_probe() {
        let tmp = tempfile::tempdir().unwrap();
        let mut profile = profile(AgentProvider::AGENT_PROVIDER_CODEX, tmp.path());
        profile.executable_path = tmp
            .path()
            .join("no-such-binary")
            .to_string_lossy()
            .into_owned();

        let status = probe_account_status(&profile, 5).await;
        assert_eq!(status.binary_version, "");
        assert_eq!(
            status.auth_state.as_known(),
            Some(AccountAuthState::ACCOUNT_AUTH_STATE_UNAUTHENTICATED)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn version_probe_parses_strips_v_prefix() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("fake-agent");
        std::fs::write(&script, "#!/bin/sh\necho 'fake-agent v0.173.0'\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut profile = profile(AgentProvider::AGENT_PROVIDER_CODEX, tmp.path());
        profile.executable_path = script.to_string_lossy().into_owned();

        let status = probe_account_status(&profile, 5).await;
        assert_eq!(status.binary_version, "0.173.0");
    }

    #[test]
    fn version_token_extraction_handles_common_formats() {
        assert_eq!(
            extract_version_token("codex-cli 0.173.0").as_deref(),
            Some("0.173.0")
        );
        assert_eq!(
            extract_version_token("claude v2.1.7 (Claude Code)").as_deref(),
            Some("2.1.7")
        );
        assert_eq!(
            extract_version_token("agy version 1.0.0-beta").as_deref(),
            Some("1.0.0")
        );
        assert_eq!(
            extract_version_token("cursor-agent 2026.03.1").as_deref(),
            Some("2026.03.1")
        );
        assert_eq!(extract_version_token("no version here"), None);
        assert_eq!(extract_version_token("build 2025"), None);
    }

    #[test]
    fn chatgpt_and_claude_tier_formatting() {
        assert_eq!(format_chatgpt_plan("free"), "ChatGPT Free Subscription");
        assert_eq!(format_chatgpt_plan("plus"), "ChatGPT Plus Subscription");
        assert_eq!(format_chatgpt_plan("pro"), "ChatGPT Pro Subscription");
        assert_eq!(format_claude_subscription("max"), "Claude Max Subscription");
        assert_eq!(format_claude_subscription("pro"), "Claude Pro Subscription");
    }

    #[test]
    fn discovery_finds_binary_on_path_and_home_dir() {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let codex = bin.join("codex");
        std::fs::write(&codex, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();

        let discovered = discover_local_providers_in(bin.as_os_str(), Some(home.as_os_str()));
        let codex_entry = discovered
            .iter()
            .find(|entry| entry.provider == AgentProvider::AGENT_PROVIDER_CODEX)
            .unwrap();
        assert!(codex_entry.binary_found);
        assert_eq!(codex_entry.display_name, "Codex");

        let claude_entry = discovered
            .iter()
            .find(|entry| entry.provider == AgentProvider::AGENT_PROVIDER_CLAUDE_CODE)
            .unwrap();
        assert!(!claude_entry.binary_found);
        assert_eq!(
            claude_entry.provider_home_dir.as_deref(),
            Some(home.join(".claude").as_path())
        );

        assert!(
            !discovered
                .iter()
                .any(|entry| entry.provider == AgentProvider::AGENT_PROVIDER_OPENCODE)
        );
    }
}
