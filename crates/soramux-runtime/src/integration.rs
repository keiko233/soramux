//! Filesystem materialization of the managed ADR 0015 Agent Skills bundle.
//!
//! The pure policy and bundled skill text live in [`soramux_core::integration`]; this module only
//! projects them onto disk. Managed skills are **copied** rather than symlinked so OCI/Apple
//! Container runtimes that bind-mount only the profile directory still see them, and so Windows
//! needs no symlink privilege. Each copied directory carries a `.soramux-managed.json` marker;
//! directories without it are user-authored and are never overwritten or deleted.
//!
//! Callers (the daemon) MUST serialize profile filesystem mutations per `profile_id`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use soramux_core::integration::{BUNDLED_SKILLS, BundledSkill, SKILL_BUNDLE_HASH};
use soramux_core::proto::{
    IntegrationArtifactKind, IntegrationArtifactState, IntegrationArtifactStatus,
};
use tokio::io::AsyncWriteExt as _;

use crate::RuntimeError;

/// Ownership marker file written inside every managed skill directory.
pub const MANAGED_MARKER_FILE: &str = ".soramux-managed.json";

/// Prefix for atomic materialization scratch directories (siblings of the target skill dir).
const TEMP_DIR_PREFIX: &str = ".soramux-tmp-";

/// Mode applied to managed skill directories on Unix.
#[cfg(unix)]
const SKILL_DIR_MODE: u32 = 0o700;

/// `managed_by` value stamped into every marker file.
const MANAGED_BY: &str = "soramux";

/// Directory (relative to the data dir) holding soramux-generated executables.
const BIN_DIR: &str = "bin";

/// Name of the CLI shim (`soramux.exe` on Windows so `PATH` lookup finds it).
#[cfg(windows)]
const CLI_SHIM_NAME: &str = "soramux.exe";
/// Name of the CLI shim on Unix.
#[cfg(not(windows))]
const CLI_SHIM_NAME: &str = "soramux";

/// Contents of a managed-skill ownership marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedMarker {
    /// Always `"soramux"`.
    pub managed_by: String,
    /// [`SKILL_BUNDLE_HASH`] at install time.
    pub bundle_hash: String,
}

/// Outcome for one bundled skill directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillArtifact {
    /// Bundled skill directory name.
    pub name: String,
    /// Absolute path that was inspected or written.
    pub path: PathBuf,
    /// Wire-compatible state.
    pub state: IntegrationArtifactState,
    /// Human-readable explanation.
    pub detail: String,
}

impl SkillArtifact {
    /// Converts to the `IntegrationArtifactStatus` wire message.
    #[must_use]
    pub fn to_proto(&self) -> IntegrationArtifactStatus {
        IntegrationArtifactStatus {
            kind: IntegrationArtifactKind::INTEGRATION_ARTIFACT_KIND_SKILL.into(),
            name: self.name.clone(),
            path: self.path.to_string_lossy().into_owned(),
            state: self.state.into(),
            detail: self.detail.clone(),
            ..IntegrationArtifactStatus::default()
        }
    }
}

/// Result of materializing, inspecting, or removing the bundle in one skills directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterializeReport {
    /// Absolute skills directory that was inspected or written.
    pub skills_dir: PathBuf,
    /// Per-skill outcome, in bundle order.
    pub artifacts: Vec<SkillArtifact>,
}

impl MaterializeReport {
    /// Returns the outcome for one bundled skill.
    #[must_use]
    pub fn state_for(&self, name: &str) -> Option<IntegrationArtifactState> {
        self.artifacts
            .iter()
            .find(|artifact| artifact.name == name)
            .map(|artifact| artifact.state)
    }

    /// Converts every artifact to the wire `IntegrationArtifactStatus` message.
    #[must_use]
    pub fn to_proto(&self) -> Vec<IntegrationArtifactStatus> {
        self.artifacts.iter().map(SkillArtifact::to_proto).collect()
    }
}

