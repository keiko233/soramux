// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtime engine for multi-repository project topologies, TOFU-approved `soramux.toml`
//! lifecycle hooks & 1-click project actions, deterministic `SORAMUX_PORT_SLOT` allocation,
//! live `HandoffToWorktree` dirty-tree migration, and 429 quota auto-failover with
//! `jiff::Timestamp` reset auto-resume (ADR 0019 / Spec 04).

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use buffa::Message as _;
use connectrpc::ConnectError;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use soramux_core::agent::{ProviderId, builtin_provider_id, validate_identifier_segment};
use soramux_core::ids::WorktreeId;
use soramux_core::proto::__buffa::oneof::daemon_event::Payload;
use soramux_core::proto::{
    AccountAuthState, AccountFailoverPolicy, AccountProfile, Project, ProjectActionState,
    ProjectKind, ProjectRepository, QuotaFailoverTriggered, QuotaSnapshot, Session,
    WorkspaceInvalidated, WorkspaceInvalidationKind,
};
use soramux_core::storage::{
    AccountStore as _, ProjectStore as _, QuotaCacheStore as _, SessionStore as _, WorktreeRecord,
    WorktreeStore as _,
};
use soramux_core::worktree::{WORKTREE_DIR, validate_slug};
use soramux_storage::SqliteStore;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::actors::account::AccountQuotaMsg;
use crate::actors::session::SessionMsg;
use crate::context::{SharedCtx, call, now_ms};
use crate::error::{DaemonError, DaemonResult};

/// File name of the checked-in project lifecycle configuration (ADR 0019 §2.1).
pub(crate) const SORAMUX_TOML_FILE: &str = "soramux.toml";
/// Exact error message required when executing an unapproved `soramux.toml` action.
pub(crate) const UNAPPROVED_CONFIG_ERROR: &str = "soramux.toml requires operator approval";
/// Maximum number of explicit repositories attachable to one `PROJECT_KIND_WORKSPACE` project.
pub(crate) const MAX_PROJECT_REPOSITORIES: usize = 64;
/// Default port stride when `[ports].stride` and `[worktree].port_stride` are omitted.
pub(crate) const DEFAULT_PORT_STRIDE: u16 = 10;
/// Bounded timeout for daemon-side `git` subprocesses.
const GIT_CMD_TIMEOUT: Duration = Duration::from_secs(60);
/// Bounded timeout for `[hooks].setup` commands executed after TOFU approval.
const HOOK_CMD_TIMEOUT: Duration = Duration::from_secs(120);
/// Fallback reset delay (5 minutes) when all profiles are rate-limited without a `resets_at_unix_ms`.
const DEFAULT_RESET_FALLBACK_SECS: i64 = 300;

/// Flexible string-or-array representation for `[hooks]` entries in `soramux.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub(crate) enum HookCommands {
    #[default]
    Empty,
    Single(String),
    Multiple(Vec<String>),
}

impl HookCommands {
    #[must_use]
    pub(crate) fn into_vec(self) -> Vec<String> {
        match self {
            Self::Empty => Vec::new(),
            Self::Single(cmd) => {
                let trimmed = cmd.trim();
                if trimmed.is_empty() {
                    Vec::new()
                } else {
                    vec![trimmed.to_owned()]
                }
            }
            Self::Multiple(cmds) => cmds
                .into_iter()
                .map(|c| c.trim().to_owned())
                .filter(|c| !c.is_empty())
                .collect(),
        }
    }
}

/// Flexible shell-string or argv-array command representation for `[actions.<id>]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub(crate) enum ActionCommandSpec {
    Shell(String),
    Argv(Vec<String>),
}

/// Lifecycle `[hooks]` table in `soramux.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct SoramuxHooksSection {
    #[serde(alias = "post_create")]
    pub(crate) setup: HookCommands,
    #[serde(alias = "pre_remove")]
    pub(crate) teardown: HookCommands,
}

/// One `[actions.<id>]` entry in `soramux.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct SoramuxActionConfig {
    #[serde(default)]
    pub(crate) label: String,
    pub(crate) command: ActionCommandSpec,
    #[serde(default)]
    pub(crate) cwd: Option<String>,
    #[serde(default)]
    pub(crate) stop_on_session_settle: bool,
}

/// Top-level `[ports]` configuration in `soramux.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct SoramuxPortsSection {
    pub(crate) base_offset: Option<u16>,
    pub(crate) stride: Option<u16>,
    #[serde(flatten)]
    pub(crate) named: BTreeMap<String, u16>,
}

/// Optional `[worktree]` configuration in `soramux.toml` (Spec 04 §2.1 compatibility).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct SoramuxWorktreeSection {
    pub(crate) branch_prefix: Option<String>,
    pub(crate) submodules: Option<String>,
    pub(crate) port_stride: Option<u16>,
    #[serde(default)]
    pub(crate) ports: BTreeMap<String, u16>,
}

/// Validated representation of `<project_root>/soramux.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SoramuxTomlConfig {
    pub(crate) ignore_repositories: Vec<String>,
    pub(crate) setup_hooks: Vec<String>,
    pub(crate) teardown_hooks: Vec<String>,
    pub(crate) actions: BTreeMap<String, SoramuxActionConfig>,
    pub(crate) base_offset: u16,
    pub(crate) stride: u16,
    pub(crate) named_ports: BTreeMap<String, u16>,
    pub(crate) branch_prefix: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawSoramuxToml {
    #[allow(
        dead_code,
        reason = "schema version accepted for forward compatibility"
    )]
    version: Option<u32>,
    ignore_repositories: Vec<String>,
    hooks: SoramuxHooksSection,
    actions: BTreeMap<String, SoramuxActionConfig>,
    ports: SoramuxPortsSection,
    worktree: SoramuxWorktreeSection,
}

/// Computes the lowercase 64-character hex SHA-256 digest of `bytes`.
#[must_use]
pub(crate) fn compute_sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Parses and validates raw `soramux.toml` content.
pub(crate) fn parse_soramux_toml(raw: &str) -> Result<SoramuxTomlConfig, String> {
    let parsed: RawSoramuxToml =
        toml::from_str(raw).map_err(|err| format!("invalid soramux.toml: {err}"))?;

    for (action_id, action) in &parsed.actions {
        validate_identifier_segment("action id", action_id)
            .map_err(|err| format!("invalid action id `{action_id}`: {err}"))?;
        match &action.command {
            ActionCommandSpec::Shell(cmd) if cmd.trim().is_empty() => {
                return Err(format!(
                    "actions.{action_id}.command must not be an empty string"
                ));
            }
            ActionCommandSpec::Argv(argv) if argv.is_empty() || argv[0].trim().is_empty() => {
                return Err(format!(
                    "actions.{action_id}.command must contain a non-empty program"
                ));
            }
            ActionCommandSpec::Shell(_) | ActionCommandSpec::Argv(_) => {}
        }
        if let Some(cwd) = &action.cwd {
            validate_relative_subpath(cwd)
                .map_err(|err| format!("actions.{action_id}.cwd: {err}"))?;
        }
    }

    let mut named_ports = parsed.worktree.ports;
    for (name, port) in parsed.ports.named {
        named_ports.insert(name, port);
    }
    for name in named_ports.keys() {
        crate::agent_config::validate_env_var_name("ports key", name)?;
    }

    let stride = parsed
        .ports
        .stride
        .or(parsed.worktree.port_stride)
        .unwrap_or(DEFAULT_PORT_STRIDE);
    let base_offset = parsed.ports.base_offset.unwrap_or(0);
    let branch_prefix = parsed
        .worktree
        .branch_prefix
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| "smux/".to_owned());

    Ok(SoramuxTomlConfig {
        ignore_repositories: parsed
            .ignore_repositories
            .into_iter()
            .map(|s| s.trim().trim_matches('/').to_owned())
            .filter(|s| !s.is_empty())
            .collect(),
        setup_hooks: parsed.hooks.setup.into_vec(),
        teardown_hooks: parsed.hooks.teardown.into_vec(),
        actions: parsed.actions,
        base_offset,
        stride,
        named_ports,
        branch_prefix,
    })
}

