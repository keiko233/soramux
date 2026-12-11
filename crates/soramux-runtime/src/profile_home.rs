//! Dual-tier provider home preparation (ADR 0012 §4.1) and ADR 0015 skill projection.
//!
//! A provider instance may share non-credential state (config, skills, rules, MCP settings) from
//! a host `provider_home_dir` while keeping credential artifacts strictly inside its dedicated
//! `isolated_config_dir`. Non-credential top-level entries are symlinked into the isolated home;
//! credential entries listed by [`soramux_core::runtime::provider_isolated_entry_names`] are never
//! linked, and existing isolated entries are never overwritten (including broken symlinks).
//!
//! ADR 0015 adds **merge-directory projection** for skill directories: every intermediate symlink
//! from `isolated_config_dir` down to the target skill directory is unwrapped with `remove_file`
//! (never `remove_dir_all`) and replaced by a real `0o700` directory whose non-overlapping host
//! children are symlinked back. Managed skills are copied into the verified directory; user skills
//! are symlinked. Writing is refused when the isolated profile overlaps a host provider home.

use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use soramux_core::integration::HOST_OVERLAP_WARNING;
use soramux_core::proto::{AgentProvider, IntegrationArtifactState};
use soramux_core::runtime::provider_isolated_entry_names;
use tokio::io::AsyncWriteExt as _;

use crate::RuntimeError;
use crate::integration;

/// Mode applied to the isolated profile directory on Unix.
#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;

/// OS metadata files that are never shared.
const ALWAYS_SKIPPED_ENTRIES: &[&str] = &[".DS_Store"];

/// Antigravity keeps its configuration inside a `.gemini` directory.
const ANTIGRAVITY_GEMINI_DIR: &str = ".gemini";

/// Antigravity credential files nested inside `.gemini` that must never be symlinked (ADR 0012
/// §4.1).
const ANTIGRAVITY_CREDENTIAL_ENTRIES: &[&str] = &["oauth_creds.json", "google_accounts.json"];

/// Content written into a fresh Codex `config.toml` so credentials land in `auth.json` instead of
/// an OS keyring (ADR 0012 §4.1).
const CODEX_CONFIG_TOML: &str = "cli_auth_credentials_store = \"file\"\n";

/// Mode applied to real merge directories on Unix.
#[cfg(unix)]
const MERGE_DIR_MODE: u32 = 0o700;

/// Names that are never projected as user skills.
const NON_SKILL_ENTRIES: &[&str] = &[".DS_Store"];

/// Returns the provider's host skill directory relative to its provider home (ADR 0015 §3.1).
///
/// # Codex verification note
///
/// Upstream Codex (2025-12) scans `$CODEX_HOME/skills` **and** `$HOME/.agents/skills`; the latter
/// is not relocated by `CODEX_HOME` (codex-rs `skills/loader.rs`). The ADR 0015 matrix pins
/// `host_skill_subdir = "skills"`, which is correct for the profile-isolated `$CODEX_HOME` path and
/// for an operator's explicit `scope = HOST` install under `~/.codex/skills`; host-scope users who
/// rely on `~/.agents/skills` must install there manually until the matrix is revisited.
#[must_use]
pub const fn host_skill_subdir(provider: AgentProvider) -> Option<&'static str> {
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE
        | AgentProvider::AGENT_PROVIDER_CODEX
        | AgentProvider::AGENT_PROVIDER_OPENCODE
        | AgentProvider::AGENT_PROVIDER_CURSOR => Some("skills"),
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => Some("config/skills"),
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => None,
    }
}

/// Returns the provider's isolated skill directory relative to `isolated_config_dir`
/// (ADR 0015 §3.1).
///
/// `OpenCode` uses `opencode/skills` because `XDG_CONFIG_HOME = isolated_config_dir` and the host
/// provider home is `~/.config/opencode` (host skills live at `opencode/skills`, not `skills`).
#[must_use]
pub const fn isolated_skill_subdir(provider: AgentProvider) -> Option<&'static str> {
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE | AgentProvider::AGENT_PROVIDER_CODEX => {
            Some("skills")
        }
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => Some(".gemini/config/skills"),
        AgentProvider::AGENT_PROVIDER_OPENCODE => Some("opencode/skills"),
        // Cursor cannot be isolated via env vars; its skills are host-only in v1.
        AgentProvider::AGENT_PROVIDER_CURSOR
        | AgentProvider::AGENT_PROVIDER_CUSTOM
        | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => None,
    }
}

/// Everything needed to project managed and user skills into a profile.
#[derive(Debug, Clone)]
pub struct ProfileSkillsSpec {
    /// `AccountProfile.provider`.
    pub provider: AgentProvider,
    /// Skill directory relative to `isolated_config_dir` for custom agents
    /// (`[custom_agents.<slug>].skill_dir`, default `skills`) and the agent's crate directory.
    pub custom_skill_subdir: Option<PathBuf>,
    /// Profile's `isolated_config_dir`.
    pub isolated_config_dir: PathBuf,
    /// Profile's `provider_home_dir`, if configured.
    pub provider_home_dir: Option<PathBuf>,
    /// Overrides `$HOME` for the host-default-home overlap check (tests inject a fake home).
    pub home: Option<PathBuf>,
}

impl ProfileSkillsSpec {
    /// Builds a spec using the process `$HOME` for the host-default-home guard.
    #[must_use]
    pub fn new(
        provider: AgentProvider,
        isolated_config_dir: impl Into<PathBuf>,
        provider_home_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            provider,
            custom_skill_subdir: None,
            isolated_config_dir: isolated_config_dir.into(),
            provider_home_dir,
            home: env::var_os("HOME").map(PathBuf::from),
        }
    }

    /// Builds a spec for a custom agent with an explicit skill directory relative to
    /// `<isolated_config_dir>/agents/<slug>/`.
    #[must_use]
    pub fn for_custom_agent(
        isolated_config_dir: impl Into<PathBuf>,
        agent_slug: &str,
        skill_subdir: &str,
        provider_home_dir: Option<PathBuf>,
    ) -> Option<Self> {
        let skill_subdir = skill_subdir.trim();
        if skill_subdir.is_empty() {
            return None;
        }
        let isolated = isolated_config_dir.into();
        Some(Self {
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
            custom_skill_subdir: Some(PathBuf::from("agents").join(agent_slug).join(skill_subdir)),
            isolated_config_dir: isolated,
            provider_home_dir,
            home: env::var_os("HOME").map(PathBuf::from),
        })
    }

    /// Skill directory relative to `isolated_config_dir` (`None` when the provider has none).
    #[must_use]
    pub fn isolated_skill_relative(&self) -> Option<&Path> {
        self.custom_skill_subdir
            .as_deref()
            .or_else(|| isolated_skill_subdir(self.provider).map(Path::new))
    }
}

fn host_skill_relative(spec: &ProfileSkillsSpec) -> &str {
    if spec.custom_skill_subdir.is_some() {
        return "skills";
    }
    host_skill_subdir(spec.provider).unwrap_or("")
}

/// Result of [`prepare_profile_skills`] / [`remove_profile_skills`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSkillsReport {
    /// `true` when the profile overlaps a host provider home and no skill was written.
    pub host_overlap: bool,
    /// Per-skill artifact state.
    pub artifacts: Vec<integration::SkillArtifact>,
    /// Human-readable warnings (currently the [`HOST_OVERLAP_WARNING`]).
    pub warnings: Vec<String>,
}

impl ProfileSkillsReport {
    /// Converts every artifact to the wire `IntegrationArtifactStatus` message.
    #[must_use]
    pub fn artifacts_to_proto(&self) -> Vec<soramux_core::proto::IntegrationArtifactStatus> {
        self.artifacts
            .iter()
            .map(integration::SkillArtifact::to_proto)
            .collect()
    }
}

