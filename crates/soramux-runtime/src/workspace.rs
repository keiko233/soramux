//! Read-only workspace helpers backing `WorkspaceService.ListDirectory` / `ReadFile` /
//! `GetGitDiff` / `GetPrStatus`, confined to the session `working_dir` like ACP `fs/*`.

use std::collections::HashMap;
use std::io::{ErrorKind, Read as _};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use soramux_core::proto::{
    BrowseHostDirectoryResponse, DirEntry, GetGitDiffResponse, GetGitStatusResponse,
    GetPrStatusResponse, GitFileChange, HostDirEntry, ReadFileResponse,
    SearchWorkspaceFilesResponse, WorkspaceFileMatch,
};
use soramux_core::worktree::is_confined_path;
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;

use crate::RuntimeError;
use crate::fs_sandbox::{resolve_confined_path, spawn_blocking};
use crate::git::git;

/// Default and maximum byte budget for [`read_file_bounded`].
pub const MAX_READ_FILE_BYTES: u32 = 4 * 1024 * 1024;

/// Bytes inspected for NUL when classifying a file as binary.
const BINARY_SNIFF_BYTES: usize = 8000;

/// Deadline for a single `gh` invocation.
const GH_TIMEOUT: Duration = Duration::from_secs(15);

/// Largest accepted `gh` stdout (JSON only; anything larger is treated as malformed).
const GH_MAX_STDOUT_BYTES: usize = 16 * 1024 * 1024;

/// Largest stderr snippet retained for error reporting.
const GH_MAX_STDERR_BYTES: usize = 8 * 1024;

/// Maximum child directories returned by [`browse_host_directory`].
const MAX_BROWSE_ENTRIES: usize = 4096;

/// Default and maximum matches returned by [`search_workspace_files`].
pub const SEARCH_WORKSPACE_DEFAULT_LIMIT: usize = 50;
pub const SEARCH_WORKSPACE_MAX_LIMIT: usize = 200;

/// Bounded number of directory entries inspected by one workspace search.
const SEARCH_WORKSPACE_MAX_ENTRIES: usize = 10_000;

/// Directories never traversed by the composer's `@` mention search.
const SEARCH_WORKSPACE_SKIPPED_DIRS: &[&str] = &[
    ".git",
    ".worktree",
    ".soramux-attachments",
    "node_modules",
    "target",
    "dist",
    ".next",
    ".turbo",
];

/// Maximum bytes read from `.git/HEAD` when classifying a browsed folder.
const MAX_GIT_HEAD_BYTES: u64 = 512;

/// Maximum bytes read from a linked-worktree `.git` pointer file.
const MAX_DOT_GIT_FILE_BYTES: u64 = 1024;

/// Canonicalizes and deduplicates configured browse roots, keeping only existing directories.
#[must_use]
pub fn canonicalize_browse_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in roots {
        let Ok(canonical) = std::fs::canonicalize(root) else {
            continue;
        };
        if std::fs::metadata(&canonical).is_ok_and(|m| m.is_dir()) && !out.contains(&canonical) {
            out.push(canonical);
        }
    }
    out
}

/// Lists immediate child **directories** on the host for the Project Picker ("Open folder…").
///
/// Read-only, directories-only (files and file contents are never returned), confined to
/// `allowed_roots` (typically the user's home directory). Rejects `..` traversals, relative
/// paths other than `~` / `~/…`, and symlink escapes outside `allowed_roots`.
///
/// # Errors
/// - [`RuntimeError::Precondition`] if `allowed_roots` contains no existing directory.
/// - [`RuntimeError::PathEscape`] if `requested_path` uses `..` or escapes `allowed_roots`.
/// - [`RuntimeError::InvalidSpec`] if `requested_path` is relative (not `~`), contains NUL, or
///   points to a non-directory.
/// - [`RuntimeError::NotFound`] if the target directory does not exist inside `allowed_roots`.
pub async fn browse_host_directory(
    allowed_roots: &[PathBuf],
    home_dir: Option<&Path>,
    requested_path: &str,
    include_hidden: bool,
) -> Result<BrowseHostDirectoryResponse, RuntimeError> {
    let raw_roots = allowed_roots.to_vec();
    let home = home_dir.map(Path::to_path_buf);
    let requested = requested_path.to_owned();
    spawn_blocking(move || {
        browse_host_directory_sync(&raw_roots, home.as_deref(), &requested, include_hidden)
    })
    .await
}

fn browse_host_directory_sync(
    raw_roots: &[PathBuf],
    home_dir: Option<&Path>,
    requested_path: &str,
    include_hidden: bool,
) -> Result<BrowseHostDirectoryResponse, RuntimeError> {
    let roots = canonicalize_browse_roots(raw_roots);
    let Some(first_root) = roots.first() else {
        return Err(RuntimeError::Precondition(
            "host directory browsing is disabled (no valid browse roots configured)".to_owned(),
        ));
    };
    let canonical_home = home_dir
        .and_then(|h| std::fs::canonicalize(h).ok())
        .filter(|h| std::fs::metadata(h).is_ok_and(|m| m.is_dir()));
    let default_root = canonical_home
        .as_ref()
        .filter(|h| is_confined_in_any(h, &roots))
        .unwrap_or(first_root)
        .clone();

    let current = resolve_browse_target(
        &roots,
        canonical_home.as_deref(),
        &default_root,
        requested_path,
    )?;

    let read = std::fs::read_dir(&current)
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", current.display()), e))?;
    let mut entries = Vec::new();
    for entry in read {
        if entries.len() >= MAX_BROWSE_ENTRIES {
            tracing::debug!(
                dir = %current.display(),
                limit = MAX_BROWSE_ENTRIES,
                "browse_host_directory entry cap reached"
            );
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let target_dir = if ft.is_dir() {
            current.join(entry.file_name())
        } else if ft.is_symlink() {
            let Ok(target) = std::fs::canonicalize(entry.path()) else {
                continue;
            };
            if !is_confined_in_any(&target, &roots)
                || !std::fs::metadata(&target).is_ok_and(|m| m.is_dir())
            {
                continue;
            }
            target
        } else {
            continue;
        };

        let (is_git_repo, git_branch) = detect_git_repo(&target_dir, &roots);
        entries.push(HostDirEntry {
            name,
            path: target_dir.to_string_lossy().into_owned(),
            is_dir: true,
            is_git_repo,
            git_branch,
            ..Default::default()
        });
    }
    entries.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });

    let parent_path = current
        .parent()
        .filter(|parent| is_confined_in_any(parent, &roots))
        .map_or_default(|parent| parent.to_string_lossy().into_owned());

    Ok(BrowseHostDirectoryResponse {
        current_path: current.to_string_lossy().into_owned(),
        parent_path,
        home_path: default_root.to_string_lossy().into_owned(),
        allowed_roots: roots
            .iter()
            .map(|r| r.to_string_lossy().into_owned())
            .collect(),
        entries,
        ..Default::default()
    })
}

fn is_confined_in_any(canonical_candidate: &Path, canonical_roots: &[PathBuf]) -> bool {
    canonical_roots
        .iter()
        .any(|root| is_confined_path(root, canonical_candidate))
}