fn validate_relative_subpath(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return Ok(PathBuf::new());
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err("path must be relative, not absolute".to_owned());
    }
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => clean.push(seg),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("path traversal (`..`) is not permitted".to_owned());
            }
        }
    }
    Ok(clean)
}

/// Computes a deterministic `SORAMUX_PORT_SLOT` (`0` for the primary checkout, `1..=99` hashed
/// from the worktree slug for isolated worktrees).
#[must_use]
pub(crate) fn compute_port_slot(is_worktree: bool, worktree_slug: Option<&str>) -> u16 {
    if !is_worktree {
        return 0;
    }
    let slug = worktree_slug.map_or("", str::trim);
    if slug.is_empty() {
        return 1;
    }
    let digest = Sha256::digest(slug.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    let hash = u64::from_be_bytes(bytes);
    let rem = u16::try_from(hash % 99).unwrap_or(0);
    1 + rem
}

/// Builds the deterministic environment map (`SORAMUX_PORT_SLOT`, `SORAMUX_WORKTREE_SLUG`,
/// named port variables such as `PORT`, `VITE_PORT`, and `SORAMUX_PORT_<NAME>`) injected into
/// `soramux.toml` actions and hooks.
#[must_use]
pub(crate) fn build_port_env_vars(
    cfg: &SoramuxTomlConfig,
    is_worktree: bool,
    worktree_slug: Option<&str>,
) -> BTreeMap<String, String> {
    let slot = compute_port_slot(is_worktree, worktree_slug);
    let mut env = BTreeMap::new();
    env.insert("SORAMUX_PORT_SLOT".to_owned(), slot.to_string());
    if let Some(slug) = worktree_slug.map(str::trim).filter(|s| !s.is_empty()) {
        env.insert("SORAMUX_WORKTREE_SLUG".to_owned(), slug.to_owned());
    }
    let offset = u32::from(cfg.base_offset).saturating_add(u32::from(slot) * u32::from(cfg.stride));
    for (name, base_port) in &cfg.named_ports {
        let computed = u32::from(*base_port).saturating_add(offset).min(65_535);
        let val = computed.to_string();
        env.insert(name.clone(), val.clone());
        let upper = name.to_ascii_uppercase();
        if !upper.starts_with("SORAMUX_PORT_") {
            env.insert(format!("SORAMUX_PORT_{upper}"), val);
        }
    }
    env
}

/// Expands `${VAR}` placeholders in an action argument against `env_vars`.
#[must_use]
fn expand_env_placeholders(arg: &str, env_vars: &BTreeMap<String, String>) -> String {
    let mut result = String::with_capacity(arg.len());
    let mut rest = arg;
    while let Some(start) = rest.find("${") {
        result.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find('}') {
            let key = &after_open[..end];
            if let Some(val) = env_vars.get(key) {
                result.push_str(val);
            } else if let Ok(host_val) = std::env::var(key) {
                result.push_str(&host_val);
            } else {
                result.push_str("${");
                result.push_str(key);
                result.push('}');
            }
            rest = &after_open[end + 1..];
        } else {
            result.push_str(&rest[start..]);
            rest = "";
        }
    }
    result.push_str(rest);
    result
}

/// Extracts `<slug>` when `working_dir` resides at or inside `<root>/.worktree/<slug>`.
#[must_use]
pub(crate) fn extract_worktree_slug(working_dir: &Path) -> Option<String> {
    let components: Vec<_> = working_dir.components().collect();
    for window in components.windows(2) {
        if let (Component::Normal(parent), Component::Normal(child)) = (window[0], window[1])
            && parent == OsStr::new(WORKTREE_DIR)
        {
            let slug = child.to_string_lossy().into_owned();
            if !slug.is_empty() && slug != ".shared-target" {
                return Some(slug);
            }
        }
    }
    None
}

#[derive(Debug)]
struct GitRawOutput {
    stdout: Vec<u8>,
}

async fn run_git_raw<I, S>(dir: &Path, git_items: I) -> Result<GitRawOutput, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let collected: Vec<std::ffi::OsString> = git_items
        .into_iter()
        .map(|a| a.as_ref().to_owned())
        .collect();
    let display = collected
        .iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(&collected)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(GIT_CMD_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("git `{display}` timed out"))?
        .map_err(|err| format!("spawn `git {display}`: {err}"))?;
    if !out.status.success() {
        return Err(format!(
            "git `{display}` failed (exit {:?}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(GitRawOutput { stdout: out.stdout })
}

async fn run_git_with_stdin<I, S>(dir: &Path, git_items: I, input: &[u8]) -> Result<(), String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let collected: Vec<std::ffi::OsString> = git_items
        .into_iter()
        .map(|a| a.as_ref().to_owned())
        .collect();
    let display = collected
        .iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(&collected)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("spawn `git {display}`: {err}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input)
            .await
            .map_err(|err| format!("write patch to `git {display}`: {err}"))?;
        stdin
            .shutdown()
            .await
            .map_err(|err| format!("close stdin for `git {display}`: {err}"))?;
    }
    let out = tokio::time::timeout(GIT_CMD_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| format!("git `{display}` timed out"))?
        .map_err(|err| format!("wait `git {display}`: {err}"))?;
    if !out.status.success() {
        return Err(format!(
            "git `{display}` failed (exit {:?}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// Validates that `raw_path` exists on disk, canonicalizes it, and verifies `git rev-parse --git-dir`
/// resolves inside that directory (rejecting plain folders that merely happen to sit inside a
/// parent repository).
pub(crate) async fn validate_canonical_git_repo(
    raw_path: &str,
) -> Result<(PathBuf, String), ConnectError> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err(ConnectError::invalid_argument("repo_root is required"));
    }
    let canonical = tokio::fs::canonicalize(trimmed).await.map_err(|err| {
        ConnectError::invalid_argument(format!("invalid repo_root `{trimmed}`: {err}"))
    })?;
    let meta = tokio::fs::metadata(&canonical).await.map_err(|err| {
        ConnectError::invalid_argument(format!("stat `{}`: {err}", canonical.display()))
    })?;
    if !meta.is_dir() {
        return Err(ConnectError::invalid_argument(format!(
            "`{}` is not a directory",
            canonical.display()
        )));
    }

    let git_dir_ok = run_git_raw(&canonical, ["rev-parse", "--git-dir"])
        .await
        .is_ok();
    if !git_dir_ok {
        return Err(ConnectError::invalid_argument(format!(
            "`{}` is not a valid Git repository",
            canonical.display()
        )));
    }
    if let Ok(top) = run_git_raw(&canonical, ["rev-parse", "--show-toplevel"]).await {
        let top_str = String::from_utf8_lossy(&top.stdout).trim().to_owned();
        if let Ok(top_canon) = tokio::fs::canonicalize(&top_str).await
            && top_canon != canonical
        {
            return Err(ConnectError::invalid_argument(format!(
                "`{}` is a subdirectory of `{}`; register the repository root instead",
                canonical.display(),
                top_canon.display()
            )));
        }
    }

    let default_branch = detect_repo_branch(&canonical).await;
    Ok((canonical, default_branch))
}

pub(crate) async fn detect_repo_branch(repo_root: &Path) -> String {
    if let Ok(out) = run_git_raw(repo_root, ["symbolic-ref", "--quiet", "--short", "HEAD"]).await {
        let branch = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !branch.is_empty() {
            return branch;
        }
    }
    if let Ok(out) = run_git_raw(repo_root, ["rev-parse", "--abbrev-ref", "HEAD"]).await {
        let branch = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !branch.is_empty() && branch != "HEAD" {
            return branch;
        }
    }
    "main".to_owned()
}

/// Discovers child Git repositories up to depth 2 under `parent_root` for `PROJECT_KIND_MULTI_REPO_DIR`.
async fn discover_child_git_repositories(
    parent_root: &Path,
    ignored_rel_paths: &[String],
) -> Vec<ProjectRepository> {
    let root = parent_root.to_path_buf();
    let ignored: Vec<String> = ignored_rel_paths.to_vec();
    let candidates = tokio::task::spawn_blocking(move || {
        let mut found: Vec<(String, PathBuf)> = Vec::new();
        let Ok(level1) = std::fs::read_dir(&root) else {
            return found;
        };
        for entry1 in level1.flatten() {
            let path1 = entry1.path();
            let name1 = entry1.file_name().to_string_lossy().into_owned();
            if should_skip_discovery_dir(&name1) || ignored.iter().any(|ig| ig == &name1) {
                continue;
            }
            let Ok(ft1) = entry1.file_type() else {
                continue;
            };
            if !ft1.is_dir() {
                continue;
            }
            if path1.join(".git").exists() {
                found.push((name1, path1));
                continue;
            }
            // Depth 2 scan (e.g. `packages/contracts` or `services/api`).
            let Ok(level2) = std::fs::read_dir(&path1) else {
                continue;
            };
            for entry2 in level2.flatten() {
                let path2 = entry2.path();
                let name2 = entry2.file_name().to_string_lossy().into_owned();
                let rel2 = format!("{name1}/{name2}");
                if should_skip_discovery_dir(&name2) || ignored.iter().any(|ig| ig == &rel2) {
                    continue;
                }
                if entry2.file_type().is_ok_and(|ft| ft.is_dir()) && path2.join(".git").exists() {
                    let alias = format!("{name1}-{name2}");
                    found.push((alias, path2));
                }
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        found
    })
    .await
    .unwrap_or_default();

    let mut out = Vec::with_capacity(candidates.len());
    for (alias, repo_path) in candidates {
        let default_branch = detect_repo_branch(&repo_path).await;
        out.push(ProjectRepository {
            alias,
            repo_root: repo_path.to_string_lossy().into_owned(),
            default_branch,
            ..Default::default()
        });
    }
    out
}

fn should_skip_discovery_dir(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "node_modules" | "target" | "dist" | "build" | "__pycache__"
        )
}

/// Reads `<project_root>/soramux.toml` if present, returning `(sha256_hex, parsed_config_if_valid)`.
pub(crate) async fn inspect_project_soramux_toml(
    project_root: &Path,
) -> Result<Option<(String, Result<SoramuxTomlConfig, String>)>, DaemonError> {
    let path = project_root.join(SORAMUX_TOML_FILE);
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let sha = compute_sha256_hex(&bytes);
            let parsed = match std::str::from_utf8(&bytes) {
                Ok(text) => parse_soramux_toml(text),
                Err(err) => Err(format!("soramux.toml is not valid UTF-8: {err}")),
            };
            Ok(Some((sha, parsed)))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(DaemonError::Internal(format!(
            "reading `{}`: {err}",
            path.display()
        ))),
    }
}

/// Enriches a stored [`Project`] with `is_git_repo`, `kind` (`SINGLE_REPO` vs `MULTI_REPO_DIR`
/// vs `WORKSPACE`), `repositories`, `config_approval_required`, and `unapproved_config_sha256`.
pub(crate) async fn enrich_project(
    sqlite: &SqliteStore,
    mut project: Project,
) -> DaemonResult<Project> {
    let root_path = PathBuf::from(&project.repo_root);
    let is_git_repo = soramux_runtime::worktree::is_git_work_tree(&root_path).await;
    let explicit_repos = sqlite
        .list_project_repositories(&project.project_id)
        .await?;
    let toml_state = inspect_project_soramux_toml(&root_path).await?;

    let mut ignored = Vec::new();
    if let Some((current_sha, parsed)) = &toml_state {
        if let Ok(cfg) = parsed {
            ignored.clone_from(&cfg.ignore_repositories);
        }
        let approval = sqlite
            .get_project_config_approval(&project.project_id)
            .await?;
        let is_approved = approval
            .as_ref()
            .is_some_and(|rec| rec.approved_sha256 == *current_sha);
        if is_approved {
            project.config_approval_required = false;
            project.unapproved_config_sha256 = String::new();
        } else {
            project.config_approval_required = true;
            project.unapproved_config_sha256 = current_sha.clone();
        }
    } else {
        project.config_approval_required = false;
        project.unapproved_config_sha256 = String::new();
    }

    if !explicit_repos.is_empty() {
        project.kind = ProjectKind::PROJECT_KIND_WORKSPACE.into();
        project.repositories = explicit_repos;
    } else if is_git_repo {
        project.kind = ProjectKind::PROJECT_KIND_SINGLE_REPO.into();
        project.repositories = Vec::new();
    } else {
        let discovered = discover_child_git_repositories(&root_path, &ignored).await;
        if discovered.is_empty() {
            project.kind = ProjectKind::PROJECT_KIND_SINGLE_REPO.into();
            project.repositories = Vec::new();
        } else {
            project.kind = ProjectKind::PROJECT_KIND_MULTI_REPO_DIR.into();
            project.repositories = discovered;
        }
    }
    project.is_git_repo = is_git_repo;
    Ok(project)
}

// ---------------------------------------------------------------------------
// Running project action process registry (`RunProjectAction` / `StopProjectAction`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ActionKey {
    daemon_ns: String,
    session_id: String,
    action_id: String,
}

#[derive(Debug, Clone)]
struct ManagedActionHandle {
    label: String,
    cancel: CancellationToken,
    state_rx: watch::Receiver<ProjectActionState>,
}

static ACTION_REGISTRY: LazyLock<Mutex<HashMap<ActionKey, ManagedActionHandle>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Resolves the session and owning project for a `RunProjectAction` / `StopProjectAction` call,
/// enforcing `soramux.toml` SHA-256 TOFU approval before starting any action.
#[allow(
    clippy::too_many_lines,
    reason = "validates TOFU approval, builds port env, spawns supervised process, and publishes action state updates"
)]
pub(crate) async fn run_project_action(
    ctx: &SharedCtx,
    session_id: &str,
    action_id: &str,
) -> Result<ProjectActionState, ConnectError> {
    let session_id = session_id.trim();
    let action_id = action_id.trim();
    if session_id.is_empty() {
        return Err(ConnectError::invalid_argument("session_id is required"));
    }
    validate_identifier_segment("action_id", action_id)
        .map_err(|err| ConnectError::invalid_argument(format!("invalid action_id: {err}")))?;

    let session = ctx
        .sqlite
        .get_session(session_id)
        .await
        .map_err(DaemonError::from)?
        .ok_or_else(|| ConnectError::not_found(format!("session `{session_id}` not found")))?;

    let project = resolve_session_project(ctx, &session)
        .await?
        .ok_or_else(|| {
            ConnectError::failed_precondition(
                "session is not attached to a registered project with soramux.toml",
            )
        })?;
    let project_root = PathBuf::from(&project.repo_root);

    let (current_sha, parsed_res) = inspect_project_soramux_toml(&project_root)
        .await
        .map_err(ConnectError::from)?
        .ok_or_else(|| {
            ConnectError::not_found(format!(
                "no `{SORAMUX_TOML_FILE}` found in `{}`",
                project_root.display()
            ))
        })?;

    let approval = ctx
        .sqlite
        .get_project_config_approval(&project.project_id)
        .await
        .map_err(DaemonError::from)?;
    let is_approved = approval
        .as_ref()
        .is_some_and(|rec| rec.approved_sha256 == current_sha);
    if !is_approved {
        return Err(ConnectError::failed_precondition(UNAPPROVED_CONFIG_ERROR));
    }

    let cfg = parsed_res.map_err(ConnectError::invalid_argument)?;
    let action_cfg = cfg.actions.get(action_id).ok_or_else(|| {
        ConnectError::not_found(format!(
            "action `{action_id}` is not defined in `{SORAMUX_TOML_FILE}`"
        ))
    })?;

    let key = ActionKey {
        daemon_ns: ctx.ns.clone(),
        session_id: session.session_id.clone(),
        action_id: action_id.to_owned(),
    };
    {
        let guard = ACTION_REGISTRY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.get(&key) {
            let current = existing.state_rx.borrow().clone();
            if current.running {
                return Ok(current);
            }
        }
    }

    let base_working_dir = PathBuf::from(&session.working_dir);
    let action_cwd = match &action_cfg.cwd {
        Some(rel) => {
            let clean = validate_relative_subpath(rel).map_err(ConnectError::invalid_argument)?;
            base_working_dir.join(clean)
        }
        None => base_working_dir.clone(),
    };
    if !tokio::fs::metadata(&action_cwd)
        .await
        .is_ok_and(|m| m.is_dir())
    {
        return Err(ConnectError::failed_precondition(format!(
            "action working directory `{}` does not exist",
            action_cwd.display()
        )));
    }

    let slug = extract_worktree_slug(&base_working_dir).or_else(|| {
        session
            .is_worktree
            .then(|| derive_slug_from_branch(&session.git_branch))
            .flatten()
    });
    let port_env = build_port_env_vars(&cfg, session.is_worktree, slug.as_deref());

    let mut cmd = match &action_cfg.command {
        ActionCommandSpec::Shell(script) => {
            let mut c = Command::new("sh");
            c.arg("-c").arg(script);
            c
        }
        ActionCommandSpec::Argv(argv) => {
            let expanded: Vec<String> = argv
                .iter()
                .map(|part| expand_env_placeholders(part, &port_env))
                .collect();
            let mut c = Command::new(&expanded[0]);
            c.args(&expanded[1..]);
            c
        }
    };
    cmd.current_dir(&action_cwd)
        .envs(&port_env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|err| {
        ConnectError::internal(format!("failed to spawn action `{action_id}`: {err}"))
    })?;

    let label = if action_cfg.label.trim().is_empty() {
        action_id.to_owned()
    } else {
        action_cfg.label.trim().to_owned()
    };

    let initial_state = ProjectActionState {
        session_id: session.session_id.clone(),
        action_id: action_id.to_owned(),
        label: label.clone(),
        running: true,
        last_exit_code: None,
        ..Default::default()
    };
    let (state_tx, state_rx) = watch::channel(initial_state.clone());
    let cancel = CancellationToken::new();

    {
        let mut guard = ACTION_REGISTRY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(
            key.clone(),
            ManagedActionHandle {
                label: label.clone(),
                cancel: cancel.clone(),
                state_rx,
            },
        );
    }

    ctx.publish(Payload::ProjectActionUpdated(Box::new(
        initial_state.clone(),
    )));

    let ctx_clone = SharedCtx::clone(ctx);
    let cancel_watch = cancel;
    let shutdown = ctx.shutdown.clone();
    let sess_id = session.session_id;
    let act_id = action_id.to_owned();
    tokio::spawn(async move {
        let exit_code = tokio::select! {
            status_res = child.wait() => {
                match status_res {
                    Ok(status) => status.code().unwrap_or(-1),
                    Err(_) => -1,
                }
            }
            () = cancel_watch.cancelled() => {
                let _ = child.start_kill();
                match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
                    Ok(Ok(status)) => status.code().unwrap_or(130),
                    _ => 137,
                }
            }
            () = shutdown.cancelled() => {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                130
            }
        };

        let final_state = ProjectActionState {
            session_id: sess_id,
            action_id: act_id,
            label,
            running: false,
            last_exit_code: Some(exit_code),
            ..Default::default()
        };
        let _ = state_tx.send(final_state.clone());
        ctx_clone.publish(Payload::ProjectActionUpdated(Box::new(final_state)));
    });

    Ok(initial_state)
}