/// Copy-materializes managed skills and symlinks user skills into an isolated profile
/// (ADR 0015 §5.2).
///
/// The target directory is `<isolated_config_dir>/<isolated_skill_subdir>`. Every intermediate
/// symlink from the isolated root to that target is unwrapped into a real merge directory; host
/// siblings are symlinked back unless they collide with a managed name. When the profile overlaps
/// a host provider home nothing is written and `host_overlap = true` is reported.
///
/// Callers MUST hold the per-`profile_id` lock; this function itself performs no locking.
///
/// # Errors
/// Returns [`RuntimeError::Io`] for filesystem failures during unwrapping or materialization, and
/// [`RuntimeError::Precondition`] when a resolved ancestor escapes confinement (a safety refusal).
pub async fn prepare_profile_skills(
    spec: &ProfileSkillsSpec,
) -> Result<ProfileSkillsReport, RuntimeError> {
    let Some(isolated_relative) = spec.isolated_skill_relative() else {
        return Ok(ProfileSkillsReport {
            host_overlap: false,
            artifacts: Vec::new(),
            warnings: Vec::new(),
        });
    };
    let host_relative = host_skill_relative(spec);

    let overlap = detect_host_overlap(spec).await?;
    if overlap.host_overlap {
        let target = spec.isolated_config_dir.join(isolated_relative);
        let artifacts = BUNDLED_SKILL_NAMES
            .iter()
            .map(|name| skipped_host_overlap(name, &target.join(name), "refusing to write skills"))
            .collect();
        return Ok(ProfileSkillsReport {
            host_overlap: true,
            artifacts,
            warnings: vec![HOST_OVERLAP_WARNING.to_owned()],
        });
    }

    ensure_private_dir(&spec.isolated_config_dir).await?;
    let isolated_canonical = canonicalize(&spec.isolated_config_dir).await?;
    let host_source_root = host_skill_source(spec, host_relative).await?;
    let host_target = host_skill_target(spec, host_relative).await?;
    let target_rel = Path::new(isolated_relative);
    // Build everything on the canonical profile root so `strip_prefix`/confinement checks compare
    // like-for-like even when the configured path contained `..` or symlinked components.
    let target = isolated_canonical.join(target_rel);
    // Custom agents may configure a nested skill dir; create its ancestor chain before the
    // symlink-unwrapping pass walks it.
    if let Some(parent) = target.parent()
        && parent.starts_with(&isolated_canonical)
        && !parent.as_os_str().is_empty()
    {
        ensure_private_dir(parent).await?;
    }

    unwrap_ancestors(
        spec.provider,
        &isolated_canonical,
        &isolated_canonical,
        target_rel,
        host_target.as_deref(),
        overlap.forbidden_roots.as_slice(),
        overlap.merge_roots.as_slice(),
    )
    .await?;
    verify_confinement(
        &isolated_canonical,
        &target,
        overlap.forbidden_roots.as_slice(),
    )
    .await?;

    ensure_private_dir(&target).await?;
    // Re-verify now that the target itself exists (and is a real directory, not a symlink).
    verify_confinement(
        &isolated_canonical,
        &target,
        overlap.forbidden_roots.as_slice(),
    )
    .await?;
    project_user_skills(
        &target,
        host_source_root.as_deref(),
        isolated_canonical.as_path(),
    )
    .await?;
    let report = integration::materialize_bundled_skills(&target).await?;
    Ok(ProfileSkillsReport {
        host_overlap: false,
        artifacts: report.artifacts,
        warnings: Vec::new(),
    })
}

/// Removes managed skills from an isolated profile, leaving user skills untouched
/// (ADR 0015 §5.2 / §5.4).
///
/// Host-overlapping profiles are never modified.
///
/// Callers MUST hold the per-`profile_id` lock.
///
/// # Errors
/// Returns [`RuntimeError::Io`] when reading or removing managed skill directories fails.
pub async fn remove_profile_skills(
    spec: &ProfileSkillsSpec,
) -> Result<ProfileSkillsReport, RuntimeError> {
    let Some(isolated_relative) = spec.isolated_skill_relative() else {
        return Ok(ProfileSkillsReport {
            host_overlap: false,
            artifacts: Vec::new(),
            warnings: Vec::new(),
        });
    };
    let overlap = detect_host_overlap(spec).await?;
    if overlap.host_overlap {
        let target = spec.isolated_config_dir.join(isolated_relative);
        let artifacts = BUNDLED_SKILL_NAMES
            .iter()
            .map(|name| skipped_host_overlap(name, &target.join(name), "refusing to remove skills"))
            .collect();
        return Ok(ProfileSkillsReport {
            host_overlap: true,
            artifacts,
            warnings: vec![HOST_OVERLAP_WARNING.to_owned()],
        });
    }
    let target = spec.isolated_config_dir.join(isolated_relative);
    // Never delete through a legacy symlink that escapes the profile (it could point at host
    // provider skills); uninstall is only safe after the merge directory exists for real.
    let isolated_canonical = canonical_or_lexical(&spec.isolated_config_dir).await?;
    verify_confinement(
        &isolated_canonical,
        &isolated_canonical.join(isolated_relative),
        overlap.forbidden_roots.as_slice(),
    )
    .await?;
    let report = integration::remove_bundled_skills(&target).await?;
    Ok(ProfileSkillsReport {
        host_overlap: false,
        artifacts: report.artifacts,
        warnings: Vec::new(),
    })
}

/// Inspects managed skill state without writing.
///
/// # Errors
/// Returns [`RuntimeError::Io`] when marker/directory reads fail.
pub async fn profile_skills_status(
    spec: &ProfileSkillsSpec,
) -> Result<ProfileSkillsReport, RuntimeError> {
    let Some(isolated_relative) = spec.isolated_skill_relative() else {
        return Ok(ProfileSkillsReport {
            host_overlap: false,
            artifacts: Vec::new(),
            warnings: Vec::new(),
        });
    };
    let overlap = detect_host_overlap(spec).await?;
    let target = spec.isolated_config_dir.join(isolated_relative);
    if overlap.host_overlap {
        let artifacts = BUNDLED_SKILL_NAMES
            .iter()
            .map(|name| skipped_host_overlap(name, &target.join(name), "auto-install is refused"))
            .collect();
        return Ok(ProfileSkillsReport {
            host_overlap: true,
            artifacts,
            warnings: vec![HOST_OVERLAP_WARNING.to_owned()],
        });
    }
    let report = integration::inspect_bundled_skills(&target).await?;
    Ok(ProfileSkillsReport {
        host_overlap: false,
        artifacts: report.artifacts,
        warnings: Vec::new(),
    })
}

/// Returns `$HOME/<default_provider_home_rel_path>/<host_skill_subdir>` for a provider.
///
/// `None` for providers without a built-in host home or skill directory (custom agents).
#[must_use]
pub fn host_skills_dir(home: &Path, provider: AgentProvider) -> Option<PathBuf> {
    let home_rel = soramux_core::runtime::default_provider_home_rel_path(provider)?;
    let skill_rel = host_skill_subdir(provider)?;
    Some(home.join(home_rel).join(skill_rel))
}

/// Prepares `isolated_config_dir` for a provider instance using dual-tier home isolation
/// (ADR 0012 §4.1).
///
/// The directory is created if missing and chmod `0o700` on Unix. When `provider_home_dir` is a
/// non-empty existing directory different from `isolated_config_dir`, non-credential top-level
/// entries are symlinked into the isolated directory without overwriting anything that already
/// exists. A missing `provider_home_dir` is not an error (the isolated directory simply stays
/// empty). When both paths point at the same directory the call is a safe no-op (direct host-home
/// mode).
///
/// Codex profiles additionally receive a `config.toml` containing
/// `cli_auth_credentials_store = "file"` when none exists yet.
///
/// # Errors
/// Returns [`RuntimeError::Io`] when creating the isolated directory, reading the base directory,
/// or creating a symlink fails.
pub async fn prepare_isolated_profile_dir(
    provider: AgentProvider,
    isolated_config_dir: &Path,
    provider_home_dir: Option<&Path>,
) -> Result<(), RuntimeError> {
    prepare_isolated_profile_dir_with_home(
        provider,
        isolated_config_dir,
        provider_home_dir,
        env::var_os("HOME").as_deref(),
    )
    .await
}