fn resolve_browse_target(
    roots: &[PathBuf],
    canonical_home: Option<&Path>,
    default_root: &Path,
    requested_path: &str,
) -> Result<PathBuf, RuntimeError> {
    if requested_path.contains('\0') {
        return Err(RuntimeError::InvalidSpec(
            "browse path must not contain NUL bytes".to_owned(),
        ));
    }
    if Path::new(requested_path)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(RuntimeError::PathEscape {
            root: default_root.to_path_buf(),
            requested: PathBuf::from(requested_path),
        });
    }

    let candidate = if requested_path.is_empty() {
        default_root.to_path_buf()
    } else if requested_path == "~" {
        canonical_home
            .ok_or_else(|| {
                RuntimeError::Precondition("home directory is not available".to_owned())
            })?
            .to_path_buf()
    } else if let Some(tail) = requested_path
        .strip_prefix("~/")
        .or_else(|| requested_path.strip_prefix("~\\"))
    {
        let home = canonical_home.ok_or_else(|| {
            RuntimeError::Precondition("home directory is not available".to_owned())
        })?;
        let tail_path = Path::new(tail);
        if tail_path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(RuntimeError::PathEscape {
                root: default_root.to_path_buf(),
                requested: PathBuf::from(requested_path),
            });
        }
        home.join(tail_path)
    } else {
        let p = PathBuf::from(requested_path);
        if !p.is_absolute() {
            return Err(RuntimeError::InvalidSpec(
                "browse path must be absolute or start with `~`".to_owned(),
            ));
        }
        p
    };

    // Check confinement of the deepest existing ancestor before exposing NotFound so callers
    // cannot probe whether paths outside `roots` exist.
    if let Some(ancestor) = deepest_existing_canonical_ancestor(&candidate)
        && !is_confined_in_any(&ancestor, roots)
    {
        return Err(RuntimeError::PathEscape {
            root: default_root.to_path_buf(),
            requested: candidate,
        });
    }

    match std::fs::canonicalize(&candidate) {
        Ok(canonical) => {
            if !is_confined_in_any(&canonical, roots) {
                return Err(RuntimeError::PathEscape {
                    root: default_root.to_path_buf(),
                    requested: candidate,
                });
            }
            if !std::fs::metadata(&canonical).is_ok_and(|m| m.is_dir()) {
                return Err(RuntimeError::InvalidSpec(format!(
                    "path `{}` is not a directory",
                    canonical.display()
                )));
            }
            Ok(canonical)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // Avoid a symlink existence oracle if any symlink component along `candidate` failed
            // to resolve (e.g. a dangling symlink pointing outside `roots`).
            if has_symlink_component(&candidate) {
                return Err(RuntimeError::PathEscape {
                    root: default_root.to_path_buf(),
                    requested: candidate,
                });
            }
            Err(RuntimeError::NotFound(candidate))
        }
        Err(e) => Err(RuntimeError::io(
            format!("canonicalize `{}`", candidate.display()),
            e,
        )),
    }
}

fn deepest_existing_canonical_ancestor(path: &Path) -> Option<PathBuf> {
    let mut cursor = Some(path);
    while let Some(p) = cursor {
        if let Ok(canonical) = std::fs::canonicalize(p) {
            return Some(canonical);
        }
        cursor = p.parent();
    }
    None
}

fn has_symlink_component(path: &Path) -> bool {
    let mut cursor = Some(path);
    while let Some(p) = cursor {
        if let Ok(meta) = std::fs::symlink_metadata(p)
            && meta.file_type().is_symlink()
        {
            return true;
        }
        cursor = p.parent();
    }
    false
}

/// Fast, read-only check for whether `dir` is a git repository or linked worktree.
/// Strictly confined to `roots` and never exposes arbitrary file contents.
fn detect_git_repo(dir: &Path, roots: &[PathBuf]) -> (bool, String) {
    let dot_git = dir.join(".git");
    let Ok(meta) = std::fs::symlink_metadata(&dot_git) else {
        return (false, String::new());
    };
    let head_path = if meta.is_dir() {
        dot_git.join("HEAD")
    } else if meta.is_file() {
        let Some(gitdir) = resolve_dot_git_file(dir, &dot_git, roots) else {
            return (false, String::new());
        };
        gitdir.join("HEAD")
    } else if meta.file_type().is_symlink() {
        let Ok(target) = std::fs::canonicalize(&dot_git) else {
            return (false, String::new());
        };
        if !is_confined_in_any(&target, roots)
            || !std::fs::metadata(&target).is_ok_and(|m| m.is_dir())
        {
            return (false, String::new());
        }
        target.join("HEAD")
    } else {
        return (false, String::new());
    };

    match read_git_head_branch(&head_path, roots) {
        Some(branch) => (true, branch),
        None => (false, String::new()),
    }
}

fn resolve_dot_git_file(dir: &Path, dot_git: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let file = std::fs::File::open(dot_git).ok()?;
    let mut raw = String::new();
    file.take(MAX_DOT_GIT_FILE_BYTES)
        .read_to_string(&mut raw)
        .ok()?;
    let line = raw.lines().next()?.trim();
    let raw_target = line.strip_prefix("gitdir:")?.trim();
    if raw_target.is_empty() || raw_target.contains('\0') {
        return None;
    }
    let candidate = if Path::new(raw_target).is_absolute() {
        PathBuf::from(raw_target)
    } else {
        dir.join(raw_target)
    };
    let canonical = std::fs::canonicalize(candidate).ok()?;
    if !is_confined_in_any(&canonical, roots)
        || !std::fs::metadata(&canonical).is_ok_and(|m| m.is_dir())
    {
        return None;
    }
    Some(canonical)
}

fn read_git_head_branch(head_path: &Path, roots: &[PathBuf]) -> Option<String> {
    let canonical = std::fs::canonicalize(head_path).ok()?;
    if !is_confined_in_any(&canonical, roots)
        || !std::fs::metadata(&canonical).is_ok_and(|m| m.is_file())
    {
        return None;
    }
    let file = std::fs::File::open(&canonical).ok()?;
    let mut raw = String::new();
    file.take(MAX_GIT_HEAD_BYTES)
        .read_to_string(&mut raw)
        .ok()?;
    parse_git_head(&raw)
}

fn parse_git_head(raw: &str) -> Option<String> {
    let line = raw.lines().next()?.trim();
    if let Some(branch) = line.strip_prefix("ref: refs/heads/") {
        if !branch.is_empty()
            && branch.len() <= 256
            && !branch.bytes().any(|b| b.is_ascii_control())
        {
            return Some(branch.to_owned());
        }
        return None;
    }
    if let Some(rest) = line.strip_prefix("ref: ") {
        let trimmed = rest.strip_prefix("refs/").unwrap_or(rest);
        if !trimmed.is_empty()
            && trimmed.len() <= 256
            && !trimmed.bytes().any(|b| b.is_ascii_control())
        {
            return Some(trimmed.to_owned());
        }
        return None;
    }
    if (line.len() == 40 || line.len() == 64) && line.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(line[..7].to_ascii_lowercase());
    }
    None
}

/// Lists `relative_path` inside `working_dir` (directories first, then by name). Symlinks are
/// reported as non-directories and never followed.
///
/// # Errors
/// [`RuntimeError::PathEscape`] on escapes, or I/O errors.
pub async fn list_directory(
    working_dir: &Path,
    relative_path: &str,
) -> Result<Vec<DirEntry>, RuntimeError> {
    let working_dir = working_dir.to_path_buf();
    let relative = relative_path.to_owned();
    spawn_blocking(move || {
        let dir = resolve_confined_path(&working_dir, Path::new(&relative))?;
        let read = std::fs::read_dir(&dir)
            .map_err(|e| RuntimeError::io(format!("read dir `{}`", dir.display()), e))?;
        let mut entries = Vec::new();
        for entry in read {
            let entry =
                entry.map_err(|e| RuntimeError::io(format!("read dir `{}`", dir.display()), e))?;
            let meta = entry
                .metadata()
                .map_err(|e| RuntimeError::io(format!("stat `{}`", entry.path().display()), e))?;
            let modified_unix_ms = meta
                .modified()
                .ok()
                .and_then(|t| jiff::Timestamp::try_from(t).ok())
                .map_or(0, jiff::Timestamp::as_millisecond);
            entries.push(DirEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                is_dir: meta.is_dir(),
                size_bytes: if meta.is_dir() { 0 } else { meta.len() },
                modified_unix_ms,
                ..Default::default()
            });
        }
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
        Ok(entries)
    })
    .await
}

/// Reads up to `max_bytes` (0 → [`MAX_READ_FILE_BYTES`], capped at it) of a file inside
/// `working_dir`.
///
/// # Errors
/// [`RuntimeError::PathEscape`] on escapes, [`RuntimeError::NotFound`], or I/O errors.
pub async fn read_file_bounded(
    working_dir: &Path,
    relative_path: &str,
    max_bytes: u32,
) -> Result<ReadFileResponse, RuntimeError> {
    let working_dir = working_dir.to_path_buf();
    let relative = relative_path.to_owned();
    let cap = if max_bytes == 0 {
        MAX_READ_FILE_BYTES
    } else {
        max_bytes.min(MAX_READ_FILE_BYTES)
    };
    spawn_blocking(move || {
        let path = resolve_confined_path(&working_dir, Path::new(&relative))?;
        let file = std::fs::File::open(&path).map_err(|e| match e.kind() {
            ErrorKind::NotFound => RuntimeError::NotFound(path.clone()),
            _ => RuntimeError::io(format!("open `{}`", path.display()), e),
        })?;
        let mut content = Vec::new();
        // Read one extra byte to learn whether the file was truncated.
        file.take(u64::from(cap) + 1)
            .read_to_end(&mut content)
            .map_err(|e| RuntimeError::io(format!("read `{}`", path.display()), e))?;
        let truncated = content.len() > cap as usize;
        content.truncate(cap as usize);
        let is_binary = content[..content.len().min(BINARY_SNIFF_BYTES)].contains(&0);
        Ok(ReadFileResponse {
            content,
            truncated,
            is_binary,
            ..Default::default()
        })
    })
    .await
}

