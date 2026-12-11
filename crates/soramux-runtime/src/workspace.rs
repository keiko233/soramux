//! Read-only workspace helpers backing `WorkspaceService.ListDirectory` / `ReadFile` /
//! `GetGitDiff` / `GetPrStatus`, confined to the session `working_dir` like ACP `fs/*`.

use std::collections::HashMap;
use std::io::{ErrorKind, Read as _};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use soramux_core::proto::{
    BrowseHostDirectoryResponse, CreatePullRequestRequest, DirEntry, DiscardGitChangesRequest,
    GetGitDiffRequest, GetGitDiffResponse, GetGitStatusResponse, GetPrStatusResponse,
    GitCommitRequest, GitCommitResponse, GitDiffScope, GitFileChange, GitPushRequest,
    GitPushResponse, HostDirEntry, ReadFileResponse, SearchWorkspaceFilesResponse,
    StageGitChangesRequest, UnstageGitChangesRequest, WorkspaceFileMatch, WriteFileRequest,
    WriteFileResponse,
};
use soramux_core::worktree::is_confined_path;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;

use crate::RuntimeError;
use crate::fs_sandbox::{resolve_confined_path, spawn_blocking};
use crate::git::git;

/// Default and maximum byte budget for [`read_file_bounded`].
pub const MAX_READ_FILE_BYTES: u32 = 4 * 1024 * 1024;

/// Maximum payload accepted by [`write_file`] (4 MiB, ADR 0016).
pub const MAX_WRITE_FILE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum unified patch size accepted by hunk stage/unstage/discard (4 MiB, ADR 0016).
pub const MAX_GIT_PATCH_BYTES: usize = 4 * 1024 * 1024;

/// Maximum file size synthesized into untracked unified diff hunks (256 KiB, ADR 0016).
pub const MAX_UNTRACKED_DIFF_BYTES: u64 = 256 * 1024;

/// Maximum diff context lines accepted on [`GetGitDiffRequest`] (ADR 0016).
pub const MAX_DIFF_CONTEXT_LINES: u32 = 50;

/// Canonical Git empty-tree SHA-1 OID for unborn `HEAD` diffs (ADR 0016).
pub const GIT_EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Error prefix used to classify [`write_file`] optimistic-lock mismatches as Connect `ABORTED`.
pub const OPTIMISTIC_LOCK_CONFLICT_PREFIX: &str = "optimistic_lock_conflict:";

