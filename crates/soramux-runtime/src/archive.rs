//! Safe archive extraction for Tier 3 ACP adapter installations
//! (docs/architecture/acp-provider-resolution-and-terminal-mode.md §4.2, ADR 0010).
//!
//! Supports `.tar.gz` / `.tgz`, `.zip`, and raw executable binaries only (rejecting `.tar.bz2`,
//! `.tar.xz`, `.7z`, etc.). Extracts into a sibling staging directory with strict Zip-Slip (`..`,
//! absolute paths, drive prefixes, backslashes), symlink-escape, and size/entry-count guards,
//! then atomically renames the staging directory into the final target directory.
//!
//! Performs zero network I/O; HTTPS download and SHA-256 verification live in `soramux-daemon`.

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use tar::{Archive, EntryType};
use zip::ZipArchive;

use crate::RuntimeError;

/// Default maximum total uncompressed bytes extracted from one archive (1 GiB).
pub const DEFAULT_MAX_EXTRACTED_BYTES: u64 = 1024 * 1024 * 1024;

/// Default maximum number of entries permitted in one archive.
pub const DEFAULT_MAX_ENTRIES: usize = 10_000;

/// Supported Tier 3 adapter binary distribution archive formats (ADR 0010 §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    /// Gzip-compressed tar archive (`.tar.gz` or `.tgz`).
    TarGz,
    /// ZIP archive (`.zip`).
    Zip,
    /// Unarchived raw executable binary.
    Raw,
}

impl ArchiveFormat {
    /// Infers the [`ArchiveFormat`] from a filename or URL path, rejecting unsupported archive
    /// extensions such as `.tar.bz2`, `.tar.xz`, `.tar.zst`, `.7z`, or `.rar`.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Archive`] if `name` uses an unsupported archive extension or is
    /// empty.
    pub fn from_name(name: &str) -> Result<Self, RuntimeError> {
        const UNSUPPORTED_EXTS: &[&str] = &[
            ".tar.bz2", ".tbz2", ".tbz", ".tar.xz", ".txz", ".tar.zst", ".tzst", ".tar", ".bz2",
            ".xz", ".zst", ".7z", ".rar", ".gz",
        ];

        let stripped = name.split(['?', '#']).next().unwrap_or_default().trim();
        if stripped.is_empty() {
            return Err(RuntimeError::Archive("empty archive name".to_owned()));
        }
        let lower = stripped.to_ascii_lowercase();
        let path = Path::new(stripped);
        if lower.ends_with(".tar.gz")
            || path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("tgz"))
        {
            return Ok(Self::TarGz);
        }
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
        {
            return Ok(Self::Zip);
        }
        if UNSUPPORTED_EXTS.iter().any(|ext| lower.ends_with(ext)) {
            return Err(RuntimeError::Archive(format!(
                "unsupported archive format `{name}`; only .tar.gz, .tgz, .zip, and raw binaries are supported"
            )));
        }
        Ok(Self::Raw)
    }
}

/// Resource bounds and options for [`extract_archive_atomically`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractOptions {
    /// Maximum total extracted bytes across all entries (decompression bomb guard).
    pub max_extracted_bytes: u64,
    /// Maximum total archive entries processed.
    pub max_entries: usize,
    /// Target filename inside `final_dir` when extracting [`ArchiveFormat::Raw`].
    /// Defaults to `archive_path.file_name()` when `None`.
    pub raw_filename: Option<String>,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            max_extracted_bytes: DEFAULT_MAX_EXTRACTED_BYTES,
            max_entries: DEFAULT_MAX_ENTRIES,
            raw_filename: None,
        }
    }
}

/// Extracts `archive_path` into a sibling staging directory and atomically renames it into
/// `final_dir` (ADR 0010 §4.2).
///
/// On any validation or I/O error, the staging directory is removed and `final_dir` is left
/// untouched.
///
/// # Errors
/// Returns [`RuntimeError::Archive`] for Zip-Slip, symlink escapes, unsupported entry types,
/// corrupt archives, or exceeded caps, and [`RuntimeError::Io`] for filesystem failures.
pub fn extract_archive_atomically(
    archive_path: &Path,
    format: ArchiveFormat,
    final_dir: &Path,
    options: &ExtractOptions,
) -> Result<(), RuntimeError> {
    let parent = final_dir.parent().ok_or_else(|| {
        RuntimeError::Archive(format!(
            "target directory `{}` has no parent directory",
            final_dir.display()
        ))
    })?;
    fs::create_dir_all(parent)
        .map_err(|e| RuntimeError::io(format!("create parent `{}`", parent.display()), e))?;

    let staging_dir = parent.join(format!(".staging-{}", uuid::Uuid::now_v7().hyphenated()));
    fs::create_dir(&staging_dir).map_err(|e| {
        RuntimeError::io(format!("create staging dir `{}`", staging_dir.display()), e)
    })?;
    let mut guard = StagingGuard::new(staging_dir.clone());

    match format {
        ArchiveFormat::TarGz => extract_tar_gz(archive_path, &staging_dir, options)?,
        ArchiveFormat::Zip => extract_zip(archive_path, &staging_dir, options)?,
        ArchiveFormat::Raw => extract_raw(archive_path, &staging_dir, options)?,
    }

    verify_no_escaping_symlinks(&staging_dir)?;
    atomic_replace_dir(&staging_dir, final_dir)?;
    guard.disarm();
    Ok(())
}

