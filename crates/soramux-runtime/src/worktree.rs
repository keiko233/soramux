//! `git worktree` operations under `<repo_root>/.worktree/<slug>`
//! (docs/SPEC.md §3, docs/architecture/worktree-management.md).
//!
//! These functions are the I/O half of the worktree standard; slug/exclude/confinement rules
//! are pure and live in [`soramux_core::worktree`]. Callers (the daemon's
//! `WorktreeManagerActor`) must serialize mutations per project.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use soramux_core::proto::{AnalyzeWorktreesResponse, PruneWorktreesResponse, WorktreeInfo};
use soramux_core::worktree::{WORKTREE_DIR, ensure_exclude_content, worktree_path};

use crate::RuntimeError;
use crate::fs_sandbox::spawn_blocking;
use crate::git::git;

/// Directory under `.worktree/` reserved for the shared Cargo target (Mode B); never a
/// worktree, never analyzed or pruned.
pub const SHARED_TARGET_DIR: &str = ".shared-target";

/// Map from worktree slug to the id of the session bound to it.
pub type BoundSessions = BTreeMap<String, String>;

/// Idempotently adds `/.worktree/` to the common gitdir's `info/exclude` (never `.gitignore`).
/// Returns `true` if the file was changed.
///
/// # Errors
/// [`RuntimeError::Git`] if `repo_root` is not a git repository, or I/O errors.
pub async fn ensure_exclude(repo_root: &Path) -> Result<bool, RuntimeError> {
    let common = git(repo_root, ["rev-parse", "--git-common-dir"]).await?;
    let common = PathBuf::from(common.stdout.trim());
    let common = if common.is_absolute() {
        common
    } else {
        repo_root.join(common)
    };
    let exclude = common.join("info").join("exclude");
    spawn_blocking(move || {
        let existing = match std::fs::read_to_string(&exclude) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                return Err(RuntimeError::io(format!("read `{}`", exclude.display()), e));
            }
        };
        let Some(updated) = ensure_exclude_content(&existing) else {
            return Ok(false);
        };
        if let Some(info) = exclude.parent() {
            std::fs::create_dir_all(info)
                .map_err(|e| RuntimeError::io(format!("create `{}`", info.display()), e))?;
        }
        std::fs::write(&exclude, updated)
            .map_err(|e| RuntimeError::io(format!("write `{}`", exclude.display()), e))?;
        Ok(true)
    })
    .await
}

/// Creates `<repo_root>/.worktree/<slug>` checked out on `branch_name` (created from `HEAD`
/// if it does not exist yet).
///
/// # Errors
/// [`RuntimeError::Core`] for an invalid slug, [`RuntimeError::InvalidSpec`] if the path is
/// already taken or the branch name is invalid, [`RuntimeError::Git`] on git failure.
pub async fn create_worktree(
    repo_root: &Path,
    slug: &str,
    branch_name: &str,
) -> Result<WorktreeInfo, RuntimeError> {
    let repo_root = canonical(repo_root).await?;
    let path = worktree_path(&repo_root, slug)?;
    git(&repo_root, ["check-ref-format", "--branch", branch_name])
        .await
        .map_err(|_| RuntimeError::InvalidSpec(format!("invalid branch name `{branch_name}`")))?;
    ensure_exclude(&repo_root).await?;

    if tokio::fs::symlink_metadata(&path).await.is_ok() {
        return Err(RuntimeError::InvalidSpec(format!(
            "worktree path `{}` already exists",
            path.display()
        )));
    }
    let container = repo_root.join(WORKTREE_DIR);
    tokio::fs::create_dir_all(&container)
        .await
        .map_err(|e| RuntimeError::io(format!("create `{}`", container.display()), e))?;

    let branch_ref = format!("refs/heads/{branch_name}");
    let branch_exists = git(
        &repo_root,
        ["rev-parse", "--verify", "--quiet", &branch_ref],
    )
    .await
    .is_ok();
    let path_os = path.as_os_str().to_owned();
    if branch_exists {
        git(
            &repo_root,
            [
                "worktree".as_ref(),
                "add".as_ref(),
                path_os.as_os_str(),
                branch_name.as_ref(),
            ],
        )
        .await?;
    } else {
        git(
            &repo_root,
            [
                "worktree".as_ref(),
                "add".as_ref(),
                "-b".as_ref(),
                branch_name.as_ref(),
                path_os.as_os_str(),
            ],
        )
        .await?;
    }
    find_worktree(&repo_root, slug, &BoundSessions::new()).await
}