/// Stops a running project action for `(session_id, action_id)` and publishes its final
/// [`ProjectActionState`]. Idempotent when the action has already exited.
pub(crate) async fn stop_project_action(
    ctx: &SharedCtx,
    session_id: &str,
    action_id: &str,
) -> Result<ProjectActionState, ConnectError> {
    let session_id = session_id.trim();
    let action_id = action_id.trim();
    if session_id.is_empty() {
        return Err(ConnectError::invalid_argument("session_id is required"));
    }
    validate_identifier_segment("action_id", action_id)
        .map_err(|err| ConnectError::invalid_argument(format!("invalid action_id: {err}")))?;

    let key = ActionKey {
        daemon_ns: ctx.ns.clone(),
        session_id: session_id.to_owned(),
        action_id: action_id.to_owned(),
    };

    let handle = {
        let guard = ACTION_REGISTRY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&key).cloned()
    };

    if let Some(mut handle) = handle {
        let snapshot = handle.state_rx.borrow().clone();
        if !snapshot.running {
            return Ok(snapshot);
        }
        handle.cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(6), async {
            while handle.state_rx.borrow().running {
                if handle.state_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;
        let finished = handle.state_rx.borrow().clone();
        return Ok(ProjectActionState {
            running: false,
            label: if finished.label.is_empty() {
                handle.label
            } else {
                finished.label
            },
            ..finished
        });
    }

    // Check that the session at least exists so unknown sessions return NOT_FOUND.
    let _session = ctx
        .sqlite
        .get_session(session_id)
        .await
        .map_err(DaemonError::from)?
        .ok_or_else(|| ConnectError::not_found(format!("session `{session_id}` not found")))?;

    let state = ProjectActionState {
        session_id: session_id.to_owned(),
        action_id: action_id.to_owned(),
        label: action_id.to_owned(),
        running: false,
        last_exit_code: None,
        ..Default::default()
    };
    Ok(state)
}

async fn resolve_session_project(
    ctx: &SharedCtx,
    session: &Session,
) -> Result<Option<Project>, ConnectError> {
    if !session.project_id.trim().is_empty() {
        return ctx
            .sqlite
            .get_project(&session.project_id)
            .await
            .map_err(|e| ConnectError::from(DaemonError::from(e)));
    }
    let root_guess = primary_root_from_working_dir(Path::new(&session.working_dir));
    ctx.sqlite
        .get_project_by_repo_root(&ctx.cluster.cluster_id, &root_guess.to_string_lossy())
        .await
        .map_err(|e| ConnectError::from(DaemonError::from(e)))
}

fn primary_root_from_working_dir(working_dir: &Path) -> PathBuf {
    let comps: Vec<_> = working_dir.components().collect();
    for (idx, comp) in comps.iter().enumerate() {
        if let Component::Normal(seg) = comp
            && *seg == OsStr::new(WORKTREE_DIR)
        {
            let mut prefix = PathBuf::new();
            for c in &comps[..idx] {
                prefix.push(c.as_os_str());
            }
            if !prefix.as_os_str().is_empty() {
                return prefix;
            }
        }
    }
    working_dir.to_path_buf()
}

fn derive_slug_from_branch(branch: &str) -> Option<String> {
    let trimmed = branch.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed
        .strip_prefix("smux/")
        .or_else(|| trimmed.strip_prefix("feat/"))
        .unwrap_or(trimmed);
    let mut slug = String::with_capacity(stripped.len());
    for ch in stripped.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if matches!(ch, '-' | '_' | '/') && !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-').to_owned();
    if slug.len() > 48 {
        slug[..48].trim_matches('-').to_owned().into()
    } else if slug.is_empty() {
        None
    } else {
        Some(slug)
    }
}

// ---------------------------------------------------------------------------
// Live Checkout <-> Worktree Handoff (`HandoffToWorktree`)
// ---------------------------------------------------------------------------

/// Migrates uncommitted working-tree state (tracked staged + unstaged + binary changes against
/// `HEAD`, plus non-ignored untracked files) from `src_repo` into `dst_repo`, then cleans
/// `src_repo` once `dst_repo` has cleanly applied all edits.
#[allow(
    clippy::too_many_lines,
    reason = "migrates binary tracked patches, symlinks, and untracked files atomically before cleaning source checkout"
)]
pub(crate) async fn migrate_uncommitted_git_changes(
    src_repo: &Path,
    dst_repo: &Path,
) -> Result<(), ConnectError> {
    let has_head = run_git_raw(src_repo, ["rev-parse", "--verify", "--quiet", "HEAD"])
        .await
        .is_ok();

    let patch_bytes = if has_head {
        run_git_raw(src_repo, ["diff", "--binary", "HEAD"])
            .await
            .map_err(ConnectError::failed_precondition)?
            .stdout
    } else {
        run_git_raw(src_repo, ["diff", "--binary"])
            .await
            .map_err(ConnectError::failed_precondition)?
            .stdout
    };

    if !patch_bytes.is_empty() {
        let applied_3way = run_git_with_stdin(
            dst_repo,
            ["apply", "--binary", "--3way", "--whitespace=nowarn"],
            &patch_bytes,
        )
        .await;
        if let Err(first_err) = applied_3way {
            run_git_with_stdin(
                dst_repo,
                ["apply", "--binary", "--whitespace=nowarn"],
                &patch_bytes,
            )
            .await
            .map_err(|second_err| {
                ConnectError::failed_precondition(format!(
                    "failed to apply uncommitted changes onto target checkout ({first_err}; {second_err})"
                ))
            })?;
        }
    }

    let untracked_out = run_git_raw(
        src_repo,
        ["ls-files", "--others", "--exclude-standard", "-z"],
    )
    .await
    .map_err(ConnectError::failed_precondition)?;

    let mut copied_untracked: Vec<PathBuf> = Vec::new();
    for raw_entry in untracked_out.stdout.split(|&b| b == 0) {
        if raw_entry.is_empty() {
            continue;
        }
        let rel_str = String::from_utf8_lossy(raw_entry);
        let Ok(clean_rel) = validate_relative_subpath(&rel_str) else {
            continue;
        };
        if clean_rel.as_os_str().is_empty()
            || clean_rel
                .components()
                .next()
                .is_some_and(|c| c.as_os_str() == OsStr::new(WORKTREE_DIR))
        {
            continue;
        }
        let src_file = src_repo.join(&clean_rel);
        let dst_file = dst_repo.join(&clean_rel);
        let Ok(meta) = tokio::fs::symlink_metadata(&src_file).await else {
            continue;
        };
        if meta.is_dir() {
            continue;
        }
        if let Some(parent) = dst_file.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|err| {
                ConnectError::internal(format!("create `{}`: {err}", parent.display()))
            })?;
        }
        if meta.file_type().is_symlink() {
            #[cfg(unix)]
            {
                let target = tokio::fs::read_link(&src_file).await.map_err(|err| {
                    ConnectError::internal(format!("read_link `{}`: {err}", src_file.display()))
                })?;
                let _ = tokio::fs::remove_file(&dst_file).await;
                tokio::fs::symlink(&target, &dst_file)
                    .await
                    .map_err(|err| {
                        ConnectError::internal(format!("symlink `{}`: {err}", dst_file.display()))
                    })?;
            }
        } else {
            tokio::fs::copy(&src_file, &dst_file).await.map_err(|err| {
                ConnectError::internal(format!(
                    "copy untracked `{}` -> `{}`: {err}",
                    src_file.display(),
                    dst_file.display()
                ))
            })?;
        }
        copied_untracked.push(clean_rel);
    }

    // Target checkout now holds every tracked and untracked change; clean source working tree.
    if !patch_bytes.is_empty() && has_head {
        let _ = run_git_raw(src_repo, ["reset", "--hard", "HEAD"]).await;
    }
    for rel in &copied_untracked {
        let _ = tokio::fs::remove_file(src_repo.join(rel)).await;
    }

    Ok(())
}