/// Deadline for local mutating Git operations (`add`, `reset`, `apply`, `checkout`, `commit`).
const GIT_WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// Deadline for network Git operations (`push`).
const GIT_PUSH_TIMEOUT: Duration = Duration::from_secs(120);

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
        let sha256 = if !truncated && !is_binary {
            sha256_hex(&content)
        } else {
            String::new()
        };
        Ok(ReadFileResponse {
            content,
            truncated,
            is_binary,
            sha256,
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
    get_git_diff_scoped(
        working_dir,
        &GetGitDiffRequest {
            staged,
            scope: GitDiffScope::GIT_DIFF_SCOPE_UNSPECIFIED.into(),
            ..Default::default()
        },
    )
    .await
}

/// Multi-scope unified diff backing `WorkspaceService.GetGitDiff` (ADR 0016).
///
/// Supports `UNSPECIFIED` (preserving legacy `staged`), `UNSTAGED`, `STAGED` (including unborn
/// `HEAD` against [`GIT_EMPTY_TREE_OID`]), `ALL_UNCOMMITTED`, `BRANCH_BASE` (`git merge-base`),
/// and `COMMIT_RANGE` (flag-injection-validated `base_rev` / `head_rev`), plus `context_lines`
/// (capped at [`MAX_DIFF_CONTEXT_LINES`]), repo-relative `paths`, and `include_untracked`.
///
/// # Errors
/// - [`RuntimeError::InvalidSpec`] / [`RuntimeError::PathEscape`] on invalid refs or paths.
/// - [`RuntimeError::Precondition`] if `BRANCH_BASE` cannot resolve a base branch.
/// - [`RuntimeError::Git`] if `working_dir` is not inside a git work tree or `git diff` fails.
pub async fn get_git_diff_scoped(
    working_dir: &Path,
    request: &GetGitDiffRequest,
) -> Result<GetGitDiffResponse, RuntimeError> {
    let validated_paths = validate_git_relative_paths(&request.paths)?;
    let context_lines = if request.context_lines == 0 {
        3
    } else {
        request.context_lines.min(MAX_DIFF_CONTEXT_LINES)
    };
    let (scope_args, allow_untracked) = build_scoped_diff_args(working_dir, request).await?;

    let mut diff_args = vec![
        "diff".to_owned(),
        "--no-color".to_owned(),
        "--no-ext-diff".to_owned(),
        format!("-U{context_lines}"),
    ];
    diff_args.extend(scope_args.iter().cloned());

    let mut numstat_args = vec![
        "diff".to_owned(),
        "--no-color".to_owned(),
        "--no-ext-diff".to_owned(),
        "--numstat".to_owned(),
    ];
    numstat_args.extend(scope_args);

    if !validated_paths.is_empty() {
        diff_args.push("--".to_owned());
        diff_args.extend(validated_paths.iter().cloned());
        numstat_args.push("--".to_owned());
        numstat_args.extend(validated_paths.iter().cloned());
    }

    let unified = git(working_dir, &diff_args).await?;
    let numstat = git(working_dir, &numstat_args).await?;

    let mut response = GetGitDiffResponse {
        unified_diff: unified.stdout,
        ..Default::default()
    };
    for line in numstat.stdout.lines().filter(|l| !l.is_empty()) {
        let mut cols = line.split('\t');
        let added: u32 = cols.next().and_then(|c| c.parse().ok()).unwrap_or(0);
        let removed: u32 = cols.next().and_then(|c| c.parse().ok()).unwrap_or(0);
        response.files_changed += 1;
        response.insertions = response.insertions.saturating_add(added);
        response.deletions = response.deletions.saturating_add(removed);
    }

    if allow_untracked {
        append_untracked_diffs(working_dir, &validated_paths, &mut response).await?;
    }

    Ok(response)
}

async fn build_scoped_diff_args(
    working_dir: &Path,
    request: &GetGitDiffRequest,
) -> Result<(Vec<String>, bool), RuntimeError> {
    let has_head = has_head_commit(working_dir).await;
    let effective_scope = match request
        .scope
        .as_known()
        .unwrap_or(GitDiffScope::GIT_DIFF_SCOPE_UNSPECIFIED)
    {
        GitDiffScope::GIT_DIFF_SCOPE_UNSPECIFIED => {
            if request.staged {
                GitDiffScope::GIT_DIFF_SCOPE_STAGED
            } else {
                GitDiffScope::GIT_DIFF_SCOPE_UNSTAGED
            }
        }
        other => other,
    };

    let mut diff_args = Vec::new();
    let mut allow_untracked = false;

    match effective_scope {
        GitDiffScope::GIT_DIFF_SCOPE_UNSPECIFIED | GitDiffScope::GIT_DIFF_SCOPE_UNSTAGED => {
            allow_untracked = request.include_untracked;
        }
        GitDiffScope::GIT_DIFF_SCOPE_STAGED => {
            diff_args.push("--cached".to_owned());
            diff_args.push(if has_head { "HEAD" } else { GIT_EMPTY_TREE_OID }.to_owned());
        }
        GitDiffScope::GIT_DIFF_SCOPE_ALL_UNCOMMITTED => {
            allow_untracked = request.include_untracked;
            diff_args.push(if has_head { "HEAD" } else { GIT_EMPTY_TREE_OID }.to_owned());
        }
        GitDiffScope::GIT_DIFF_SCOPE_BRANCH_BASE => {
            allow_untracked = request.include_untracked;
            if has_head {
                let base_ref = if request.base_rev.trim().is_empty() {
                    resolve_default_base_ref(working_dir).await.ok_or_else(|| {
                        RuntimeError::Precondition(
                            "cannot determine base branch for BRANCH_BASE diff".to_owned(),
                        )
                    })?
                } else {
                    validate_git_rev(&request.base_rev, "base_rev")?
                };
                let mb_out = git(working_dir, ["merge-base", "HEAD", &base_ref]).await?;
                diff_args.push(validate_git_rev(mb_out.stdout.trim(), "merge_base")?);
            } else {
                diff_args.push(GIT_EMPTY_TREE_OID.to_owned());
            }
        }
        GitDiffScope::GIT_DIFF_SCOPE_COMMIT_RANGE => {
            diff_args.push(validate_git_rev(&request.base_rev, "base_rev")?);
            if !request.head_rev.trim().is_empty() {
                diff_args.push(validate_git_rev(&request.head_rev, "head_rev")?);
            }
        }
    }

    Ok((diff_args, allow_untracked))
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
/// Missing or unauthenticated `gh`, a branch with no associated PR, and non-GitHub remotes all
/// return `has_pr = false` instead of failing the RPC. Malformed or timed-out `gh` output is a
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
        if gh_reports_unauthenticated(status.code(), stderr) {
            // An installed-but-logged-out `gh` cannot answer; that is the same as `gh` being
            // absent and must not turn a passive status probe into an RPC failure.
            tracing::debug!(
                dir = %working_dir.display(),
                "`gh` is not authenticated; reporting no PR"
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

/// `gh` exits with code 4 and points at `gh auth login` / `GH_TOKEN` when it has no credentials.
fn gh_reports_unauthenticated(code: Option<i32>, stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    code == Some(4) || lower.contains("gh auth login") || lower.contains("gh_token")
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

/// Computes a lowercase 64-character hex FIPS 180-4 SHA-256 digest of `data`.
#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let (blocks, rem) = data.as_chunks::<64>();
    for block in blocks {
        sha256_compress(&mut state, block);
    }

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total_blocks = if rem.len() < 56 { 1 } else { 2 };
    let len_offset = total_blocks * 64 - 8;
    tail[len_offset..len_offset + 8].copy_from_slice(&bit_len.to_be_bytes());

    let (tail_blocks, _) = tail.as_chunks::<64>();
    sha256_compress(&mut state, &tail_blocks[0]);
    if total_blocks == 2 {
        sha256_compress(&mut state, &tail_blocks[1]);
    }

    let mut out = String::with_capacity(64);
    for word in state {
        for byte in word.to_be_bytes() {
            out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
            out.push(char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
        }
    }
    out
}

const SHA256_ROUND_CONSTS: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

fn sha256_compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut schedule = [0u32; 64];
    for (idx, word_bytes) in block.as_chunks::<4>().0.iter().enumerate() {
        schedule[idx] = u32::from_be_bytes(*word_bytes);
    }
    for idx in 16..64 {
        let s0 = schedule[idx - 15].rotate_right(7)
            ^ schedule[idx - 15].rotate_right(18)
            ^ (schedule[idx - 15] >> 3);
        let s1 = schedule[idx - 2].rotate_right(17)
            ^ schedule[idx - 2].rotate_right(19)
            ^ (schedule[idx - 2] >> 10);
        schedule[idx] = schedule[idx - 16]
            .wrapping_add(s0)
            .wrapping_add(schedule[idx - 7])
            .wrapping_add(s1);
    }

    let [
        mut reg_a,
        mut reg_b,
        mut reg_c,
        mut reg_d,
        mut reg_e,
        mut reg_f,
        mut reg_g,
        mut reg_h,
    ] = *state;
    for idx in 0..64 {
        let s1 = reg_e.rotate_right(6) ^ reg_e.rotate_right(11) ^ reg_e.rotate_right(25);
        let ch = (reg_e & reg_f) ^ ((!reg_e) & reg_g);
        let temp1 = reg_h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_ROUND_CONSTS[idx])
            .wrapping_add(schedule[idx]);
        let s0 = reg_a.rotate_right(2) ^ reg_a.rotate_right(13) ^ reg_a.rotate_right(22);
        let maj = (reg_a & reg_b) ^ (reg_a & reg_c) ^ (reg_b & reg_c);
        let temp2 = s0.wrapping_add(maj);

        reg_h = reg_g;
        reg_g = reg_f;
        reg_f = reg_e;
        reg_e = reg_d.wrapping_add(temp1);
        reg_d = reg_c;
        reg_c = reg_b;
        reg_b = reg_a;
        reg_a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(reg_a);
    state[1] = state[1].wrapping_add(reg_b);
    state[2] = state[2].wrapping_add(reg_c);
    state[3] = state[3].wrapping_add(reg_d);
    state[4] = state[4].wrapping_add(reg_e);
    state[5] = state[5].wrapping_add(reg_f);
    state[6] = state[6].wrapping_add(reg_g);
    state[7] = state[7].wrapping_add(reg_h);
}

/// Returns `true` when `err` represents an optimistic-concurrency (`expected_sha256`) conflict
/// from [`write_file`], mapped to Connect `Code::Aborted` at the RPC boundary.
#[must_use]
pub fn is_optimistic_lock_conflict(err: &RuntimeError) -> bool {
    matches!(
        err,
        RuntimeError::Precondition(msg) if msg.starts_with(OPTIMISTIC_LOCK_CONFLICT_PREFIX)
    )
}

/// Returns `true` when `err` represents an `ALREADY_EXISTS` failure from [`write_file`]
/// (`create_only = true`).
#[must_use]
pub fn is_already_exists_error(err: &RuntimeError) -> bool {
    matches!(
        err,
        RuntimeError::Io { source, .. } if source.kind() == ErrorKind::AlreadyExists
    )
}

/// Atomically writes `request.content` to `request.relative_path` inside `working_dir` with
/// path confinement and SHA-256 optimistic concurrency (ADR 0016).
///
/// # Errors
/// - [`RuntimeError::InvalidSpec`] if `content` exceeds [`MAX_WRITE_FILE_BYTES`], `relative_path`
///   is empty/invalid/points to a directory, or `expected_sha256` is omitted when overwriting an
///   existing file.
/// - [`RuntimeError::PathEscape`] if `relative_path` escapes `working_dir` (via `..` or symlinks)
///   or targets `.git/` or `.worktree/`.
/// - [`RuntimeError::Io`] with [`ErrorKind::AlreadyExists`] when `create_only` is set and the
///   target file already exists ([`is_already_exists_error`]).
/// - [`RuntimeError::Precondition`] tagged with [`OPTIMISTIC_LOCK_CONFLICT_PREFIX`] when
///   `expected_sha256` does not match the on-disk file ([`is_optimistic_lock_conflict`]).
pub async fn write_file(
    working_dir: &Path,
    request: &WriteFileRequest,
) -> Result<WriteFileResponse, RuntimeError> {
    if request.content.len() > MAX_WRITE_FILE_BYTES {
        return Err(RuntimeError::InvalidSpec(format!(
            "WriteFile content is {} bytes; limit is {MAX_WRITE_FILE_BYTES}",
            request.content.len()
        )));
    }
    let working_dir = working_dir.to_path_buf();
    let req = request.clone();
    spawn_blocking(move || write_file_sync(&working_dir, &req)).await
}

fn write_file_sync(
    working_dir: &Path,
    request: &WriteFileRequest,
) -> Result<WriteFileResponse, RuntimeError> {
    let canonical_root = std::fs::canonicalize(working_dir).map_err(|e| match e.kind() {
        ErrorKind::NotFound => RuntimeError::NotFound(working_dir.to_path_buf()),
        _ => RuntimeError::io(
            format!("canonicalize working dir `{}`", working_dir.display()),
            e,
        ),
    })?;

    let (rel, resolved) = resolve_confined_write_target(&canonical_root, &request.relative_path)?;
    let existing_permissions = verify_existing_write_target(
        &canonical_root,
        &rel,
        &resolved,
        request.create_only,
        request.expected_sha256.trim(),
    )?;

    let parent = resolved.parent().ok_or_else(|| {
        RuntimeError::InvalidSpec(format!("cannot determine parent directory for `{rel}`"))
    })?;
    std::fs::create_dir_all(parent)
        .map_err(|e| RuntimeError::io(format!("create dir `{}`", parent.display()), e))?;
    let canonical_parent = std::fs::canonicalize(parent)
        .map_err(|e| RuntimeError::io(format!("canonicalize `{}`", parent.display()), e))?;
    if !is_confined_path(&canonical_root, &canonical_parent) {
        return Err(RuntimeError::PathEscape {
            root: canonical_root,
            requested: PathBuf::from(&rel),
        });
    }

    let file_name = resolved
        .file_name()
        .ok_or_else(|| RuntimeError::InvalidSpec(format!("invalid file name in `{rel}`")))?;
    let final_target = canonical_parent.join(file_name);
    atomic_write_target(
        &canonical_parent,
        &final_target,
        &request.content,
        existing_permissions,
    )?;

    let final_meta = std::fs::metadata(&final_target)
        .map_err(|e| RuntimeError::io(format!("stat `{}`", final_target.display()), e))?;
    let modified_unix_ms = final_meta
        .modified()
        .ok()
        .and_then(|t| jiff::Timestamp::try_from(t).ok())
        .map_or(0, jiff::Timestamp::as_millisecond);

    Ok(WriteFileResponse {
        sha256: sha256_hex(&request.content),
        size_bytes: u64::try_from(request.content.len()).unwrap_or(u64::MAX),
        modified_unix_ms,
        ..Default::default()
    })
}

fn resolve_confined_write_target(
    canonical_root: &Path,
    raw_relative: &str,
) -> Result<(String, PathBuf), RuntimeError> {
    let rel = raw_relative.trim();
    if rel.is_empty() || rel.contains('\0') {
        return Err(RuntimeError::InvalidSpec(
            "relative_path must be non-empty and must not contain NUL bytes".to_owned(),
        ));
    }
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err(RuntimeError::PathEscape {
            root: canonical_root.to_path_buf(),
            requested: rel_path.to_path_buf(),
        });
    }
    for comp in rel_path.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(RuntimeError::PathEscape {
                    root: canonical_root.to_path_buf(),
                    requested: rel_path.to_path_buf(),
                });
            }
            Component::Normal(seg) if seg == ".git" || seg == ".worktree" => {
                return Err(RuntimeError::PathEscape {
                    root: canonical_root.to_path_buf(),
                    requested: rel_path.to_path_buf(),
                });
            }
            Component::Normal(_) | Component::CurDir => {}
        }
    }

    let raw_joined = canonical_root.join(rel_path);
    if let Ok(raw_meta) = std::fs::symlink_metadata(&raw_joined)
        && raw_meta.file_type().is_symlink()
    {
        return Err(RuntimeError::PathEscape {
            root: canonical_root.to_path_buf(),
            requested: rel_path.to_path_buf(),
        });
    }

    let resolved = resolve_confined_path(canonical_root, rel_path)?;
    if let Ok(rel_from_root) = resolved.strip_prefix(canonical_root) {
        for comp in rel_from_root.components() {
            if let Component::Normal(seg) = comp
                && (seg == ".git" || seg == ".worktree")
            {
                return Err(RuntimeError::PathEscape {
                    root: canonical_root.to_path_buf(),
                    requested: rel_path.to_path_buf(),
                });
            }
        }
    }
    Ok((rel.to_owned(), resolved))
}