/// One operator-visible action for a host-scope install/uninstall (dry-run previewable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostScopeAction {
    /// Absolute skill directory the action applies to.
    pub path: PathBuf,
    /// `true` when a managed copy would be written (install) or deleted (uninstall).
    pub changes: bool,
    /// Outcome the action produces.
    pub state: IntegrationArtifactState,
    /// Short description (`create`, `replace`, `skip: unmanaged`, …).
    pub detail: String,
}

/// Result of installing or uninstalling managed skills in a host provider home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSkillsReport {
    /// Absolute host skill directory (`$HOME/<default provider home>/<host_skill_subdir>`).
    pub skills_dir: PathBuf,
    /// Planned or executed actions, in bundle order.
    pub actions: Vec<HostScopeAction>,
    /// Per-skill status after (or as previewed by) the operation.
    pub artifacts: Vec<SkillArtifact>,
}

impl HostSkillsReport {
    /// Converts every artifact to the wire `IntegrationArtifactStatus` message.
    #[must_use]
    pub fn to_proto(&self) -> Vec<IntegrationArtifactStatus> {
        self.artifacts.iter().map(SkillArtifact::to_proto).collect()
    }
}

/// Materializes the three bundled skills into `skills_dir` (ADR 0015 §5.2).
///
/// Every copy is written to a sibling `.soramux-tmp-<uuid>` directory and renamed into place, so
/// readers never observe a partially written skill. Existing managed copies are left alone when
/// their marker hash matches [`SKILL_BUNDLE_HASH`] and atomically replaced when stale. A directory
/// that exists without a valid marker is reported as
/// [`IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT`] and never modified.
/// Skill directories are never symlinked.
///
/// # Errors
/// Returns [`RuntimeError::Io`] when creating the target directory, reading or writing skill files,
/// or performing the atomic rename fails.
pub async fn materialize_bundled_skills(
    skills_dir: &Path,
) -> Result<MaterializeReport, RuntimeError> {
    tokio::fs::create_dir_all(skills_dir)
        .await
        .map_err(|e| RuntimeError::io(format!("create dir `{}`", skills_dir.display()), e))?;

    let mut artifacts = Vec::with_capacity(BUNDLED_SKILLS.len());
    for skill in BUNDLED_SKILLS {
        artifacts.push(materialize_skill(skills_dir, skill).await?);
    }
    Ok(MaterializeReport {
        skills_dir: skills_dir.to_path_buf(),
        artifacts,
    })
}

/// Removes managed skills from `skills_dir`, leaving unmanaged directories untouched.
///
/// Only directories carrying a valid `.soramux-managed.json` marker are deleted. A user-authored
/// `soramux-*` directory without a marker is reported as
/// [`IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT`].
///
/// # Errors
/// Returns [`RuntimeError::Io`] when reading the directory or deleting a managed skill fails.
pub async fn remove_bundled_skills(skills_dir: &Path) -> Result<MaterializeReport, RuntimeError> {
    let mut artifacts = Vec::with_capacity(BUNDLED_SKILLS.len());
    for skill in BUNDLED_SKILLS {
        artifacts.push(remove_skill(skills_dir, skill).await?);
    }
    Ok(MaterializeReport {
        skills_dir: skills_dir.to_path_buf(),
        artifacts,
    })
}

/// Reports the current state of the bundled skills in `skills_dir` without writing anything.
///
/// # Errors
/// Returns [`RuntimeError::Io`] when reading a marker or directory entry fails.
pub async fn inspect_bundled_skills(skills_dir: &Path) -> Result<MaterializeReport, RuntimeError> {
    let mut artifacts = Vec::with_capacity(BUNDLED_SKILLS.len());
    for skill in BUNDLED_SKILLS {
        artifacts.push(inspect_skill(skills_dir, skill).await?);
    }
    Ok(MaterializeReport {
        skills_dir: skills_dir.to_path_buf(),
        artifacts,
    })
}