/// Executes `HandoffToWorktree` for single-repo or multi-repo sessions, migrating dirty files,
/// running TOFU-approved `setup` hooks on worktree creation, persisting the updated session
/// location, and emitting `SessionUpserted` + `WorkspaceInvalidated`.
#[allow(
    clippy::too_many_lines,
    reason = "coordinates single-repo and multi-repo checkout/worktree migration, TOFU hooks, SQLite persistence, and event fanout"
)]
pub(crate) async fn handoff_session_worktree(
    ctx: &SharedCtx,
    session_id: &str,
    to_worktree: bool,
    requested_branch: &str,
) -> Result<Session, ConnectError> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err(ConnectError::invalid_argument("session_id is required"));
    }
    let session = ctx
        .sqlite
        .get_session(session_id)
        .await
        .map_err(DaemonError::from)?
        .ok_or_else(|| ConnectError::not_found(format!("session `{session_id}` not found")))?;

    if to_worktree && session.is_worktree {
        return Err(ConnectError::failed_precondition(
            "session is already running in an isolated worktree",
        ));
    }
    if !to_worktree && !session.is_worktree {
        return Err(ConnectError::failed_precondition(
            "session is already running in the primary checkout",
        ));
    }

    let maybe_project = resolve_session_project(ctx, &session).await?;
    let enriched_project = match maybe_project {
        Some(proj) => Some(
            enrich_project(&ctx.sqlite, proj)
                .await
                .map_err(ConnectError::from)?,
        ),
        None => None,
    };

    let current_working_dir = PathBuf::from(&session.working_dir);
    let primary_root = match &enriched_project {
        Some(proj) => PathBuf::from(&proj.repo_root),
        None => primary_root_from_working_dir(&current_working_dir),
    };

    let toml_state = inspect_project_soramux_toml(&primary_root)
        .await
        .map_err(ConnectError::from)?;
    let approved_cfg = match (&enriched_project, &toml_state) {
        (Some(proj), Some((_, Ok(cfg)))) if !proj.config_approval_required => Some(cfg.clone()),
        _ => None,
    };

    let (new_working_dir, new_branch) = if to_worktree {
        let short_suffix: String = session
            .session_id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .rev()
            .take(8)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>()
            .to_ascii_lowercase();
        let prefix = approved_cfg
            .as_ref()
            .map_or("smux/", |c| c.branch_prefix.as_str());
        let branch_name = if requested_branch.trim().is_empty() {
            format!("{prefix}handoff-{short_suffix}")
        } else {
            requested_branch.trim().to_owned()
        };
        let base_slug = derive_slug_from_branch(&branch_name)
            .unwrap_or_else(|| format!("handoff-{short_suffix}"));
        let candidate_slug = if primary_root.join(WORKTREE_DIR).join(&base_slug).exists() {
            format!("{base_slug}-{short_suffix}")
        } else {
            base_slug
        };
        validate_slug(&candidate_slug).map_err(|err| {
            ConnectError::invalid_argument(format!("invalid worktree slug: {err}"))
        })?;

        let is_multi_repo = enriched_project.as_ref().is_some_and(|p| {
            matches!(
                p.kind.as_known(),
                Some(
                    ProjectKind::PROJECT_KIND_MULTI_REPO_DIR | ProjectKind::PROJECT_KIND_WORKSPACE
                )
            ) && !p.repositories.is_empty()
        });

        let wt_dir = if is_multi_repo {
            let umbrella = primary_root.join(WORKTREE_DIR).join(&candidate_slug);
            tokio::fs::create_dir_all(&umbrella).await.map_err(|err| {
                ConnectError::internal(format!("create `{}`: {err}", umbrella.display()))
            })?;
            copy_top_level_workspace_files(&primary_root, &umbrella).await;

            if let Some(proj) = &enriched_project {
                for repo in &proj.repositories {
                    let member_src = PathBuf::from(&repo.repo_root);
                    let member_rel = member_relative_dest(&primary_root, &member_src, &repo.alias);
                    let member_dst = umbrella.join(&member_rel);
                    if let Some(parent) = member_dst.parent() {
                        tokio::fs::create_dir_all(parent).await.map_err(|err| {
                            ConnectError::internal(format!("create `{}`: {err}", parent.display()))
                        })?;
                    }
                    create_linked_worktree(&member_src, &member_dst, &branch_name).await?;
                    migrate_uncommitted_git_changes(&member_src, &member_dst).await?;
                }
            }
            umbrella
        } else {
            let wt_info = soramux_runtime::worktree::create_worktree(
                &primary_root,
                &candidate_slug,
                &branch_name,
            )
            .await
            .map_err(|err| ConnectError::failed_precondition(err.to_string()))?;
            let dst = PathBuf::from(&wt_info.path);
            migrate_uncommitted_git_changes(&primary_root, &dst).await?;
            if let Some(proj) = &enriched_project {
                let _ = ctx
                    .sqlite
                    .upsert_worktree(&WorktreeRecord {
                        worktree_id: WorktreeId::new().to_string(),
                        project_id: proj.project_id.clone(),
                        slug: candidate_slug.clone(),
                        path: wt_info.path,
                        branch: branch_name.clone(),
                        bound_session_id: Some(session.session_id.clone()),
                        locked: false,
                        lock_reason: None,
                        created_unix_ms: now_ms(),
                        last_analyzed_unix_ms: None,
                        disk_bytes: 0,
                        is_dirty: false,
                        unmerged_commits: 0,
                    })
                    .await;
            }
            dst
        };

        // Execute `[hooks].setup` ONLY when `soramux.toml` has an active TOFU SHA-256 approval.
        if let Some(cfg) = &approved_cfg
            && !cfg.setup_hooks.is_empty()
        {
            let hook_env = build_port_env_vars(cfg, true, Some(&candidate_slug));
            run_approved_lifecycle_hooks(&wt_dir, &cfg.setup_hooks, &hook_env).await;
        }

        (wt_dir, branch_name)
    } else {
        // Handoff from isolated `.worktree/<slug>` back to primary checkout.
        let is_multi_repo = enriched_project.as_ref().is_some_and(|p| {
            matches!(
                p.kind.as_known(),
                Some(
                    ProjectKind::PROJECT_KIND_MULTI_REPO_DIR | ProjectKind::PROJECT_KIND_WORKSPACE
                )
            ) && !p.repositories.is_empty()
        });
        if is_multi_repo {
            if let Some(proj) = &enriched_project {
                for repo in &proj.repositories {
                    let member_primary = PathBuf::from(&repo.repo_root);
                    let member_rel =
                        member_relative_dest(&primary_root, &member_primary, &repo.alias);
                    let member_wt = current_working_dir.join(&member_rel);
                    if member_wt.exists() {
                        migrate_uncommitted_git_changes(&member_wt, &member_primary).await?;
                    }
                }
            }
        } else {
            migrate_uncommitted_git_changes(&current_working_dir, &primary_root).await?;
        }
        let target_branch = if requested_branch.trim().is_empty() {
            detect_repo_branch(&primary_root).await
        } else {
            requested_branch.trim().to_owned()
        };
        (primary_root, target_branch)
    };

    let now = now_ms();
    let new_dir_str = new_working_dir.to_string_lossy().into_owned();
    ctx.sqlite
        .update_session_worktree_location(
            &session.session_id,
            &new_dir_str,
            to_worktree,
            &new_branch,
            now,
        )
        .await
        .map_err(DaemonError::from)?;

    let updated = ctx
        .sqlite
        .get_session(&session.session_id)
        .await
        .map_err(DaemonError::from)?
        .ok_or_else(|| ConnectError::not_found(format!("session `{session_id}` disappeared")))?;

    ctx.publish(Payload::SessionUpserted(Box::new(updated.clone())));
    ctx.publish(Payload::WorkspaceInvalidated(Box::new(
        WorkspaceInvalidated {
            session_id: updated.session_id.clone(),
            kinds: vec![
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_GIT_STATUS.into(),
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_FILES.into(),
            ],
            ..Default::default()
        },
    )));

    Ok(updated)
}