/// RAII cleanup guard ensuring temporary staging directories are removed on error or unwind.
struct StagingGuard {
    path: PathBuf,
    active: bool,
}

impl StagingGuard {
    const fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn atomic_replace_dir(staging_dir: &Path, final_dir: &Path) -> Result<(), RuntimeError> {
    if !final_dir.exists() {
        return fs::rename(staging_dir, final_dir).map_err(|e| {
            RuntimeError::io(
                format!(
                    "rename staging `{}` to `{}`",
                    staging_dir.display(),
                    final_dir.display()
                ),
                e,
            )
        });
    }

    let parent = final_dir.parent().ok_or_else(|| {
        RuntimeError::Archive(format!(
            "target directory `{}` has no parent directory",
            final_dir.display()
        ))
    })?;
    let backup = parent.join(format!(".old-{}", uuid::Uuid::now_v7().hyphenated()));
    fs::rename(final_dir, &backup).map_err(|e| {
        RuntimeError::io(
            format!(
                "move existing `{}` aside to `{}`",
                final_dir.display(),
                backup.display()
            ),
            e,
        )
    })?;
    if let Err(err) = fs::rename(staging_dir, final_dir) {
        // Restore previous install if promoting the new staging directory failed.
        let _ = fs::rename(&backup, final_dir);
        return Err(RuntimeError::io(
            format!(
                "rename staging `{}` to `{}`",
                staging_dir.display(),
                final_dir.display()
            ),
            err,
        ));
    }
    let _ = fs::remove_dir_all(&backup);
    Ok(())
}

fn extract_raw(
    archive_path: &Path,
    staging_dir: &Path,
    options: &ExtractOptions,
) -> Result<(), RuntimeError> {
    let raw_name = match options.raw_filename.as_deref() {
        Some(name) => name.to_owned(),
        None => archive_path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
            .ok_or_else(|| {
                RuntimeError::Archive("raw binary path has no valid UTF-8 filename".to_owned())
            })?,
    };
    let clean_name = validate_single_filename(&raw_name)?;
    let dest = staging_dir.join(clean_name);
    let mut src = File::open(archive_path)
        .map_err(|e| RuntimeError::io(format!("open `{}`", archive_path.display()), e))?;
    let mut total_bytes = 0u64;
    copy_bounded(
        &mut src,
        &dest,
        options.max_extracted_bytes,
        &mut total_bytes,
    )?;
    set_file_mode(&dest, 0o755)?;
    Ok(())
}

fn extract_tar_gz(
    archive_path: &Path,
    staging_dir: &Path,
    options: &ExtractOptions,
) -> Result<(), RuntimeError> {
    let file = File::open(archive_path)
        .map_err(|e| RuntimeError::io(format!("open `{}`", archive_path.display()), e))?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);

    let entries = archive
        .entries()
        .map_err(|e| RuntimeError::Archive(format!("reading tar.gz entries: {e}")))?;

    let mut count = 0usize;
    let mut total_bytes = 0u64;
    for entry_res in entries {
        count += 1;
        if count > options.max_entries {
            return Err(RuntimeError::Archive(format!(
                "archive exceeds maximum entry limit ({})",
                options.max_entries
            )));
        }

        let mut entry =
            entry_res.map_err(|e| RuntimeError::Archive(format!("corrupt tar.gz entry: {e}")))?;
        extract_tar_entry(&mut entry, staging_dir, options, &mut total_bytes)?;
    }

    Ok(())
}

