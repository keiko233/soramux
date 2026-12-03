//! Pure prompt-attachment domain types and helpers.
//!
//! File bytes are deliberately not modeled here: `soramux-core` has zero I/O. The daemon owns
//! the immutable `<data_dir>/attachments/` store, while SQLite keeps the metadata record.

use std::path::Path;

use crate::proto::Attachment;

/// Maximum accepted uploaded attachment size (16 MiB).
pub const MAX_ATTACHMENT_BYTES: usize = 16 * 1024 * 1024;

/// Longest sanitized attachment basename, in bytes.
pub const MAX_ATTACHMENT_NAME_BYTES: usize = 180;

/// One uploaded prompt attachment (metadata only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentRecord {
    /// `att_<uuid>` identifier used by RPCs and inline prompt references.
    pub attachment_id: String,
    /// Sanitized basename shown in the UI and to the agent.
    pub name: String,
    /// Sniffed MIME type.
    pub mime_type: String,
    /// Payload size in bytes.
    pub size_bytes: u64,
    /// Lowercase SHA-256 hex digest of the payload.
    pub sha256: String,
    /// Filename relative to `<data_dir>/attachments/`.
    pub storage_rel_path: String,
    /// Whether the payload is a supported image MIME type.
    pub is_image: bool,
    /// Upload timestamp (Unix ms).
    pub created_unix_ms: i64,
}

impl AttachmentRecord {
    /// Converts this record to the wire [`Attachment`] message.
    #[must_use]
    pub fn to_proto(&self) -> Attachment {
        Attachment {
            attachment_id: self.attachment_id.clone(),
            name: self.name.clone(),
            mime_type: self.mime_type.clone(),
            size_bytes: self.size_bytes,
            created_unix_ms: self.created_unix_ms,
            is_image: self.is_image,
            ..Default::default()
        }
    }
}

/// Generates a new `att_<uuidv7>` attachment id.
#[must_use]
pub fn new_attachment_id() -> String {
    format!("att_{}", uuid::Uuid::now_v7())
}

/// Returns whether `id` has the attachment-id shape (a UUIDv7 body after the `att_` prefix).
#[must_use]
pub fn is_valid_attachment_id(id: &str) -> bool {
    id.strip_prefix("att_")
        .and_then(|value| uuid::Uuid::try_parse(value).ok())
        .is_some_and(|uuid| uuid.get_version_num() == 7)
}

/// Sanitizes an uploaded filename into a safe basename.
///
/// Rejects empty/NUL-only names, strips directory components (both `/` and `\`), removes
/// control characters, trims leading dots/spaces, and bounds the final UTF-8 length while
/// preserving the extension when possible.
#[must_use]
pub fn sanitize_attachment_name(raw: &str) -> String {
    let basename = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw)
        .trim_matches(|c: char| c.is_whitespace() || c == '.')
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    if basename.is_empty() {
        return "attachment".to_owned();
    }
    if basename.len() <= MAX_ATTACHMENT_NAME_BYTES {
        return basename;
    }
    let path = Path::new(&basename);
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty() && ext.len() <= 16);
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("attachment");
    let suffix = extension.map_or_else(String::new, |ext| format!(".{ext}"));
    let suffix_len = suffix.len();
    if suffix_len >= MAX_ATTACHMENT_NAME_BYTES {
        return basename.chars().take(MAX_ATTACHMENT_NAME_BYTES).collect();
    }
    let budget = MAX_ATTACHMENT_NAME_BYTES - suffix_len;
    let mut truncated = String::new();
    for character in stem.chars() {
        if truncated.len() + character.len_utf8() > budget {
            break;
        }
        truncated.push(character);
    }
    if truncated.is_empty() {
        truncated.push_str("attachment");
    }
    format!("{truncated}{suffix}")
}

/// Returns the lowercase file extension (without the dot) used to name the stored payload.
#[must_use]
pub fn attachment_storage_extension(name: &str, mime_type: &str) -> String {
    let from_name = Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|ext| {
            !ext.is_empty()
                && ext.len() <= 16
                && ext
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        });
    if let Some(extension) = from_name {
        return extension;
    }
    match mime_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/avif" => "avif",
        "image/svg+xml" => "svg",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        "text/markdown" => "md",
        "application/json" => "json",
        "application/zip" => "zip",
        _ => "bin",
    }
    .to_owned()
}

/// Sniffs a payload's MIME type, falling back to the client-declared type and extension.
///
/// The signature check intentionally wins over the declared type so a mislabeled binary is not
/// rendered as an image (or vice versa) in the Web UI.
#[must_use]
pub fn sniff_attachment_mime(data: &[u8], declared_mime: &str, name: &str) -> String {
    if let Some(mime) = sniff_magic(data) {
        return mime.to_owned();
    }
    let declared = declared_mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if !declared.is_empty() && is_safe_mime_type(&declared) {
        return declared;
    }
    match Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("avif") => "image/avif",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("md" | "markdown") => "text/markdown",
        Some("json") => "application/json",
        Some("txt" | "log") => "text/plain",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
    .to_owned()
}

/// Classifies whether a MIME type is an image supported for inline preview.
#[must_use]
pub fn is_image_mime_type(mime_type: &str) -> bool {
    matches!(
        mime_type,
        "image/png"
            | "image/jpeg"
            | "image/webp"
            | "image/gif"
            | "image/avif"
            | "image/svg+xml"
            | "image/bmp"
            | "image/tiff"
    )
}