async fn prepare_isolated_profile_dir_with_home(
    provider: AgentProvider,
    isolated_config_dir: &Path,
    provider_home_dir: Option<&Path>,
    home: Option<&OsStr>,
) -> Result<(), RuntimeError> {
    ensure_private_dir(isolated_config_dir).await?;

    if let Some(base) = provider_home_dir
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| expand_home_with(path, home))
        .filter(|path| path.is_dir())
        && !same_directory(&base, isolated_config_dir).await
    {
        let antigravity_gemini_dir = if provider == AgentProvider::AGENT_PROVIDER_ANTIGRAVITY {
            antigravity_gemini_dir(&base).await
        } else {
            None
        };
        if let Some(gemini_dir) = antigravity_gemini_dir {
            prepare_antigravity_gemini_dir(&gemini_dir, isolated_config_dir).await?;
        } else if provider == AgentProvider::AGENT_PROVIDER_OPENCODE {
            // `XDG_CONFIG_HOME` is the isolated dir while the host provider home is
            // `~/.config/opencode`; project host entries into `<isolated>/opencode/`.
            prepare_opencode_dir(&base, isolated_config_dir).await?;
        } else {
            link_top_level_entries(provider, &base, isolated_config_dir).await?;
        }
    }

    if provider == AgentProvider::AGENT_PROVIDER_CODEX {
        ensure_codex_config_toml(isolated_config_dir).await?;
    }

    Ok(())
}

/// Creates `path` (if needed) and tightens it to `0o700` on Unix.
async fn ensure_private_dir(path: &Path) -> Result<(), RuntimeError> {
    tokio::fs::create_dir_all(path)
        .await
        .map_err(|e| RuntimeError::io(format!("create dir `{}`", path.display()), e))?;
    set_private_permissions(path).await
}

#[cfg(unix)]
async fn set_private_permissions(path: &Path) -> Result<(), RuntimeError> {
    use std::os::unix::fs::PermissionsExt as _;

    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(PRIVATE_DIR_MODE))
        .await
        .map_err(|e| RuntimeError::io(format!("chmod `{}`", path.display()), e))
}

#[cfg(not(unix))]
#[allow(
    clippy::unused_async,
    reason = "keeps the same async signature as the Unix implementation"
)]
async fn set_private_permissions(path: &Path) -> Result<(), RuntimeError> {
    let _ = path;
    Ok(())
}

fn expand_home_with(path: &Path, home: Option<&OsStr>) -> PathBuf {
    let Some(home) = home else {
        return path.to_path_buf();
    };
    match path.to_str() {
        Some("~") => PathBuf::from(home),
        Some(raw) => raw
            .strip_prefix("~/")
            .map_or_else(|| path.to_path_buf(), |rest| PathBuf::from(home).join(rest)),
        None => path.to_path_buf(),
    }
}

/// Bundled skill directory names (kept in sync with `soramux_core::integration::BUNDLED_SKILLS`).
const BUNDLED_SKILL_NAMES: &[&str] =
    &["soramux-orchestration", "soramux-tasks", "soramux-worktree"];

fn skipped_host_overlap(name: &str, path: &Path, detail: &str) -> integration::SkillArtifact {
    integration::SkillArtifact {
        name: name.to_owned(),
        path: path.to_path_buf(),
        state: IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_SKIPPED_HOST_OVERLAP,
        detail: format!("profile overlaps a host provider home; {detail}"),
    }
}

/// Host paths a profile must never write into.
#[expect(
    clippy::struct_field_names,
    reason = "`host_overlap` is the public report concept mirrored here for clarity"
)]
#[derive(Debug, Default)]
struct HostOverlap {
    host_overlap: bool,
    forbidden_roots: Vec<PathBuf>,
    /// Host roots whose existing directories may be used as (read-only) merge sources.
    merge_roots: Vec<PathBuf>,
}

/// Detects overlap with `provider_home_dir`, `$HOME/<default rel path>`, and Antigravity's host
/// gemini directory (ADR 0015 §5.2).
async fn detect_host_overlap(spec: &ProfileSkillsSpec) -> Result<HostOverlap, RuntimeError> {
    let isolated = canonical_or_lexical(&spec.isolated_config_dir).await?;
    let mut host_roots = Vec::new();
    if let Some(provider_home) = spec
        .provider_home_dir
        .as_deref()
        .filter(|path| !path.as_os_str().is_empty())
    {
        host_roots.push(expand_home(provider_home, spec.home.as_deref()));
    }
    if let Some(rel) = soramux_core::runtime::default_provider_home_rel_path(spec.provider)
        && let Some(home) = spec.home.as_deref()
    {
        host_roots.push(home.join(rel));
    }

    let mut forbidden = Vec::new();
    let mut merge = Vec::new();
    let mut host_overlap = false;
    for root in host_roots {
        let canonical_root = canonical_or_lexical(&root).await?;
        merge.push(canonical_root.clone());
        forbidden.push(canonical_root.clone());
        if paths_overlap(&isolated, &canonical_root) {
            host_overlap = true;
        }
    }
    if spec.provider == AgentProvider::AGENT_PROVIDER_ANTIGRAVITY
        && let Some(home) = spec.home.as_deref()
    {
        // A profile that points straight at host `~/.gemini` (or nests under it) must be refused
        // before any `config/skills` write. Compare against the host gemini root itself rather than
        // the profile's computed gemini dir, so an ordinary `<profile>/.gemini` is never flagged.
        let host_gemini = home.join(ANTIGRAVITY_GEMINI_DIR);
        let canonical_gemini = canonical_or_lexical(&host_gemini).await?;
        merge.push(canonical_gemini.clone());
        forbidden.push(canonical_gemini.clone());
        if isolated.starts_with(&canonical_gemini) || canonical_gemini.starts_with(&isolated) {
            host_overlap = true;
        }
    }
    Ok(HostOverlap {
        host_overlap,
        forbidden_roots: forbidden,
        merge_roots: merge,
    })
}

/// `true` when either canonical path equals, contains, or is nested inside the other.
fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

/// Canonicalizes the longest existing prefix of `path`, then appends the missing components.
///
/// A profile directory may not exist yet (the daemon creates it on demand), but the overlap guard
/// must still see that it is lexically nested under a host provider home.
async fn canonical_or_lexical(path: &Path) -> Result<PathBuf, RuntimeError> {
    let mut missing = Vec::new();
    let mut current = path;
    loop {
        match tokio::fs::canonicalize(current).await {
            Ok(mut canonical) => {
                for component in missing.into_iter().rev() {
                    canonical.push(component);
                }
                return Ok(canonical);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let Some(parent) = current.parent() else {
                    return Ok(path.to_path_buf());
                };
                if let Some(name) = current.file_name() {
                    missing.push(name.to_os_string());
                }
                current = parent;
            }
            Err(e) => {
                return Err(RuntimeError::io(
                    format!("canonicalize `{}`", current.display()),
                    e,
                ));
            }
        }
    }
}

fn expand_home(path: &Path, home: Option<&Path>) -> PathBuf {
    let Some(home) = home else {
        return path.to_path_buf();
    };
    match path.to_str() {
        Some("~") => home.to_path_buf(),
        Some(raw) => raw
            .strip_prefix("~/")
            .map_or_else(|| path.to_path_buf(), |rest| home.join(rest)),
        None => path.to_path_buf(),
    }
}

