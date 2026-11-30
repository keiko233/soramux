//! Worktree-confined file access backing ACP `fs/*` and the read-only workspace helpers
//! (docs/SPEC.md §6.5, docs/protocols/acp-integration.md §1.8).
//!
//! Every path is canonicalized (resolving symlinks) and must stay inside the session's
//! `working_dir`. Escapes — `..` traversal, absolute paths elsewhere, or symlinks pointing
//! outside — are rejected with [`RuntimeError::PathEscape`]; nothing is ever silently
//! redirected.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use soramux_core::worktree::is_confined_path;

use crate::RuntimeError;

/// Largest text file served through `fs/read_text_file` (guards daemon memory).
pub const MAX_TEXT_FILE_BYTES: u64 = 32 * 1024 * 1024;

/// Resolves `requested` against `working_dir` and verifies it stays inside it.
///
/// - Relative paths are joined onto `working_dir`; absolute paths are used as-is.
/// - Existing paths are canonicalized (symlinks resolved).
/// - Non-existent paths (e.g. a file about to be written) resolve their deepest existing
///   ancestor and append the remaining components, which must all be plain names
///   (no `..`, no dangling symlink).
///
/// This performs blocking filesystem calls; async callers should use
/// [`tokio::task::spawn_blocking`] (as [`read_text_file_confined`] does).
///
/// # Errors
/// [`RuntimeError::PathEscape`] if the path leaves `working_dir`, or [`RuntimeError::Io`] if
/// `working_dir` itself cannot be canonicalized.
pub fn resolve_confined_path(
    working_dir: &Path,
    requested: &Path,
) -> Result<PathBuf, RuntimeError> {
    let root = std::fs::canonicalize(working_dir).map_err(|e| {
        RuntimeError::io(
            format!("canonicalize working dir `{}`", working_dir.display()),
            e,
        )
    })?;
    let escape = || RuntimeError::PathEscape {
        root: root.clone(),
        requested: requested.to_path_buf(),
    };

    let candidate = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        root.join(requested)
    };

    let resolved = match std::fs::canonicalize(&candidate) {
        Ok(path) => path,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            resolve_missing(&candidate).ok_or_else(escape)?
        }
        Err(e) => {
            return Err(RuntimeError::io(
                format!("canonicalize `{}`", candidate.display()),
                e,
            ));
        }
    };

    if is_confined_path(&root, &resolved) {
        Ok(resolved)
    } else {
        Err(escape())
    }
}

/// Resolves a path whose tail does not exist yet. Returns `None` if the non-existent tail
/// contains anything but plain names, or if its first component is a dangling symlink
/// (whose eventual target could not be verified).
fn resolve_missing(candidate: &Path) -> Option<PathBuf> {
    let mut ancestor = candidate.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        let name = match ancestor.components().next_back()? {
            Component::Normal(name) => name.to_os_string(),
            Component::CurDir => {
                ancestor.pop();
                continue;
            }
            // `..`, a root or a prefix in the unresolvable tail: refuse to guess.
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        };
        if !ancestor.pop() {
            return None;
        }
        tail.push(name);
        match std::fs::canonicalize(&ancestor) {
            Ok(base) => {
                // The first missing component must not exist at all: an entry that exists
                // but failed to canonicalize is a dangling symlink.
                let first = tail.last()?;
                if std::fs::symlink_metadata(base.join(first)).is_ok() {
                    return None;
                }
                let mut out = base;
                for part in tail.iter().rev() {
                    out.push(part);
                }
                return Some(out);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
}

/// Reads a UTF-8 text file inside `working_dir`, optionally sliced to `limit` lines
/// starting at 1-based `line` (ACP `fs/read_text_file` semantics).
///
/// # Errors
/// [`RuntimeError::PathEscape`] on escapes, [`RuntimeError::NotFound`] if missing,
/// [`RuntimeError::InvalidSpec`] if the file is too large, or [`RuntimeError::Io`].
pub async fn read_text_file_confined(
    working_dir: &Path,
    path: &Path,
    line: Option<u32>,
    limit: Option<u32>,
) -> Result<String, RuntimeError> {
    let working_dir = working_dir.to_path_buf();
    let path = path.to_path_buf();
    let content = spawn_blocking(move || {
        let resolved = resolve_confined_path(&working_dir, &path)?;
        let meta = std::fs::metadata(&resolved).map_err(|e| match e.kind() {
            ErrorKind::NotFound => RuntimeError::NotFound(path.clone()),
            _ => RuntimeError::io(format!("stat `{}`", resolved.display()), e),
        })?;
        if meta.len() > MAX_TEXT_FILE_BYTES {
            return Err(RuntimeError::InvalidSpec(format!(
                "`{}` is {} bytes; the limit is {MAX_TEXT_FILE_BYTES}",
                path.display(),
                meta.len()
            )));
        }
        std::fs::read_to_string(&resolved)
            .map_err(|e| RuntimeError::io(format!("read `{}`", resolved.display()), e))
    })
    .await?;
    Ok(slice_lines(&content, line, limit))
}

/// Applies ACP `line` (1-based start) / `limit` (max lines) slicing, preserving line endings.
fn slice_lines(content: &str, line: Option<u32>, limit: Option<u32>) -> String {
    if line.is_none() && limit.is_none() {
        return content.to_owned();
    }
    let skip = line.map_or(0, |l| {
        usize::try_from(l.saturating_sub(1)).unwrap_or(usize::MAX)
    });
    let take = limit.map_or(usize::MAX, |l| usize::try_from(l).unwrap_or(usize::MAX));
    content
        .split_inclusive('\n')
        .skip(skip)
        .take(take)
        .collect()
}

/// Writes `content` to a file inside `working_dir`, creating missing parent directories
/// (which are themselves inside `working_dir` by construction).
///
/// # Errors
/// [`RuntimeError::PathEscape`] on escapes, or [`RuntimeError::Io`].
pub async fn write_text_file_confined(
    working_dir: &Path,
    path: &Path,
    content: String,
) -> Result<(), RuntimeError> {
    let working_dir = working_dir.to_path_buf();
    let path = path.to_path_buf();
    spawn_blocking(move || {
        let resolved = resolve_confined_path(&working_dir, &path)?;
        if let Some(parent) = resolved.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| RuntimeError::io(format!("create `{}`", parent.display()), e))?;
            // Re-check after creating directories to close the gap between resolve and write.
            let canonical_parent = std::fs::canonicalize(parent)
                .map_err(|e| RuntimeError::io(format!("canonicalize `{}`", parent.display()), e))?;
            let root = std::fs::canonicalize(&working_dir).map_err(|e| {
                RuntimeError::io(format!("canonicalize `{}`", working_dir.display()), e)
            })?;
            if !is_confined_path(&root, &canonical_parent) {
                return Err(RuntimeError::PathEscape {
                    root,
                    requested: path.clone(),
                });
            }
        }
        std::fs::write(&resolved, content)
            .map_err(|e| RuntimeError::io(format!("write `{}`", resolved.display()), e))
    })
    .await
}