/// Installs managed skills into an explicit host provider home (ADR 0015 §5.4).
///
/// This is the **Skills-only** host path: it never edits MCP configuration files. With
/// `dry_run = true` it reports the actions that would be taken without writing.
///
/// # Errors
/// Returns [`RuntimeError::Io`] when reading or writing the host skills directory fails.
pub async fn install_host_skills(
    host_skills_dir: &Path,
    dry_run: bool,
) -> Result<HostSkillsReport, RuntimeError> {
    let before = inspect_bundled_skills(host_skills_dir).await?;
    let artifacts = if dry_run {
        before.artifacts
    } else {
        materialize_bundled_skills(host_skills_dir).await?.artifacts
    };
    let actions = artifacts
        .iter()
        .map(|artifact| HostScopeAction {
            path: artifact.path.clone(),
            changes: matches!(
                artifact.state,
                IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_MISSING
                    | IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_OUTDATED
            ),
            state: artifact.state,
            detail: artifact.detail.clone(),
        })
        .collect();
    Ok(HostSkillsReport {
        skills_dir: host_skills_dir.to_path_buf(),
        actions,
        artifacts,
    })
}

/// Removes managed skills from an explicit host provider home, marker-verified (ADR 0015 §5.4).
///
/// Unmanaged `soramux-*` directories are reported and never deleted. Never edits MCP
/// configuration files.
///
/// # Errors
/// Returns [`RuntimeError::Io`] when reading or deleting managed skill directories fails.
pub async fn uninstall_host_skills(
    host_skills_dir: &Path,
    dry_run: bool,
) -> Result<HostSkillsReport, RuntimeError> {
    let before = inspect_bundled_skills(host_skills_dir).await?;
    let was_installed: Vec<bool> = before
        .artifacts
        .iter()
        .map(|artifact| {
            matches!(
                artifact.state,
                IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED
                    | IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_OUTDATED
            )
        })
        .collect();
    let artifacts = if dry_run {
        before.artifacts
    } else {
        remove_bundled_skills(host_skills_dir).await?.artifacts
    };
    let actions = artifacts
        .iter()
        .zip(was_installed)
        .map(|(artifact, was_installed)| HostScopeAction {
            path: artifact.path.clone(),
            changes: was_installed,
            state: artifact.state,
            detail: artifact.detail.clone(),
        })
        .collect();
    Ok(HostSkillsReport {
        skills_dir: host_skills_dir.to_path_buf(),
        actions,
        artifacts,
    })
}

async fn materialize_skill(
    skills_dir: &Path,
    skill: &BundledSkill,
) -> Result<SkillArtifact, RuntimeError> {
    let target = skills_dir.join(skill.name);
    let current = inspect_skill(skills_dir, skill).await?;
    match current.state {
        IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED
        | IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT => {
            return Ok(current);
        }
        _ => {}
    }

    let temp_dir = skills_dir.join(format!("{TEMP_DIR_PREFIX}{}", uuid::Uuid::now_v7()));
    if let Err(error) = write_skill_tree(&temp_dir, skill).await {
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        return Err(error);
    }
    if let Err(error) = rename_over(&temp_dir, &target).await {
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        return Err(error);
    }
    Ok(installed(&target, skill))
}

async fn write_skill_tree(dir: &Path, skill: &BundledSkill) -> Result<(), RuntimeError> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| RuntimeError::io(format!("create dir `{}`", dir.display()), e))?;
    set_dir_mode(dir).await?;

    write_file(&dir.join("SKILL.md"), skill.skill_md.as_bytes()).await?;
    for (relative, contents) in skill.references.iter().copied() {
        let path = dir.join(relative);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| RuntimeError::io(format!("create dir `{}`", parent.display()), e))?;
            set_dir_mode(parent).await?;
        }
        write_file(&path, contents.as_bytes()).await?;
    }

    let marker = ManagedMarker {
        managed_by: MANAGED_BY.to_owned(),
        bundle_hash: SKILL_BUNDLE_HASH.to_owned(),
    };
    let marker_json = serde_json::to_vec(&marker)
        .map_err(|e| RuntimeError::InvalidSpec(format!("managed marker: {e}")))?;
    write_file(&dir.join(MANAGED_MARKER_FILE), &marker_json).await
}