/// Canonicalizes a path, returning `None` when it does not exist.
async fn canonicalize_existing(path: &Path) -> Result<Option<PathBuf>, RuntimeError> {
    match tokio::fs::canonicalize(path).await {
        Ok(path) => Ok(Some(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(RuntimeError::io(
            format!("canonicalize `{}`", path.display()),
            e,
        )),
    }
}

/// Canonicalizes a path that is required to exist.
async fn canonicalize(path: &Path) -> Result<PathBuf, RuntimeError> {
    tokio::fs::canonicalize(path)
        .await
        .map_err(|e| RuntimeError::io(format!("canonicalize `{}`", path.display()), e))
}

/// The host directory user skills should be symlinked from, if the provider home exists.
async fn host_skill_source(
    spec: &ProfileSkillsSpec,
    host_relative: &str,
) -> Result<Option<PathBuf>, RuntimeError> {
    let Some(provider_home) = spec
        .provider_home_dir
        .as_deref()
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| expand_home(path, spec.home.as_deref()))
    else {
        return Ok(None);
    };
    let candidate = match spec.provider {
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => {
            let Some(gemini_root) = find_antigravity_gemini_dir(&provider_home).await? else {
                return Ok(None);
            };
            gemini_root.join(host_relative)
        }
        _ => provider_home.join(host_relative),
    };
    Ok(tokio::fs::metadata(&candidate)
        .await
        .is_ok_and(|meta| meta.is_dir())
        .then_some(candidate))
}

/// Resolves Antigravity's gemini root: `base` itself when it is `.gemini`, else its `.gemini`
/// child when present, else `base` (a bare state directory).
async fn find_antigravity_gemini_dir(base: &Path) -> Result<Option<PathBuf>, RuntimeError> {
    if base.file_name() == Some(OsStr::new(ANTIGRAVITY_GEMINI_DIR)) {
        return Ok(Some(base.to_path_buf()));
    }
    let nested = base.join(ANTIGRAVITY_GEMINI_DIR);
    Ok(tokio::fs::metadata(&nested)
        .await
        .is_ok_and(|meta| meta.is_dir())
        .then_some(nested)
        .or_else(|| Some(base.to_path_buf())))
}

/// Walks each intermediate component of `relative` under `root`, unwrapping symlinks into merge
/// directories whose non-overlapping host children are linked back.
///
/// `host_target` is the host skill directory path (whether or not user skills exist there). It is
/// used to link host siblings when a legacy symlink's target is unavailable.
async fn unwrap_ancestors(
    provider: AgentProvider,
    root: &Path,
    root_canonical: &Path,
    relative: &Path,
    host_target: Option<&Path>,
    forbidden: &[PathBuf],
    merge_roots: &[PathBuf],
) -> Result<(), RuntimeError> {
    let mut current = root.to_path_buf();
    let components: Vec<_> = relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(name) => Some(name.to_os_string()),
            _ => None,
        })
        .collect();
    let total = components.len();

    for (index, name) in components.iter().enumerate() {
        let next = current.join(name);
        let is_last = index + 1 == total;
        let next_name = components.get(index + 1).map(|name| name.to_string_lossy());
        match tokio::fs::symlink_metadata(&next).await {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let link_target = tokio::fs::read_link(&next)
                    .await
                    .map_err(|e| RuntimeError::io(format!("read link `{}`", next.display()), e))?;
                let resolved = resolve_link(&next, &link_target).await?;
                // A legacy link may point at host provider state (that is exactly what the ADR
                // unwraps) or stay inside the profile. Refuse arbitrary external targets so
                // removing the link never hides unrelated user data.
                let mergeable = resolved.as_deref().is_none_or(|resolved| {
                    resolved.starts_with(root_canonical)
                        || merge_roots
                            .iter()
                            .chain(forbidden)
                            .any(|root| resolved.starts_with(root))
                });
                if !mergeable {
                    return Err(RuntimeError::Precondition(format!(
                        "refusing to unwrap `{}`: symlink resolves outside the isolated profile and is not a host provider directory",
                        next.display()
                    )));
                }
                tokio::fs::remove_file(&next).await.map_err(|e| {
                    RuntimeError::io(format!("remove symlink `{}`", next.display()), e)
                })?;
                tokio::fs::create_dir_all(&next)
                    .await
                    .map_err(|e| RuntimeError::io(format!("create dir `{}`", next.display()), e))?;
                set_merge_dir_mode(&next).await?;
                if !is_last {
                    // Prefer the link's own target (it may be an explicit host state dir), but
                    // fall back to the aligned host ancestor so a wholesale `.gemini` legacy link
                    // still preserves `config/rules` and `config/mcp_config.json`.
                    let source = resolved.clone().or_else(|| {
                        host_target.and_then(|host_target| {
                            host_ancestor_for(host_target, relative, index + 1)
                        })
                    });
                    if let Some(source) = source.as_deref() {
                        merge_link_children(provider, source, &next, next_name.as_deref()).await?;
                    }
                }
            }
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(RuntimeError::Precondition(format!(
                    "`{}` exists and is not a directory",
                    next.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tokio::fs::create_dir_all(&next)
                    .await
                    .map_err(|e| RuntimeError::io(format!("create dir `{}`", next.display()), e))?;
                set_merge_dir_mode(&next).await?;
                if !is_last
                    && let Some(source) = host_target
                        .and_then(|host_target| host_ancestor_for(host_target, relative, index + 1))
                {
                    merge_link_children(provider, &source, &next, next_name.as_deref()).await?;
                }
            }
            Err(e) => {
                return Err(RuntimeError::io(format!("stat `{}`", next.display()), e));
            }
        }
        current = next;
    }
    Ok(())
}

/// Resolves a symlink target to its canonical form when it exists.
async fn resolve_link(link: &Path, target: &Path) -> Result<Option<PathBuf>, RuntimeError> {
    let absolute = if target.is_absolute() {
        target.to_path_buf()
    } else {
        link.parent().unwrap_or(link).join(target)
    };
    canonicalize_existing(&absolute).await
}

/// Host path aligned with target component `index` (the number of target components already built).
///
/// Both the target and host skill paths end in the same skill subdir, so dropping the same number
/// of trailing components from each yields the matching ancestor (Antigravity's extra `config`
/// segment is swallowed by the target's `.gemini` prefix).
fn host_ancestor_for(host_target: &Path, relative: &Path, index: usize) -> Option<PathBuf> {
    let remaining = relative.components().count().saturating_sub(index);
    let mut ancestor = host_target.to_path_buf();
    for _ in 0..remaining {
        if !ancestor.pop() {
            return None;
        }
    }
    Some(ancestor)
}

/// Host path of the skill directory itself (independent of whether user skills exist there).
async fn host_skill_target(
    spec: &ProfileSkillsSpec,
    host_relative: &str,
) -> Result<Option<PathBuf>, RuntimeError> {
    let Some(provider_home) = spec
        .provider_home_dir
        .as_deref()
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| expand_home(path, spec.home.as_deref()))
    else {
        return Ok(None);
    };
    Ok(match spec.provider {
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => {
            let Some(gemini_root) = find_antigravity_gemini_dir(&provider_home).await? else {
                return Ok(None);
            };
            Some(gemini_root.join(host_relative))
        }
        _ => Some(provider_home.join(host_relative)),
    })
}

/// Symlinks children of `source` into `target`, skipping the path component that is built next,
/// existing entries, and credential names that must stay isolated.
async fn merge_link_children(
    provider: AgentProvider,
    source: &Path,
    target: &Path,
    exclude_name: Option<&str>,
) -> Result<(), RuntimeError> {
    if tokio::fs::metadata(source).await.is_err() {
        return Ok(());
    }
    let mut entries = tokio::fs::read_dir(source)
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", source.display()), e))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", source.display()), e))?
    {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if Some(name) == exclude_name
            || NON_SKILL_ENTRIES.contains(&name)
            || provider_isolated_entry_names(provider).contains(&name)
        {
            continue;
        }
        link_entry(&entry.path(), &target.join(name)).await?;
    }
    Ok(())
}