/// Runs blocking filesystem work off the async executor.
pub(crate) async fn spawn_blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, RuntimeError> + Send + 'static,
) -> Result<T, RuntimeError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| RuntimeError::io("blocking task", std::io::Error::other(e)))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("repo/.worktree/feat");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(wt.join("src/lib.rs"), "a\nb\nc\nd\n").unwrap();
        std::fs::write(tmp.path().join("secret.txt"), "top secret").unwrap();
        (tmp, wt)
    }

    #[tokio::test]
    async fn reads_and_writes_inside_worktree() {
        let (_tmp, wt) = setup();
        let all = read_text_file_confined(&wt, Path::new("src/lib.rs"), None, None)
            .await
            .unwrap();
        assert_eq!(all, "a\nb\nc\nd\n");
        let sliced = read_text_file_confined(&wt, &wt.join("src/lib.rs"), Some(2), Some(2))
            .await
            .unwrap();
        assert_eq!(sliced, "b\nc\n");

        write_text_file_confined(&wt, Path::new("new/dir/file.txt"), "hi".to_owned())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(wt.join("new/dir/file.txt")).unwrap(),
            "hi"
        );
    }

    #[tokio::test]
    async fn rejects_parent_dir_escape() {
        let (tmp, wt) = setup();
        let err = read_text_file_confined(&wt, Path::new("../../../secret.txt"), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::PathEscape { .. }), "{err}");

        let err = write_text_file_confined(&wt, Path::new("../escaped.txt"), "x".to_owned())
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::PathEscape { .. }), "{err}");
        assert!(!wt.parent().unwrap().join("escaped.txt").exists());

        // Missing tail containing `..` is refused even if it would land inside.
        let err = resolve_confined_path(&wt, Path::new("nope/../../x")).unwrap_err();
        assert!(matches!(err, RuntimeError::PathEscape { .. }), "{err}");

        let abs = tmp.path().join("secret.txt");
        let err = resolve_confined_path(&wt, &abs).unwrap_err();
        assert!(matches!(err, RuntimeError::PathEscape { .. }), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlink_escape() {
        let (tmp, wt) = setup();
        std::os::unix::fs::symlink(tmp.path().join("secret.txt"), wt.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(tmp.path(), wt.join("outside")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("missing.txt"), wt.join("dangling")).unwrap();

        let err = read_text_file_confined(&wt, Path::new("link.txt"), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::PathEscape { .. }), "{err}");

        let err = write_text_file_confined(&wt, Path::new("outside/pwned.txt"), "x".to_owned())
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::PathEscape { .. }), "{err}");
        assert!(!tmp.path().join("pwned.txt").exists());

        let err = write_text_file_confined(&wt, Path::new("dangling"), "x".to_owned())
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::PathEscape { .. }), "{err}");
        assert!(!tmp.path().join("missing.txt").exists());

        // Symlinks that stay inside the worktree are fine.
        std::os::unix::fs::symlink(wt.join("src/lib.rs"), wt.join("inner")).unwrap();
        let ok = read_text_file_confined(&wt, Path::new("inner"), Some(4), None)
            .await
            .unwrap();
        assert_eq!(ok, "d\n");
    }
}