fn member_relative_dest(project_root: &Path, member_root: &Path, alias: &str) -> PathBuf {
    if let Ok(stripped) = member_root.strip_prefix(project_root)
        && !stripped.as_os_str().is_empty()
    {
        return stripped.to_path_buf();
    }
    PathBuf::from(alias)
}

async fn create_linked_worktree(
    member_repo_root: &Path,
    target_wt_dir: &Path,
    branch_name: &str,
) -> Result<(), ConnectError> {
    let _ = soramux_runtime::worktree::ensure_exclude(member_repo_root).await;
    run_git_raw(
        member_repo_root,
        ["check-ref-format", "--branch", branch_name],
    )
    .await
    .map_err(|_| ConnectError::invalid_argument(format!("invalid branch name `{branch_name}`")))?;
    let branch_ref = format!("refs/heads/{branch_name}");
    let exists = run_git_raw(
        member_repo_root,
        ["rev-parse", "--verify", "--quiet", &branch_ref],
    )
    .await
    .is_ok();
    let dst_os = target_wt_dir.as_os_str();
    if exists {
        run_git_raw(
            member_repo_root,
            [
                OsStr::new("worktree"),
                OsStr::new("add"),
                dst_os,
                OsStr::new(branch_name),
            ],
        )
        .await
        .map_err(ConnectError::failed_precondition)?;
    } else {
        run_git_raw(
            member_repo_root,
            [
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("-b"),
                OsStr::new(branch_name),
                dst_os,
            ],
        )
        .await
        .map_err(ConnectError::failed_precondition)?;
    }
    Ok(())
}