/// Verifies `target` and every existing ancestor stays strictly inside `isolated` and outside each
/// host root (ADR 0015 §5.2).
async fn verify_confinement(
    isolated: &Path,
    target: &Path,
    forbidden: &[PathBuf],
) -> Result<(), RuntimeError> {
    let relative = target.strip_prefix(isolated).map_err(|_| {
        RuntimeError::Precondition(format!(
            "skill target `{}` is outside the isolated profile `{}`",
            target.display(),
            isolated.display()
        ))
    })?;
    if relative.as_os_str().is_empty() {
        return Err(RuntimeError::Precondition(format!(
            "skill target `{}` must not be the isolated profile root",
            target.display()
        )));
    }

    // Re-walk from the isolated root (the same path shape as before, not the host root). This
    // verifies that every existing intermediate directory still canonicalizes inside the profile.
    let mut current = isolated.to_path_buf();
    for component in relative.components() {
        current.push(component);
        if !current.exists() {
            continue;
        }
        let canonical = canonicalize(&current).await?;
        if !canonical.starts_with(isolated) || canonical == isolated {
            return Err(RuntimeError::Precondition(format!(
                "`{}` escapes the isolated profile `{}`",
                current.display(),
                isolated.display()
            )));
        }
        if forbidden.iter().any(|root| paths_overlap(&canonical, root)) {
            return Err(RuntimeError::Precondition(format!(
                "`{}` overlaps a host provider home",
                current.display()
            )));
        }
    }
    Ok(())
}

/// Copies non-managed user skills (symlinks) from host skills dir into `target`.
async fn project_user_skills(
    target: &Path,
    host_source: Option<&Path>,
    isolated: &Path,
) -> Result<(), RuntimeError> {
    let Some(source) = host_source else {
        return Ok(());
    };
    let source = canonicalize(source).await?;
    if paths_overlap(&source, isolated) {
        // Never project a directory that is inside the profile itself (would be a no-op loop).
        return Ok(());
    }
    let mut entries = tokio::fs::read_dir(&source)
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", source.display()), e))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", source.display()), e))?
    {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name.starts_with("soramux-") || NON_SKILL_ENTRIES.contains(&name) {
            continue;
        }
        let meta = entry
            .metadata()
            .await
            .map_err(|e| RuntimeError::io(format!("stat `{}`", entry.path().display()), e))?;
        if !meta.is_dir() {
            continue;
        }
        link_entry(&entry.path(), &target.join(name)).await?;
    }
    Ok(())
}

#[cfg(unix)]
async fn set_merge_dir_mode(path: &Path) -> Result<(), RuntimeError> {
    use std::os::unix::fs::PermissionsExt as _;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(MERGE_DIR_MODE))
        .await
        .map_err(|e| RuntimeError::io(format!("chmod `{}`", path.display()), e))
}

#[cfg(not(unix))]
fn set_merge_dir_mode(path: &Path) -> impl Future<Output = Result<(), RuntimeError>> {
    let _ = path;
    std::future::ready(Ok(()))
}

/// Returns `true` when `a` and `b` denote the same directory (canonicalizing when possible).
async fn same_directory(a: &Path, b: &Path) -> bool {
    let canonical_a = tokio::fs::canonicalize(a).await;
    let canonical_b = tokio::fs::canonicalize(b).await;
    match (canonical_a, canonical_b) {
        (Ok(canonical_a), Ok(canonical_b)) => canonical_a == canonical_b,
        _ => a == b,
    }
}

/// Finds the `.gemini` directory Antigravity state should be shared from: `base` itself when it
/// already is `.gemini`, or the `.gemini` child of a broader provider home.
async fn antigravity_gemini_dir(base: &Path) -> Option<PathBuf> {
    if base.file_name() == Some(OsStr::new(ANTIGRAVITY_GEMINI_DIR)) {
        return Some(base.to_path_buf());
    }
    let nested = base.join(ANTIGRAVITY_GEMINI_DIR);
    tokio::fs::metadata(&nested)
        .await
        .is_ok_and(|meta| meta.is_dir())
        .then_some(nested)
}

/// Symlinks non-credential top-level entries of `base` into `isolated_config_dir`.
async fn link_top_level_entries(
    provider: AgentProvider,
    base: &Path,
    isolated_config_dir: &Path,
) -> Result<(), RuntimeError> {
    let mut entries = tokio::fs::read_dir(base)
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", base.display()), e))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", base.display()), e))?
    {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if should_skip(provider, name) {
            continue;
        }
        let source = entry.path();
        if provider == AgentProvider::AGENT_PROVIDER_ANTIGRAVITY && name == ANTIGRAVITY_GEMINI_DIR {
            // Never share a whole `.gemini` directory wholesale: its credential files are nested
            // inside it. Share only its non-credential children.
            if tokio::fs::metadata(&source)
                .await
                .is_ok_and(|meta| meta.is_dir())
            {
                prepare_antigravity_gemini_dir(&source, isolated_config_dir).await?;
            }
            continue;
        }
        link_entry(&source, &isolated_config_dir.join(name)).await?;
    }
    Ok(())
}

/// Creates `isolated_config_dir/opencode` and symlinks non-credential entries of `base`
/// (`~/.config/opencode`) inside it (ADR 0015 §3.1 / §5.2).
async fn prepare_opencode_dir(base: &Path, isolated_config_dir: &Path) -> Result<(), RuntimeError> {
    let target_dir = isolated_config_dir.join("opencode");
    ensure_private_dir(&target_dir).await?;
    let mut entries = tokio::fs::read_dir(base)
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", base.display()), e))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", base.display()), e))?
    {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if should_skip(AgentProvider::AGENT_PROVIDER_OPENCODE, name) {
            continue;
        }
        link_entry(&entry.path(), &target_dir.join(name)).await?;
    }
    Ok(())
}

/// Creates `isolated_config_dir/.gemini` and symlinks the non-credential entries of
/// `gemini_dir` inside it (ADR 0012 §4.1).
async fn prepare_antigravity_gemini_dir(
    gemini_dir: &Path,
    isolated_config_dir: &Path,
) -> Result<(), RuntimeError> {
    let target_dir = isolated_config_dir.join(ANTIGRAVITY_GEMINI_DIR);
    ensure_private_dir(&target_dir).await?;
    let mut entries = tokio::fs::read_dir(gemini_dir)
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", gemini_dir.display()), e))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", gemini_dir.display()), e))?
    {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if should_skip(AgentProvider::AGENT_PROVIDER_ANTIGRAVITY, name)
            || ANTIGRAVITY_CREDENTIAL_ENTRIES.contains(&name)
        {
            continue;
        }
        link_entry(&entry.path(), &target_dir.join(name)).await?;
    }
    Ok(())
}

/// Returns `true` for entries that must never be shared into an isolated home.
fn should_skip(provider: AgentProvider, name: &str) -> bool {
    ALWAYS_SKIPPED_ENTRIES.contains(&name)
        || provider_isolated_entry_names(provider).contains(&name)
}

/// Creates `target` as a symlink to `source` unless `target` already exists (including as a
/// broken symlink). Non-Unix platforms skip symlinking gracefully.
async fn link_entry(source: &Path, target: &Path) -> Result<(), RuntimeError> {
    match tokio::fs::symlink_metadata(target).await {
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(RuntimeError::io(format!("stat `{}`", target.display()), e));
        }
    }

    #[cfg(unix)]
    {
        match tokio::fs::symlink(source, target).await {
            Ok(()) => Ok(()),
            // A concurrent preparation may have won the race; never overwrite it.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(RuntimeError::io(
                format!("symlink `{}` -> `{}`", target.display(), source.display()),
                e,
            )),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = source;
        Ok(())
    }
}