fn extract_tar_entry<R: io::Read>(
    entry: &mut tar::Entry<'_, R>,
    staging_dir: &Path,
    options: &ExtractOptions,
    total_bytes: &mut u64,
) -> Result<(), RuntimeError> {
    let raw_path = entry
        .path()
        .map_err(|e| RuntimeError::Archive(format!("invalid tar entry path: {e}")))?
        .into_owned();
    let entry_type = entry.header().entry_type();
    let mode = entry.header().mode().unwrap_or(0o644);

    let Some(rel_path) = sanitize_entry_path(&raw_path)? else {
        return Ok(());
    };

    match entry_type {
        EntryType::Directory => {
            ensure_no_symlink_ancestors(staging_dir, &rel_path)?;
            let dest = staging_dir.join(&rel_path);
            fs::create_dir_all(&dest)
                .map_err(|e| RuntimeError::io(format!("create dir `{}`", dest.display()), e))?;
        }
        EntryType::Regular | EntryType::Continuous => {
            ensure_parent_dirs_safe(staging_dir, &rel_path)?;
            let dest = staging_dir.join(&rel_path);
            ensure_dest_not_symlink(&dest)?;
            copy_bounded(entry, &dest, options.max_extracted_bytes, total_bytes)?;
            set_file_mode(&dest, sanitize_file_mode(mode))?;
        }
        EntryType::Symlink => {
            let link_target = entry
                .link_name()
                .map_err(|e| RuntimeError::Archive(format!("invalid symlink target: {e}")))?
                .ok_or_else(|| {
                    RuntimeError::Archive(format!(
                        "symlink `{}` missing link target",
                        rel_path.display()
                    ))
                })?
                .into_owned();
            validate_symlink_within_root(&rel_path, &link_target)?;
            ensure_parent_dirs_safe(staging_dir, &rel_path)?;
            let dest = staging_dir.join(&rel_path);
            create_symlink(&link_target, &dest)?;
        }
        EntryType::Link => {
            let link_target = entry
                .link_name()
                .map_err(|e| RuntimeError::Archive(format!("invalid hardlink target: {e}")))?
                .ok_or_else(|| {
                    RuntimeError::Archive(format!(
                        "hardlink `{}` missing target",
                        rel_path.display()
                    ))
                })?
                .into_owned();
            let Some(clean_target) = sanitize_entry_path(&link_target)? else {
                return Err(RuntimeError::Archive(format!(
                    "hardlink `{}` has empty target",
                    rel_path.display()
                )));
            };
            ensure_no_symlink_ancestors(staging_dir, &clean_target)?;
            ensure_parent_dirs_safe(staging_dir, &rel_path)?;
            let src = staging_dir.join(&clean_target);
            let dest = staging_dir.join(&rel_path);
            ensure_dest_not_symlink(&src)?;
            ensure_dest_not_symlink(&dest)?;
            fs::hard_link(&src, &dest).map_err(|e| {
                RuntimeError::io(
                    format!("hardlink `{}` -> `{}`", dest.display(), src.display()),
                    e,
                )
            })?;
        }
        EntryType::XGlobalHeader
        | EntryType::XHeader
        | EntryType::GNULongName
        | EntryType::GNULongLink => {}
        other => {
            return Err(RuntimeError::Archive(format!(
                "unsupported tar entry type `{other:?}` for `{}`",
                rel_path.display()
            )));
        }
    }

    Ok(())
}

fn extract_zip(
    archive_path: &Path,
    staging_dir: &Path,
    options: &ExtractOptions,
) -> Result<(), RuntimeError> {
    let file = File::open(archive_path)
        .map_err(|e| RuntimeError::io(format!("open `{}`", archive_path.display()), e))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| RuntimeError::Archive(format!("invalid zip archive: {e}")))?;

    if archive.len() > options.max_entries {
        return Err(RuntimeError::Archive(format!(
            "archive exceeds maximum entry limit ({})",
            options.max_entries
        )));
    }

    let mut total_bytes = 0u64;
    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| RuntimeError::Archive(format!("reading zip entry #{idx}: {e}")))?;
        let raw_name = entry
            .name()
            .map_err(|e| RuntimeError::Archive(format!("invalid zip entry name #{idx}: {e}")))?
            .into_owned();
        let Some(rel_path) = sanitize_zip_entry_name(&raw_name, entry.enclosed_name())? else {
            continue;
        };

        let is_symlink = entry.is_symlink()
            || entry
                .unix_mode()
                .is_some_and(|mode| (mode & 0o170_000) == 0o120_000);

        if is_symlink {
            let mut target_buf = String::new();
            entry
                .by_ref()
                .take(4096)
                .read_to_string(&mut target_buf)
                .map_err(|e| RuntimeError::Archive(format!("reading zip symlink target: {e}")))?;
            let link_target = PathBuf::from(target_buf);
            validate_symlink_within_root(&rel_path, &link_target)?;
            ensure_parent_dirs_safe(staging_dir, &rel_path)?;
            let dest = staging_dir.join(&rel_path);
            create_symlink(&link_target, &dest)?;
        } else if entry.is_dir() {
            ensure_no_symlink_ancestors(staging_dir, &rel_path)?;
            let dest = staging_dir.join(&rel_path);
            fs::create_dir_all(&dest)
                .map_err(|e| RuntimeError::io(format!("create dir `{}`", dest.display()), e))?;
        } else {
            ensure_parent_dirs_safe(staging_dir, &rel_path)?;
            let dest = staging_dir.join(&rel_path);
            ensure_dest_not_symlink(&dest)?;
            copy_bounded(
                &mut entry,
                &dest,
                options.max_extracted_bytes,
                &mut total_bytes,
            )?;
            let mode = entry.unix_mode().map_or(0o644, sanitize_file_mode);
            set_file_mode(&dest, mode)?;
        }
    }

    Ok(())
}