async fn copy_top_level_workspace_files(project_root: &Path, umbrella_wt: &Path) {
    const TOP_FILES: &[&str] = &[
        "soramux.toml",
        "pnpm-workspace.yaml",
        "AGENTS.md",
        "CLAUDE.md",
        "package.json",
    ];
    for name in TOP_FILES {
        let src = project_root.join(name);
        let dst = umbrella_wt.join(name);
        if tokio::fs::metadata(&src).await.is_ok_and(|m| m.is_file()) {
            let _ = tokio::fs::copy(&src, &dst).await;
        }
    }
}

async fn run_approved_lifecycle_hooks(
    cwd: &Path,
    hooks: &[String],
    env_vars: &BTreeMap<String, String>,
) {
    for script in hooks {
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(script)
            .current_dir(cwd)
            .envs(env_vars)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        match tokio::time::timeout(HOOK_CMD_TIMEOUT, cmd.status()).await {
            Ok(Ok(status)) if status.success() => {}
            Ok(Ok(status)) => {
                tracing::warn!(
                    script,
                    code = ?status.code(),
                    "approved soramux.toml lifecycle hook exited non-zero"
                );
            }
            Ok(Err(error)) => {
                tracing::warn!(script, %error, "failed to execute soramux.toml lifecycle hook");
            }
            Err(_) => {
                tracing::warn!(script, "approved soramux.toml lifecycle hook timed out");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Automated Quota 429 Failover & `jiff::Timestamp` Reset Auto-Resume
// ---------------------------------------------------------------------------

/// Outcome computed by [`plan_quota_failover`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum QuotaFailoverPlan {
    /// Auto-failover is not enabled for this provider.
    Disabled,
    /// Rotate immediately to a healthy, authenticated fallback `AccountProfile`.
    SwitchToProfile {
        target_profile: Box<AccountProfile>,
        reason: String,
    },
    /// All candidate profiles are exhausted; pause and wake at `resume_at` (`jiff::Timestamp`).
    ScheduleResetResume {
        resume_at: jiff::Timestamp,
        reason: String,
    },
}

fn canonical_profile_provider_id(profile: &AccountProfile) -> String {
    let trimmed = profile.provider_id.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    profile
        .provider
        .as_known()
        .and_then(builtin_provider_id)
        .unwrap_or_default()
        .to_owned()
}

fn is_profile_authenticated(profile: &AccountProfile) -> bool {
    if profile.auth_ready {
        return true;
    }
    profile
        .status
        .as_option()
        .and_then(|st| st.auth_state.as_known())
        == Some(AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED)
}

fn is_rate_window_name(window_name: &str) -> bool {
    let lower = window_name.to_ascii_lowercase();
    !lower.contains("spend") && !lower.contains("credit")
}

fn is_profile_quota_healthy(
    snapshot: Option<&QuotaSnapshot>,
    proactive_threshold_percent: f64,
    now_unix_ms: i64,
) -> bool {
    let Some(snap) = snapshot else {
        return true;
    };
    if snap.rate_limited {
        // Still rate-limited unless every advertised rate window has already passed its reset time.
        let has_active_rate_limit = snap.windows.is_empty()
            || snap.windows.iter().any(|w| {
                is_rate_window_name(&w.window_name)
                    && (w.resets_at_unix_ms <= 0 || w.resets_at_unix_ms > now_unix_ms)
            });
        if has_active_rate_limit {
            return false;
        }
    }

    let effective_cap = if proactive_threshold_percent > 0.0 {
        proactive_threshold_percent
    } else {
        100.0
    };

    for win in &snap.windows {
        if !is_rate_window_name(&win.window_name) {
            continue;
        }
        if win.resets_at_unix_ms > 0 && win.resets_at_unix_ms <= now_unix_ms {
            continue;
        }
        if win.used_percent >= effective_cap {
            return false;
        }
    }
    true
}

/// Computes the earliest future quota reset [`jiff::Timestamp`] across `snapshots` relative to
/// `now_ts`, falling back to `now_ts + 5m` when no snapshot advertises a future reset window.
#[must_use]
pub(crate) fn compute_earliest_reset_timestamp(
    snapshots: &[&QuotaSnapshot],
    now_ts: jiff::Timestamp,
) -> jiff::Timestamp {
    let reference_unix_ms = now_ts.as_millisecond();
    let mut earliest: Option<jiff::Timestamp> = None;

    for snap in snapshots {
        for win in &snap.windows {
            if !is_rate_window_name(&win.window_name) || win.resets_at_unix_ms <= reference_unix_ms
            {
                continue;
            }
            if let Ok(candidate) = jiff::Timestamp::from_millisecond(win.resets_at_unix_ms) {
                earliest = Some(match earliest {
                    Some(prev) if prev <= candidate => prev,
                    _ => candidate,
                });
            }
        }
        if earliest.is_none()
            && snap.next_allowed_probe_unix_ms > reference_unix_ms
            && let Ok(candidate) =
                jiff::Timestamp::from_millisecond(snap.next_allowed_probe_unix_ms)
        {
            earliest = Some(candidate);
        }
    }

    earliest.unwrap_or_else(|| {
        now_ts
            .checked_add(jiff::SignedDuration::from_secs(DEFAULT_RESET_FALLBACK_SECS))
            .unwrap_or(now_ts)
    })
}

/// Pure, deterministic planner for 429 / proactive quota failover and reset auto-resume.
#[must_use]
pub(crate) fn plan_quota_failover(
    provider_id: &str,
    current_profile_id: &str,
    policy: &AccountFailoverPolicy,
    profiles: &[AccountProfile],
    snapshots_by_profile: &HashMap<String, QuotaSnapshot>,
    trigger_reason: &str,
    now_ts: jiff::Timestamp,
) -> QuotaFailoverPlan {
    if !policy.auto_switch_on_rate_limit && !policy.auto_resume_on_reset {
        return QuotaFailoverPlan::Disabled;
    }

    let now_unix_ms = now_ts.as_millisecond();
    let profile_by_id: HashMap<&str, &AccountProfile> = profiles
        .iter()
        .map(|p| (p.profile_id.as_str(), p))
        .collect();

    let ordered_candidate_ids: Vec<String> = if policy.fallback_profile_ids.is_empty() {
        profiles
            .iter()
            .filter(|p| {
                p.enabled
                    && p.profile_id != current_profile_id
                    && canonical_profile_provider_id(p) == provider_id
            })
            .map(|p| p.profile_id.clone())
            .collect()
    } else {
        policy
            .fallback_profile_ids
            .iter()
            .filter(|id| id.as_str() != current_profile_id)
            .cloned()
            .collect()
    };

    if policy.auto_switch_on_rate_limit {
        for candidate_id in &ordered_candidate_ids {
            let Some(candidate) = profile_by_id.get(candidate_id.as_str()).copied() else {
                continue;
            };
            if !candidate.enabled
                || canonical_profile_provider_id(candidate) != provider_id
                || !is_profile_authenticated(candidate)
            {
                continue;
            }
            let snap = snapshots_by_profile.get(candidate_id.as_str());
            if is_profile_quota_healthy(snap, policy.proactive_threshold_percent, now_unix_ms) {
                let reason = if trigger_reason.trim().is_empty() {
                    format!(
                        "rate limit reached on `{current_profile_id}`; switched to `{candidate_id}`"
                    )
                } else {
                    trigger_reason.trim().to_owned()
                };
                return QuotaFailoverPlan::SwitchToProfile {
                    target_profile: Box::new(candidate.clone()),
                    reason,
                };
            }
        }
    }

    if policy.auto_resume_on_reset {
        let mut relevant_snapshots: Vec<&QuotaSnapshot> = Vec::new();
        if let Some(cur_snap) = snapshots_by_profile.get(current_profile_id) {
            relevant_snapshots.push(cur_snap);
        }
        for candidate_id in &ordered_candidate_ids {
            if let Some(snap) = snapshots_by_profile.get(candidate_id.as_str()) {
                relevant_snapshots.push(snap);
            }
        }
        let resume_at = compute_earliest_reset_timestamp(&relevant_snapshots, now_ts);
        let reason = if trigger_reason.trim().is_empty() {
            "all fallback profiles exhausted; scheduled auto-resume on quota reset".to_owned()
        } else {
            trigger_reason.trim().to_owned()
        };
        return QuotaFailoverPlan::ScheduleResetResume { resume_at, reason };
    }

    QuotaFailoverPlan::Disabled
}

/// Validates an [`AccountFailoverPolicy`] before persisting it via `SetAccountFailoverPolicy`.
pub(crate) fn validate_failover_policy_input(
    policy: &AccountFailoverPolicy,
) -> Result<String, ConnectError> {
    let provider_id = policy.provider_id.trim();
    if provider_id.is_empty() {
        return Err(ConnectError::invalid_argument("provider_id is required"));
    }
    if provider_id != "*" && ProviderId::parse(provider_id).is_err() {
        return Err(ConnectError::invalid_argument(format!(
            "provider_id `{provider_id}` must be `*` or a canonical provider id"
        )));
    }
    let threshold = policy.proactive_threshold_percent;
    if !threshold.is_finite() || !(0.0..=100.0).contains(&threshold) {
        return Err(ConnectError::invalid_argument(
            "proactive_threshold_percent must be finite and within 0.0..=100.0",
        ));
    }
    Ok(provider_id.to_owned())
}

/// Evaluates quota failover for `session_id` (callable on HTTP 429 or quota snapshot updates):
/// selects the next healthy authenticated [`AccountProfile`], switches the session account (live
/// `SessionActor` or persisted `SessionStore`), or schedules a Tokio wakeup timer using
/// [`jiff::Timestamp`] when all fallbacks are exhausted and `auto_resume_on_reset == true`,
/// publishing [`Payload::QuotaFailoverTriggered`].
#[allow(
    clippy::too_many_lines,
    reason = "evaluates failover policy, rotates live or stored session account, schedules jiff reset timer, and emits event"
)]
/// Spawns the deferred "quota window reset" wake-up for a session.
///
/// This is deliberately a plain (non-`async`) function rather than an inline
/// `tokio::spawn` inside [`evaluate_quota_failover`]: the spawned task calls
/// `evaluate_quota_failover` again, and spawning it from within that async
/// function's own body makes the compiler unable to prove the recursive future
/// is `Send` (auto-trait cycle). Keeping the spawn behind a sync fn boundary
/// breaks the cycle.
fn spawn_quota_reset_timer(
    ctx: &SharedCtx,
    session_id: String,
    provider_id: String,
    from_profile_id: String,
    sleep_dur: Duration,
) {
    let ctx_timer = SharedCtx::clone(ctx);
    let shutdown = ctx.shutdown.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = shutdown.cancelled() => {}
            () = tokio::time::sleep(sleep_dur) => {
                let wake_now = jiff::Timestamp::now();
                // Attempt to fail over to any newly reset profile or notify wakeup.
                if let Ok(None) = evaluate_quota_failover(
                    &ctx_timer,
                    &session_id,
                    "quota window reset timer elapsed",
                    wake_now,
                ).await {
                    ctx_timer.publish(Payload::QuotaFailoverTriggered(Box::new(
                        QuotaFailoverTriggered {
                            session_id,
                            provider_id,
                            from_profile_id: from_profile_id.clone(),
                            to_profile_id: from_profile_id,
                            scheduled_resume_unix_ms: wake_now.as_millisecond(),
                            reason: "quota reset timer elapsed; resuming session".to_owned(),
                            ..Default::default()
                        },
                    )));
                }
            }
        }
    });
}

