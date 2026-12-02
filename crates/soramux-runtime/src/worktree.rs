//! `git worktree` operations under `<repo_root>/.worktree/<slug>`
//! (docs/SPEC.md §3, docs/architecture/worktree-management.md).
//!
//! These functions are the I/O half of the worktree standard; slug/exclude/confinement rules
//! are pure and live in [`soramux_core::worktree`]. Callers (the daemon's
//! `WorktreeManagerActor`) must serialize mutations per project.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use soramux_core::proto::{AnalyzeWorktreesResponse, PruneWorktreesResponse, WorktreeInfo};
use soramux_core::worktree::{WORKTREE_DIR, ensure_exclude_content, validate_slug, worktree_path};

use crate::RuntimeError;
use crate::fs_sandbox::spawn_blocking;
use crate::git::git;

/// Directory under `.worktree/` reserved for the shared Cargo target (Mode B); never a
/// worktree, never analyzed or pruned.
pub const SHARED_TARGET_DIR: &str = ".shared-target";

/// Map from worktree slug to the id of the session bound to it.
pub type BoundSessions = BTreeMap<String, String>;

/// Whether `dir` is inside a git work tree. Plain folders can be registered as
/// projects too; they simply cannot host `.worktree/` session worktrees.
/// Any git failure (not a repo, git missing, timeout) reads as `false`.
pub async fn is_git_work_tree(dir: &Path) -> bool {
    git(dir, ["rev-parse", "--is-inside-work-tree"])
        .await
        .is_ok_and(|out| out.stdout.trim() == "true")
}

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
    // Reject a symlinked/non-directory container: `create_dir_all` would silently follow it,
    // placing the worktree outside `<repo_root>/.worktree/`.
    if let Ok(meta) = tokio::fs::symlink_metadata(&container).await
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(RuntimeError::InvalidSpec(format!(
            "worktree container `{}` must be a real directory",
            container.display()
        )));
    }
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
        match analyze_entry(&repo_root, entry, &listing.main_head, bound_sessions).await {
            Ok(info) => worktrees.push(info),
            Err(error) => {
                // A broken/stale worktree must not hide the rest of the report. It is
                // reported conservatively (locked) so pruning never touches it.
                tracing::warn!(path = %entry.path.display(), %error, "worktree analysis failed");
                worktrees.push(WorktreeInfo {
                    path: entry.path.to_string_lossy().into_owned(),
                    branch: entry.branch.clone(),
                    disk_bytes: 0,
                    is_dirty: true,
                    unmerged_commits: u32::MAX,
                    slug: entry.slug.clone(),
                    locked: true,
                    lock_reason: "analysis failed".to_owned(),
                    ..Default::default()
                });
            }
        }
    }
    let total_disk_bytes = worktrees
        .iter()
        .fold(0u64, |total, w| total.saturating_add(w.disk_bytes));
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
    let Some(canonical_container) = managed_container(&repo_root).await? else {
        return Ok(PruneWorktreesResponse::default());
    };
    let analysis = analyze_worktrees(&repo_root, bound_sessions).await?;
    let mut response = PruneWorktreesResponse::default();
    for wt in analysis.worktrees {
        let skip_reason = prune_skip_reason(&wt, include_dirty);
        if let Some(reason) = skip_reason {
            tracing::debug!(path = %wt.path, reason, "prune: skipping worktree");
            continue;
        }
        let path = PathBuf::from(&wt.path);
        let Some(canonical_path) = validate_managed_path(&canonical_container, &path).await else {
            tracing::warn!(path = %wt.path, "prune: refusing path outside .worktree/");
            continue;
        };
        if !dry_run {
            let mut args = vec!["worktree".into(), "remove".into()];
            if wt.is_dirty {
                args.push("--force".into());
            }
            args.push(canonical_path.into_os_string());
            git(&repo_root, &args).await?;
            tracing::info!(path = %wt.path, bytes = wt.disk_bytes, "pruned worktree");
        }
        response.reclaimed_bytes = response.reclaimed_bytes.saturating_add(wt.disk_bytes);
        response.removed_paths.push(wt.path);
    }
    Ok(response)
}

/// Removes one clean, unlocked worktree after a fresh safety analysis. Used for automatic
/// session cleanup, which follows the same rules as [`prune_worktrees`]: dirty worktrees and
/// worktrees with unmerged commits are always refused (there is no `include_dirty` override
/// on this path), and the path must canonicalize to a direct child of `.worktree/`.
///
/// # Errors
/// [`RuntimeError::WorktreeProtected`] if the worktree is dirty, locked, unmerged, or no
/// longer a managed worktree; [`RuntimeError::Git`] if `git worktree remove` fails.
pub async fn remove_worktree_safe(
    repo_root: &Path,
    path: &Path,
    bound_sessions: &BoundSessions,
) -> Result<(), RuntimeError> {
    let repo_root = canonical(repo_root).await?;
    let Some(canonical_container) = managed_container(&repo_root).await? else {
        return Err(RuntimeError::WorktreeProtected {
            path: path.to_path_buf(),
            reason: "no `.worktree/` container".to_owned(),
        });
    };
    let analysis = analyze_worktrees(&repo_root, bound_sessions).await?;
    let wt = analysis
        .worktrees
        .into_iter()
        .find(|w| Path::new(&w.path) == path)
        .ok_or_else(|| RuntimeError::WorktreeProtected {
            path: path.to_path_buf(),
            reason: "not a managed worktree".to_owned(),
        })?;
    if let Some(reason) = prune_skip_reason(&wt, false) {
        return Err(RuntimeError::WorktreeProtected {
            path: path.to_path_buf(),
            reason: reason.to_owned(),
        });
    }
    let canonical_path = validate_managed_path(&canonical_container, path)
        .await
        .ok_or_else(|| RuntimeError::WorktreeProtected {
            path: path.to_path_buf(),
            reason: "path is outside `<repo_root>/.worktree/`".to_owned(),
        })?;
    git(
        &repo_root,
        ["worktree", "remove", &canonical_path.to_string_lossy()],
    )
    .await?;
    Ok(())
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
    let parsed = parse_porcelain(&out.stdout);
    // `git worktree list` always lists the main working tree first, even when it is bare.
    let main_head = parsed.first().map_or_default(|e| e.head.clone());
    let entries = parsed.into_iter();
    let container = managed_container(repo_root).await?;
    let mut managed = Vec::new();
    for mut entry in entries {
        let Some(container) = container.as_deref() else {
            continue;
        };
        // Registered paths may be stale (prunable); fall back to the raw path.
        let path = tokio::fs::canonicalize(&entry.path)
            .await
            .unwrap_or_else(|_| entry.path.clone());
        if !is_direct_child(container, &path) {
            continue;
        }
        let Some(slug) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if slug == SHARED_TARGET_DIR || !is_managed_slug(slug) {
            tracing::debug!(path = %path.display(), slug, "ignoring non-managed worktree");
            continue;
        }
        entry.slug = slug.to_owned();
        entry.path = path;
        managed.push(entry);
    }
    Ok(Listing { main_head, managed })
}