fn verify_existing_write_target(
    canonical_root: &Path,
    rel: &str,
    resolved: &Path,
    create_only: bool,
    expected_sha: &str,
) -> Result<Option<std::fs::Permissions>, RuntimeError> {
    match std::fs::symlink_metadata(resolved) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(RuntimeError::PathEscape {
                    root: canonical_root.to_path_buf(),
                    requested: PathBuf::from(rel),
                });
            }
            if meta.is_dir() {
                return Err(RuntimeError::InvalidSpec(format!(
                    "path `{rel}` is a directory"
                )));
            }
            if create_only {
                return Err(RuntimeError::io(
                    format!("create `{rel}`"),
                    std::io::Error::new(
                        ErrorKind::AlreadyExists,
                        format!("file `{rel}` already exists"),
                    ),
                ));
            }
            if expected_sha.is_empty() {
                return Err(RuntimeError::InvalidSpec(
                    "expected_sha256 is required when modifying an existing file".to_owned(),
                ));
            }
            let existing_bytes = std::fs::read(resolved)
                .map_err(|e| RuntimeError::io(format!("read `{}`", resolved.display()), e))?;
            let actual_sha = sha256_hex(&existing_bytes);
            if !actual_sha.eq_ignore_ascii_case(expected_sha) {
                return Err(RuntimeError::Precondition(format!(
                    "{OPTIMISTIC_LOCK_CONFLICT_PREFIX} `{rel}` changed on disk (expected {expected_sha}, actual {actual_sha})"
                )));
            }
            Ok(Some(meta.permissions()))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if !create_only && !expected_sha.is_empty() {
                return Err(RuntimeError::Precondition(format!(
                    "{OPTIMISTIC_LOCK_CONFLICT_PREFIX} `{rel}` does not exist on disk (expected {expected_sha})"
                )));
            }
            Ok(None)
        }
        Err(e) => Err(RuntimeError::io(
            format!("stat `{}`", resolved.display()),
            e,
        )),
    }
}