async fn write_file(path: &Path, contents: &[u8]) -> Result<(), RuntimeError> {
    let mut file = tokio::fs::File::create(path)
        .await
        .map_err(|e| RuntimeError::io(format!("create `{}`", path.display()), e))?;
    file.write_all(contents)
        .await
        .map_err(|e| RuntimeError::io(format!("write `{}`", path.display()), e))?;
    file.flush()
        .await
        .map_err(|e| RuntimeError::io(format!("flush `{}`", path.display()), e))
}

/// Replaces `target` with `temp_dir` atomically.
///
/// An existing verified managed copy is removed first; a symlink at the target is unlinked (never
/// followed) because managed skills are always real directories.
async fn rename_over(temp_dir: &Path, target: &Path) -> Result<(), RuntimeError> {
    match tokio::fs::symlink_metadata(target).await {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            tokio::fs::remove_file(target).await.map_err(|e| {
                RuntimeError::io(format!("remove symlink `{}`", target.display()), e)
            })?;
        }
        Ok(_) => {
            tokio::fs::remove_dir_all(target)
                .await
                .map_err(|e| RuntimeError::io(format!("remove `{}`", target.display()), e))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(RuntimeError::io(format!("stat `{}`", target.display()), e));
        }
    }

    tokio::fs::rename(temp_dir, target)
        .await
        .map_err(|e| RuntimeError::io(format!("rename `{}`", target.display()), e))
}

async fn remove_skill(
    skills_dir: &Path,
    skill: &BundledSkill,
) -> Result<SkillArtifact, RuntimeError> {
    let target = skills_dir.join(skill.name);
    let current = inspect_skill(skills_dir, skill).await?;
    match current.state {
        IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_MISSING
        | IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT => Ok(current),
        _ => {
            tokio::fs::remove_dir_all(&target)
                .await
                .map_err(|e| RuntimeError::io(format!("remove `{}`", target.display()), e))?;
            Ok(missing(&target, skill))
        }
    }
}

async fn inspect_skill(
    skills_dir: &Path,
    skill: &BundledSkill,
) -> Result<SkillArtifact, RuntimeError> {
    let target = skills_dir.join(skill.name);
    match tokio::fs::symlink_metadata(&target).await {
        // Managed skills are always real copies; a symlink here is user-authored/legacy.
        Ok(metadata) if metadata.file_type().is_symlink() => Ok(unmanaged_conflict(&target, skill)),
        Ok(metadata) if metadata.is_dir() => match read_marker(&target).await? {
            // Only a marker owned by soramux makes a directory ours to replace/delete. A marker
            // written by anything else (or a malformed file) is treated as user data.
            Some(marker) if marker.managed_by == MANAGED_BY => {
                if marker.bundle_hash == SKILL_BUNDLE_HASH {
                    Ok(installed(&target, skill))
                } else {
                    Ok(outdated(&target, skill))
                }
            }
            Some(_) | None => Ok(unmanaged_conflict(&target, skill)),
        },
        Ok(_) => Ok(unmanaged_conflict(&target, skill)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(missing(&target, skill)),
        Err(e) => Err(RuntimeError::io(format!("stat `{}`", target.display()), e)),
    }
}

/// Reads a marker file; `None` when it is missing or malformed (treated as unmanaged).
async fn read_marker(skill_dir: &Path) -> Result<Option<ManagedMarker>, RuntimeError> {
    let marker_path = skill_dir.join(MANAGED_MARKER_FILE);
    let bytes = match tokio::fs::read(&marker_path).await {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(RuntimeError::io(
                format!("read `{}`", marker_path.display()),
                e,
            ));
        }
    };
    Ok(serde_json::from_slice(&bytes).ok())
}

fn installed(target: &Path, skill: &BundledSkill) -> SkillArtifact {
    artifact(
        target,
        skill,
        IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED,
        "managed copy up to date",
    )
}

fn outdated(target: &Path, skill: &BundledSkill) -> SkillArtifact {
    artifact(
        target,
        skill,
        IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_OUTDATED,
        "managed copy has a stale bundle hash",
    )
}

fn missing(target: &Path, skill: &BundledSkill) -> SkillArtifact {
    artifact(
        target,
        skill,
        IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_MISSING,
        "managed skill not installed",
    )
}