/// Loads the enabled account profiles for `provider_id` plus their cached quota
/// snapshots (including the session's current profile, which may be disabled).
async fn load_failover_candidates(
    ctx: &SharedCtx,
    provider_id: &str,
    current_profile_id: &str,
) -> DaemonResult<(Vec<AccountProfile>, HashMap<String, QuotaSnapshot>)> {
    let profiles = if let Ok(accounts_actor) = ctx.accounts() {
        call(
            &accounts_actor,
            |r| AccountQuotaMsg::ListProfiles {
                provider_filter: None,
                provider_id_filter: Some(provider_id.to_owned()),
                enabled_only: true,
                reply: r,
            },
            None,
        )
        .await
        .unwrap_or_default()
    } else {
        ctx.sqlite.list_profiles(None).await?
    };

    let mut snapshots_by_profile = HashMap::new();
    for prof in &profiles {
        if let Ok(Some(entry)) = ctx.hot.get_quota_cache(&prof.profile_id).await
            && let Ok(decoded) = QuotaSnapshot::decode_from_slice(&entry.encoded_snapshot)
        {
            snapshots_by_profile.insert(prof.profile_id.clone(), decoded);
        }
    }
    if !current_profile_id.is_empty()
        && !snapshots_by_profile.contains_key(current_profile_id)
        && let Ok(Some(entry)) = ctx.hot.get_quota_cache(current_profile_id).await
        && let Ok(decoded) = QuotaSnapshot::decode_from_slice(&entry.encoded_snapshot)
    {
        snapshots_by_profile.insert(current_profile_id.to_owned(), decoded);
    }
    Ok((profiles, snapshots_by_profile))
}