fn atomic_write_target(
    canonical_parent: &Path,
    final_target: &Path,
    content: &[u8],
    existing_permissions: Option<std::fs::Permissions>,
) -> Result<(), RuntimeError> {
    use std::io::Write as _;
    let tmp_path = canonical_parent.join(format!(".soramux-write-{}.tmp", uuid::Uuid::now_v7()));
    let write_res = (|| -> Result<(), RuntimeError> {
        let mut tmp_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| RuntimeError::io(format!("open temp `{}`", tmp_path.display()), e))?;
        tmp_file
            .write_all(content)
            .map_err(|e| RuntimeError::io(format!("write temp `{}`", tmp_path.display()), e))?;
        tmp_file
            .sync_all()
            .map_err(|e| RuntimeError::io(format!("sync temp `{}`", tmp_path.display()), e))?;
        drop(tmp_file);

        if let Some(perms) = existing_permissions {
            std::fs::set_permissions(&tmp_path, perms)
                .map_err(|e| RuntimeError::io(format!("chmod temp `{}`", tmp_path.display()), e))?;
        }

        std::fs::rename(&tmp_path, final_target).map_err(|e| {
            RuntimeError::io(
                format!(
                    "atomic rename `{}` -> `{}`",
                    tmp_path.display(),
                    final_target.display()
                ),
                e,
            )
        })
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

async fn has_head_commit(dir: &Path) -> bool {
    git(dir, ["rev-parse", "--verify", "--quiet", "HEAD"])
        .await
        .is_ok()
}

async fn resolve_default_base_ref(working_dir: &Path) -> Option<String> {
    let canonical = tokio::fs::canonicalize(working_dir).await.ok()?;
    let probe = probe_git_repo(&canonical, false).await?;
    if let Ok(out) = git(
        &probe.toplevel,
        [
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    )
    .await
    {
        let upstream = out.stdout.trim();
        if !upstream.is_empty() {
            return Some(upstream.to_owned());
        }
    }
    let current = git(
        &probe.toplevel,
        ["symbolic-ref", "--quiet", "--short", "HEAD"],
    )
    .await
    .ok()
    .map_or_default(|o| o.stdout.trim().to_owned());
    infer_base_branch(&probe.toplevel, &current, probe.is_worktree).await
}

fn validate_git_rev(raw: &str, field_name: &str) -> Result<String, RuntimeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RuntimeError::InvalidSpec(format!(
            "`{field_name}` must not be empty"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(RuntimeError::InvalidSpec(format!(
            "`{field_name}` must not start with `-`"
        )));
    }
    if trimmed.len() > 256
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(RuntimeError::InvalidSpec(format!(
            "`{field_name}` contains disallowed whitespace or control characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_git_relative_paths(paths: &[String]) -> Result<Vec<String>, RuntimeError> {
    let mut out = Vec::with_capacity(paths.len());
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(RuntimeError::InvalidSpec(
                "repository-relative path must not be empty".to_owned(),
            ));
        }
        if trimmed.contains('\0') {
            return Err(RuntimeError::InvalidSpec(
                "repository-relative path must not contain NUL bytes".to_owned(),
            ));
        }
        if trimmed.starts_with('-') {
            return Err(RuntimeError::InvalidSpec(format!(
                "repository-relative path `{trimmed}` must not start with `-`"
            )));
        }
        let normalized = trimmed.replace('\\', "/");
        let p = Path::new(&normalized);
        if p.is_absolute() {
            return Err(RuntimeError::InvalidSpec(format!(
                "path `{trimmed}` must be repository-relative"
            )));
        }
        for comp in p.components() {
            match comp {
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(RuntimeError::InvalidSpec(format!(
                        "path `{trimmed}` must not traverse outside the repository"
                    )));
                }
                Component::Normal(seg) if seg == ".git" || seg == ".worktree" => {
                    return Err(RuntimeError::InvalidSpec(format!(
                        "path `{trimmed}` must not target `.git` or `.worktree`"
                    )));
                }
                Component::Normal(_) | Component::CurDir => {}
            }
        }
        out.push(normalized);
    }
    Ok(out)
}

fn validate_unified_patch(raw_patch: &str) -> Result<String, RuntimeError> {
    if raw_patch.trim().is_empty() {
        return Err(RuntimeError::InvalidSpec(
            "unified_patch must not be empty".to_owned(),
        ));
    }
    if raw_patch.len() > MAX_GIT_PATCH_BYTES {
        return Err(RuntimeError::InvalidSpec(format!(
            "unified_patch exceeds {MAX_GIT_PATCH_BYTES} bytes limit"
        )));
    }
    if raw_patch.contains('\0') {
        return Err(RuntimeError::InvalidSpec(
            "unified_patch must not contain NUL bytes".to_owned(),
        ));
    }
    for line in raw_patch.lines() {
        for prefix in ["--- ", "+++ "] {
            if let Some(rest) = line.strip_prefix(prefix) {
                let path_token = rest.split('\t').next().unwrap_or(rest).trim();
                let unquoted = path_token
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(path_token);
                if unquoted == "/dev/null" {
                    continue;
                }
                let stripped = unquoted
                    .strip_prefix("a/")
                    .or_else(|| unquoted.strip_prefix("b/"))
                    .unwrap_or(unquoted);
                validate_git_relative_paths(&[stripped.to_owned()])?;
            }
        }
    }
    let mut normalized = raw_patch.to_owned();
    if !normalized.ends_with('\n') {
        normalized.push('\n');
    }
    Ok(normalized)
}

async fn append_untracked_diffs(
    working_dir: &Path,
    paths: &[String],
    response: &mut GetGitDiffResponse,
) -> Result<(), RuntimeError> {
    let canonical = tokio::fs::canonicalize(working_dir)
        .await
        .map_err(|e| RuntimeError::io(format!("canonicalize `{}`", working_dir.display()), e))?;
    let Some(probe) = probe_git_repo(&canonical, false).await else {
        return Ok(());
    };
    let mut ls_args = vec![
        "ls-files".to_owned(),
        "--others".to_owned(),
        "--exclude-standard".to_owned(),
        "-z".to_owned(),
    ];
    if !paths.is_empty() {
        ls_args.push("--".to_owned());
        ls_args.extend(paths.iter().cloned());
    }
    let ls_out = git(&probe.toplevel, &ls_args).await?;
    let mut untracked: Vec<String> = ls_out
        .stdout
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if untracked.is_empty() {
        return Ok(());
    }
    untracked.sort();

    let toplevel = probe.toplevel.clone();
    let (extra_diff, extra_files, extra_insertions) =
        spawn_blocking(move || Ok(synthesize_untracked_diffs(&toplevel, &untracked))).await?;
    if !extra_diff.is_empty() {
        if !response.unified_diff.is_empty() && !response.unified_diff.ends_with('\n') {
            response.unified_diff.push('\n');
        }
        response.unified_diff.push_str(&extra_diff);
        response.files_changed = response.files_changed.saturating_add(extra_files);
        response.insertions = response.insertions.saturating_add(extra_insertions);
    }
    Ok(())
}

fn synthesize_untracked_diffs(toplevel: &Path, untracked: &[String]) -> (String, u32, u32) {
    use std::fmt::Write as _;
    let mut out = String::new();
    let mut files_added: u32 = 0;
    let mut insertions: u32 = 0;

    for rel in untracked {
        let Ok(resolved) = resolve_confined_path(toplevel, Path::new(rel)) else {
            continue;
        };
        let Ok(meta) = std::fs::symlink_metadata(&resolved) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_UNTRACKED_DIFF_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&resolved) else {
            continue;
        };
        if bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };

        files_added = files_added.saturating_add(1);
        let _ = writeln!(out, "diff --git a/{rel} b/{rel}");
        out.push_str("new file mode 100644\n");
        out.push_str("--- /dev/null\n");
        let _ = writeln!(out, "+++ b/{rel}");

        if text.is_empty() {
            continue;
        }

        let has_trailing_newline = text.ends_with('\n');
        let trimmed = text.strip_suffix('\n').unwrap_or(text);
        let lines: Vec<&str> = trimmed.split('\n').collect();
        let count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
        insertions = insertions.saturating_add(count);

        let _ = writeln!(out, "@@ -0,0 +1,{count} @@");
        for line in lines {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
        if !has_trailing_newline {
            out.push_str("\\ No newline at end of file\n");
        }
    }

    (out, files_added, insertions)
}

async fn resolve_git_worktree_toplevel(
    working_dir: &Path,
    is_worktree_hint: bool,
) -> Result<GitRepoProbe, RuntimeError> {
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
    probe_git_repo(&canonical, is_worktree_hint)
        .await
        .ok_or_else(|| {
            RuntimeError::Precondition(format!(
                "working dir `{}` is not a git repository",
                canonical.display()
            ))
        })
}

async fn git_write(
    dir: &Path,
    args: &[String],
    stdin_bytes: Option<&[u8]>,
    deadline: Duration,
) -> Result<String, RuntimeError> {
    let display = args.join(" ");
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| RuntimeError::io(format!("spawn `git {display}`"), e))?;
    let mut child_stdin = child.stdin.take();
    let mut child_stdout = child.stdout.take();
    let mut child_stderr = child.stderr.take();

    let run = async {
        let write_fut =
            async {
                if let Some(payload) = stdin_bytes
                    && let Some(mut writer) = child_stdin.take()
                {
                    writer.write_all(payload).await.map_err(|e| {
                        RuntimeError::io(format!("write stdin to `git {display}`"), e)
                    })?;
                    writer.shutdown().await.map_err(|e| {
                        RuntimeError::io(format!("close stdin of `git {display}`"), e)
                    })?;
                }
                Ok::<(), RuntimeError>(())
            };
        let out_fut = read_limited(&mut child_stdout, GH_MAX_STDOUT_BYTES);
        let err_fut = read_limited(&mut child_stderr, GH_MAX_STDERR_BYTES);
        let (write_res, out_res, err_res, wait_res) =
            tokio::join!(write_fut, out_fut, err_fut, child.wait());
        let (stdout, _) = out_res?;
        let (stderr, _) = err_res?;
        let status = wait_res.map_err(|e| RuntimeError::io(format!("wait `git {display}`"), e))?;
        if !status.success() {
            return Err(RuntimeError::Git {
                args: display.clone(),
                code: status.code(),
                stderr: String::from_utf8_lossy(&stderr).trim().to_owned(),
            });
        }
        write_res?;
        Ok::<String, RuntimeError>(String::from_utf8_lossy(&stdout).into_owned())
    };

    if let Ok(res) = Box::pin(tokio::time::timeout(deadline, run)).await {
        res
    } else {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        Err(RuntimeError::Timeout(deadline))
    }
}

/// Stages all changes, explicit repository-relative `paths`, or a single hunk `unified_patch`
/// (`git apply --cached --unidiff-zero`) and returns the refreshed [`GetGitStatusResponse`]
/// (ADR 0016).
///
/// # Errors
/// - [`RuntimeError::InvalidSpec`] if zero or multiple selection modes are specified, or if
///   paths/patch validation fails.
/// - [`RuntimeError::Precondition`] if `working_dir` is not a git repository.
/// - [`RuntimeError::Git`] if `git add` / `git apply` fails.
pub async fn stage_git_changes(
    working_dir: &Path,
    is_worktree_hint: bool,
    request: &StageGitChangesRequest,
) -> Result<GetGitStatusResponse, RuntimeError> {
    let modes = u8::from(request.stage_all)
        + u8::from(!request.paths.is_empty())
        + u8::from(!request.unified_patch.trim().is_empty());
    if modes != 1 {
        return Err(RuntimeError::InvalidSpec(
            "StageGitChanges requires exactly one of `stage_all`, `paths`, or `unified_patch`"
                .to_owned(),
        ));
    }

    let probe = resolve_git_worktree_toplevel(working_dir, is_worktree_hint).await?;
    if request.stage_all {
        git_write(
            &probe.toplevel,
            &["add".to_owned(), "-A".to_owned()],
            None,
            GIT_WRITE_TIMEOUT,
        )
        .await?;
    } else if !request.paths.is_empty() {
        let paths = validate_git_relative_paths(&request.paths)?;
        let mut args = vec!["add".to_owned(), "-A".to_owned(), "--".to_owned()];
        args.extend(paths);
        git_write(&probe.toplevel, &args, None, GIT_WRITE_TIMEOUT).await?;
    } else {
        let patch = validate_unified_patch(&request.unified_patch)?;
        let args = vec![
            "apply".to_owned(),
            "--cached".to_owned(),
            "--unidiff-zero".to_owned(),
            "--whitespace=nowarn".to_owned(),
            "-".to_owned(),
        ];
        git_write(
            &probe.toplevel,
            &args,
            Some(patch.as_bytes()),
            GIT_WRITE_TIMEOUT,
        )
        .await?;
    }

    get_git_status(&probe.toplevel, probe.is_worktree).await
}

/// Unstages all staged changes, explicit repository-relative `paths`, or a single hunk
/// `unified_patch` (`git apply --cached --reverse --unidiff-zero`) and returns the refreshed
/// [`GetGitStatusResponse`] (ADR 0016).
///
/// # Errors
/// - [`RuntimeError::InvalidSpec`] if zero or multiple selection modes are specified, or if
///   paths/patch validation fails.
/// - [`RuntimeError::Precondition`] if `working_dir` is not a git repository.
/// - [`RuntimeError::Git`] if `git reset` / `git rm --cached` / `git apply` fails.
pub async fn unstage_git_changes(
    working_dir: &Path,
    is_worktree_hint: bool,
    request: &UnstageGitChangesRequest,
) -> Result<GetGitStatusResponse, RuntimeError> {
    let modes = u8::from(request.unstage_all)
        + u8::from(!request.paths.is_empty())
        + u8::from(!request.unified_patch.trim().is_empty());
    if modes != 1 {
        return Err(RuntimeError::InvalidSpec(
            "UnstageGitChanges requires exactly one of `unstage_all`, `paths`, or `unified_patch`"
                .to_owned(),
        ));
    }

    let probe = resolve_git_worktree_toplevel(working_dir, is_worktree_hint).await?;
    let has_head = has_head_commit(&probe.toplevel).await;

    if request.unstage_all {
        let args = if has_head {
            vec!["reset".to_owned(), "-q".to_owned(), "HEAD".to_owned()]
        } else {
            vec![
                "rm".to_owned(),
                "-q".to_owned(),
                "--cached".to_owned(),
                "-r".to_owned(),
                "--ignore-unmatch".to_owned(),
                ".".to_owned(),
            ]
        };
        git_write(&probe.toplevel, &args, None, GIT_WRITE_TIMEOUT).await?;
    } else if !request.paths.is_empty() {
        let paths = validate_git_relative_paths(&request.paths)?;
        let mut args = if has_head {
            vec![
                "reset".to_owned(),
                "-q".to_owned(),
                "HEAD".to_owned(),
                "--".to_owned(),
            ]
        } else {
            vec![
                "rm".to_owned(),
                "-q".to_owned(),
                "--cached".to_owned(),
                "-r".to_owned(),
                "--ignore-unmatch".to_owned(),
                "--".to_owned(),
            ]
        };
        args.extend(paths);
        git_write(&probe.toplevel, &args, None, GIT_WRITE_TIMEOUT).await?;
    } else {
        let patch = validate_unified_patch(&request.unified_patch)?;
        let args = vec![
            "apply".to_owned(),
            "--cached".to_owned(),
            "--reverse".to_owned(),
            "--unidiff-zero".to_owned(),
            "--whitespace=nowarn".to_owned(),
            "-".to_owned(),
        ];
        git_write(
            &probe.toplevel,
            &args,
            Some(patch.as_bytes()),
            GIT_WRITE_TIMEOUT,
        )
        .await?;
    }

    get_git_status(&probe.toplevel, probe.is_worktree).await
}

/// Discards uncommitted working-tree changes for `paths` (tracked `git checkout --`, untracked
/// confined unlink) or a single hunk `unified_patch` (`git apply --reverse --unidiff-zero`)
/// (ADR 0016).
///
/// Requires `request.confirm_destructive == true`.
///
/// # Errors
/// - [`RuntimeError::InvalidSpec`] if `confirm_destructive` is `false`, or if `paths` /
///   `unified_patch` are invalid.
/// - [`RuntimeError::PathEscape`] if an untracked path escapes the worktree.
/// - [`RuntimeError::Precondition`] if `working_dir` is not a git repository.
/// - [`RuntimeError::Git`] if `git checkout` / `git apply` fails.
pub async fn discard_git_changes(
    working_dir: &Path,
    is_worktree_hint: bool,
    request: &DiscardGitChangesRequest,
) -> Result<GetGitStatusResponse, RuntimeError> {
    if !request.confirm_destructive {
        return Err(RuntimeError::InvalidSpec(
            "confirm_destructive must be true to discard working-tree changes".to_owned(),
        ));
    }
    let modes =
        u8::from(!request.paths.is_empty()) + u8::from(!request.unified_patch.trim().is_empty());
    if modes != 1 {
        return Err(RuntimeError::InvalidSpec(
            "DiscardGitChanges requires either `paths` or `unified_patch` (mutually exclusive)"
                .to_owned(),
        ));
    }

    let probe = resolve_git_worktree_toplevel(working_dir, is_worktree_hint).await?;
    if request.unified_patch.trim().is_empty() {
        let paths = validate_git_relative_paths(&request.paths)?;
        let mut tracked = Vec::new();
        let mut untracked = Vec::new();
        for path in paths {
            let is_tracked = git(
                &probe.toplevel,
                ["ls-files", "--error-unmatch", "--", &path],
            )
            .await
            .is_ok();
            if is_tracked {
                tracked.push(path);
            } else {
                untracked.push(path);
            }
        }
        if !tracked.is_empty() {
            let mut args = vec!["checkout".to_owned(), "--".to_owned()];
            args.extend(tracked);
            git_write(&probe.toplevel, &args, None, GIT_WRITE_TIMEOUT).await?;
        }
        if !untracked.is_empty() {
            let toplevel = probe.toplevel.clone();
            spawn_blocking(move || unlink_confined_untracked(&toplevel, &untracked)).await?;
        }
    } else {
        let patch = validate_unified_patch(&request.unified_patch)?;
        let args = vec![
            "apply".to_owned(),
            "--reverse".to_owned(),
            "--unidiff-zero".to_owned(),
            "--whitespace=nowarn".to_owned(),
            "-".to_owned(),
        ];
        git_write(
            &probe.toplevel,
            &args,
            Some(patch.as_bytes()),
            GIT_WRITE_TIMEOUT,
        )
        .await?;
    }

    get_git_status(&probe.toplevel, probe.is_worktree).await
}

fn unlink_confined_untracked(toplevel: &Path, untracked: &[String]) -> Result<(), RuntimeError> {
    let canonical_root = std::fs::canonicalize(toplevel)
        .map_err(|e| RuntimeError::io(format!("canonicalize `{}`", toplevel.display()), e))?;
    for rel in untracked {
        let raw_target = canonical_root.join(rel);
        let meta = match std::fs::symlink_metadata(&raw_target) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(RuntimeError::io(
                    format!("stat `{}`", raw_target.display()),
                    e,
                ));
            }
        };
        if meta.file_type().is_symlink() {
            let parent = raw_target.parent().unwrap_or(&canonical_root);
            let canonical_parent = std::fs::canonicalize(parent)
                .map_err(|e| RuntimeError::io(format!("canonicalize `{}`", parent.display()), e))?;
            if !is_confined_path(&canonical_root, &canonical_parent) {
                return Err(RuntimeError::PathEscape {
                    root: canonical_root,
                    requested: PathBuf::from(rel),
                });
            }
            std::fs::remove_file(&raw_target).map_err(|e| {
                RuntimeError::io(format!("remove symlink `{}`", raw_target.display()), e)
            })?;
            continue;
        }
        let resolved = resolve_confined_path(&canonical_root, Path::new(rel))?;
        if resolved == canonical_root {
            return Err(RuntimeError::InvalidSpec(
                "refusing to unlink worktree root".to_owned(),
            ));
        }
        if meta.is_dir() {
            std::fs::remove_dir_all(&resolved).map_err(|e| {
                RuntimeError::io(format!("remove untracked dir `{}`", resolved.display()), e)
            })?;
        } else {
            std::fs::remove_file(&resolved).map_err(|e| {
                RuntimeError::io(format!("remove untracked file `{}`", resolved.display()), e)
            })?;
        }
    }
    Ok(())
}