fn unmanaged_conflict(target: &Path, skill: &BundledSkill) -> SkillArtifact {
    artifact(
        target,
        skill,
        IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT,
        "user-authored directory without a soramux marker was left untouched",
    )
}

fn artifact(
    target: &Path,
    skill: &BundledSkill,
    state: IntegrationArtifactState,
    detail: &str,
) -> SkillArtifact {
    SkillArtifact {
        name: skill.name.to_owned(),
        path: target.to_path_buf(),
        state,
        detail: detail.to_owned(),
    }
}

#[cfg(unix)]
async fn set_dir_mode(path: &Path) -> Result<(), RuntimeError> {
    use std::os::unix::fs::PermissionsExt as _;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(SKILL_DIR_MODE))
        .await
        .map_err(|e| RuntimeError::io(format!("chmod `{}`", path.display()), e))
}

#[cfg(not(unix))]
fn set_dir_mode(path: &Path) -> impl Future<Output = Result<(), RuntimeError>> {
    let _ = path;
    std::future::ready(Ok(()))
}

/// State of the `<data_dir>/bin/soramux` shim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliShimReport {
    /// Absolute path of the shim.
    pub path: PathBuf,
    /// Current link target on Unix; `None` when absent or when the shim is a Windows copy.
    pub linked_target: Option<PathBuf>,
    /// `true` when the shim already points at (or matches) the resolved CLI binary.
    pub up_to_date: bool,
}

/// Returns `<data_dir>/bin/soramux` (`soramux.exe` on Windows).
#[must_use]
pub fn cli_bin_shim_path(data_dir: &Path) -> PathBuf {
    data_dir.join(BIN_DIR).join(CLI_SHIM_NAME)
}

/// Ensures `<data_dir>/bin/soramux` points at `resolved_cli_binary` (ADR 0015 §5.3).
///
/// The shim is an absolute symlink on Unix and a file copy on Windows. Both are written to a
/// sibling temp path and renamed into place, so concurrent readers never observe a half-written
/// shim. An existing shim that already matches is left untouched; a stale link/copy is replaced.
///
/// # Errors
/// Returns [`RuntimeError::Io`] when creating `<data_dir>/bin`, linking/copying the binary, or
/// renaming the temp path fails.
pub async fn ensure_cli_bin_shim(
    data_dir: &Path,
    resolved_cli_binary: &Path,
) -> Result<CliShimReport, RuntimeError> {
    let bin_dir = data_dir.join(BIN_DIR);
    tokio::fs::create_dir_all(&bin_dir)
        .await
        .map_err(|e| RuntimeError::io(format!("create dir `{}`", bin_dir.display()), e))?;

    let current = cli_bin_shim_state(data_dir, resolved_cli_binary).await?;
    if current.up_to_date {
        return Ok(current);
    }

    let temp = bin_dir.join(format!("{TEMP_DIR_PREFIX}{}", uuid::Uuid::now_v7()));
    remove_if_exists(&temp).await?;

    #[cfg(unix)]
    {
        let target = resolve_binary(resolved_cli_binary).await;
        tokio::fs::symlink(&target, &temp).await.map_err(|e| {
            RuntimeError::io(
                format!("symlink `{}` -> `{}`", temp.display(), target.display()),
                e,
            )
        })?;
    }
    #[cfg(not(unix))]
    {
        tokio::fs::copy(resolved_cli_binary, &temp)
            .await
            .map_err(|e| {
                RuntimeError::io(
                    format!(
                        "copy `{}` -> `{}`",
                        resolved_cli_binary.display(),
                        temp.display()
                    ),
                    e,
                )
            })?;
    }

    // Unix `rename` atomically replaces the old link/copy. Windows refuses to replace, so the
    // stale shim is removed first (still no partially written file is ever visible).
    if cfg!(windows) {
        remove_if_exists(&cli_bin_shim_path(data_dir)).await?;
    }
    let path = cli_bin_shim_path(data_dir);
    tokio::fs::rename(&temp, &path)
        .await
        .map_err(|e| RuntimeError::io(format!("rename `{}`", path.display()), e))?;

    cli_bin_shim_state(data_dir, resolved_cli_binary).await
}