/// Validates a zip entry name against Zip-Slip before touching the filesystem.
fn sanitize_zip_entry_name(
    raw_name: &str,
    enclosed: Option<PathBuf>,
) -> Result<Option<PathBuf>, RuntimeError> {
    if raw_name.contains('\0') {
        return Err(RuntimeError::Archive(
            "zip entry contains NUL byte".to_owned(),
        ));
    }
    if raw_name.starts_with('/') || raw_name.starts_with('\\') {
        return Err(RuntimeError::Archive(format!(
            "Zip-Slip rejected: absolute zip path `{raw_name}`"
        )));
    }
    if has_windows_drive_prefix(raw_name) {
        return Err(RuntimeError::Archive(format!(
            "Zip-Slip rejected: drive-prefixed zip path `{raw_name}`"
        )));
    }
    for segment in raw_name.split(['/', '\\']) {
        if segment == ".." {
            return Err(RuntimeError::Archive(format!(
                "Zip-Slip rejected: parent traversal in `{raw_name}`"
            )));
        }
    }
    let Some(enclosed_path) = enclosed else {
        return Err(RuntimeError::Archive(format!(
            "Zip-Slip rejected: unsafe zip path `{raw_name}`"
        )));
    };
    sanitize_entry_path(&enclosed_path)
}