/// Enumerates soramux worktrees (`.worktree/<slug>`, excluding `.shared-target`) with disk
/// usage, dirty state, unmerged commits relative to the main worktree's `HEAD`, lock state
/// and bound session.
///
/// # Errors
/// [`RuntimeError::Git`] / I/O errors.
pub async fn analyze_worktrees(
    repo_root: &Path,
    bound_sessions: &BoundSessions,
) -> Result<AnalyzeWorktreesResponse, RuntimeError> {
    let repo_root = canonical(repo_root).await?;
    let listing = list_entries(&repo_root).await?;
    let mut worktrees = Vec::new();
    for entry in &listing.managed {
        worktrees.push(analyze_entry(&repo_root, entry, &listing.main_head, bound_sessions).await?);
    }
    let total_disk_bytes = worktrees.iter().map(|w| w.disk_bytes).sum();
    let orphaned_count = u32::try_from(
        worktrees
            .iter()
            .filter(|w| w.bound_session_id.is_empty())
            .count(),
    )
    .unwrap_or(u32::MAX);
    Ok(AnalyzeWorktreesResponse {
        worktrees,
        total_disk_bytes,
        orphaned_count,
        ..Default::default()
    })
}

/// Removes stale worktrees after a fresh analysis. Never touches the main tree, locked
/// worktrees, worktrees bound to a session, worktrees with unmerged commits, or dirty ones
/// unless `include_dirty`. With `dry_run`, only reports what would be removed.
///
/// On the first failed removal the operation stops and returns the error; remaining
/// worktrees are left untouched.
///
/// # Errors
/// [`RuntimeError::Git`] / I/O errors.
pub async fn prune_worktrees(
    repo_root: &Path,
    dry_run: bool,
    include_dirty: bool,
    bound_sessions: &BoundSessions,
) -> Result<PruneWorktreesResponse, RuntimeError> {
    let repo_root = canonical(repo_root).await?;
    let container = repo_root.join(WORKTREE_DIR);
    let analysis = analyze_worktrees(&repo_root, bound_sessions).await?;
    let mut response = PruneWorktreesResponse::default();
    for wt in analysis.worktrees {
        let skip_reason = if wt.locked {
            Some("locked")
        } else if !wt.bound_session_id.is_empty() {
            Some("bound to a session")
        } else if wt.is_dirty && !include_dirty {
            Some("dirty")
        } else if wt.unmerged_commits > 0 {
            Some("unmerged commits")
        } else {
            None
        };
        if let Some(reason) = skip_reason {
            tracing::debug!(path = %wt.path, reason, "prune: skipping worktree");
            continue;
        }
        let path = PathBuf::from(&wt.path);
        if path.parent() != Some(container.as_path()) {
            tracing::warn!(path = %wt.path, "prune: refusing path outside .worktree/");
            continue;
        }
        if !dry_run {
            let mut args = vec!["worktree".into(), "remove".into()];
            if wt.is_dirty {
                args.push("--force".into());
            }
            args.push(path.into_os_string());
            git(&repo_root, &args).await?;
            tracing::info!(path = %wt.path, bytes = wt.disk_bytes, "pruned worktree");
        }
        response.reclaimed_bytes += wt.disk_bytes;
        response.removed_paths.push(wt.path);
    }
    Ok(response)
}

/// Locks a worktree with `git worktree lock --reason` so it is never pruned. Re-locking with a
/// different reason replaces the reason.
///
/// # Errors
/// [`RuntimeError::NotFound`] if no such managed worktree exists, or git errors.
pub async fn lock_worktree(
    repo_root: &Path,
    slug: &str,
    reason: &str,
) -> Result<WorktreeInfo, RuntimeError> {
    let repo_root = canonical(repo_root).await?;
    let current = find_worktree(&repo_root, slug, &BoundSessions::new()).await?;
    if current.locked {
        if current.lock_reason == reason {
            return Ok(current);
        }
        git(&repo_root, ["worktree", "unlock", current.path.as_str()]).await?;
    }
    if reason.is_empty() {
        git(&repo_root, ["worktree", "lock", current.path.as_str()]).await?;
    } else {
        git(
            &repo_root,
            [
                "worktree",
                "lock",
                "--reason",
                reason,
                current.path.as_str(),
            ],
        )
        .await?;
    }
    find_worktree(&repo_root, slug, &BoundSessions::new()).await
}

/// Unlocks a worktree (`git worktree unlock`); a no-op if it is not locked.
///
/// # Errors
/// [`RuntimeError::NotFound`] if no such managed worktree exists, or git errors.
pub async fn unlock_worktree(repo_root: &Path, slug: &str) -> Result<WorktreeInfo, RuntimeError> {
    let repo_root = canonical(repo_root).await?;
    let current = find_worktree(&repo_root, slug, &BoundSessions::new()).await?;
    if !current.locked {
        return Ok(current);
    }
    git(&repo_root, ["worktree", "unlock", current.path.as_str()]).await?;
    find_worktree(&repo_root, slug, &BoundSessions::new()).await
}

/// Analyzes a single managed worktree by slug.
///
/// # Errors
/// [`RuntimeError::NotFound`] if `slug` is not a registered worktree under `.worktree/`.
pub async fn find_worktree(
    repo_root: &Path,
    slug: &str,
    bound_sessions: &BoundSessions,
) -> Result<WorktreeInfo, RuntimeError> {
    let repo_root = canonical(repo_root).await?;
    let expected = worktree_path(&repo_root, slug)?;
    let listing = list_entries(&repo_root).await?;
    let entry = listing
        .managed
        .iter()
        .find(|e| e.slug == slug)
        .ok_or(RuntimeError::NotFound(expected))?;
    analyze_entry(&repo_root, entry, &listing.main_head, bound_sessions).await
}

