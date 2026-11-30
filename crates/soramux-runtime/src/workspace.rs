//! Read-only workspace helpers backing `WorkspaceService.ListDirectory` / `ReadFile` /
//! `GetGitDiff`, confined to the session `working_dir` like ACP `fs/*`.

use std::io::Read as _;
use std::path::Path;

use soramux_core::proto::{DirEntry, GetGitDiffResponse, ReadFileResponse};

use crate::RuntimeError;
use crate::fs_sandbox::{resolve_confined_path, spawn_blocking};
use crate::git::git;

/// Default and maximum byte budget for [`read_file_bounded`].
pub const MAX_READ_FILE_BYTES: u32 = 4 * 1024 * 1024;

/// Bytes inspected for NUL when classifying a file as binary.
const BINARY_SNIFF_BYTES: usize = 8000;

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
            std::io::ErrorKind::NotFound => RuntimeError::NotFound(path.clone()),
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
