//! Read-only workspace helpers backing `WorkspaceService.ListDirectory` / `ReadFile` /
//! `GetGitDiff` / `GetPrStatus`, confined to the session `working_dir` like ACP `fs/*`.

use std::io::{ErrorKind, Read as _};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use soramux_core::proto::{
    BrowseHostDirectoryResponse, DirEntry, GetGitDiffResponse, GetPrStatusResponse, HostDirEntry,
    ReadFileResponse,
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
}