/// One record of `git worktree list --porcelain -z`.
#[derive(Debug, Default, Clone)]
struct Entry {
    path: PathBuf,
    head: String,
    branch: String,
    locked: Option<String>,
    slug: String,
}

struct Listing {
    main_head: String,
    managed: Vec<Entry>,
}

async fn canonical(path: &Path) -> Result<PathBuf, RuntimeError> {
    tokio::fs::canonicalize(path)
        .await
        .map_err(|e| RuntimeError::io(format!("canonicalize `{}`", path.display()), e))
}

fn parse_porcelain(raw: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut current: Option<Entry> = None;
    for field in raw.split('\0') {
        if field.is_empty() {
            if let Some(e) = current.take() {
                entries.push(e);
            }
            continue;
        }
        let (key, value) = field.split_once(' ').unwrap_or((field, ""));
        if key == "worktree" {
            if let Some(e) = current.take() {
                entries.push(e);
            }
            current = Some(Entry {
                path: PathBuf::from(value),
                ..Entry::default()
            });
            continue;
        }
        let Some(e) = current.as_mut() else { continue };
        match key {
            "HEAD" => value.clone_into(&mut e.head),
            "branch" => {
                value
                    .strip_prefix("refs/heads/")
                    .unwrap_or(value)
                    .clone_into(&mut e.branch);
            }
            "locked" => e.locked = Some(value.to_owned()),
            _ => {}
        }
    }
    if let Some(e) = current {
        entries.push(e);
    }
    entries
}

async fn list_entries(repo_root: &Path) -> Result<Listing, RuntimeError> {
    let out = git(repo_root, ["worktree", "list", "--porcelain", "-z"]).await?;
    let mut entries = parse_porcelain(&out.stdout).into_iter();
    let main_head = entries.next().map_or_default(|e| e.head);
    let container = repo_root.join(WORKTREE_DIR);
    let mut managed = Vec::new();
    for mut entry in entries {
        // Registered paths may be stale (prunable); fall back to the raw path.
        let path = tokio::fs::canonicalize(&entry.path)
            .await
            .unwrap_or_else(|_| entry.path.clone());
        if path.parent() != Some(container.as_path()) {
            continue;
        }
        let Some(slug) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if slug == SHARED_TARGET_DIR {
            continue;
        }
        entry.slug = slug.to_owned();
        entry.path = path;
        managed.push(entry);
    }
    Ok(Listing { main_head, managed })
}

async fn analyze_entry(
    repo_root: &Path,
    entry: &Entry,
    main_head: &str,
    bound_sessions: &BoundSessions,
) -> Result<WorktreeInfo, RuntimeError> {
    let exists = tokio::fs::metadata(&entry.path)
        .await
        .is_ok_and(|m| m.is_dir());
    let (is_dirty, disk_bytes) = if exists {
        let status = git(&entry.path, ["status", "--porcelain"]).await?;
        let root = entry.path.clone();
        let bytes = spawn_blocking(move || Ok(dir_size(&root))).await?;
        (!status.stdout.trim().is_empty(), bytes)
    } else {
        (false, 0)
    };
    let unmerged_commits = if entry.head.is_empty() || main_head.is_empty() {
        0
    } else {
        let range = format!("{main_head}..{}", entry.head);
        let out = git(repo_root, ["rev-list", "--count", &range]).await?;
        out.stdout.trim().parse().unwrap_or(0)
    };
    Ok(WorktreeInfo {
        path: entry.path.to_string_lossy().into_owned(),
        branch: entry.branch.clone(),
        bound_session_id: bound_sessions.get(&entry.slug).cloned().unwrap_or_default(),
        disk_bytes,
        is_dirty,
        unmerged_commits,
        slug: entry.slug.clone(),
        locked: entry.locked.is_some(),
        lock_reason: entry.locked.clone().unwrap_or_default(),
        ..Default::default()
    })
}

/// Apparent size of a directory tree, not following symlinks; unreadable entries are skipped.
fn dir_size(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_records() {
        let raw = "worktree /r\0HEAD aaa\0branch refs/heads/main\0\0\
                   worktree /r/.worktree/a\0HEAD bbb\0detached\0locked busy agent\0\0\
                   worktree /r/.worktree/b\0HEAD ccc\0branch refs/heads/feat/x\0locked\0\0";
        let entries = parse_porcelain(raw);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].branch, "main");
        assert_eq!(entries[1].locked.as_deref(), Some("busy agent"));
        assert_eq!(entries[1].branch, "");
        assert_eq!(entries[2].branch, "feat/x");
        assert_eq!(entries[2].locked.as_deref(), Some(""));
    }
}