/// Creates or amends a Git commit in `working_dir` without invoking a shell (ADR 0016).
///
/// Supports `stage_all_if_nothing_staged`, `signoff`, `generate_message` fallback, and `amend`
/// (guarded by `ahead > 0` whenever an upstream tracking branch is configured so already-pushed
/// commits are not amended accidentally).
///
/// # Errors
/// - [`RuntimeError::InvalidSpec`] if `message` is empty and `generate_message` is `false`.
/// - [`RuntimeError::Precondition`] if nothing is staged (without `stage_all_if_nothing_staged`
///   or `amend`), or if `amend` is requested when `HEAD` is unborn or `ahead == 0` on upstream.
/// - [`RuntimeError::Git`] if `git commit` fails (e.g. pre-commit hook or missing identity).
pub async fn git_commit(
    working_dir: &Path,
    is_worktree_hint: bool,
    request: &GitCommitRequest,
) -> Result<GitCommitResponse, RuntimeError> {
    if request.message.contains('\0') {
        return Err(RuntimeError::InvalidSpec(
            "commit message must not contain NUL bytes".to_owned(),
        ));
    }
    let probe = resolve_git_worktree_toplevel(working_dir, is_worktree_hint).await?;
    let current_status = get_git_status(&probe.toplevel, probe.is_worktree).await?;
    let has_head = has_head_commit(&probe.toplevel).await;

    if request.amend {
        if !has_head {
            return Err(RuntimeError::Precondition(
                "cannot amend on an unborn branch with no commits".to_owned(),
            ));
        }
        let has_upstream = git(
            &probe.toplevel,
            [
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ],
        )
        .await
        .is_ok();
        if has_upstream && current_status.ahead == 0 {
            return Err(RuntimeError::Precondition(
                "refusing to amend a commit that is not ahead of upstream (`ahead == 0`)"
                    .to_owned(),
            ));
        }
    }

    let any_staged = current_status.files.iter().any(|f| f.staged);
    if !any_staged {
        if request.stage_all_if_nothing_staged && !current_status.files.is_empty() {
            git_write(
                &probe.toplevel,
                &["add".to_owned(), "-A".to_owned()],
                None,
                GIT_WRITE_TIMEOUT,
            )
            .await?;
        } else if !request.amend {
            return Err(RuntimeError::Precondition(
                "no staged changes to commit".to_owned(),
            ));
        }
    }

    let trimmed_msg = request.message.trim();
    let commit_message = if !trimmed_msg.is_empty() {
        trimmed_msg.to_owned()
    } else if request.generate_message {
        synthesize_commit_message(&current_status.files)
    } else {
        return Err(RuntimeError::InvalidSpec(
            "commit message must not be empty".to_owned(),
        ));
    };

    let mut args = vec!["commit".to_owned(), "-F".to_owned(), "-".to_owned()];
    if request.amend {
        args.push("--amend".to_owned());
    }
    if request.signoff {
        args.push("--signoff".to_owned());
    }
    git_write(
        &probe.toplevel,
        &args,
        Some(commit_message.as_bytes()),
        GIT_WRITE_TIMEOUT,
    )
    .await?;

    let commit_sha = git(&probe.toplevel, ["rev-parse", "HEAD"])
        .await?
        .stdout
        .trim()
        .to_owned();
    let summary = git(&probe.toplevel, ["log", "-1", "--pretty=%s", "HEAD"])
        .await?
        .stdout
        .trim()
        .to_owned();
    let refreshed_status = get_git_status(&probe.toplevel, probe.is_worktree).await?;

    Ok(GitCommitResponse {
        commit_sha,
        branch: refreshed_status.branch.clone(),
        summary,
        status: refreshed_status.into(),
        ..Default::default()
    })
}