/// Validates and normalizes a relative archive path, rejecting absolute paths, `..`, backslashes,
/// NUL bytes, and Windows drive prefixes (Zip-Slip guard).
fn sanitize_entry_path(raw: &Path) -> Result<Option<PathBuf>, RuntimeError> {
    let raw_str = raw.to_string_lossy();
    if raw_str.contains('\0') {
        return Err(RuntimeError::Archive(
            "archive entry contains NUL byte".to_owned(),
        ));
    }
    if raw.is_absolute()
        || raw_str.starts_with('/')
        || raw_str.starts_with('\\')
        || has_windows_drive_prefix(&raw_str)
    {
        return Err(RuntimeError::Archive(format!(
            "Zip-Slip rejected: absolute entry path `{raw_str}`"
        )));
    }
    if raw_str.contains('\\') {
        return Err(RuntimeError::Archive(format!(
            "Zip-Slip rejected: backslash in entry path `{raw_str}`"
        )));
    }

    let mut clean = PathBuf::new();
    for component in raw.components() {
        match component {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s == ".." || s.contains('/') || s.contains('\\') {
                    return Err(RuntimeError::Archive(format!(
                        "Zip-Slip rejected: unsafe segment `{s}` in `{raw_str}`"
                    )));
                }
                clean.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(RuntimeError::Archive(format!(
                    "Zip-Slip rejected: parent traversal in `{raw_str}`"
                )));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(RuntimeError::Archive(format!(
                    "Zip-Slip rejected: absolute entry path `{raw_str}`"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Ok(None);
    }
    Ok(Some(clean))
}

fn validate_single_filename(name: &str) -> Result<PathBuf, RuntimeError> {
    let Some(clean) = sanitize_entry_path(Path::new(name))? else {
        return Err(RuntimeError::Archive(
            "empty raw binary filename".to_owned(),
        ));
    };
    if clean.components().count() != 1 {
        return Err(RuntimeError::Archive(format!(
            "raw binary filename must be a single path segment: `{name}`"
        )));
    }
    Ok(clean)
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Lexically checks that a symlink at `rel_link_path` pointing to `target` cannot escape the
/// extraction root (rejecting absolute targets, drive prefixes, backslashes, and `..` climbing
/// above root).
fn validate_symlink_within_root(rel_link_path: &Path, target: &Path) -> Result<(), RuntimeError> {
    let target_str = target.to_string_lossy();
    if target_str.is_empty()
        || target_str.contains('\0')
        || target.is_absolute()
        || target_str.starts_with('/')
        || target_str.starts_with('\\')
        || has_windows_drive_prefix(&target_str)
        || target_str.contains('\\')
    {
        return Err(RuntimeError::Archive(format!(
            "symlink escape rejected: `{}` -> `{target_str}`",
            rel_link_path.display()
        )));
    }

    let mut depth: usize = rel_link_path
        .parent()
        .map_or(0, |parent| parent.components().count());
    for component in target.components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => {
                if depth == 0 {
                    return Err(RuntimeError::Archive(format!(
                        "symlink escape rejected: `{}` -> `{target_str}` escapes extraction root",
                        rel_link_path.display()
                    )));
                }
                depth -= 1;
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(RuntimeError::Archive(format!(
                    "symlink escape rejected: `{}` -> `{target_str}`",
                    rel_link_path.display()
                )));
            }
        }
    }
    Ok(())
}

/// Ensures no existing prefix of `rel_path` under `staging_dir` is a symlink, blocking two-entry
/// symlink write-through attacks (`sub -> ../outside`, then `sub/file`).
fn ensure_no_symlink_ancestors(staging_dir: &Path, rel_path: &Path) -> Result<(), RuntimeError> {
    let mut cur = staging_dir.to_path_buf();
    for component in rel_path.components() {
        if let Component::Normal(seg) = component {
            cur.push(seg);
            match fs::symlink_metadata(&cur) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(RuntimeError::Archive(format!(
                        "refusing to traverse symlink `{}` during extraction",
                        rel_path.display()
                    )));
                }
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => break,
                Err(err) => {
                    return Err(RuntimeError::io(format!("lstat `{}`", cur.display()), err));
                }
            }
        }
    }
    Ok(())
}

fn ensure_parent_dirs_safe(staging_dir: &Path, rel_path: &Path) -> Result<(), RuntimeError> {
    ensure_no_symlink_ancestors(staging_dir, rel_path)?;
    if let Some(parent) = rel_path.parent()
        && !parent.as_os_str().is_empty()
    {
        let dir = staging_dir.join(parent);
        fs::create_dir_all(&dir)
            .map_err(|e| RuntimeError::io(format!("create dir `{}`", dir.display()), e))?;
    }
    Ok(())
}

fn ensure_dest_not_symlink(dest: &Path) -> Result<(), RuntimeError> {
    match fs::symlink_metadata(dest) {
        Ok(meta) if meta.file_type().is_symlink() => Err(RuntimeError::Archive(format!(
            "refusing to overwrite symlink `{}` during extraction",
            dest.display()
        ))),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(RuntimeError::io(format!("lstat `{}`", dest.display()), err)),
    }
}

/// Post-extraction verification walking every symlink inside `staging_dir` and confirming its
/// resolved target (including chained symlinks) remains strictly inside `staging_dir`.
fn verify_no_escaping_symlinks(staging_dir: &Path) -> Result<(), RuntimeError> {
    let canon_root = fs::canonicalize(staging_dir)
        .map_err(|e| RuntimeError::io(format!("canonicalize `{}`", staging_dir.display()), e))?;
    let mut stack = vec![staging_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir)
            .map_err(|e| RuntimeError::io(format!("read_dir `{}`", dir.display()), e))?;
        for entry_res in entries {
            let entry = entry_res.map_err(|e| {
                RuntimeError::io(format!("read_dir entry in `{}`", dir.display()), e)
            })?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)
                .map_err(|e| RuntimeError::io(format!("lstat `{}`", path.display()), e))?;
            if meta.file_type().is_symlink() {
                verify_symlink_chain_confined(&canon_root, &path)?;
            } else if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}

fn verify_symlink_chain_confined(
    canon_root: &Path,
    symlink_path: &Path,
) -> Result<(), RuntimeError> {
    const MAX_HOPS: usize = 16;
    let mut current = symlink_path.to_path_buf();
    for _ in 0..MAX_HOPS {
        let target = fs::read_link(&current)
            .map_err(|e| RuntimeError::io(format!("read_link `{}`", current.display()), e))?;
        let rel_current = current
            .strip_prefix(canon_root)
            .map(Path::to_path_buf)
            .or_else(|_| {
                let canon_parent = fs::canonicalize(current.parent().unwrap_or(canon_root))
                    .unwrap_or_else(|_| canon_root.to_path_buf());
                canon_parent
                    .strip_prefix(canon_root)
                    .map(|p| p.join(current.file_name().unwrap_or_default()))
                    .map_err(|_| ())
            })
            .map_err(|()| {
                RuntimeError::Archive(format!(
                    "symlink `{}` escaped extraction root",
                    symlink_path.display()
                ))
            })?;
        validate_symlink_within_root(&rel_current, &target)?;

        let parent_dir = current.parent().unwrap_or(canon_root);
        let next = normalize_joined_inside(canon_root, parent_dir, &target).ok_or_else(|| {
            RuntimeError::Archive(format!(
                "symlink chain from `{}` escapes extraction root",
                symlink_path.display()
            ))
        })?;
        match fs::symlink_metadata(&next) {
            Ok(meta) if meta.file_type().is_symlink() => current = next,
            Ok(_) => {
                let canon_target = fs::canonicalize(&next).map_err(|e| {
                    RuntimeError::io(format!("canonicalize `{}`", next.display()), e)
                })?;
                if !canon_target.starts_with(canon_root) {
                    return Err(RuntimeError::Archive(format!(
                        "symlink `{}` resolves outside extraction root",
                        symlink_path.display()
                    )));
                }
                return Ok(());
            }
            // Dangling relative symlink already validated lexically to stay within root.
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                return Err(RuntimeError::io(
                    format!("lstat symlink target `{}`", next.display()),
                    err,
                ));
            }
        }
    }
    Err(RuntimeError::Archive(format!(
        "symlink loop detected at `{}`",
        symlink_path.display()
    )))
}