/// Searches files under `root` for a case-insensitive substring match.
///
/// The walk is read-only, confined to a canonicalized `root`, skips VCS/build/cache directories,
/// stops after [`SEARCH_WORKSPACE_MAX_ENTRIES`] entries, and ranks exact basename matches first,
/// then basename prefix matches, then path substring matches. Symlinks are never followed.
///
/// # Errors
/// [`RuntimeError::NotFound`] / [`RuntimeError::InvalidSpec`] if `root` is not a directory, or
/// [`RuntimeError::Io`] if canonicalization or directory reads fail.
pub async fn search_workspace_files(
    root: &Path,
    query: &str,
    limit: usize,
) -> Result<SearchWorkspaceFilesResponse, RuntimeError> {
    let root = root.to_path_buf();
    let query = query.trim().to_lowercase();
    let limit = match limit {
        0 => SEARCH_WORKSPACE_DEFAULT_LIMIT,
        value => value.min(SEARCH_WORKSPACE_MAX_LIMIT),
    };
    spawn_blocking(move || search_workspace_files_sync(&root, &query, limit)).await
}

fn search_workspace_files_sync(
    root: &Path,
    query: &str,
    limit: usize,
) -> Result<SearchWorkspaceFilesResponse, RuntimeError> {
    let canonical_root = std::fs::canonicalize(root).map_err(|error| match error.kind() {
        ErrorKind::NotFound => RuntimeError::NotFound(root.to_path_buf()),
        _ => RuntimeError::io(format!("canonicalize `{}`", root.display()), error),
    })?;
    if !std::fs::metadata(&canonical_root).is_ok_and(|meta| meta.is_dir()) {
        return Err(RuntimeError::InvalidSpec(format!(
            "workspace root `{}` is not a directory",
            canonical_root.display()
        )));
    }

    let mut pending = vec![canonical_root.clone()];
    let mut inspected = 0usize;
    let mut truncated = false;
    let mut matches = Vec::new();

    while let Some(dir) = pending.pop() {
        let read = std::fs::read_dir(&dir)
            .map_err(|error| RuntimeError::io(format!("read dir `{}`", dir.display()), error))?;
        for entry in read {
            inspected += 1;
            if inspected > SEARCH_WORKSPACE_MAX_ENTRIES {
                truncated = true;
                pending.clear();
                break;
            }
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if file_type.is_dir() {
                if !SEARCH_WORKSPACE_SKIPPED_DIRS.contains(&name.as_str()) {
                    pending.push(entry.path());
                }
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let relative_path = entry.path().strip_prefix(&canonical_root).map_or_else(
                |_| name.clone(),
                |path| path.to_string_lossy().replace('\\', "/"),
            );
            let lower_name = name.to_lowercase();
            let lower_path = relative_path.to_lowercase();
            let rank = if query.is_empty() || lower_name == query {
                0
            } else if lower_name.starts_with(query) {
                1
            } else if lower_name.contains(query) {
                2
            } else if lower_path.contains(query) {
                3
            } else {
                continue;
            };
            let size_bytes = entry.metadata().map_or(0, |meta| meta.len());
            matches.push((
                rank,
                relative_path.len(),
                lower_name,
                WorkspaceFileMatch {
                    relative_path,
                    name,
                    size_bytes,
                    ..Default::default()
                },
            ));
        }
        if truncated {
            break;
        }
    }

    matches.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.2.len().cmp(&right.2.len()))
            .then_with(|| left.2.cmp(&right.2))
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.3.relative_path.cmp(&right.3.relative_path))
    });
    if matches.len() > limit {
        matches.truncate(limit);
        truncated = true;
    }

    Ok(SearchWorkspaceFilesResponse {
        files: matches.into_iter().map(|(_, _, _, file)| file).collect(),
        truncated,
        ..Default::default()
    })
}

/// Unified diff of the working tree (`staged = false`) or index (`staged = true`) with
/// `--numstat` counters.
///
/// # Errors
/// [`RuntimeError::Git`] if `working_dir` is not inside a git work tree.
pub async fn get_git_diff(
    working_dir: &Path,
    staged: bool,
) -> Result<GetGitDiffResponse, RuntimeError> {
    let mut base = vec!["diff", "--no-color", "--no-ext-diff"];
    if staged {
        base.push("--cached");
    }
    let unified = git(working_dir, &base).await?;
    base.push("--numstat");
    let numstat = git(working_dir, &base).await?;

    let mut response = GetGitDiffResponse {
        unified_diff: unified.stdout,
        ..Default::default()
    };
    for line in numstat.stdout.lines().filter(|l| !l.is_empty()) {
        let mut cols = line.split('\t');
        // Binary files report `-` for both counters.
        let added: u32 = cols.next().and_then(|c| c.parse().ok()).unwrap_or(0);
        let removed: u32 = cols.next().and_then(|c| c.parse().ok()).unwrap_or(0);
        response.files_changed += 1;
        response.insertions = response.insertions.saturating_add(added);
        response.deletions = response.deletions.saturating_add(removed);
    }
    Ok(response)
}

/// Inspects git branch, ahead/behind counts, worktree status, and per-file change statistics for
/// `working_dir` (backing `WorkspaceService.GetGitStatus`).
///
/// Non-git directories (such as scratch sessions) return `is_git_repo = false` instead of failing.
///
/// # Errors
/// [`RuntimeError::NotFound`] / [`RuntimeError::InvalidSpec`] if `working_dir` does not exist or
/// is not a directory, or [`RuntimeError::Git`] / I/O errors if git inspection fails.
pub async fn get_git_status(
    working_dir: &Path,
    is_worktree_hint: bool,
) -> Result<GetGitStatusResponse, RuntimeError> {
    let canonical = match tokio::fs::canonicalize(working_dir).await {
        Ok(p) => p,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(RuntimeError::NotFound(working_dir.to_path_buf()));
        }
        Err(e) => {
            return Err(RuntimeError::io(
                format!("canonicalize `{}`", working_dir.display()),
                e,
            ));
        }
    };
    if !tokio::fs::metadata(&canonical)
        .await
        .is_ok_and(|m| m.is_dir())
    {
        return Err(RuntimeError::InvalidSpec(format!(
            "working dir `{}` is not a directory",
            canonical.display()
        )));
    }

    let Some(repo_info) = probe_git_repo(&canonical, is_worktree_hint).await else {
        return Ok(GetGitStatusResponse {
            is_git_repo: false,
            is_worktree: false,
            worktree_path: canonical.to_string_lossy().into_owned(),
            ..Default::default()
        });
    };

    let status_out = git(
        &repo_info.toplevel,
        [
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ],
    )
    .await?;
    let mut parsed = parse_porcelain_v2(&status_out.stdout);

    let (base_branch, ahead, behind) =
        resolve_ahead_behind(&repo_info.toplevel, &parsed, repo_info.is_worktree).await;

    let mut numstat = collect_numstat(&repo_info.toplevel, parsed.unborn_head).await;
    let untracked_paths: Vec<String> = parsed
        .files
        .iter()
        .filter(|f| f.status == "?")
        .map(|f| f.path.clone())
        .collect();
    if !untracked_paths.is_empty() {
        let toplevel = repo_info.toplevel.clone();
        let untracked_counts =
            spawn_blocking(move || Ok(count_untracked_lines(&toplevel, &untracked_paths))).await?;
        for (path, lines) in untracked_counts {
            numstat.insert(path, (lines, 0));
        }
    }

    let mut total_insertions: u32 = 0;
    let mut total_deletions: u32 = 0;
    for file in &mut parsed.files {
        if let Some(&(ins, del)) = numstat.get(&file.path) {
            file.insertions = ins;
            file.deletions = del;
            total_insertions = total_insertions.saturating_add(ins);
            total_deletions = total_deletions.saturating_add(del);
        }
    }
    parsed.files.sort_by(|a, b| a.path.cmp(&b.path));

    Ok(GetGitStatusResponse {
        is_git_repo: true,
        branch: parsed.branch,
        base_branch,
        ahead,
        behind,
        is_worktree: repo_info.is_worktree,
        worktree_path: repo_info.toplevel.to_string_lossy().into_owned(),
        total_insertions,
        total_deletions,
        files: parsed.files,
        ..Default::default()
    })
}