pub(crate) async fn evaluate_quota_failover(
    ctx: &SharedCtx,
    session_id: &str,
    trigger_reason: &str,
    now_ts: jiff::Timestamp,
) -> DaemonResult<Option<QuotaFailoverTriggered>> {
    let Some(mut session) = ctx.sqlite.get_session(session_id).await? else {
        return Err(DaemonError::not_found(format!(
            "session `{session_id}` not found"
        )));
    };
    let provider_id = if session.provider_id.trim().is_empty() {
        session
            .provider
            .as_known()
            .and_then(builtin_provider_id)
            .unwrap_or_default()
            .to_owned()
    } else {
        session.provider_id.trim().to_owned()
    };
    if provider_id.is_empty() {
        return Ok(None);
    }

    let policy = match ctx.sqlite.get_account_failover_policy(&provider_id).await? {
        Some(p) => Some(p),
        None => ctx.sqlite.get_account_failover_policy("*").await?,
    };
    let Some(policy) = policy else {
        return Ok(None);
    };

    let (profiles, snapshots_by_profile) =
        load_failover_candidates(ctx, &provider_id, &session.profile_id).await?;

    let from_profile_id = session.profile_id.clone();
    match plan_quota_failover(
        &provider_id,
        &from_profile_id,
        &policy,
        &profiles,
        &snapshots_by_profile,
        trigger_reason,
        now_ts,
    ) {
        QuotaFailoverPlan::Disabled => Ok(None),
        QuotaFailoverPlan::SwitchToProfile {
            target_profile,
            reason,
        } => {
            let to_profile_id = target_profile.profile_id.clone();
            if let Ok(live) = crate::rpc::session::live_session(ctx, session_id).await {
                let timeout = ctx.tunables.agent_start_timeout + Duration::from_secs(30);
                let _ = call(
                    &live,
                    |r| SessionMsg::SwitchAccount {
                        profile: target_profile,
                        auto_resume: true,
                        reply: r,
                    },
                    Some(timeout),
                )
                .await?;
            } else {
                session.profile_id.clone_from(&to_profile_id);
                session.updated_unix_ms = now_ts.as_millisecond();
                ctx.sqlite.upsert_session(&session, None, None).await?;
                ctx.publish(Payload::SessionUpserted(Box::new(session)));
            }

            let event = QuotaFailoverTriggered {
                session_id: session_id.to_owned(),
                provider_id,
                from_profile_id,
                to_profile_id,
                scheduled_resume_unix_ms: 0,
                reason,
                ..Default::default()
            };
            ctx.publish(Payload::QuotaFailoverTriggered(Box::new(event.clone())));
            Ok(Some(event))
        }
        QuotaFailoverPlan::ScheduleResetResume { resume_at, reason } => {
            let scheduled_ms = resume_at.as_millisecond();
            let signed_delay = resume_at.duration_since(now_ts);
            let sleep_dur = Duration::try_from(signed_delay).unwrap_or(Duration::ZERO);

            spawn_quota_reset_timer(
                ctx,
                session_id.to_owned(),
                provider_id.clone(),
                from_profile_id.clone(),
                sleep_dur,
            );

            let event = QuotaFailoverTriggered {
                session_id: session_id.to_owned(),
                provider_id,
                from_profile_id,
                to_profile_id: String::new(),
                scheduled_resume_unix_ms: scheduled_ms,
                reason,
                ..Default::default()
            };
            ctx.publish(Payload::QuotaFailoverTriggered(Box::new(event.clone())));
            Ok(Some(event))
        }
    }
}