fn normalize_joined_inside(canon_root: &Path, base: &Path, rel: &Path) -> Option<PathBuf> {
    let canon_base = fs::canonicalize(base).ok()?;
    let rel_base = canon_base.strip_prefix(canon_root).ok()?;
    let mut parts: Vec<std::ffi::OsString> = rel_base
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_os_string()),
            _ => None,
        })
        .collect();
    for component in rel.components() {
        match component {
            Component::Normal(s) => parts.push(s.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let mut out = canon_root.to_path_buf();
    for part in parts {
        out.push(part);
    }
    Some(out)
}

fn copy_bounded(
    reader: &mut impl io::Read,
    dest: &Path,
    max_total_bytes: u64,
    total_bytes: &mut u64,
) -> Result<(), RuntimeError> {
    let remaining = max_total_bytes.saturating_sub(*total_bytes);
    let mut out = File::create(dest)
        .map_err(|e| RuntimeError::io(format!("create `{}`", dest.display()), e))?;
    // Read up to `remaining + 1` bytes so exceeding the cap by even 1 byte is detected cleanly.
    let limit = remaining.saturating_add(1);
    let copied = io::copy(&mut reader.take(limit), &mut out)
        .map_err(|e| RuntimeError::io(format!("write `{}`", dest.display()), e))?;
    if copied > remaining {
        return Err(RuntimeError::Archive(format!(
            "extracted content exceeds maximum size limit ({max_total_bytes} bytes)"
        )));
    }
    *total_bytes = total_bytes.saturating_add(copied);
    Ok(())
}

fn sanitize_file_mode(raw_mode: u32) -> u32 {
    if raw_mode & 0o111 != 0 { 0o755 } else { 0o644 }
}

#[cfg(unix)]
fn set_file_mode(path: &Path, mode: u32) -> Result<(), RuntimeError> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|e| RuntimeError::io(format!("chmod `{}`", path.display()), e))
}

#[cfg(not(unix))]
#[allow(
    clippy::unnecessary_wraps,
    reason = "keeps the same fallible signature as the Unix implementation"
)]
fn set_file_mode(_path: &Path, _mode: u32) -> Result<(), RuntimeError> {
    Ok(())
}

#[cfg(unix)]
fn create_symlink(target: &Path, dest: &Path) -> Result<(), RuntimeError> {
    std::os::unix::fs::symlink(target, dest).map_err(|e| {
        RuntimeError::io(
            format!("symlink `{}` -> `{}`", dest.display(), target.display()),
            e,
        )
    })
}