struct GitRepoProbe {
    toplevel: PathBuf,
    is_worktree: bool,
}

async fn probe_git_repo(dir: &Path, is_worktree_hint: bool) -> Option<GitRepoProbe> {
    let out = git(
        dir,
        [
            "rev-parse",
            "--is-inside-work-tree",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
        ],
    )
    .await
    .ok()?;
    let mut lines = out.stdout.lines();
    if lines.next()?.trim() != "true" {
        return None;
    }
    let toplevel_raw = PathBuf::from(lines.next()?.trim());
    let toplevel = tokio::fs::canonicalize(&toplevel_raw)
        .await
        .unwrap_or(toplevel_raw);
    let git_dir_raw = PathBuf::from(lines.next()?.trim());
    let common_dir_raw = PathBuf::from(lines.next()?.trim());
    let resolve = |p: PathBuf| if p.is_absolute() { p } else { dir.join(p) };
    let git_dir = tokio::fs::canonicalize(resolve(git_dir_raw.clone()))
        .await
        .unwrap_or(git_dir_raw);
    let common_dir = tokio::fs::canonicalize(resolve(common_dir_raw.clone()))
        .await
        .unwrap_or(common_dir_raw);
    let is_worktree = is_worktree_hint || git_dir != common_dir;
    Some(GitRepoProbe {
        toplevel,
        is_worktree,
    })
}

struct ParsedGitStatus {
    branch: String,
    upstream: String,
    ahead: u32,
    behind: u32,
    unborn_head: bool,
    files: Vec<GitFileChange>,
}