/// Reports whether the `<data_dir>/bin/soramux` shim is present and current (no writes).
///
/// # Errors
/// Returns [`RuntimeError::Io`] when reading the shim's link/file metadata fails for a reason
/// other than "not found".
pub async fn cli_bin_shim_state(
    data_dir: &Path,
    resolved_cli_binary: &Path,
) -> Result<CliShimReport, RuntimeError> {
    let path = cli_bin_shim_path(data_dir);
    let metadata = match tokio::fs::symlink_metadata(&path).await {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CliShimReport {
                path,
                linked_target: None,
                up_to_date: false,
            });
        }
        Err(e) => {
            return Err(RuntimeError::io(format!("stat `{}`", path.display()), e));
        }
    };

    #[cfg(unix)]
    {
        if metadata.file_type().is_symlink() {
            let linked = tokio::fs::read_link(&path)
                .await
                .map_err(|e| RuntimeError::io(format!("read link `{}`", path.display()), e))?;
            let up_to_date =
                resolve_binary(&linked).await == resolve_binary(resolved_cli_binary).await;
            return Ok(CliShimReport {
                path,
                linked_target: Some(linked),
                up_to_date,
            });
        }
        Ok(CliShimReport {
            path,
            linked_target: None,
            up_to_date: false,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        let up_to_date = match (
            tokio::fs::metadata(&path).await,
            tokio::fs::metadata(resolved_cli_binary).await,
        ) {
            (Ok(shim), Ok(binary)) => shim.len() == binary.len(),
            _ => false,
        };
        Ok(CliShimReport {
            path,
            linked_target: None,
            up_to_date,
        })
    }
}

#[cfg(unix)]
async fn resolve_binary(path: &Path) -> PathBuf {
    tokio::fs::canonicalize(path)
        .await
        .unwrap_or_else(|_| path.to_path_buf())
}

async fn remove_if_exists(path: &Path) -> Result<(), RuntimeError> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(_) => tokio::fs::remove_file(path)
            .await
            .map_err(|e| RuntimeError::io(format!("remove `{}`", path.display()), e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(RuntimeError::io(format!("stat `{}`", path.display()), e)),
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(
        clippy::unwrap_used,
        reason = "unit-test helpers outside #[test] fns panic on setup failure"
    )]

    use super::*;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    fn skills_root(root: &Path) -> PathBuf {
        root.join("skills")
    }

    async fn write_script(path: &Path, contents: &str) {
        tokio::fs::write(path, contents).await.unwrap();
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn materializes_all_bundled_skills_with_references_and_markers() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = skills_root(tmp.path());
        let report = materialize_bundled_skills(&dir).await.unwrap();

        assert_eq!(report.artifacts.len(), BUNDLED_SKILLS.len());
        for skill in BUNDLED_SKILLS {
            let target = dir.join(skill.name);
            assert_eq!(
                report.state_for(skill.name),
                Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED)
            );
            assert!(!target.is_symlink());
            assert_eq!(
                tokio::fs::read_to_string(target.join("SKILL.md"))
                    .await
                    .unwrap(),
                skill.skill_md
            );
            for (relative, contents) in skill.references {
                let reference = target.join(relative);
                assert!(reference.is_file(), "{} missing", reference.display());
                assert_eq!(
                    tokio::fs::read_to_string(&reference).await.unwrap(),
                    *contents
                );
            }
            let marker: ManagedMarker = serde_json::from_str(
                &tokio::fs::read_to_string(target.join(MANAGED_MARKER_FILE))
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(marker.managed_by, "soramux");
            assert_eq!(marker.bundle_hash, SKILL_BUNDLE_HASH);
        }
        let mode = std::fs::metadata(dir.join("soramux-orchestration"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, SKILL_DIR_MODE);
    }

    #[tokio::test]
    async fn idempotent_when_hash_matches_and_replaces_outdated() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = skills_root(tmp.path());
        materialize_bundled_skills(&dir).await.unwrap();
        let installed_at = tokio::fs::metadata(dir.join("soramux-tasks"))
            .await
            .unwrap();

        let second = materialize_bundled_skills(&dir).await.unwrap();
        assert_eq!(
            second.state_for("soramux-tasks"),
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED)
        );
        // No rewrite: the directory (and its inode ctime) stays as-is.
        assert_eq!(
            tokio::fs::metadata(dir.join("soramux-tasks"))
                .await
                .unwrap()
                .modified()
                .unwrap(),
            installed_at.modified().unwrap()
        );

        // Stale hash in the marker -> OUTDATED, then replaced.
        let stale = ManagedMarker {
            managed_by: "soramux".to_owned(),
            bundle_hash: "0".repeat(64),
        };
        tokio::fs::write(
            dir.join("soramux-tasks").join(MANAGED_MARKER_FILE),
            serde_json::to_vec(&stale).unwrap(),
        )
        .await
        .unwrap();
        let inspected = inspect_bundled_skills(&dir).await.unwrap();
        assert_eq!(
            inspected.state_for("soramux-tasks"),
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_OUTDATED)
        );
        let replaced = materialize_bundled_skills(&dir).await.unwrap();
        assert_eq!(
            replaced.state_for("soramux-tasks"),
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED)
        );
        let marker: ManagedMarker = serde_json::from_str(
            &tokio::fs::read_to_string(dir.join("soramux-tasks").join(MANAGED_MARKER_FILE))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(marker.bundle_hash, SKILL_BUNDLE_HASH);
    }

    #[tokio::test]
    async fn unmanaged_soramux_directory_is_never_overwritten_or_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = skills_root(tmp.path());
        let user_skill = dir.join("soramux-tasks");
        tokio::fs::create_dir_all(&user_skill).await.unwrap();
        tokio::fs::write(user_skill.join("SKILL.md"), "user-authored")
            .await
            .unwrap();

        let report = materialize_bundled_skills(&dir).await.unwrap();
        assert_eq!(
            report.state_for("soramux-tasks"),
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT)
        );
        assert_eq!(
            tokio::fs::read_to_string(user_skill.join("SKILL.md"))
                .await
                .unwrap(),
            "user-authored"
        );
        assert!(!user_skill.join(MANAGED_MARKER_FILE).exists());

        let removed = remove_bundled_skills(&dir).await.unwrap();
        assert_eq!(
            removed.state_for("soramux-tasks"),
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT)
        );
        assert!(user_skill.join("SKILL.md").is_file());
    }

    #[tokio::test]
    async fn removal_only_deletes_marker_verified_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = skills_root(tmp.path());
        materialize_bundled_skills(&dir).await.unwrap();
        let report = remove_bundled_skills(&dir).await.unwrap();
        for skill in BUNDLED_SKILLS {
            assert_eq!(
                report.state_for(skill.name),
                Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_MISSING)
            );
            assert!(!dir.join(skill.name).exists());
        }
    }

    #[tokio::test]
    async fn user_skills_are_symlinked_not_copied() {
        // Rendered by `project_user_skills`, which is exercised in `profile_home` tests; this
        // verifies the materializer never follows a user symlink.
        let tmp = tempfile::tempdir().unwrap();
        let dir = skills_root(tmp.path());
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let host = tmp.path().join("host-skill");
        tokio::fs::create_dir_all(&host).await.unwrap();
        tokio::fs::write(host.join("SKILL.md"), "user")
            .await
            .unwrap();
        symlink(&host, dir.join("soramux-orchestration")).unwrap();
        let report = materialize_bundled_skills(&dir).await.unwrap();
        assert_eq!(
            report.state_for("soramux-orchestration"),
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT)
        );
        assert!(dir.join("soramux-orchestration").is_symlink());
        assert!(host.join("SKILL.md").is_file());
    }

    #[tokio::test]
    async fn cli_shim_is_idempotent_and_replaces_stale_links() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let first_bin = tmp.path().join("soramux-v1");
        let second_bin = tmp.path().join("soramux-v2");
        write_script(&first_bin, "#!/bin/sh\necho v1\n").await;
        write_script(&second_bin, "#!/bin/sh\necho v2\n").await;

        let report = ensure_cli_bin_shim(&data_dir, &first_bin).await.unwrap();
        assert!(report.up_to_date);
        assert_eq!(std::fs::read_link(&report.path).unwrap(), first_bin);

        // Stale target is replaced.
        let report = ensure_cli_bin_shim(&data_dir, &second_bin).await.unwrap();
        assert!(report.up_to_date);
        assert_eq!(std::fs::read_link(&report.path).unwrap(), second_bin);

        // Re-running with the current target leaves the inode alone.
        let before = tokio::fs::symlink_metadata(&report.path).await.unwrap();
        let again = ensure_cli_bin_shim(&data_dir, &second_bin).await.unwrap();
        assert!(again.up_to_date);
        let after = tokio::fs::symlink_metadata(&report.path).await.unwrap();
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    }

    #[tokio::test]
    async fn host_scope_install_and_uninstall_never_touch_unmanaged_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let host = tmp.path().join(".claude").join("skills");
        tokio::fs::create_dir_all(host.join("soramux-tasks"))
            .await
            .unwrap();
        tokio::fs::write(host.join("soramux-tasks").join("SKILL.md"), "mine")
            .await
            .unwrap();

        let preview = install_host_skills(&host, true).await.unwrap();
        assert!(!host.join("soramux-orchestration").exists());
        assert_eq!(
            preview
                .artifacts
                .iter()
                .find(|artifact| artifact.name == "soramux-tasks")
                .map(|artifact| artifact.state),
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT)
        );

        let installed = install_host_skills(&host, false).await.unwrap();
        assert_eq!(
            installed
                .artifacts
                .iter()
                .find(|artifact| artifact.name == "soramux-tasks")
                .map(|artifact| artifact.state),
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT)
        );
        assert_eq!(
            tokio::fs::read_to_string(host.join("soramux-tasks").join("SKILL.md"))
                .await
                .unwrap(),
            "mine"
        );

        let uninstalled = uninstall_host_skills(&host, false).await.unwrap();
        assert_eq!(
            uninstalled
                .artifacts
                .iter()
                .find(|artifact| artifact.name == "soramux-tasks")
                .map(|artifact| artifact.state),
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT)
        );
        assert!(host.join("soramux-tasks").join("SKILL.md").is_file());
        assert!(!host.join("soramux-orchestration").exists());
        assert!(!host.join("soramux-worktree").exists());
    }

    #[tokio::test]
    async fn host_scope_dry_run_reports_actions_without_writing() {
        let tmp = tempfile::tempdir().unwrap();
        let host = tmp.path().join(".codex").join("skills");
        let preview = install_host_skills(&host, true).await.unwrap();
        assert!(preview.actions.iter().all(|action| action.changes));
        assert!(!host.exists());

        install_host_skills(&host, false).await.unwrap();
        let cleanup = uninstall_host_skills(&host, true).await.unwrap();
        assert!(cleanup.actions.iter().all(|action| action.changes));
        assert!(host.join("soramux-tasks").is_dir());
    }

    #[tokio::test]
    async fn marker_owned_by_another_tool_is_treated_as_unmanaged() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = skills_root(tmp.path());
        let skill_dir = dir.join("soramux-worktree");
        tokio::fs::create_dir_all(&skill_dir).await.unwrap();
        let foreign = ManagedMarker {
            managed_by: "another-tool".to_owned(),
            bundle_hash: SKILL_BUNDLE_HASH.to_owned(),
        };
        tokio::fs::write(
            skill_dir.join(MANAGED_MARKER_FILE),
            serde_json::to_vec(&foreign).unwrap(),
        )
        .await
        .unwrap();
        tokio::fs::write(skill_dir.join("SKILL.md"), "foreign")
            .await
            .unwrap();

        let report = materialize_bundled_skills(&dir).await.unwrap();
        assert_eq!(
            report.state_for("soramux-worktree"),
            Some(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT)
        );
        assert_eq!(
            tokio::fs::read_to_string(skill_dir.join("SKILL.md"))
                .await
                .unwrap(),
            "foreign"
        );
    }
}