#[cfg(not(unix))]
fn create_symlink(target: &Path, dest: &Path) -> Result<(), RuntimeError> {
    Err(RuntimeError::Archive(format!(
        "symlinks in archives are unsupported on this platform (`{}` -> `{}`)",
        dest.display(),
        target.display()
    )))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn write_tar_gz(path: &Path, build: impl FnOnce(&mut tar::Builder<GzEncoder<File>>)) {
        let file = File::create(path).unwrap();
        let enc = GzEncoder::new(file, Compression::default());
        let mut builder = tar::Builder::new(enc);
        build(&mut builder);
        let enc = builder.into_inner().unwrap();
        enc.finish().unwrap();
    }

    fn append_tar_file(
        builder: &mut tar::Builder<GzEncoder<File>>,
        name: &str,
        data: &[u8],
        mode: u32,
    ) {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(mode);
        header.set_cksum();
        builder.append_data(&mut header, name, data).unwrap();
    }

    /// Appends a raw tar entry bypassing `tar::Builder::append_data`'s path sanitizer so tests
    /// can craft malicious `..` / absolute Zip-Slip paths.
    fn append_raw_tar_entry(
        builder: &mut tar::Builder<GzEncoder<File>>,
        raw_name: &str,
        entry_type: EntryType,
        link_name: Option<&str>,
        data: &[u8],
    ) {
        let mut header = tar::Header::new_gnu();
        let name_bytes = raw_name.as_bytes();
        let header_bytes = header.as_old_mut();
        header_bytes.name[..name_bytes.len()].copy_from_slice(name_bytes);
        if let Some(link) = link_name {
            let link_bytes = link.as_bytes();
            header_bytes.linkname[..link_bytes.len()].copy_from_slice(link_bytes);
        }
        header.set_entry_type(entry_type);
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder.append(&header, data).unwrap();
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8], u32)]) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for &(name, data, mode) in entries {
            let opts = SimpleFileOptions::default().unix_permissions(mode);
            writer.start_file(name, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }

    fn assert_no_staging_dirs(parent: &Path) {
        let leftovers: Vec<_> = fs::read_dir(parent)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".staging-") || name.starts_with(".old-"))
            .collect();
        assert_eq!(leftovers, Vec::<String>::new());
    }

    #[test]
    fn archive_format_detection_allows_supported_and_rejects_unsupported() {
        assert_eq!(
            ArchiveFormat::from_name("goose-linux-x86_64.tar.gz").unwrap(),
            ArchiveFormat::TarGz
        );
        assert_eq!(
            ArchiveFormat::from_name("https://example.com/agent.TGZ?sig=1").unwrap(),
            ArchiveFormat::TarGz
        );
        assert_eq!(
            ArchiveFormat::from_name("agent-win64.zip").unwrap(),
            ArchiveFormat::Zip
        );
        assert_eq!(
            ArchiveFormat::from_name("goose-linux-x86_64").unwrap(),
            ArchiveFormat::Raw
        );
        assert_eq!(
            ArchiveFormat::from_name("goose.exe").unwrap(),
            ArchiveFormat::Raw
        );
        for bad in [
            "",
            "agent.tar.bz2",
            "agent.tbz2",
            "agent.tar.xz",
            "agent.tar.zst",
            "agent.7z",
            "agent.rar",
            "agent.gz",
        ] {
            assert!(
                matches!(ArchiveFormat::from_name(bad), Err(RuntimeError::Archive(_))),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn extracts_valid_tar_gz_zip_and_raw_atomically() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let tools_dir = tmp.path().join("tools");

        // 1. Valid .tar.gz with executable binary and safe internal relative symlink.
        let tgz = tmp.path().join("adapter.tar.gz");
        write_tar_gz(&tgz, |b| {
            append_tar_file(b, "bin/adapter", b"#!/bin/sh\necho ok\n", 0o755);
            append_raw_tar_entry(
                b,
                "adapter-link",
                EntryType::Symlink,
                Some("bin/adapter"),
                b"",
            );
        });
        let tar_dest = tools_dir.join("goose/1.0.0/linux-x86_64");
        extract_archive_atomically(
            &tgz,
            ArchiveFormat::TarGz,
            &tar_dest,
            &ExtractOptions::default(),
        )
        .unwrap();
        let bin = tar_dest.join("bin/adapter");
        assert_eq!(fs::read(&bin).unwrap(), b"#!/bin/sh\necho ok\n");
        assert_ne!(fs::metadata(&bin).unwrap().permissions().mode() & 0o111, 0);
        assert_eq!(
            fs::read(tar_dest.join("adapter-link")).unwrap(),
            b"#!/bin/sh\necho ok\n"
        );
        assert_no_staging_dirs(tar_dest.parent().unwrap());

        // 2. Valid .zip extraction.
        let zip_path = tmp.path().join("adapter.zip");
        write_zip(&zip_path, &[("bin/agent", b"zip-bin", 0o755)]);
        let zip_dest = tools_dir.join("zipagent/2.0.0/linux-x86_64");
        extract_archive_atomically(
            &zip_path,
            ArchiveFormat::Zip,
            &zip_dest,
            &ExtractOptions::default(),
        )
        .unwrap();
        assert_eq!(fs::read(zip_dest.join("bin/agent")).unwrap(), b"zip-bin");
        assert_ne!(
            fs::metadata(zip_dest.join("bin/agent"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0
        );
        assert_no_staging_dirs(zip_dest.parent().unwrap());

        // 3. Valid raw binary extraction + atomic replacement of existing final_dir.
        let raw_path = tmp.path().join("raw-agent");
        fs::write(&raw_path, b"raw-v1").unwrap();
        let raw_dest = tools_dir.join("rawagent/1.0.0/linux-x86_64");
        extract_archive_atomically(
            &raw_path,
            ArchiveFormat::Raw,
            &raw_dest,
            &ExtractOptions::default(),
        )
        .unwrap();
        assert_eq!(fs::read(raw_dest.join("raw-agent")).unwrap(), b"raw-v1");
        assert_ne!(
            fs::metadata(raw_dest.join("raw-agent"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0
        );
        fs::write(&raw_path, b"raw-v2").unwrap();
        extract_archive_atomically(
            &raw_path,
            ArchiveFormat::Raw,
            &raw_dest,
            &ExtractOptions::default(),
        )
        .unwrap();
        assert_eq!(fs::read(raw_dest.join("raw-agent")).unwrap(), b"raw-v2");
        assert_no_staging_dirs(raw_dest.parent().unwrap());
    }

    #[test]
    fn rejects_zip_slip_in_tar_and_zip_and_cleans_up_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("tools/bad");

        for malicious_path in [
            "../escape.txt",
            "sub/../../escape.txt",
            "/etc/evil.txt",
            r"..\win.txt",
        ] {
            let tgz = tmp.path().join("evil.tar.gz");
            write_tar_gz(&tgz, |b| {
                append_raw_tar_entry(b, malicious_path, EntryType::Regular, None, b"pwned");
            });
            let dest = parent.join("tar-target");
            let err = extract_archive_atomically(
                &tgz,
                ArchiveFormat::TarGz,
                &dest,
                &ExtractOptions::default(),
            )
            .unwrap_err();
            assert!(
                matches!(err, RuntimeError::Archive(_)),
                "{malicious_path}: {err}"
            );
            assert!(!dest.exists());
            assert_no_staging_dirs(&parent);

            let zp = tmp.path().join("evil.zip");
            write_zip(&zp, &[(malicious_path, b"pwned", 0o644)]);
            let zip_dest = parent.join("zip-target");
            let err_zip = extract_archive_atomically(
                &zp,
                ArchiveFormat::Zip,
                &zip_dest,
                &ExtractOptions::default(),
            )
            .unwrap_err();
            assert!(
                matches!(err_zip, RuntimeError::Archive(_)),
                "{malicious_path}: {err_zip}"
            );
            assert!(!zip_dest.exists());
            assert_no_staging_dirs(&parent);
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escapes_and_symlink_write_through_in_tar_and_zip() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("tools/sym");

        // 1. Absolute symlink in tar.gz.
        let tgz_abs = tmp.path().join("abs-sym.tar.gz");
        write_tar_gz(&tgz_abs, |b| {
            append_raw_tar_entry(b, "link", EntryType::Symlink, Some("/etc/passwd"), b"");
        });
        assert!(matches!(
            extract_archive_atomically(
                &tgz_abs,
                ArchiveFormat::TarGz,
                &parent.join("abs"),
                &ExtractOptions::default()
            ),
            Err(RuntimeError::Archive(_))
        ));

        // 2. Relative escaping symlink in tar.gz.
        let tgz_rel = tmp.path().join("rel-sym.tar.gz");
        write_tar_gz(&tgz_rel, |b| {
            append_raw_tar_entry(b, "a/link", EntryType::Symlink, Some("../../outside"), b"");
        });
        assert!(matches!(
            extract_archive_atomically(
                &tgz_rel,
                ArchiveFormat::TarGz,
                &parent.join("rel"),
                &ExtractOptions::default()
            ),
            Err(RuntimeError::Archive(_))
        ));

        // 3. Two-entry symlink write-through attack (`sub -> .`, then `sub/file`).
        let tgz_wt = tmp.path().join("writethrough.tar.gz");
        write_tar_gz(&tgz_wt, |b| {
            append_raw_tar_entry(b, "sub", EntryType::Symlink, Some("."), b"");
            append_tar_file(b, "sub/payload", b"boom", 0o644);
        });
        assert!(matches!(
            extract_archive_atomically(
                &tgz_wt,
                ArchiveFormat::TarGz,
                &parent.join("wt"),
                &ExtractOptions::default()
            ),
            Err(RuntimeError::Archive(_))
        ));

        // 4. Escaping symlink inside a zip archive.
        let zp_sym = tmp.path().join("sym.zip");
        {
            let file = File::create(&zp_sym).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .add_symlink(
                    "escape-link",
                    "../outside.txt",
                    SimpleFileOptions::default(),
                )
                .unwrap();
            writer.finish().unwrap();
        }
        assert!(matches!(
            extract_archive_atomically(
                &zp_sym,
                ArchiveFormat::Zip,
                &parent.join("zipsym"),
                &ExtractOptions::default()
            ),
            Err(RuntimeError::Archive(_))
        ));
        assert_no_staging_dirs(&parent);
    }

    #[test]
    fn enforces_max_extracted_bytes_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let tgz = tmp.path().join("big.tar.gz");
        write_tar_gz(&tgz, |b| {
            append_tar_file(b, "blob.bin", &[b'A'; 4096], 0o644);
        });
        let dest = tmp.path().join("tools/capped");
        let opts = ExtractOptions {
            max_extracted_bytes: 1024,
            ..Default::default()
        };
        let err = extract_archive_atomically(&tgz, ArchiveFormat::TarGz, &dest, &opts).unwrap_err();
        assert!(matches!(err, RuntimeError::Archive(_)), "{err}");
        assert!(!dest.exists());
        assert_no_staging_dirs(dest.parent().unwrap());
    }
}