fn synthesize_commit_message(files: &[GitFileChange]) -> String {
    if files.is_empty() {
        return "chore: update workspace".to_owned();
    }
    if files.len() == 1 {
        return format!("chore: update {}", files[0].path);
    }
    format!("chore: update {} files", files.len())
}

/// Pushes the current branch to `request.remote` (default `"origin"`) without raw `--force`,
/// supporting `set_upstream` (`-u`) and `force_with_lease` (`--force-with-lease`) (ADR 0016).
///
/// # Errors
/// - [`RuntimeError::InvalidSpec`] if `remote` contains option-injection `-*` or control chars.
/// - [`RuntimeError::Precondition`] if `working_dir` is not a git repository or `HEAD` is
///   detached / unborn.
/// - [`RuntimeError::Git`] if `git push` fails.
pub async fn git_push(
    working_dir: &Path,
    request: &GitPushRequest,
) -> Result<GitPushResponse, RuntimeError> {
    let remote = if request.remote.trim().is_empty() {
        "origin".to_owned()
    } else {
        validate_git_rev(&request.remote, "remote")?
    };

    let probe = resolve_git_worktree_toplevel(working_dir, false).await?;
    if !has_head_commit(&probe.toplevel).await {
        return Err(RuntimeError::Precondition(
            "cannot push an unborn branch with no commits".to_owned(),
        ));
    }
    let branch_out = git(
        &probe.toplevel,
        ["symbolic-ref", "--quiet", "--short", "HEAD"],
    )
    .await
    .map_err(|_| RuntimeError::Precondition("cannot push from a detached HEAD".to_owned()))?;
    let branch = branch_out.stdout.trim().to_owned();
    if branch.is_empty() {
        return Err(RuntimeError::Precondition(
            "cannot push from a detached HEAD".to_owned(),
        ));
    }

    let mut args = vec!["push".to_owned()];
    if request.set_upstream {
        args.push("-u".to_owned());
    }
    if request.force_with_lease {
        args.push("--force-with-lease".to_owned());
    }
    args.push("--".to_owned());
    args.push(remote.clone());
    args.push(branch.clone());

    git_write(&probe.toplevel, &args, None, GIT_PUSH_TIMEOUT).await?;

    let upstream_ref = git(
        &probe.toplevel,
        [
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    )
    .await
    .ok()
    .map(|o| o.stdout.trim().to_owned())
    .filter(|s| !s.is_empty())
    .unwrap_or_else(|| format!("{remote}/{branch}"));

    Ok(GitPushResponse {
        remote,
        branch,
        upstream_ref,
        ..Default::default()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ForgeKind {
    GitHub,
    GitLab,
}

fn detect_forge_kind(remote_url: &str) -> ForgeKind {
    if remote_url.to_ascii_lowercase().contains("gitlab") {
        ForgeKind::GitLab
    } else {
        ForgeKind::GitHub
    }
}

fn build_compare_url_hint(remote_url: &str, branch: &str) -> Option<String> {
    let trimmed = remote_url.trim().trim_end_matches(".git");
    if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        return Some(format!("https://{rest}/compare/{branch}?expand=1"));
    }
    if let Some(rest) = trimmed.strip_prefix("git@")
        && let Some((host, path)) = rest.split_once(':')
    {
        return Some(format!(
            "https://{host}/{}/compare/{branch}?expand=1",
            path.trim_start_matches('/')
        ));
    }
    None
}

/// Creates a Pull Request (`gh pr create`) or Merge Request (`glab mr create`) for the session's
/// current branch, optionally pushing with `-u` first, and returns the refreshed
/// [`GetPrStatusResponse`] (ADR 0016).
///
/// # Errors
/// - [`RuntimeError::InvalidSpec`] if `title` is empty or `base_branch` fails ref validation.
/// - [`RuntimeError::Precondition`] if `working_dir` is not a git repo or the forge CLI is absent.
/// - [`RuntimeError::Gh`] / [`RuntimeError::Git`] / [`RuntimeError::Timeout`] on CLI failures.
pub async fn create_pull_request(
    working_dir: &Path,
    request: &CreatePullRequestRequest,
) -> Result<GetPrStatusResponse, RuntimeError> {
    create_pull_request_with_programs(working_dir, request, "gh", "glab").await
}

async fn create_pull_request_with_programs(
    working_dir: &Path,
    request: &CreatePullRequestRequest,
    gh_program: &str,
    glab_program: &str,
) -> Result<GetPrStatusResponse, RuntimeError> {
    let title = request.title.trim();
    if title.is_empty() || title.contains('\0') || request.body.contains('\0') {
        return Err(RuntimeError::InvalidSpec(
            "PR title must be non-empty and title/body must not contain NUL bytes".to_owned(),
        ));
    }
    let base_branch = if request.base_branch.trim().is_empty() {
        None
    } else {
        Some(validate_git_rev(&request.base_branch, "base_branch")?)
    };

    let probe = resolve_git_worktree_toplevel(working_dir, false).await?;
    if request.push_first {
        git_push(
            &probe.toplevel,
            &GitPushRequest {
                session_id: request.session_id.clone(),
                remote: "origin".to_owned(),
                set_upstream: true,
                force_with_lease: false,
                ..Default::default()
            },
        )
        .await?;
    }

    let remote_url = git(&probe.toplevel, ["remote", "get-url", "origin"])
        .await
        .ok()
        .map_or_default(|o| o.stdout.trim().to_owned());
    let branch = git(
        &probe.toplevel,
        ["symbolic-ref", "--quiet", "--short", "HEAD"],
    )
    .await
    .ok()
    .map_or_default(|o| o.stdout.trim().to_owned());

    let forge = detect_forge_kind(&remote_url);
    let (program, cli_args) = build_forge_create_args(
        forge,
        gh_program,
        glab_program,
        title,
        &request.body,
        base_branch.as_deref(),
        request.draft,
    );
    let stdout =
        run_forge_create_cli(&probe.toplevel, program, &cli_args, &remote_url, &branch).await?;

    if forge == ForgeKind::GitHub
        && let Ok(refreshed) = run_gh_pr_view(&probe.toplevel, gh_program).await
        && refreshed.has_pr
    {
        return Ok(refreshed);
    }
    if let Ok(parsed) = parse_gh_pr_view(&stdout) {
        return Ok(parsed);
    }

    let created_output = String::from_utf8_lossy(&stdout);
    let url = created_output
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with("https://") || l.starts_with("http://"))
        .unwrap_or_default()
        .to_owned();
    let pr_number = extract_trailing_pr_number(&url);

    Ok(GetPrStatusResponse {
        has_pr: !url.is_empty() || pr_number > 0,
        pr_number,
        title: title.to_owned(),
        url,
        state: "OPEN".to_owned(),
        ci_status: "none".to_owned(),
        ..Default::default()
    })
}

fn build_forge_create_args<'a>(
    forge: ForgeKind,
    gh_program: &'a str,
    glab_program: &'a str,
    title: &str,
    body: &str,
    base_branch: Option<&str>,
    draft: bool,
) -> (&'a str, Vec<String>) {
    match forge {
        ForgeKind::GitHub => {
            let mut args = vec![
                "pr".to_owned(),
                "create".to_owned(),
                "--title".to_owned(),
                title.to_owned(),
                "--body".to_owned(),
                body.to_owned(),
            ];
            if let Some(base) = base_branch {
                args.push("--base".to_owned());
                args.push(base.to_owned());
            }
            if draft {
                args.push("--draft".to_owned());
            }
            (gh_program, args)
        }
        ForgeKind::GitLab => {
            let mut args = vec![
                "mr".to_owned(),
                "create".to_owned(),
                "--yes".to_owned(),
                "--title".to_owned(),
                title.to_owned(),
                "--description".to_owned(),
                body.to_owned(),
            ];
            if let Some(base) = base_branch {
                args.push("--target-branch".to_owned());
                args.push(base.to_owned());
            }
            if draft {
                args.push("--draft".to_owned());
            }
            (glab_program, args)
        }
    }
}

async fn run_forge_create_cli(
    toplevel: &Path,
    program: &str,
    cli_args: &[String],
    remote_url: &str,
    branch: &str,
) -> Result<Vec<u8>, RuntimeError> {
    let mut cmd = Command::new(program);
    cmd.args(cli_args)
        .current_dir(toplevel)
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
            let hint = build_compare_url_hint(remote_url, branch)
                .map_or_else(String::new, |url| format!(" (compare URL: {url})"));
            return Err(RuntimeError::Precondition(format!(
                "forge CLI `{program}` is not installed{hint}"
            )));
        }
        Err(e) => {
            return Err(RuntimeError::io(
                format!("spawn `{program}` in `{}`", toplevel.display()),
                e,
            ));
        }
    };

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let run = async {
        let out = read_limited(&mut stdout_pipe, GH_MAX_STDOUT_BYTES);
        let err = read_limited(&mut stderr_pipe, GH_MAX_STDERR_BYTES);
        let (out, err, status) = tokio::join!(out, err, child.wait());
        let (stdout, _) = out?;
        let (stderr, _) = err?;
        let status = status.map_err(|e| RuntimeError::io(format!("wait `{program}`"), e))?;
        Ok::<_, RuntimeError>((stdout, stderr, status))
    };

    let (stdout, stderr, status) =
        if let Ok(result) = Box::pin(tokio::time::timeout(GH_TIMEOUT, run)).await {
            result?
        } else {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            return Err(RuntimeError::Timeout(GH_TIMEOUT));
        };

    if !status.success() {
        let stderr_str = String::from_utf8_lossy(&stderr);
        return Err(RuntimeError::Gh {
            args: cli_args.join(" "),
            code: status.code(),
            stderr: truncate_chars(stderr_str.trim(), GH_MAX_STDERR_BYTES),
        });
    }
    Ok(stdout)
}

