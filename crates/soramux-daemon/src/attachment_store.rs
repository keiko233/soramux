//! Daemon-owned immutable attachment payload store.
//!
//! Metadata is persisted in SQLite; file bytes live under `<data_dir>/attachments/`. Payloads
//! are written to a temporary sibling and renamed into place so a partial upload is never
//! visible to `GetAttachment` or a prompt turn.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest as _, Sha256};
use soramux_core::attachment::{
    MAX_ATTACHMENT_BYTES, sanitize_attachment_name, sniff_attachment_mime,
};
use soramux_core::worktree::is_confined_path;

use crate::error::{DaemonError, DaemonResult};

/// Directory under `<data_dir>` holding attachment payloads.
pub const ATTACHMENTS_DIR: &str = "attachments";

/// Root directory of the immutable attachment payload store.
#[must_use]
pub fn attachments_root(data_dir: &Path) -> PathBuf {
    data_dir.join(ATTACHMENTS_DIR)
}

/// Verifies a stored relative path has no traversal, absolute, or platform-prefix components.
///
/// # Errors
/// [`DaemonError::InvalidArgument`] if `rel` is empty, absolute, not a single filename, or
/// contains any non-normal path component (`..`, `.`, prefixes).
pub fn validate_storage_rel_path(rel: &str) -> DaemonResult<()> {
    let path = Path::new(rel);
    let valid = !rel.is_empty()
        && !path.is_absolute()
        && path.components().count() == 1
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
    if valid {
        Ok(())
    } else {
        Err(DaemonError::invalid(format!(
            "attachment storage path `{rel}` is not a normalized relative filename"
        )))
    }
}

/// Computes the lowercase SHA-256 digest of a payload.
#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Validates and atomically writes an uploaded payload under `root`.
///
/// Returns `(sanitized_name, mime_type, storage_rel_path)`. The file is capped at
/// [`MAX_ATTACHMENT_BYTES`] before touching the disk.
///
/// # Errors
/// [`DaemonError::InvalidArgument`] for empty/oversized payloads or an invalid id; [`DaemonError::Internal`]
/// when the store directory cannot be created or the temp file cannot be written/renamed.
pub async fn write_upload(
    root: &Path,
    raw_name: &str,
    declared_mime: &str,
    attachment_id: &str,
    data: &[u8],
) -> DaemonResult<(String, String, String)> {
    if data.is_empty() {
        return Err(DaemonError::invalid("attachment data is empty"));
    }
    if data.len() > MAX_ATTACHMENT_BYTES {
        return Err(DaemonError::invalid(format!(
            "attachment exceeds the {} MiB limit",
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        )));
    }
    let name = sanitize_attachment_name(raw_name);
    let mime_type = sniff_attachment_mime(data, declared_mime, &name);
    let extension = soramux_core::attachment::attachment_storage_extension(&name, &mime_type);
    let storage_rel_path = format!("{attachment_id}.{extension}");
    validate_storage_rel_path(&storage_rel_path)?;

    tokio::fs::create_dir_all(root)
        .await
        .map_err(|error| DaemonError::Internal(format!("create attachments dir: {error}")))?;
    let final_path = root.join(&storage_rel_path);
    let temp_path = root.join(format!(".{attachment_id}.upload"));
    tokio::fs::write(&temp_path, data)
        .await
        .map_err(|error| DaemonError::Internal(format!("write attachment: {error}")))?;
    match tokio::fs::rename(&temp_path, &final_path).await {
        Ok(()) => Ok((name, mime_type, storage_rel_path)),
        Err(error) => {
            let _ = tokio::fs::remove_file(&temp_path).await;
            Err(DaemonError::Internal(format!("commit attachment: {error}")))
        }
    }
}

/// Reads a payload after resolving and confining it under `root`.
///
/// # Errors
/// [`DaemonError::InvalidArgument`] for a non-normalized relative path, [`DaemonError::NotFound`]
/// when the payload is missing, and [`DaemonError::Internal`] when canonicalization or the read
/// fails.
pub async fn read_payload(root: &Path, storage_rel_path: &str) -> DaemonResult<Vec<u8>> {
    validate_storage_rel_path(storage_rel_path)?;
    let root = root.to_path_buf();
    let rel = storage_rel_path.to_owned();
    tokio::task::spawn_blocking(move || {
        let canonical_root = std::fs::canonicalize(&root).map_err(|error| {
            DaemonError::Internal(format!(
                "canonicalize attachments dir `{}`: {error}",
                root.display()
            ))
        })?;
        let candidate = canonical_root.join(&rel);
        let canonical = std::fs::canonicalize(&candidate).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                DaemonError::not_found(format!("attachment payload `{rel}` not found"))
            } else {
                DaemonError::Internal(format!("read attachment `{rel}`: {error}"))
            }
        })?;
        if !is_confined_path(&canonical_root, &canonical) {
            return Err(DaemonError::invalid(
                "attachment path escapes the attachment store",
            ));
        }
        let metadata = std::fs::metadata(&canonical)
            .map_err(|error| DaemonError::Internal(format!("stat attachment: {error}")))?;
        if !metadata.is_file() {
            return Err(DaemonError::not_found(format!(
                "attachment payload `{rel}` is not a file"
            )));
        }
        if metadata.len() > MAX_ATTACHMENT_BYTES as u64 {
            return Err(DaemonError::invalid(
                "stored attachment exceeds the size limit",
            ));
        }
        std::fs::read(&canonical)
            .map_err(|error| DaemonError::Internal(format!("read attachment: {error}")))
    })
    .await
    .map_err(|error| DaemonError::Internal(format!("attachment read task failed: {error}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn storage_paths_reject_traversal_and_absolute_paths() {
        assert!(validate_storage_rel_path("att_1.png").is_ok());
        for bad in ["", "../att_1.png", "a/b.png", "/tmp/att_1.png"] {
            assert!(validate_storage_rel_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[tokio::test]
    async fn uploads_are_sanitized_sniffed_and_atomically_visible() {
        let dir = TempDir::new().unwrap();
        let root = attachments_root(dir.path());
        let (name, mime, rel) = write_upload(
            &root,
            "../../image.txt",
            "text/plain",
            "att_1",
            b"\x89PNG\r\n\x1a\nbody",
        )
        .await
        .unwrap();
        assert_eq!(name, "image.txt");
        assert_eq!(mime, "image/png");
        assert_eq!(rel, "att_1.txt");
        assert_eq!(
            read_payload(&root, &rel).await.unwrap(),
            b"\x89PNG\r\n\x1a\nbody"
        );
        assert!(!root.join(".att_1.upload").exists());
    }

    #[tokio::test]
    async fn empty_and_oversized_uploads_are_rejected() {
        let dir = TempDir::new().unwrap();
        let root = attachments_root(dir.path());
        assert!(
            write_upload(&root, "a.txt", "text/plain", "att_1", b"")
                .await
                .is_err()
        );
        assert!(
            write_upload(
                &root,
                "a.bin",
                "application/octet-stream",
                "att_2",
                &vec![0u8; MAX_ATTACHMENT_BYTES + 1],
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn reads_are_confined_to_the_attachment_store() {
        let dir = TempDir::new().unwrap();
        let root = attachments_root(dir.path());
        tokio::fs::create_dir_all(&root).await.unwrap();
        tokio::fs::write(dir.path().join("secret.txt"), b"secret")
            .await
            .unwrap();
        assert!(read_payload(&root, "../secret.txt").await.is_err());
        assert!(read_payload(&root, "missing.txt").await.is_err());
    }
}