/// Why a clean analysis candidate must not be pruned.
fn prune_skip_reason(wt: &WorktreeInfo, include_dirty: bool) -> Option<&'static str> {
    if wt.slug.is_empty() || !is_managed_slug(&wt.slug) {
        Some("not a managed worktree")
    } else if wt.locked {
        Some("locked")
    } else if !wt.bound_session_id.is_empty() {
        Some("bound to a session")
    } else if wt.is_dirty && !include_dirty {
        Some("dirty")
    } else if wt.unmerged_commits > 0 {
        Some("unmerged commits")
    } else {
        None
    }
}

/// Whether `child` is exactly one level below `container` (never a prefix-only match).
fn is_direct_child(container: &Path, child: &Path) -> bool {
    child.parent() == Some(container)
}

/// Managed slugs are deliberately ASCII-only ([`validate_slug`]): this rejects `.`/`..`,
/// empty names, and non-ASCII or otherwise unportable names.
fn is_managed_slug(slug: &str) -> bool {
    validate_slug(slug).is_ok()
}

/// Resolves `<repo_root>/.worktree` when present, rejecting a symlinked or non-directory
/// container so paths can never escape the repository via `.worktree` itself.
async fn managed_container(repo_root: &Path) -> Result<Option<PathBuf>, RuntimeError> {
    let container = repo_root.join(WORKTREE_DIR);
    let meta = match tokio::fs::symlink_metadata(&container).await {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(RuntimeError::io(
                format!("stat worktree container `{}`", container.display()),
                e,
            ));
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(RuntimeError::InvalidSpec(format!(
            "worktree container `{}` must be a real directory",
            container.display()
        )));
    }
    let canonical = tokio::fs::canonicalize(&container).await.map_err(|e| {
        RuntimeError::io(
            format!("canonicalize worktree container `{}`", container.display()),
            e,
        )
    })?;
    if canonical != container {
        return Err(RuntimeError::InvalidSpec(format!(
            "worktree container `{}` resolves outside the repository",
            container.display()
        )));
    }
    Ok(Some(canonical))
}

/// Canonicalizes a candidate and verifies it is exactly one level below the canonical
/// `.worktree/` container.
async fn validate_managed_path(canonical_container: &Path, path: &Path) -> Option<PathBuf> {
    let canonical_path = tokio::fs::canonicalize(path).await.ok()?;
    if !is_direct_child(canonical_container, &canonical_path) {
        return None;
    }
    let file_name = canonical_path.file_name()?.to_str()?;
    if file_name == SHARED_TARGET_DIR || !is_managed_slug(file_name) {
        return None;
    }
    Some(canonical_path)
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
        let is_dirty = worktree_is_dirty(&entry.path).await?;
        let root = entry.path.clone();
        let bytes = spawn_blocking(move || Ok(dir_size(&root))).await?;
        (is_dirty, bytes)
    } else {
        (false, 0)
    };
    let unmerged_commits = unmerged_commits(repo_root, main_head, &entry.head).await?;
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

/// Counts commits reachable from `head` but not from the main worktree's `HEAD`. A non-zero
/// count protects the worktree from pruning even when the commit was merged (historically or
/// via a different merge strategy); only an explicitly re-based/truncated worktree reports 0.
async fn unmerged_commits(
    repo_root: &Path,
    main_head: &str,
    head: &str,
) -> Result<u32, RuntimeError> {
    if head.is_empty() || main_head.is_empty() {
        return Ok(0);
    }
    // `git rev-list --count` writes a plain decimal; anything else is a failed probe, not 0.
    let range = format!("{main_head}..{head}");
    let out = git(repo_root, ["rev-list", "--count", &range]).await?;
    out.stdout.trim().parse().map_err(|_| {
        RuntimeError::InvalidSpec(format!(
            "`git rev-list --count {range}` returned `{}`",
            out.stdout.trim()
        ))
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
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file()
                && let Ok(meta) = entry.metadata()
            {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// Whether the worktree has staged, unstaged, or untracked changes (`git status --porcelain`
/// covers all three). Analysis is read-only, so `GIT_OPTIONAL_LOCKS=0` prevents index refreshes.
async fn worktree_is_dirty(path: &Path) -> Result<bool, RuntimeError> {
    let status = git(path, ["status", "--porcelain"]).await?;
    Ok(!status.stdout.trim().is_empty())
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