fn extract_trailing_pr_number(url: &str) -> u32 {
    url.trim_end_matches('/')
        .rsplit('/')
        .next()
        .and_then(|seg| seg.parse::<u32>().ok())
        .unwrap_or(0)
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
    async fn unauthenticated_gh_reports_no_pr() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("gh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'To get started with GitHub CLI, please run:  gh auth login' >&2\nexit 4\n",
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

    #[test]
    fn sha256_hex_matches_fips_180_4_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(sha256_hex(&[b'a'; 55]).len(), 64);
        assert_eq!(sha256_hex(&[b'a'; 56]).len(), 64);
        assert_eq!(
            sha256_hex(&[b'a'; 64]),
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
        );
    }

    #[tokio::test]
    async fn read_and_write_file_enforce_optimistic_lock_and_create_only() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();

        let created = write_file(
            &wt,
            &WriteFileRequest {
                relative_path: "src/hello.txt".to_owned(),
                content: b"line1\nline2\n".to_vec(),
                create_only: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(created.size_bytes, 12);
        assert_eq!(created.sha256, sha256_hex(b"line1\nline2\n"));
        assert!(created.modified_unix_ms > 0);

        let read_full = read_file_bounded(&wt, "src/hello.txt", 0).await.unwrap();
        assert_eq!(read_full.sha256, created.sha256);
        let read_trunc = read_file_bounded(&wt, "src/hello.txt", 4).await.unwrap();
        assert!(read_trunc.truncated);
        assert_eq!(read_trunc.sha256, "");

        let exists_err = write_file(
            &wt,
            &WriteFileRequest {
                relative_path: "src/hello.txt".to_owned(),
                content: b"dup".to_vec(),
                create_only: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(is_already_exists_error(&exists_err));

        let updated = write_file(
            &wt,
            &WriteFileRequest {
                relative_path: "src/hello.txt".to_owned(),
                content: b"line1\nline2-edited\n".to_vec(),
                expected_sha256: created.sha256.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_ne!(updated.sha256, created.sha256);

        let conflict_err = write_file(
            &wt,
            &WriteFileRequest {
                relative_path: "src/hello.txt".to_owned(),
                content: b"clobber".to_vec(),
                expected_sha256: created.sha256,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(is_optimistic_lock_conflict(&conflict_err));
        assert_eq!(
            std::fs::read_to_string(wt.join("src/hello.txt")).unwrap(),
            "line1\nline2-edited\n"
        );
    }

    #[tokio::test]
    async fn write_file_enforces_size_limit_and_path_confinement() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        let outside = tmp.path().join("outside.txt");
        std::fs::create_dir_all(wt.join(".git")).unwrap();
        std::fs::create_dir_all(wt.join(".worktree")).unwrap();
        std::fs::write(wt.join("existing.txt"), "hi").unwrap();
        std::fs::write(&outside, "outside").unwrap();

        assert!(matches!(
            write_file(
                &wt,
                &WriteFileRequest {
                    relative_path: "existing.txt".to_owned(),
                    content: b"no-lock".to_vec(),
                    ..Default::default()
                },
            )
            .await,
            Err(RuntimeError::InvalidSpec(_))
        ));
        assert!(matches!(
            write_file(
                &wt,
                &WriteFileRequest {
                    relative_path: "huge.bin".to_owned(),
                    content: vec![b'x'; MAX_WRITE_FILE_BYTES + 1],
                    create_only: true,
                    ..Default::default()
                },
            )
            .await,
            Err(RuntimeError::InvalidSpec(_))
        ));
        for forbidden in ["../outside.txt", ".git/config", ".worktree/nested/a.txt"] {
            assert!(
                matches!(
                    write_file(
                        &wt,
                        &WriteFileRequest {
                            relative_path: forbidden.to_owned(),
                            content: b"nope".to_vec(),
                            create_only: true,
                            ..Default::default()
                        },
                    )
                    .await,
                    Err(RuntimeError::PathEscape { .. })
                ),
                "expected PathEscape for {forbidden}"
            );
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, wt.join("escape-link.txt")).unwrap();
            assert!(matches!(
                write_file(
                    &wt,
                    &WriteFileRequest {
                        relative_path: "escape-link.txt".to_owned(),
                        content: b"nope".to_vec(),
                        expected_sha256: sha256_hex(b"outside"),
                        ..Default::default()
                    },
                )
                .await,
                Err(RuntimeError::PathEscape { .. })
            ));
        }
    }

    #[tokio::test]
    async fn get_git_diff_scoped_supports_all_scopes_untracked_and_rejects_flag_injection() {
        let tmp = tempfile::tempdir().unwrap();
        let unborn = tmp.path().join("unborn");
        std::fs::create_dir_all(&unborn).unwrap();
        run_git_test(&unborn, &["init", "-q", "-b", "main"]);
        std::fs::write(unborn.join("staged.txt"), "alpha\nbeta\n").unwrap();
        run_git_test(&unborn, &["add", "staged.txt"]);
        std::fs::write(unborn.join("untracked.txt"), "u1\nu2").unwrap();

        let unborn_staged = get_git_diff_scoped(
            &unborn,
            &GetGitDiffRequest {
                scope: GitDiffScope::GIT_DIFF_SCOPE_STAGED.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(unborn_staged.files_changed, 1);
        assert_eq!(unborn_staged.insertions, 2);
        assert!(unborn_staged.unified_diff.contains("+alpha"));

        let unborn_all = get_git_diff_scoped(
            &unborn,
            &GetGitDiffRequest {
                scope: GitDiffScope::GIT_DIFF_SCOPE_ALL_UNCOMMITTED.into(),
                include_untracked: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(unborn_all.files_changed, 2);
        assert_eq!(unborn_all.insertions, 4);
        assert!(unborn_all.unified_diff.contains("+++ b/untracked.txt"));
        assert!(
            unborn_all
                .unified_diff
                .contains("\\ No newline at end of file")
        );

        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git_test(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("base.txt"), "1\n2\n3\n4\n5\n").unwrap();
        run_git_test(&repo, &["add", "."]);
        run_git_test(&repo, &["commit", "-q", "-m", "c1"]);

        run_git_test(&repo, &["checkout", "-q", "-b", "feat/scope"]);
        std::fs::write(repo.join("feat.txt"), "branch-change\n").unwrap();
        run_git_test(&repo, &["add", "feat.txt"]);
        run_git_test(&repo, &["commit", "-q", "-m", "c2"]);

        run_git_test(&repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("main-later.txt"), "later\n").unwrap();
        run_git_test(&repo, &["add", "main-later.txt"]);
        run_git_test(&repo, &["commit", "-q", "-m", "c3"]);
        run_git_test(&repo, &["checkout", "-q", "feat/scope"]);

        std::fs::write(repo.join("base.txt"), "1\n2\nthree-staged\n4\n5\n").unwrap();
        run_git_test(&repo, &["add", "base.txt"]);
        std::fs::write(repo.join("base.txt"), "1\n2\nthree-staged\n4\nfive-wt\n").unwrap();

        let branch_diff = get_git_diff_scoped(
            &repo,
            &GetGitDiffRequest {
                scope: GitDiffScope::GIT_DIFF_SCOPE_BRANCH_BASE.into(),
                context_lines: 99,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(branch_diff.files_changed, 2);
        assert!(branch_diff.unified_diff.contains("+branch-change"));
        assert!(branch_diff.unified_diff.contains("+five-wt"));
        assert!(!branch_diff.unified_diff.contains("main-later.txt"));

        let range_diff = get_git_diff_scoped(
            &repo,
            &GetGitDiffRequest {
                scope: GitDiffScope::GIT_DIFF_SCOPE_COMMIT_RANGE.into(),
                base_rev: "HEAD~1".to_owned(),
                head_rev: "HEAD".to_owned(),
                paths: vec!["feat.txt".to_owned()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(range_diff.files_changed, 1);
        assert!(range_diff.unified_diff.contains("+branch-change"));

        assert!(matches!(
            get_git_diff_scoped(
                &repo,
                &GetGitDiffRequest {
                    scope: GitDiffScope::GIT_DIFF_SCOPE_COMMIT_RANGE.into(),
                    base_rev: "--output=/tmp/pwn".to_owned(),
                    ..Default::default()
                },
            )
            .await,
            Err(RuntimeError::InvalidSpec(_))
        ));
    }

    #[tokio::test]
    async fn hunk_stage_unstage_and_discard_work_without_clobbering_sibling_hunks() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git_test(&repo, &["init", "-q", "-b", "main"]);
        run_git_test(&repo, &["config", "user.name", "soramux-test"]);
        run_git_test(&repo, &["config", "user.email", "test@example.invalid"]);

        std::fs::write(
            repo.join("app.rs"),
            "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
        )
        .unwrap();
        run_git_test(&repo, &["add", "app.rs"]);
        run_git_test(&repo, &["commit", "-q", "-m", "initial"]);

        std::fs::write(
            repo.join("app.rs"),
            "l1-edited\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10-edited\n",
        )
        .unwrap();
        std::fs::write(repo.join("scratch.txt"), "temp\n").unwrap();

        let hunk1_patch = "--- a/app.rs\n+++ b/app.rs\n@@ -1,1 +1,1 @@\n-l1\n+l1-edited\n";
        let st = stage_git_changes(
            &repo,
            false,
            &StageGitChangesRequest {
                unified_patch: hunk1_patch.to_owned(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let app_change = st.files.iter().find(|f| f.path == "app.rs").unwrap();
        assert!(app_change.staged && app_change.unstaged);

        let st_unstaged = unstage_git_changes(
            &repo,
            false,
            &UnstageGitChangesRequest {
                unified_patch: hunk1_patch.to_owned(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let app_unstaged = st_unstaged
            .files
            .iter()
            .find(|f| f.path == "app.rs")
            .unwrap();
        assert!(!app_unstaged.staged && app_unstaged.unstaged);

        stage_git_changes(
            &repo,
            false,
            &StageGitChangesRequest {
                unified_patch: hunk1_patch.to_owned(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        git_commit(
            &repo,
            false,
            &GitCommitRequest {
                message: "feat: apply hunk 1".to_owned(),
                signoff: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert!(matches!(
            discard_git_changes(
                &repo,
                false,
                &DiscardGitChangesRequest {
                    paths: vec!["scratch.txt".to_owned()],
                    confirm_destructive: false,
                    ..Default::default()
                },
            )
            .await,
            Err(RuntimeError::InvalidSpec(_))
        ));

        let after_discard = discard_git_changes(
            &repo,
            false,
            &DiscardGitChangesRequest {
                paths: vec!["app.rs".to_owned(), "scratch.txt".to_owned()],
                confirm_destructive: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(after_discard.files, Vec::new());
        assert!(!repo.join("scratch.txt").exists());
        assert_eq!(
            std::fs::read_to_string(repo.join("app.rs")).unwrap(),
            "l1-edited\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n"
        );
    }

    fn init_repo_with_bare_origin(root_dir: &Path) -> PathBuf {
        let origin_bare = root_dir.join("origin.git");
        let repo = root_dir.join("repo");
        std::fs::create_dir_all(&origin_bare).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        run_git_test(&origin_bare, &["init", "-q", "--bare", "-b", "main"]);
        run_git_test(&repo, &["init", "-q", "-b", "main"]);
        run_git_test(&repo, &["config", "user.name", "soramux-test"]);
        run_git_test(&repo, &["config", "user.email", "test@example.invalid"]);
        run_git_test(
            &repo,
            &["remote", "add", "origin", &origin_bare.to_string_lossy()],
        );
        std::fs::write(repo.join("app.rs"), "fn main() {}\n").unwrap();
        run_git_test(&repo, &["add", "app.rs"]);
        run_git_test(&repo, &["commit", "-q", "-m", "initial"]);
        run_git_test(&repo, &["push", "-q", "-u", "origin", "main"]);
        run_git_test(&repo, &["checkout", "-q", "-b", "feat/git-loop"]);
        repo
    }

    #[tokio::test]
    async fn commit_amend_guard_push_and_create_pull_request_work_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = init_repo_with_bare_origin(tmp.path());

        std::fs::write(repo.join("feat.rs"), "pub fn v1() {}\n").unwrap();
        git_commit(
            &repo,
            false,
            &GitCommitRequest {
                message: "feat: add v1".to_owned(),
                stage_all_if_nothing_staged: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let push_res = git_push(
            &repo,
            &GitPushRequest {
                set_upstream: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(push_res.upstream_ref, "origin/feat/git-loop");

        // Amending an already-pushed commit (`ahead == 0`) is rejected.
        assert!(matches!(
            git_commit(
                &repo,
                false,
                &GitCommitRequest {
                    message: "feat: illegal amend".to_owned(),
                    amend: true,
                    ..Default::default()
                },
            )
            .await,
            Err(RuntimeError::Precondition(_))
        ));

        // Local commit (`ahead == 1`) can be amended and pushed + PR created.
        std::fs::write(repo.join("feat.rs"), "pub fn v2() {}\n").unwrap();
        git_commit(
            &repo,
            false,
            &GitCommitRequest {
                message: "feat: v2 draft".to_owned(),
                stage_all_if_nothing_staged: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let amended = git_commit(
            &repo,
            false,
            &GitCommitRequest {
                message: "feat: v2 final".to_owned(),
                amend: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(amended.summary, "feat: v2 final");
    }

    #[tokio::test]
    async fn create_pull_request_pushes_first_and_refreshes_pr_status() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = init_repo_with_bare_origin(tmp.path());
        std::fs::write(repo.join("pr.rs"), "pub fn pr() {}\n").unwrap();
        git_commit(
            &repo,
            false,
            &GitCommitRequest {
                message: "feat: pr ready".to_owned(),
                stage_all_if_nothing_staged: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mock_gh = tmp.path().join("mock-gh");
            std::fs::write(
                &mock_gh,
                r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "create" ]; then
  echo 'https://github.com/keiko233/soramux/pull/77'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  printf '%s\n' '{"number":77,"title":"feat: git write loop","url":"https://github.com/keiko233/soramux/pull/77","state":"OPEN","statusCheckRollup":[]}'
  exit 0
fi
exit 1
"#,
            )
            .unwrap();
            let mut perms = std::fs::metadata(&mock_gh).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&mock_gh, perms).unwrap();

            let pr = create_pull_request_with_programs(
                &repo,
                &CreatePullRequestRequest {
                    title: "feat: git write loop".to_owned(),
                    body: "Implements ADR 0016".to_owned(),
                    base_branch: "main".to_owned(),
                    draft: true,
                    push_first: true,
                    ..Default::default()
                },
                &mock_gh.to_string_lossy(),
                "glab",
            )
            .await
            .unwrap();
            assert!(pr.has_pr);
            assert_eq!(pr.pr_number, 77);
            assert_eq!(pr.state, "OPEN");
        }
    }
}