/// Writes the Codex file-credential-store configuration when `config.toml` is absent.
async fn ensure_codex_config_toml(isolated_config_dir: &Path) -> Result<(), RuntimeError> {
    let config_path = isolated_config_dir.join("config.toml");
    match tokio::fs::symlink_metadata(&config_path).await {
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(RuntimeError::io(
                format!("stat `{}`", config_path.display()),
                e,
            ));
        }
    }

    match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&config_path)
        .await
    {
        Ok(mut file) => {
            file.write_all(CODEX_CONFIG_TOML.as_bytes())
                .await
                .map_err(|e| RuntimeError::io(format!("write `{}`", config_path.display()), e))?;
            file.flush()
                .await
                .map_err(|e| RuntimeError::io(format!("write `{}`", config_path.display()), e))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(RuntimeError::io(
            format!("create `{}`", config_path.display()),
            e,
        )),
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(
        clippy::unwrap_used,
        reason = "unit-test helpers outside #[test] fns panic on setup failure"
    )]

    use super::*;
    use soramux_core::integration::BUNDLED_SKILLS;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    fn write(path: &Path, contents: &str) {
        std::fs::write(path, contents).unwrap();
    }

    fn symlink_target(path: &Path) -> PathBuf {
        std::fs::read_link(path).unwrap()
    }

    #[tokio::test]
    async fn links_non_credential_entries_only() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(base.join("skills")).unwrap();
        std::fs::create_dir_all(&isolated).unwrap();
        write(&base.join("config.toml"), "model = \"shared\"\n");
        write(&base.join("auth.json"), "{\"token\":\"secret\"}");
        std::fs::create_dir_all(base.join("sessions")).unwrap();
        write(&base.join("sessions").join("s1.jsonl"), "{}");
        write(&base.join(".DS_Store"), "junk");

        prepare_isolated_profile_dir(AgentProvider::AGENT_PROVIDER_CODEX, &isolated, Some(&base))
            .await
            .unwrap();

        assert_eq!(
            symlink_target(&isolated.join("config.toml")),
            base.join("config.toml")
        );
        assert_eq!(
            symlink_target(&isolated.join("skills")),
            base.join("skills")
        );
        assert!(!isolated.join("auth.json").exists());
        assert!(!isolated.join("sessions").exists());
        assert!(!isolated.join(".DS_Store").exists());
    }

    #[tokio::test]
    async fn claude_never_links_credentials_or_projects() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("claude");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(base.join("projects")).unwrap();
        std::fs::create_dir_all(&isolated).unwrap();
        write(&base.join("settings.json"), "{}");
        write(&base.join(".credentials.json"), "{}");
        write(&base.join(".claude.json"), "{}");
        write(&base.join("projects").join("p.jsonl"), "{}");

        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &isolated,
            Some(&base),
        )
        .await
        .unwrap();

        assert!(isolated.join("settings.json").is_symlink());
        assert!(!isolated.join(".credentials.json").exists());
        assert!(!isolated.join(".claude.json").exists());
        assert!(!isolated.join("projects").exists());
    }

    #[tokio::test]
    async fn never_overwrites_existing_entries_or_broken_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&isolated).unwrap();
        write(&base.join("settings.json"), "shared");
        write(&base.join("notes.txt"), "shared");
        write(&isolated.join("settings.json"), "local");
        let broken_target = tmp.path().join("missing");
        symlink(&broken_target, isolated.join("notes.txt")).unwrap();

        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &isolated,
            Some(&base),
        )
        .await
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(isolated.join("settings.json")).unwrap(),
            "local"
        );
        assert!(!isolated.join("settings.json").is_symlink());
        assert_eq!(symlink_target(&isolated.join("notes.txt")), broken_target);
    }

    #[tokio::test]
    async fn same_base_and_isolated_is_a_safe_no_op() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("codex-home");
        std::fs::create_dir_all(&home).unwrap();
        write(&home.join("config.toml"), "model = \"o3\"\n");
        write(&home.join("auth.json"), "{\"token\":\"secret\"}");
        write(&home.join("settings.json"), "{}");

        prepare_isolated_profile_dir(AgentProvider::AGENT_PROVIDER_CODEX, &home, Some(&home))
            .await
            .unwrap();

        assert!(!home.join("settings.json").is_symlink());
        assert!(home.join("auth.json").is_file());
        assert_eq!(
            std::fs::read_to_string(home.join("config.toml")).unwrap(),
            "model = \"o3\"\n"
        );
    }

    #[tokio::test]
    async fn missing_base_is_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let isolated = tmp.path().join("isolated");
        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_CODEX,
            &isolated,
            Some(&tmp.path().join("does-not-exist")),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(isolated.join("config.toml")).unwrap(),
            CODEX_CONFIG_TOML
        );
    }

    #[tokio::test]
    async fn codex_config_toml_is_created_once_and_never_clobbered() {
        let tmp = tempfile::tempdir().unwrap();
        let isolated = tmp.path().join("isolated");

        prepare_isolated_profile_dir(AgentProvider::AGENT_PROVIDER_CODEX, &isolated, None)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(isolated.join("config.toml")).unwrap(),
            CODEX_CONFIG_TOML
        );

        write(&isolated.join("config.toml"), "model = \"custom\"\n");
        prepare_isolated_profile_dir(AgentProvider::AGENT_PROVIDER_CODEX, &isolated, None)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(isolated.join("config.toml")).unwrap(),
            "model = \"custom\"\n"
        );
    }

    #[tokio::test]
    async fn antigravity_shares_gemini_entries_but_not_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        let gemini = tmp.path().join(".gemini");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(gemini.join("skills")).unwrap();
        write(&gemini.join("settings.json"), "{}");
        write(
            &gemini.join("oauth_creds.json"),
            "{\"access_token\":\"secret\"}",
        );
        write(
            &gemini.join("google_accounts.json"),
            "{\"active\":\"user@example.com\"}",
        );

        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &isolated,
            Some(&gemini),
        )
        .await
        .unwrap();

        let shared = isolated.join(ANTIGRAVITY_GEMINI_DIR);
        assert!(shared.is_dir());
        assert_eq!(
            symlink_target(&shared.join("settings.json")),
            gemini.join("settings.json")
        );
        assert_eq!(
            symlink_target(&shared.join("skills")),
            gemini.join("skills")
        );
        assert!(!shared.join("oauth_creds.json").exists());
        assert!(!shared.join("google_accounts.json").exists());
        assert!(!isolated.join("settings.json").exists());
    }

    #[tokio::test]
    async fn antigravity_base_directory_uses_nested_gemini_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("host-home");
        let gemini = home.join(".gemini");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(gemini.join("extensions")).unwrap();
        std::fs::create_dir_all(home.join("other")).unwrap();
        write(&gemini.join("settings.json"), "{}");
        write(
            &gemini.join("oauth_creds.json"),
            "{\"access_token\":\"secret\"}",
        );
        write(
            &gemini.join("google_accounts.json"),
            "{\"active\":\"a@b.c\"}",
        );

        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &isolated,
            Some(&home),
        )
        .await
        .unwrap();

        let shared = isolated.join(ANTIGRAVITY_GEMINI_DIR);
        assert!(shared.join("settings.json").is_symlink());
        assert!(shared.join("extensions").is_symlink());
        assert!(!shared.join("oauth_creds.json").exists());
        assert!(!shared.join("google_accounts.json").exists());
        assert!(!isolated.join("other").exists());
    }

    #[tokio::test]
    async fn antigravity_base_without_gemini_dir_links_top_level_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("agy-state");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(&base).unwrap();
        write(&base.join("settings.json"), "{}");
        write(&base.join("oauth_creds.json"), "{}");

        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &isolated,
            Some(&base),
        )
        .await
        .unwrap();

        assert!(isolated.join("settings.json").is_symlink());
        assert!(!isolated.join("oauth_creds.json").exists());
        assert!(!isolated.join(ANTIGRAVITY_GEMINI_DIR).exists());
    }

    #[tokio::test]
    async fn empty_provider_home_dir_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let isolated = tmp.path().join("isolated");
        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &isolated,
            Some(Path::new("")),
        )
        .await
        .unwrap();
        assert!(isolated.is_dir());
    }

    #[tokio::test]
    async fn tilde_prefixed_base_is_expanded_via_home() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let base = home.join(".claude");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(&base).unwrap();
        write(&base.join("settings.json"), "{}");

        prepare_isolated_profile_dir_with_home(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &isolated,
            Some(Path::new("~/.claude")),
            Some(home.as_os_str()),
        )
        .await
        .unwrap();
        assert_eq!(
            symlink_target(&isolated.join("settings.json")),
            base.join("settings.json")
        );
    }

    #[tokio::test]
    async fn isolated_dir_is_private() {
        let tmp = tempfile::tempdir().unwrap();
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(&isolated).unwrap();
        std::fs::set_permissions(&isolated, std::fs::Permissions::from_mode(0o755)).unwrap();

        prepare_isolated_profile_dir(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE, &isolated, None)
            .await
            .unwrap();

        let mode = std::fs::metadata(&isolated).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn expands_leading_tilde_with_home() {
        let home = OsStr::new("/home/soramux");
        assert_eq!(
            expand_home_with(Path::new("~/.codex"), Some(home)),
            PathBuf::from("/home/soramux/.codex")
        );
        assert_eq!(
            expand_home_with(Path::new("~"), Some(home)),
            PathBuf::from("/home/soramux")
        );
        assert_eq!(
            expand_home_with(Path::new("/absolute/.codex"), Some(home)),
            PathBuf::from("/absolute/.codex")
        );
        assert_eq!(
            expand_home_with(Path::new("~/x"), None),
            PathBuf::from("~/x")
        );
    }

    fn fake_spec(
        provider: AgentProvider,
        isolated: &Path,
        host: Option<&Path>,
        home: &Path,
    ) -> ProfileSkillsSpec {
        ProfileSkillsSpec {
            provider,
            custom_skill_subdir: None,
            isolated_config_dir: isolated.to_path_buf(),
            provider_home_dir: host.map(Path::to_path_buf),
            home: Some(home.to_path_buf()),
        }
    }

    #[tokio::test]
    async fn antigravity_legacy_config_symlink_is_unwrapped_without_touching_host_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let host_gemini = home.join(".gemini");
        let host_config = host_gemini.join("config");
        std::fs::create_dir_all(host_config.join("rules")).unwrap();
        std::fs::create_dir_all(host_config.join("skills").join("user-skill")).unwrap();
        std::fs::write(host_config.join("mcp_config.json"), "{}").unwrap();
        std::fs::write(
            host_config
                .join("skills")
                .join("user-skill")
                .join("SKILL.md"),
            "user",
        )
        .unwrap();

        let isolated = tmp.path().join("profile");
        std::fs::create_dir_all(isolated.join(".gemini")).unwrap();
        // Pre-ADR-0015 profiles link `<isolated>/.gemini/config` at host `~/.gemini/config`.
        symlink(&host_config, isolated.join(".gemini/config")).unwrap();

        let spec = fake_spec(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &isolated,
            Some(&host_gemini),
            &home,
        );
        let report = prepare_profile_skills(&spec).await.unwrap();
        assert!(!report.host_overlap);
        for skill in BUNDLED_SKILLS {
            assert_eq!(
                report
                    .artifacts
                    .iter()
                    .find(|artifact| artifact.name == skill.name)
                    .map(|artifact| artifact.state),
                Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED)
            );
        }

        let config = isolated.join(".gemini/config");
        assert!(!config.is_symlink());
        assert!(config.is_dir());
        let mode = std::fs::metadata(&config).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        assert!(config.join("rules").is_symlink());
        assert_eq!(
            std::fs::read_link(config.join("rules")).unwrap(),
            host_config.join("rules")
        );
        assert_eq!(
            std::fs::read_to_string(config.join("mcp_config.json")).unwrap_or_else(|_| {
                std::fs::read_to_string(host_config.join("mcp_config.json")).unwrap()
            }),
            "{}"
        );
        // User skills are symlinked back, never copied into host.
        assert!(config.join("skills").join("user-skill").is_symlink());
        assert_eq!(
            std::fs::read_link(config.join("skills").join("user-skill")).unwrap(),
            host_config.join("skills").join("user-skill")
        );
        // Managed copies land inside the profile only.
        assert!(config.join("skills").join("soramux-tasks").is_dir());
        assert!(!config.join("skills").join("soramux-tasks").is_symlink());

        // Host remains untouched.
        assert_eq!(
            std::fs::read_to_string(
                host_config
                    .join("skills")
                    .join("user-skill")
                    .join("SKILL.md")
            )
            .unwrap(),
            "user"
        );
        let host_skills = host_config.join("skills");
        let host_entries: Vec<_> = std::fs::read_dir(&host_skills)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(host_entries, vec![std::ffi::OsString::from("user-skill")]);
        assert!(!host_skills.join("soramux-tasks").exists());
        assert!(!host_skills.join(".soramux-tmp-test").exists());
        assert!(!host_config.join("soramux-orchestration").exists());
    }

    #[tokio::test]
    async fn opencode_projects_host_entries_under_opencode_and_writes_opencode_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let host = home.join(".config/opencode");
        std::fs::create_dir_all(host.join("skills").join("user-skill")).unwrap();
        std::fs::write(host.join("opencode.json"), "{}").unwrap();
        std::fs::write(host.join("skills").join("user-skill").join("SKILL.md"), "u").unwrap();

        let isolated = tmp.path().join("profile");
        std::fs::create_dir_all(&isolated).unwrap();
        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_OPENCODE,
            &isolated,
            Some(&host),
        )
        .await
        .unwrap();

        // Host `opencode.json` is projected to `<isolated>/opencode/opencode.json` (not at root).
        assert!(isolated.join("opencode").join("opencode.json").is_symlink());
        assert!(!isolated.join("opencode.json").exists());

        let spec = fake_spec(
            AgentProvider::AGENT_PROVIDER_OPENCODE,
            &isolated,
            Some(&host),
            &home,
        );
        let report = prepare_profile_skills(&spec).await.unwrap();
        assert!(!report.host_overlap);

        let skills = isolated.join("opencode").join("skills");
        assert!(skills.join("user-skill").is_symlink());
        assert!(skills.join("soramux-tasks").is_dir());
        assert!(!skills.join("soramux-tasks").is_symlink());
        assert!(!host.join("skills").join("soramux-tasks").is_dir());
    }

    #[tokio::test]
    async fn claude_and_codex_skills_layout_with_legacy_symlink_upgrade() {
        for (provider, home_rel) in [
            (AgentProvider::AGENT_PROVIDER_CLAUDE_CODE, ".claude"),
            (AgentProvider::AGENT_PROVIDER_CODEX, ".codex"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let host = home.join(home_rel);
            std::fs::create_dir_all(host.join("skills").join("user-skill")).unwrap();
            std::fs::write(host.join("skills").join("user-skill").join("SKILL.md"), "u").unwrap();
            std::fs::write(host.join("settings.json"), "{}").unwrap();

            let isolated = tmp.path().join("profile");
            std::fs::create_dir_all(&isolated).unwrap();
            // Legacy profiles linked `skills` wholesale at the host directory.
            symlink(host.join("skills"), isolated.join("skills")).unwrap();
            prepare_isolated_profile_dir(provider, &isolated, Some(&host))
                .await
                .unwrap();

            let spec = fake_spec(provider, &isolated, Some(&host), &home);
            let report = prepare_profile_skills(&spec).await.unwrap();
            assert!(!report.host_overlap);

            let skills = isolated.join("skills");
            assert!(!skills.is_symlink());
            assert!(skills.is_dir());
            let mode = std::fs::metadata(&skills).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
            assert!(skills.join("user-skill").is_symlink());
            assert!(skills.join("soramux-tasks").is_dir());
            // Host directory contents are intact.
            assert!(
                host.join("skills")
                    .join("user-skill")
                    .join("SKILL.md")
                    .is_file()
            );
            assert!(!host.join("skills").join("soramux-tasks").exists());
        }
    }

    #[tokio::test]
    async fn host_overlap_skips_writes_and_reports_warning() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let host = home.join(".codex");
        std::fs::create_dir_all(&host).unwrap();
        std::fs::write(host.join("config.toml"), "{}").unwrap();

        // Direct host-home profile.
        let report = prepare_profile_skills(&fake_spec(
            AgentProvider::AGENT_PROVIDER_CODEX,
            &host,
            Some(&host),
            &home,
        ))
        .await
        .unwrap();
        assert!(report.host_overlap);
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning == HOST_OVERLAP_WARNING)
        );
        assert_eq!(
            report.artifacts.first().map(|artifact| artifact.state),
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_SKIPPED_HOST_OVERLAP)
        );
        assert!(!host.join("skills").exists());
        assert!(host.join("config.toml").is_file());

        // Nested isolated dir under host home.
        let nested = host.join("profiles/nested");
        let report = prepare_profile_skills(&fake_spec(
            AgentProvider::AGENT_PROVIDER_CODEX,
            &nested,
            None,
            &home,
        ))
        .await
        .unwrap();
        assert!(report.host_overlap);
        assert!(!nested.join("skills").exists());

        // Antigravity profile pointing straight at host `~/.gemini`.
        let report = prepare_profile_skills(&fake_spec(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &home.join(".gemini"),
            None,
            &home,
        ))
        .await
        .unwrap();
        assert!(report.host_overlap);
        assert!(!home.join(".gemini/config/skills").exists());
    }

    #[tokio::test]
    async fn unmanaged_soramux_conflict_is_untouched_by_profile_projection() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let isolated = tmp.path().join("profile");
        std::fs::create_dir_all(isolated.join("skills").join("soramux-tasks")).unwrap();
        std::fs::write(
            isolated
                .join("skills")
                .join("soramux-tasks")
                .join("SKILL.md"),
            "mine",
        )
        .unwrap();

        let spec = fake_spec(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &isolated,
            None,
            &home,
        );
        let report = prepare_profile_skills(&spec).await.unwrap();
        let state = report
            .artifacts
            .iter()
            .find(|artifact| artifact.name == "soramux-tasks")
            .map(|artifact| artifact.state);
        assert_eq!(
            state,
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT)
        );
        assert_eq!(
            std::fs::read_to_string(
                isolated
                    .join("skills")
                    .join("soramux-tasks")
                    .join("SKILL.md")
            )
            .unwrap(),
            "mine"
        );
        // The other two are installed.
        assert!(
            isolated
                .join("skills")
                .join("soramux-orchestration")
                .is_dir()
        );
        assert!(isolated.join("skills").join("soramux-worktree").is_dir());

        let removed = remove_profile_skills(&spec).await.unwrap();
        assert_eq!(
            removed
                .artifacts
                .iter()
                .find(|artifact| artifact.name == "soramux-tasks")
                .map(|artifact| artifact.state),
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT)
        );
        assert!(
            isolated
                .join("skills")
                .join("soramux-tasks")
                .join("SKILL.md")
                .is_file()
        );
    }

    #[tokio::test]
    async fn antigravity_wholesale_gemini_symlink_preserves_config_siblings() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let host_gemini = home.join(".gemini");
        std::fs::create_dir_all(host_gemini.join("config").join("rules")).unwrap();
        std::fs::write(host_gemini.join("config").join("mcp_config.json"), "{}").unwrap();
        std::fs::write(host_gemini.join("settings.json"), "{}").unwrap();

        let isolated = tmp.path().join("profile");
        std::fs::create_dir_all(&isolated).unwrap();
        // Older profiles may have linked the whole `.gemini` directory.
        symlink(&host_gemini, isolated.join(".gemini")).unwrap();

        prepare_profile_skills(&fake_spec(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &isolated,
            Some(&host_gemini),
            &home,
        ))
        .await
        .unwrap();

        let gemini = isolated.join(".gemini");
        assert!(!gemini.is_symlink());
        assert!(gemini.is_dir());
        let config = gemini.join("config");
        assert!(!config.is_symlink());
        assert!(config.join("rules").is_symlink());
        assert_eq!(
            std::fs::read_link(config.join("rules")).unwrap(),
            host_gemini.join("config").join("rules")
        );
        assert!(config.join("mcp_config.json").is_symlink());
        assert!(config.join("skills").join("soramux-tasks").is_dir());
        // Host untouched.
        assert!(!host_gemini.join("config").join("skills").exists());
        assert!(!host_gemini.join("soramux-tasks").exists());
    }

    #[tokio::test]
    async fn managed_skills_never_link_outside_the_isolated_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let host = home.join(".claude");
        std::fs::create_dir_all(host.join("skills").join("user-skill")).unwrap();
        std::fs::write(host.join("skills").join("user-skill").join("SKILL.md"), "u").unwrap();

        let isolated = tmp.path().join("profile");
        std::fs::create_dir_all(&isolated).unwrap();
        prepare_profile_skills(&fake_spec(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &isolated,
            Some(&host),
            &home,
        ))
        .await
        .unwrap();

        // Every path under the managed skill directories must be a real file/dir, never a
        // symlink escaping the profile (containers bind only the profile directory).
        for skill in BUNDLED_SKILLS {
            let root = isolated.join("skills").join(skill.name);
            let mut pending = vec![root.clone()];
            while let Some(dir) = pending.pop() {
                assert!(!dir.is_symlink(), "{} must not be a symlink", dir.display());
                for entry in std::fs::read_dir(&dir).unwrap() {
                    let path = entry.unwrap().path();
                    assert!(
                        path.canonicalize()
                            .unwrap()
                            .starts_with(isolated.canonicalize().unwrap()),
                        "{} escapes the isolated profile",
                        path.display()
                    );
                    if path.is_dir() && !path.is_symlink() {
                        pending.push(path);
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn removal_refuses_to_delete_through_a_host_skill_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let host = home.join(".claude");
        std::fs::create_dir_all(host.join("skills").join("soramux-tasks")).unwrap();
        std::fs::write(
            host.join("skills").join("soramux-tasks").join("SKILL.md"),
            "host",
        )
        .unwrap();

        let isolated = tmp.path().join("profile");
        std::fs::create_dir_all(&isolated).unwrap();
        // Legacy layout: `skills` still points at the host directory.
        symlink(host.join("skills"), isolated.join("skills")).unwrap();

        let spec = fake_spec(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &isolated,
            Some(&host),
            &home,
        );
        let result = remove_profile_skills(&spec).await;
        assert!(result.is_err());
        assert!(
            host.join("skills")
                .join("soramux-tasks")
                .join("SKILL.md")
                .is_file()
        );
        assert!(isolated.join("skills").is_symlink());
    }

    #[tokio::test]
    async fn custom_agent_skill_dir_is_projected_under_its_agent_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let isolated = tmp.path().join("profile");
        std::fs::create_dir_all(&isolated).unwrap();
        let Some(spec) =
            ProfileSkillsSpec::for_custom_agent(&isolated, "acme", "custom-skills", None)
        else {
            panic!("custom spec");
        };
        let report = prepare_profile_skills(&spec).await.unwrap();
        assert!(!report.host_overlap);
        let target = isolated.join("agents/acme/custom-skills");
        assert_eq!(report.artifacts.len(), BUNDLED_SKILL_NAMES.len());
        assert!(target.join("soramux-tasks/SKILL.md").is_file());
        assert!(!target.join("soramux-tasks").is_symlink());
        let removed = remove_profile_skills(&spec).await.unwrap();
        assert!(!target.join("soramux-tasks").exists());
        assert_eq!(removed.artifacts.len(), BUNDLED_SKILL_NAMES.len());
    }
}