fn parse_porcelain_v2(raw: &str) -> ParsedGitStatus {
    let mut branch = String::new();
    let mut oid = String::new();
    let mut upstream = String::new();
    let mut ahead: u32 = 0;
    let mut behind: u32 = 0;
    let mut unborn_head = false;
    let mut files = Vec::new();

    let mut records = raw.split('\0');
    while let Some(rec) = records.next() {
        if rec.is_empty() {
            continue;
        }
        if let Some(rest) = rec.strip_prefix("# branch.oid ") {
            let trimmed = rest.trim();
            unborn_head = trimmed == "(initial)";
            trimmed.clone_into(&mut oid);
        } else if let Some(rest) = rec.strip_prefix("# branch.head ") {
            rest.trim().clone_into(&mut branch);
        } else if let Some(rest) = rec.strip_prefix("# branch.upstream ") {
            rest.trim().clone_into(&mut upstream);
        } else if let Some(rest) = rec.strip_prefix("# branch.ab ") {
            let mut parts = rest.split_whitespace();
            ahead = parts
                .next()
                .and_then(|s| s.strip_prefix('+'))
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            behind = parts
                .next()
                .and_then(|s| s.strip_prefix('-'))
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if rec.starts_with("1 ") {
            if let Some((x, y, path)) = parse_xy_record(rec, 8) {
                files.push(GitFileChange {
                    path: path.to_owned(),
                    status: classify_xy(x, y, false),
                    staged: x != '.',
                    unstaged: y != '.',
                    ..Default::default()
                });
            }
        } else if rec.starts_with("2 ") {
            let old_path = records.next().unwrap_or_default().to_owned();
            if let Some((x, y, path)) = parse_xy_record(rec, 9) {
                files.push(GitFileChange {
                    path: path.to_owned(),
                    old_path,
                    status: classify_xy(x, y, true),
                    staged: x != '.',
                    unstaged: y != '.',
                    ..Default::default()
                });
            }
        } else if rec.starts_with("u ") {
            if let Some(path) = after_nth_space(rec, 10) {
                files.push(GitFileChange {
                    path: path.to_owned(),
                    status: "U".to_owned(),
                    staged: true,
                    unstaged: true,
                    ..Default::default()
                });
            }
        } else if let Some(path) = rec.strip_prefix("? ") {
            files.push(GitFileChange {
                path: path.to_owned(),
                status: "?".to_owned(),
                staged: false,
                unstaged: true,
                ..Default::default()
            });
        }
    }

    if branch == "(detached)"
        && (oid.len() == 40 || oid.len() == 64)
        && oid.bytes().all(|b| b.is_ascii_hexdigit())
    {
        branch = oid[..7].to_ascii_lowercase();
    }

    ParsedGitStatus {
        branch,
        upstream,
        ahead,
        behind,
        unborn_head,
        files,
    }
}

fn parse_xy_record(rec: &str, spaces_before_path: usize) -> Option<(char, char, &str)> {
    let xy = rec.get(2..4)?;
    let mut chars = xy.chars();
    let x = chars.next()?;
    let y = chars.next()?;
    let path = after_nth_space(rec, spaces_before_path)?;
    Some((x, y, path))
}

fn after_nth_space(s: &str, n: usize) -> Option<&str> {
    let mut count = 0usize;
    for (idx, b) in s.bytes().enumerate() {
        if b == b' ' {
            count += 1;
            if count == n {
                return s.get(idx + 1..);
            }
        }
    }
    None
}

fn classify_xy(x: char, y: char, is_rename_copy: bool) -> String {
    if is_rename_copy {
        if x == 'R' || y == 'R' {
            return "R".to_owned();
        }
        if x == 'C' || y == 'C' {
            return "C".to_owned();
        }
    }
    if x == 'A' {
        return "A".to_owned();
    }
    if x == 'D' || y == 'D' {
        return "D".to_owned();
    }
    if matches!(x, 'M' | 'T') || matches!(y, 'M' | 'T') {
        return "M".to_owned();
    }
    if x != '.' {
        return x.to_string();
    }
    if y != '.' {
        return y.to_string();
    }
    "M".to_owned()
}

async fn resolve_ahead_behind(
    toplevel: &Path,
    parsed: &ParsedGitStatus,
    is_worktree: bool,
) -> (String, u32, u32) {
    if !parsed.upstream.is_empty() {
        return (parsed.upstream.clone(), parsed.ahead, parsed.behind);
    }
    if parsed.unborn_head {
        return (String::new(), 0, 0);
    }
    let Some(base) = infer_base_branch(toplevel, &parsed.branch, is_worktree).await else {
        return (String::new(), 0, 0);
    };
    let range = format!("{base}...HEAD");
    let Ok(out) = git(toplevel, ["rev-list", "--left-right", "--count", &range]).await else {
        return (base, 0, 0);
    };
    let mut cols = out.stdout.split_whitespace();
    let behind = cols.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let ahead = cols.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (base, ahead, behind)
}

async fn infer_base_branch(
    toplevel: &Path,
    current_branch: &str,
    is_worktree: bool,
) -> Option<String> {
    // 1. For linked worktrees, prefer the primary worktree's checked-out branch when distinct.
    if is_worktree
        && let Ok(out) = git(toplevel, ["worktree", "list", "--porcelain"]).await
        && let Some(main_branch) = first_worktree_branch(&out.stdout)
        && main_branch != current_branch
    {
        return Some(main_branch);
    }
    // 2. Remote default branch (`origin/HEAD`).
    if let Ok(out) = git(
        toplevel,
        [
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    )
    .await
    {
        let candidate = out.stdout.trim();
        if !candidate.is_empty() && candidate != current_branch {
            return Some(candidate.to_owned());
        }
    }
    // 3. Local `main` or `master` fallback when distinct from the current branch.
    for candidate in ["main", "master"] {
        if candidate == current_branch {
            continue;
        }
        let full_ref = format!("refs/heads/{candidate}");
        if git(toplevel, ["rev-parse", "--verify", "--quiet", &full_ref])
            .await
            .is_ok()
        {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn first_worktree_branch(porcelain: &str) -> Option<String> {
    for line in porcelain.lines() {
        if line.is_empty() {
            break;
        }
        if let Some(branch) = line.strip_prefix("branch refs/heads/") {
            let trimmed = branch.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

async fn collect_numstat(toplevel: &Path, unborn_head: bool) -> HashMap<String, (u32, u32)> {
    let mut stats = HashMap::new();
    if unborn_head {
        if let Ok(cached) = git(
            toplevel,
            ["diff", "--cached", "--numstat", "-M", "-z", "--no-ext-diff"],
        )
        .await
        {
            parse_numstat_z(&cached.stdout, &mut stats);
        }
        if let Ok(wt) = git(toplevel, ["diff", "--numstat", "-M", "-z", "--no-ext-diff"]).await {
            parse_numstat_z(&wt.stdout, &mut stats);
        }
    } else if let Ok(diff) = git(
        toplevel,
        ["diff", "--numstat", "-M", "-z", "--no-ext-diff", "HEAD"],
    )
    .await
    {
        parse_numstat_z(&diff.stdout, &mut stats);
    }
    stats
}

fn parse_numstat_z(raw: &str, stats: &mut HashMap<String, (u32, u32)>) {
    let mut tokens = raw.split('\0');
    while let Some(tok) = tokens.next() {
        if tok.is_empty() {
            continue;
        }
        let mut cols = tok.splitn(3, '\t');
        let Some(added_s) = cols.next() else {
            continue;
        };
        let Some(deleted_s) = cols.next() else {
            continue;
        };
        let Some(path_col) = cols.next() else {
            continue;
        };
        let added: u32 = added_s.parse().unwrap_or(0);
        let deleted: u32 = deleted_s.parse().unwrap_or(0);
        let path = if path_col.is_empty() {
            // Rename/copy under `-z`: empty path column followed by `old_path\0new_path\0`.
            let _old = tokens.next();
            let Some(new_path) = tokens.next() else {
                break;
            };
            new_path.to_owned()
        } else {
            path_col.to_owned()
        };
        let entry = stats.entry(path).or_insert((0, 0));
        entry.0 = entry.0.saturating_add(added);
        entry.1 = entry.1.saturating_add(deleted);
    }
}

fn count_untracked_lines(toplevel: &Path, paths: &[String]) -> Vec<(String, u32)> {
    let mut out = Vec::with_capacity(paths.len());
    for rel in paths {
        let Ok(resolved) = resolve_confined_path(toplevel, Path::new(rel)) else {
            continue;
        };
        let Ok(meta) = std::fs::symlink_metadata(&resolved) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(file) = std::fs::File::open(&resolved) else {
            continue;
        };
        let mut buf = Vec::new();
        if file
            .take(u64::from(MAX_READ_FILE_BYTES))
            .read_to_end(&mut buf)
            .is_err()
        {
            continue;
        }
        let lines = count_text_lines(&buf);
        out.push((rel.clone(), lines));
    }
    out
}

fn count_text_lines(bytes: &[u8]) -> u32 {
    if bytes.is_empty() || bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0) {
        return 0;
    }
    let count = bytes
        .split(|&b| b == b'\n')
        .count()
        .saturating_sub(usize::from(bytes.ends_with(b"\n")));
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// Runs `gh pr view --json number,title,url,state,statusCheckRollup` in `working_dir` and
/// summarizes the PR plus CI state.
///
/// Missing `gh`, a branch with no associated PR, and non-GitHub remotes all return
/// `has_pr = false` instead of failing the RPC. Malformed or timed-out `gh` output is a
/// [`RuntimeError`] so callers learn that the probe, not the repository, failed.
///
/// # Errors
/// [`RuntimeError::Timeout`] if `gh` exceeds [`GH_TIMEOUT`], or a `gh`/I/O error.
pub async fn get_pr_status(working_dir: &Path) -> Result<GetPrStatusResponse, RuntimeError> {
    run_gh_pr_view(working_dir, "gh").await
}

async fn run_gh_pr_view(
    working_dir: &Path,
    program: &str,
) -> Result<GetPrStatusResponse, RuntimeError> {
    run_gh_pr_view_with_timeout(working_dir, program, GH_TIMEOUT).await
}

async fn run_gh_pr_view_with_timeout(
    working_dir: &Path,
    program: &str,
    deadline: Duration,
) -> Result<GetPrStatusResponse, RuntimeError> {
    match tokio::fs::metadata(working_dir).await {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(RuntimeError::InvalidSpec(format!(
                "working dir `{}` is not a directory",
                working_dir.display()
            )));
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(RuntimeError::NotFound(working_dir.to_path_buf()));
        }
        Err(e) => {
            return Err(RuntimeError::io(
                format!("stat working dir `{}`", working_dir.display()),
                e,
            ));
        }
    }
    let mut cmd = Command::new(program);
    cmd.arg("pr")
        .arg("view")
        .arg("--json")
        .arg("number,title,url,state,statusCheckRollup")
        .current_dir(working_dir)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            tracing::debug!(program, "`gh` is not installed; reporting no PR");
            return Ok(GetPrStatusResponse::default());
        }
        Err(e) => {
            return Err(RuntimeError::io(
                format!("spawn `{program} pr view` in `{}`", working_dir.display()),
                e,
            ));
        }
    };

    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let run = async {
        let out = read_limited(&mut stdout, GH_MAX_STDOUT_BYTES);
        let err = read_limited(&mut stderr, GH_MAX_STDERR_BYTES);
        let (out, err, status) = tokio::join!(out, err, child.wait());
        let (stdout, stdout_truncated) = out?;
        let (stderr, _) = err?;
        let status = status.map_err(|e| RuntimeError::io("wait for `gh pr view`", e))?;
        Ok::<_, RuntimeError>((stdout, stdout_truncated, stderr, status))
    };
    let result = Box::pin(tokio::time::timeout(deadline, run)).await;
    let (stdout, stdout_truncated, stderr, status) = if let Ok(result) = result {
        result?
    } else {
        if let Err(e) = child.start_kill() {
            tracing::debug!(error = %e, "`gh pr view` was already gone after timeout");
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        return Err(RuntimeError::Timeout(deadline));
    };

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        let stderr = stderr.trim();
        if gh_reports_no_pr(stderr) {
            tracing::debug!(
                dir = %working_dir.display(),
                stderr,
                "no PR is associated with this branch"
            );
            return Ok(GetPrStatusResponse::default());
        }
        return Err(RuntimeError::Gh {
            args: "pr view --json number,title,url,state,statusCheckRollup".to_owned(),
            code: status.code(),
            stderr: truncate_chars(stderr, GH_MAX_STDERR_BYTES),
        });
    }

    if stdout_truncated {
        return Err(RuntimeError::InvalidSpec(format!(
            "`gh pr view` produced more than {GH_MAX_STDOUT_BYTES} bytes of JSON"
        )));
    }
    parse_gh_pr_view(&stdout)
}

/// Parses the JSON emitted by `gh pr view --json number,title,url,state,statusCheckRollup`.
///
/// `statusCheckRollup` entries are either GitHub `CheckRun`s (`status` / `conclusion`) or
/// legacy `StatusContext`s (`state`); their combined outcome is reported as `ci_status`
/// (`"passing"`, `"failing"`, `"pending"`, or `"none"` for an empty rollup).
///
/// # Errors
/// [`RuntimeError::InvalidSpec`] if the JSON is malformed or lacks required fields.
pub fn parse_gh_pr_view(stdout: &[u8]) -> Result<GetPrStatusResponse, RuntimeError> {
    let view: GhPrView = serde_json::from_slice(stdout)
        .map_err(|e| RuntimeError::InvalidSpec(format!("malformed `gh pr view` JSON: {e}")))?;
    let pr_number = u32::try_from(view.number).map_err(|_| {
        RuntimeError::InvalidSpec(format!("PR number {} does not fit in uint32", view.number))
    })?;
    let checks = view.status_check_rollup.as_deref().unwrap_or(&[]);
    Ok(GetPrStatusResponse {
        has_pr: true,
        pr_number,
        title: view.title,
        url: view.url,
        state: normalize_pr_state(&view.state),
        ci_status: summarize_checks(checks),
        ..Default::default()
    })
}

/// Whether `gh`'s stderr means “this branch has no PR” (or the remote is not GitHub), which
/// is a normal empty result rather than an RPC failure.
fn gh_reports_no_pr(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("no pull requests found")
        || lower.contains("no pull request found")
        || lower.contains("not a github repository")
        || lower.contains("no remotes")
        || lower.contains("does not have a github remote")
        || lower.contains("no git remotes found")
        || lower.contains("point to a known github host")
        || lower.contains("could not determine base repository")
}

fn normalize_pr_state(state: &str) -> String {
    match state.to_ascii_lowercase().as_str() {
        "open" => "OPEN",
        "merged" => "MERGED",
        "closed" => "CLOSED",
        _ => state,
    }
    .to_owned()
}

fn summarize_checks(checks: &[GhCheck]) -> String {
    let mut saw_pending = false;
    let mut saw_passing = false;
    for check in checks {
        match check.outcome() {
            CheckOutcome::Failing => return "failing".to_owned(),
            CheckOutcome::Pending => saw_pending = true,
            CheckOutcome::Passing => saw_passing = true,
            CheckOutcome::Neutral => {}
        }
    }
    if saw_pending {
        "pending".to_owned()
    } else if saw_passing {
        "passing".to_owned()
    } else {
        "none".to_owned()
    }
}

#[derive(Debug, Deserialize)]
struct GhPrView {
    number: u64,
    title: String,
    url: String,
    state: String,
    #[serde(default, rename = "statusCheckRollup")]
    status_check_rollup: Option<Vec<GhCheck>>,
}

#[derive(Debug, Deserialize)]
struct GhCheck {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    state: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckOutcome {
    Passing,
    Failing,
    Pending,
    Neutral,
}

impl GhCheck {
    fn outcome(&self) -> CheckOutcome {
        if let Some(state) = self.state.as_deref() {
            return classify_status_context(state);
        }
        let status = self.status.as_deref().map(str::to_ascii_lowercase);
        let conclusion = self.conclusion.as_deref().map(str::to_ascii_lowercase);
        if matches!(status.as_deref(), Some("completed")) {
            return conclusion
                .as_deref()
                .map_or(CheckOutcome::Neutral, classify_conclusion);
        }
        if matches!(
            status.as_deref(),
            Some("queued" | "in_progress" | "waiting" | "requested" | "pending")
        ) {
            return CheckOutcome::Pending;
        }
        conclusion
            .as_deref()
            .map_or(CheckOutcome::Neutral, classify_conclusion)
    }
}

fn classify_status_context(state: &str) -> CheckOutcome {
    match state.to_ascii_lowercase().as_str() {
        "success" => CheckOutcome::Passing,
        "failure" | "error" => CheckOutcome::Failing,
        "pending" | "expected" => CheckOutcome::Pending,
        _ => CheckOutcome::Neutral,
    }
}

fn classify_conclusion(conclusion: &str) -> CheckOutcome {
    match conclusion {
        "success" => CheckOutcome::Passing,
        "failure" | "timed_out" | "cancelled" | "action_required" | "startup_failure" | "stale" => {
            CheckOutcome::Failing
        }
        _ => CheckOutcome::Neutral,
    }
}

async fn read_limited(
    reader: &mut Option<impl tokio::io::AsyncRead + Unpin>,
    cap: usize,
) -> Result<(Vec<u8>, bool), RuntimeError> {
    let Some(reader) = reader else {
        return Ok((Vec::new(), false));
    };
    let mut out = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut buf)
            .await
            .map_err(|e| RuntimeError::io("read `gh` output", e))?;
        if n == 0 {
            return Ok((out, truncated));
        }
        let room = cap.saturating_sub(out.len());
        if n > room {
            truncated = true;
        }
        out.extend_from_slice(&buf[..n.min(room)]);
    }
}

fn truncate_chars(input: &str, max: usize) -> String {
    input.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gh_json(state: &str, rollup: &str) -> Vec<u8> {
        format!(
            r#"{{"number":42,"title":"feat: thing","url":"https://github.com/o/r/pull/42","state":"{state}","statusCheckRollup":{rollup}}}"#
        )
        .into_bytes()
    }

    #[test]
    fn parses_open_pr_with_mixed_checks() {
        let out = gh_json(
            "OPEN",
            r#"[{"status":"COMPLETED","conclusion":"SUCCESS"},
                {"status":"COMPLETED","conclusion":"FAILURE"},
                {"state":"PENDING"}]"#,
        );
        let status = parse_gh_pr_view(&out).unwrap();
        assert!(status.has_pr);
        assert_eq!(status.pr_number, 42);
        assert_eq!(status.title, "feat: thing");
        assert_eq!(status.url, "https://github.com/o/r/pull/42");
        assert_eq!(status.state, "OPEN");
        assert_eq!(status.ci_status, "failing");
    }

    #[test]
    fn parses_check_run_and_status_context_outcomes() {
        let cases = [
            (
                r#"[{"status":"COMPLETED","conclusion":"SUCCESS"}]"#,
                "passing",
            ),
            (r#"[{"state":"SUCCESS"}]"#, "passing"),
            (
                r#"[{"status":"COMPLETED","conclusion":"TIMED_OUT"},
                    {"state":"ERROR"}]"#,
                "failing",
            ),
            (
                r#"[{"status":"IN_PROGRESS"},
                    {"state":"PENDING"}]"#,
                "pending",
            ),
            (r"[]", "none"),
            (r#"[{"status":"COMPLETED","conclusion":"SKIPPED"}]"#, "none"),
            (
                r#"[{"status":"QUEUED"},{"status":"IN_PROGRESS"},
                    {"status":"COMPLETED","conclusion":"SUCCESS"}]"#,
                "pending",
            ),
        ];
        for (rollup, expected) in cases {
            assert_eq!(
                parse_gh_pr_view(&gh_json("OPEN", rollup))
                    .unwrap()
                    .ci_status,
                expected,
                "{rollup}"
            );
        }
    }

    #[test]
    fn parses_merged_and_closed_prs_and_missing_rollup() {
        for state in ["MERGED", "CLOSED", "merged", "closed"] {
            let out =
                format!(r#"{{"number":7,"title":"t","url":"u","state":"{state}"}}"#).into_bytes();
            let status = parse_gh_pr_view(&out).unwrap();
            assert_eq!(status.pr_number, 7);
            assert_eq!(status.state, normalize_pr_state(state));
            assert_eq!(status.ci_status, "none");
        }
    }

    #[test]
    fn accepts_null_or_missing_rollup() {
        let with_null =
            br#"{"number":3,"title":"t","url":"u","state":"OPEN","statusCheckRollup":null}"#;
        let status = parse_gh_pr_view(with_null).unwrap();
        assert_eq!(status.ci_status, "none");
        let missing = br#"{"number":3,"title":"t","url":"u","state":"OPEN"}"#;
        assert_eq!(parse_gh_pr_view(missing).unwrap().ci_status, "none");
    }

    #[test]
    fn rejects_malformed_gh_json_and_out_of_range_numbers() {
        assert!(matches!(
            parse_gh_pr_view(b"not json"),
            Err(RuntimeError::InvalidSpec(_))
        ));
        assert!(matches!(
            parse_gh_pr_view(br#"{"number":1}"#),
            Err(RuntimeError::InvalidSpec(_))
        ));
        let too_large = format!(
            r#"{{"number":{},"title":"t","url":"u","state":"OPEN"}}"#,
            u64::from(u32::MAX) + 1
        );
        assert!(matches!(
            parse_gh_pr_view(too_large.as_bytes()),
            Err(RuntimeError::InvalidSpec(_))
        ));
    }

    #[tokio::test]
    async fn missing_gh_binary_reports_no_pr() {
        let tmp = tempfile::tempdir().unwrap();
        let status = run_gh_pr_view(tmp.path(), "/definitely/not/a/gh-binary")
            .await
            .unwrap();
        assert!(!status.has_pr);
    }

    #[tokio::test]
    async fn gh_no_pr_stderr_reports_no_pr() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("gh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'no pull requests found for branch' >&2\nexit 1\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).unwrap();
            let status = run_gh_pr_view(tmp.path(), &script.to_string_lossy())
                .await
                .unwrap();
            assert!(!status.has_pr);
        }
    }

    #[tokio::test]
    async fn gh_success_parses_json_and_failure_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("gh");
        std::fs::write(
            &script,
            concat!(
                "#!/bin/sh\n",
                "case \"$4\" in\n",
                "  number,title,url,state,statusCheckRollup)\n",
                "    printf '%s\\n' '{\"number\":9,\"title\":\"t\",",
                "\"url\":\"u\",\"state\":\"OPEN\",",
                "\"statusCheckRollup\":[{\"status\":\"COMPLETED\",",
                "\"conclusion\":\"SUCCESS\"}]}' ;;\n",
                "  *) echo 'boom' >&2; exit 2 ;;\n",
                "esac\n",
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).unwrap();
            let program = script.to_string_lossy();
            let status = run_gh_pr_view(tmp.path(), &program).await.unwrap();
            assert!(status.has_pr);
            assert_eq!(status.pr_number, 9);
            assert_eq!(status.ci_status, "passing");

            let script2 = tmp.path().join("gh-fail");
            std::fs::write(&script2, "#!/bin/sh\necho boom >&2\nexit 2\n").unwrap();
            let mut perms = std::fs::metadata(&script2).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script2, perms).unwrap();
            let failing = run_gh_pr_view(tmp.path(), &script2.to_string_lossy()).await;
            assert!(matches!(failing, Err(RuntimeError::Gh { .. })));
        }
    }

    #[tokio::test]
    async fn gh_timeout_is_bounded_and_kills_the_child() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("gh-slow");
        std::fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).unwrap();
            let start = std::time::Instant::now();
            let result = run_gh_pr_view_with_timeout(
                tmp.path(),
                &script.to_string_lossy(),
                Duration::from_millis(250),
            )
            .await;
            assert!(matches!(result, Err(RuntimeError::Timeout(_))));
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "the `gh` deadline must bound the call"
            );
        }
    }

    #[tokio::test]
    async fn lists_and_reads_confined() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(wt.join("a.txt"), "hello world").unwrap();
        std::fs::write(wt.join("bin"), [1u8, 0, 2]).unwrap();

        let entries = list_directory(&wt, "").await.unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["src", "a.txt", "bin"]);
        assert!(entries[0].is_dir);
        assert_eq!(entries[1].size_bytes, 11);
        assert!(entries[1].modified_unix_ms > 0);

        let r = read_file_bounded(&wt, "a.txt", 5).await.unwrap();
        assert_eq!(r.content, b"hello");
        assert!(r.truncated && !r.is_binary);
        let r = read_file_bounded(&wt, "bin", 0).await.unwrap();
        assert!(!r.truncated && r.is_binary);

        assert!(matches!(
            list_directory(&wt, "..").await,
            Err(RuntimeError::PathEscape { .. })
        ));
        assert!(matches!(
            read_file_bounded(&wt, "../wt/../../etc/passwd", 0).await,
            Err(RuntimeError::PathEscape { .. })
        ));
    }

    #[tokio::test]
    async fn browse_host_directory_lists_dirs_only_and_detects_git_repos() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let code = home.join("code");
        let repo = code.join("soramux");
        let detached = code.join("detached-repo");
        let worktree = code.join("linked-wt");
        let plain = code.join("notes");
        let hidden = code.join(".secret-dir");
        let fake_git = code.join("fake-git");

        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feat/ui-v2\n").unwrap();

        std::fs::create_dir_all(detached.join(".git")).unwrap();
        std::fs::write(
            detached.join(".git/HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();

        let wt_gitdir = repo.join(".git/worktrees/linked-wt");
        std::fs::create_dir_all(&wt_gitdir).unwrap();
        std::fs::write(wt_gitdir.join("HEAD"), "ref: refs/heads/wt-branch\n").unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .unwrap();

        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&hidden).unwrap();
        std::fs::create_dir_all(fake_git.join(".git")).unwrap();
        std::fs::write(fake_git.join(".git/HEAD"), "TOP_SECRET_FILE_CONTENT\n").unwrap();
        std::fs::write(code.join("README.md"), "must never be returned").unwrap();

        let roots = vec![home.clone()];

        // Default path opens home; parent_path is empty at the root boundary.
        let top = browse_host_directory(&roots, Some(&home), "", false)
            .await
            .unwrap();
        let canonical_home = std::fs::canonicalize(&home).unwrap();
        assert_eq!(top.current_path, canonical_home.to_string_lossy());
        assert_eq!(top.home_path, canonical_home.to_string_lossy());
        assert_eq!(top.parent_path, "");
        assert_eq!(top.allowed_roots, vec![canonical_home.to_string_lossy()]);
        assert_eq!(top.entries.len(), 1);
        assert_eq!(top.entries[0].name, "code");
        assert!(top.entries[0].is_dir);

        // `~/code` expands cleanly; files and hidden dirs are excluded; git repos detected.
        let listing = browse_host_directory(&roots, Some(&home), "~/code", false)
            .await
            .unwrap();
        assert_eq!(listing.parent_path, canonical_home.to_string_lossy());
        let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            ["detached-repo", "fake-git", "linked-wt", "notes", "soramux"]
        );
        assert!(listing.entries.iter().all(|e| e.is_dir));

        let by_name = |name: &str| listing.entries.iter().find(|e| e.name == name).unwrap();
        assert!(by_name("soramux").is_git_repo);
        assert_eq!(by_name("soramux").git_branch, "feat/ui-v2");
        assert!(by_name("detached-repo").is_git_repo);
        assert_eq!(by_name("detached-repo").git_branch, "0123456");
        assert!(by_name("linked-wt").is_git_repo);
        assert_eq!(by_name("linked-wt").git_branch, "wt-branch");
        assert!(!by_name("notes").is_git_repo);
        assert_eq!(by_name("notes").git_branch, "");
        // Arbitrary non-git content in .git/HEAD must never leak.
        assert!(!by_name("fake-git").is_git_repo);
        assert_eq!(by_name("fake-git").git_branch, "");

        // include_hidden exposes dot-prefixed directories (still no files).
        let with_hidden = browse_host_directory(&roots, Some(&home), "~/code", true)
            .await
            .unwrap();
        assert!(with_hidden.entries.iter().any(|e| e.name == ".secret-dir"));
        assert!(!with_hidden.entries.iter().any(|e| e.name == "README.md"));
    }

    #[tokio::test]
    async fn browse_host_directory_enforces_confinement_and_rejects_escapes() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let outside = tmp.path().join("outside");
        let inside_target = home.join("inside-target");
        std::fs::create_dir_all(&inside_target).unwrap();
        std::fs::create_dir_all(outside.join(".git")).unwrap();
        std::fs::write(outside.join(".git/HEAD"), "ref: refs/heads/secret\n").unwrap();
        std::fs::write(home.join("file.txt"), "data").unwrap();

        // Malicious linked-worktree `.git` file pointing outside roots must be ignored.
        let sneaky_repo = home.join("sneaky-repo");
        std::fs::create_dir_all(&sneaky_repo).unwrap();
        std::fs::write(
            sneaky_repo.join(".git"),
            format!("gitdir: {}\n", outside.join(".git").display()),
        )
        .unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, home.join("escape-link")).unwrap();
            std::os::unix::fs::symlink(&inside_target, home.join("safe-link")).unwrap();
            std::os::unix::fs::symlink(outside.join("missing"), home.join("dangling-escape"))
                .unwrap();
        }

        let roots = vec![home.clone()];

        // Empty roots fail closed.
        assert!(matches!(
            browse_host_directory(&[], Some(&home), "", false).await,
            Err(RuntimeError::Precondition(_))
        ));

        // Listing omits symlink pointing outside roots, keeps symlink inside roots, and ignores
        // `.git` file pointing outside roots.
        let listing = browse_host_directory(&roots, Some(&home), "", false)
            .await
            .unwrap();
        let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(!names.contains(&"escape-link"));
        assert!(!names.contains(&"dangling-escape"));
        #[cfg(unix)]
        assert!(names.contains(&"safe-link"));
        let sneaky = listing
            .entries
            .iter()
            .find(|e| e.name == "sneaky-repo")
            .unwrap();
        assert!(!sneaky.is_git_repo);
        assert_eq!(sneaky.git_branch, "");

        // `..`, outside paths, non-existent outside paths (no existence oracle), and symlink
        // escapes all return PathEscape.
        assert!(matches!(
            browse_host_directory(&roots, Some(&home), "~/../outside", false).await,
            Err(RuntimeError::PathEscape { .. })
        ));
        assert!(matches!(
            browse_host_directory(&roots, Some(&home), &outside.to_string_lossy(), false).await,
            Err(RuntimeError::PathEscape { .. })
        ));
        assert!(matches!(
            browse_host_directory(
                &roots,
                Some(&home),
                &outside.join("definitely-missing").to_string_lossy(),
                false
            )
            .await,
            Err(RuntimeError::PathEscape { .. })
        ));
        #[cfg(unix)]
        {
            assert!(matches!(
                browse_host_directory(&roots, Some(&home), "~/escape-link", false).await,
                Err(RuntimeError::PathEscape { .. })
            ));
            assert!(matches!(
                browse_host_directory(&roots, Some(&home), "~/dangling-escape", false).await,
                Err(RuntimeError::PathEscape { .. })
            ));
        }

        // Non-existent path inside roots returns NotFound; relative path and files return InvalidSpec.
        assert!(matches!(
            browse_host_directory(&roots, Some(&home), "~/does-not-exist", false).await,
            Err(RuntimeError::NotFound(_))
        ));
        assert!(matches!(
            browse_host_directory(&roots, Some(&home), "relative/dir", false).await,
            Err(RuntimeError::InvalidSpec(_))
        ));
        assert!(matches!(
            browse_host_directory(&roots, Some(&home), "~/file.txt", false).await,
            Err(RuntimeError::InvalidSpec(_))
        ));
    }

    #[tokio::test]
    async fn search_workspace_files_ranks_and_skips_noise_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join(".git/objects")).unwrap();
        std::fs::create_dir_all(root.join(".soramux-attachments")).unwrap();
        std::fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("src/deep/main-helper.rs"), "helper\n").unwrap();
        std::fs::write(root.join("src/domain.rs"), "domain\n").unwrap();
        std::fs::write(root.join("node_modules/pkg/main.rs"), "ignored\n").unwrap();
        std::fs::write(root.join("target/debug/main.rs"), "ignored\n").unwrap();
        std::fs::write(root.join(".git/objects/main.rs"), "ignored\n").unwrap();
        std::fs::write(root.join(".soramux-attachments/main.rs"), "ignored\n").unwrap();

        let result = search_workspace_files(&root, "MAIN", 10).await.unwrap();
        assert!(!result.truncated);
        assert_eq!(
            result
                .files
                .iter()
                .map(|file| file.relative_path.as_str())
                .collect::<Vec<_>>(),
            vec![
                "main.rs",
                "src/main.rs",
                "src/deep/main-helper.rs",
                "src/domain.rs",
            ]
        );
        assert_eq!(result.files[0].name, "main.rs");
        assert!(result.files[0].size_bytes > 0);

        // Limit truncation is reported so the composer can hint at narrowing the query.
        let limited = search_workspace_files(&root, "main", 2).await.unwrap();
        assert_eq!(limited.files.len(), 2);
        assert!(limited.truncated);

        // Empty query is a broad listing, but still skips excluded directories.
        let all = search_workspace_files(&root, "", 100).await.unwrap();
        assert!(
            all.files
                .iter()
                .all(|file| !file.relative_path.contains("node_modules"))
        );
        assert!(
            all.files
                .iter()
                .all(|file| !file.relative_path.contains(".soramux-attachments"))
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn search_workspace_files_never_follows_symlinks_outside_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "secret\n").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
        std::fs::write(root.join("visible.txt"), "visible\n").unwrap();

        let result = search_workspace_files(&root, "txt", 10).await.unwrap();
        assert_eq!(result.files.len(), 1);
        assert_eq!(result.files[0].relative_path, "visible.txt");
    }

    fn run_git_test(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "soramux-test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "soramux-test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} failed");
    }

    #[tokio::test]
    async fn get_git_status_reports_non_git_unborn_and_all_file_change_kinds() {
        let tmp = tempfile::tempdir().unwrap();

        // 1. Non-git directory returns is_git_repo = false cleanly.
        let plain = tmp.path().join("scratch");
        std::fs::create_dir_all(&plain).unwrap();
        let non_git = get_git_status(&plain, false).await.unwrap();
        assert!(!non_git.is_git_repo);
        assert!(!non_git.is_worktree);
        assert_eq!(non_git.files, Vec::new());

        // 2. Unborn git repository (no commits yet) with a staged file and an untracked file.
        let unborn = tmp.path().join("unborn");
        std::fs::create_dir_all(&unborn).unwrap();
        run_git_test(&unborn, &["init", "-q", "-b", "main"]);
        std::fs::write(unborn.join("init.txt"), "one\ntwo\n").unwrap();
        run_git_test(&unborn, &["add", "init.txt"]);
        std::fs::write(unborn.join("notes.txt"), "hello\nworld").unwrap();
        let st_unborn = get_git_status(&unborn, false).await.unwrap();
        assert!(st_unborn.is_git_repo);
        assert_eq!(st_unborn.branch, "main");
        assert_eq!(st_unborn.ahead, 0);
        assert_eq!(st_unborn.behind, 0);
        assert_eq!(st_unborn.files.len(), 2);
        assert_eq!(st_unborn.total_insertions, 4);
        assert_eq!(st_unborn.total_deletions, 0);

        // 3. Full repo + linked worktree ahead of `main` with M, A, D, R, ? (text + binary).
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git_test(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("mod.txt"), "line1\nline2\nline3\n").unwrap();
        std::fs::write(repo.join("del.txt"), "bye1\nbye2\n").unwrap();
        std::fs::write(repo.join("old.txt"), "keep1\nkeep2\nkeep3\n").unwrap();
        run_git_test(&repo, &["add", "."]);
        run_git_test(&repo, &["commit", "-q", "-m", "initial"]);

        // Create a linked worktree on a new branch `feat/changes`.
        let wt = repo.join(".worktree/feat-changes");
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        run_git_test(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/changes",
                &wt.to_string_lossy(),
            ],
        );
        // Make 1 commit ahead on `feat/changes` and 1 commit on `main` (so ahead=1, behind=1).
        std::fs::write(wt.join("ahead.txt"), "ahead\n").unwrap();
        run_git_test(&wt, &["add", "ahead.txt"]);
        run_git_test(&wt, &["commit", "-q", "-m", "worktree commit"]);

        std::fs::write(repo.join("main-only.txt"), "main\n").unwrap();
        run_git_test(&repo, &["add", "main-only.txt"]);
        run_git_test(&repo, &["commit", "-q", "-m", "main commit"]);

        // Now create M (unstaged), A (staged), D (unstaged), R (staged rename), ? (text & bin).
        std::fs::write(wt.join("mod.txt"), "line1\nchanged\nline3\nadded\n").unwrap();
        std::fs::write(wt.join("added.txt"), "a1\na2\na3\n").unwrap();
        run_git_test(&wt, &["add", "added.txt"]);
        std::fs::remove_file(wt.join("del.txt")).unwrap();
        run_git_test(&wt, &["mv", "old.txt", "renamed.txt"]);
        std::fs::write(wt.join("untracked.txt"), "u1\nu2\n").unwrap();
        std::fs::write(wt.join("blob.bin"), [0u8, 1, 2, 3, 4]).unwrap();

        let status = get_git_status(&wt, false).await.unwrap();
        assert!(status.is_git_repo);
        assert!(status.is_worktree);
        assert_eq!(status.branch, "feat/changes");
        assert_eq!(status.base_branch, "main");
        assert_eq!(status.ahead, 1);
        assert_eq!(status.behind, 1);
        assert_eq!(
            status.worktree_path,
            std::fs::canonicalize(&wt).unwrap().to_string_lossy()
        );

        let by_path = |p: &str| status.files.iter().find(|f| f.path == p).unwrap();
        let added = by_path("added.txt");
        assert_eq!(added.status, "A");
        assert!(added.staged && !added.unstaged);
        assert_eq!((added.insertions, added.deletions), (3, 0));

        let deleted = by_path("del.txt");
        assert_eq!(deleted.status, "D");
        assert!(!deleted.staged && deleted.unstaged);
        assert_eq!((deleted.insertions, deleted.deletions), (0, 2));

        let modified = by_path("mod.txt");
        assert_eq!(modified.status, "M");
        assert!(!modified.staged && modified.unstaged);
        assert_eq!((modified.insertions, modified.deletions), (2, 1));

        let renamed = by_path("renamed.txt");
        assert_eq!(renamed.status, "R");
        assert_eq!(renamed.old_path, "old.txt");
        assert!(renamed.staged && !renamed.unstaged);

        let untracked = by_path("untracked.txt");
        assert_eq!(untracked.status, "?");
        assert!(!untracked.staged && untracked.unstaged);
        assert_eq!((untracked.insertions, untracked.deletions), (2, 0));

        let bin = by_path("blob.bin");
        assert_eq!(bin.status, "?");
        assert_eq!((bin.insertions, bin.deletions), (0, 0));

        assert_eq!(status.total_insertions, 3 + 2 + 2);
        assert_eq!(status.total_deletions, 2 + 1);
    }
}