fn sniff_magic(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if data.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if data.len() >= 12
        && &data[4..8] == b"ftyp"
        && (&data[8..12] == b"avif" || &data[8..12] == b"avis")
    {
        return Some("image/avif");
    }
    if data.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    if data.starts_with(b"PK\x03\x04") || data.starts_with(b"PK\x05\x06") {
        return Some("application/zip");
    }
    if data.starts_with(b"\x1f\x8b") {
        return Some("application/gzip");
    }
    if data.starts_with(b"BM") && data.len() >= 14 {
        return Some("image/bmp");
    }
    if data.starts_with(b"II*\0") || data.starts_with(b"MM\0*") {
        return Some("image/tiff");
    }
    let text_prefix = data
        .iter()
        .take(512)
        .all(|byte| *byte == b'\n' || *byte == b'\r' || *byte == b'\t' || !byte.is_ascii_control());
    if text_prefix {
        let trimmed = data
            .iter()
            .skip_while(|byte| byte.is_ascii_whitespace())
            .copied()
            .take(64)
            .collect::<Vec<_>>();
        if trimmed.starts_with(b"<svg")
            || trimmed.starts_with(b"<?xml") && String::from_utf8_lossy(&trimmed).contains("<svg")
        {
            return Some("image/svg+xml");
        }
        if trimmed.starts_with(b"<!DOCTYPE html") || trimmed.starts_with(b"<html") {
            return Some("text/html");
        }
    }
    None
}

fn is_safe_mime_type(value: &str) -> bool {
    let Some((kind, subtype)) = value.split_once('/') else {
        return false;
    };
    !kind.is_empty()
        && !subtype.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'+' | b'-' | b'.' | b'_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_ids_are_prefixed_uuid_v7() {
        let id = new_attachment_id();
        assert!(id.starts_with("att_"));
        assert!(is_valid_attachment_id(&id));
        assert!(!is_valid_attachment_id(
            "att_00000000-0000-0000-0000-000000000000"
        ));
        assert!(!is_valid_attachment_id(
            "ref_6f1c2e8a-3b0e-4c8f-9a51-2d5f0c3e7b11"
        ));
    }

    #[test]
    fn names_are_confined_to_safe_basenames() {
        assert_eq!(sanitize_attachment_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_attachment_name(r"C:\temp\image.png"), "image.png");
        assert_eq!(sanitize_attachment_name(" .hidden. "), "hidden");
        assert_eq!(sanitize_attachment_name("\u{0}\u{1}"), "attachment");
        assert_eq!(sanitize_attachment_name(".."), "attachment");
    }

    #[test]
    fn long_names_preserve_the_extension() {
        let raw = format!("{}.pdf", "x".repeat(300));
        let name = sanitize_attachment_name(&raw);
        assert!(name.len() <= MAX_ATTACHMENT_NAME_BYTES);
        assert!(name.to_lowercase().ends_with(".pdf"));
    }

    #[test]
    fn mime_sniffing_prefers_magic_bytes() {
        assert_eq!(
            sniff_attachment_mime(b"\x89PNG\r\n\x1a\nrest", "text/plain", "x.txt"),
            "image/png"
        );
        assert_eq!(
            sniff_attachment_mime(b"%PDF-1.7", "application/octet-stream", "x.bin"),
            "application/pdf"
        );
        assert_eq!(
            sniff_attachment_mime(b"hello", "text/plain; charset=utf-8", "x.bin"),
            "text/plain"
        );
        assert_eq!(
            sniff_attachment_mime(b"\x00\x01", "not a mime", "photo.jpeg"),
            "image/jpeg"
        );
    }

    #[test]
    fn image_classification_covers_supported_previews() {
        for mime in [
            "image/png",
            "image/jpeg",
            "image/webp",
            "image/gif",
            "image/avif",
        ] {
            assert!(is_image_mime_type(mime));
        }
        assert!(!is_image_mime_type("application/pdf"));
        assert!(!is_image_mime_type("text/plain"));
    }

    #[test]
    fn storage_extensions_are_safe_and_mime_derived() {
        assert_eq!(
            attachment_storage_extension("photo.PNG", "image/png"),
            "png"
        );
        assert_eq!(
            attachment_storage_extension("weird", "application/pdf"),
            "pdf"
        );
        assert_eq!(
            attachment_storage_extension("no-extension", "application/octet-stream"),
            "bin"
        );
        assert_eq!(
            attachment_storage_extension("bad.weird ext", "text/plain"),
            "txt"
        );
    }

    #[test]
    fn records_convert_to_proto() {
        let record = AttachmentRecord {
            attachment_id: "att_x".to_owned(),
            name: "image.png".to_owned(),
            mime_type: "image/png".to_owned(),
            size_bytes: 123,
            sha256: "abc".to_owned(),
            storage_rel_path: "att_x.png".to_owned(),
            is_image: true,
            created_unix_ms: 456,
        };
        let proto = record.to_proto();
        assert_eq!(proto.attachment_id, "att_x");
        assert_eq!(proto.size_bytes, 123);
        assert!(proto.is_image);
    }
}
