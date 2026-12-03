//! The `.worktree/` standard (docs/SPEC.md §3, docs/architecture/worktree-management.md).
//!
//! Pure path/slug/exclude logic only; git operations live in `soramux-runtime`.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use crate::CoreError;

/// Directory (relative to the repo root) that holds every soramux-managed worktree.
pub const WORKTREE_DIR: &str = ".worktree";

/// Line appended to `<repo_root>/.git/info/exclude` (never to the tracked `.gitignore`).
pub const EXCLUDE_LINE: &str = "/.worktree/";

/// Directory (relative to a session working dir) holding container-runtime attachment copies.
pub const ATTACHMENTS_DIR: &str = ".soramux-attachments";

/// Line appended to `<repo_root>/.git/info/exclude` for staged prompt attachments.
pub const ATTACHMENTS_EXCLUDE_LINE: &str = "/.soramux-attachments/";

/// Maximum slug length in bytes.
pub const MAX_SLUG_LEN: usize = 48;

/// Windows reserved device basenames rejected as worktree slugs.
const RESERVED_SLUGS: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Validates a session slug: `[a-z0-9-]`, no leading/trailing/double `-`, 1..=48 bytes,
/// not a reserved Windows device name.
///
/// # Errors
/// Returns [`CoreError::InvalidSlug`] describing the first violated rule.
pub fn validate_slug(slug: &str) -> Result<(), CoreError> {
    let invalid = |reason| CoreError::InvalidSlug {
        slug: slug.to_owned(),
        reason,
    };
    if slug.is_empty() || slug.len() > MAX_SLUG_LEN {
        return Err(invalid("length must be 1..=48"));
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(invalid("only [a-z0-9-] allowed"));
    }
    if slug.starts_with('-') || slug.ends_with('-') || slug.contains("--") {
        return Err(invalid("no leading, trailing or repeated '-'"));
    }
    if RESERVED_SLUGS.contains(&slug) {
        return Err(invalid("reserved device name"));
    }
    Ok(())
}

/// Derives a valid slug from free text (e.g. a session title). Returns `None` if
/// nothing usable remains.
#[must_use]
pub fn slugify(title: &str) -> Option<String> {
    let mut out = String::with_capacity(title.len().min(MAX_SLUG_LEN));
    for ch in title.chars() {
        if out.len() >= MAX_SLUG_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() || RESERVED_SLUGS.contains(&trimmed) {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Allocates a collision-free valid slug from `title` (falling back to `session-<id-prefix>`
/// or `"session"`), appending `-2`, `-3`, … while staying within [`MAX_SLUG_LEN`].
#[must_use]
pub fn allocate_slug(title: &str, session_id: &str, existing: &BTreeSet<String>) -> String {
    let base = slugify(title).unwrap_or_else(|| {
        let short: String = session_id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if short.is_empty() {
            "session".to_owned()
        } else {
            format!("session-{short}")
        }
    });

    if !existing.contains(&base) {
        return base;
    }

    for suffix_num in 2u32.. {
        let suffix = format!("-{suffix_num}");
        let max_base = MAX_SLUG_LEN.saturating_sub(suffix.len());
        let prefix = base[..base.len().min(max_base)].trim_end_matches('-');
        let candidate = if prefix.is_empty() {
            format!("s{suffix}")
        } else {
            format!("{prefix}{suffix}")
        };
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!("u32 suffix space exhausted")
}

/// Returns `<repo_root>/.worktree/<slug>` after validating `slug`.
///
/// # Errors
/// Returns [`CoreError::InvalidSlug`] if the slug is invalid.
pub fn worktree_path(repo_root: &Path, slug: &str) -> Result<PathBuf, CoreError> {
    validate_slug(slug)?;
    Ok(repo_root.join(WORKTREE_DIR).join(slug))
}

/// Checks whether `existing` `.git/info/exclude` content already excludes `.worktree/`.
/// Returns `Some(updated_content)` if an append is needed, or `None` if already excluded.
#[must_use]
pub fn ensure_exclude_content(existing: &str) -> Option<String> {
    let already_present = existing.lines().any(|line| {
        let trimmed = line.trim();
        matches!(
            trimmed,
            ".worktree" | ".worktree/" | "/.worktree" | "/.worktree/"
        )
    });
    if already_present {
        return None;
    }

    let line_ending = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut out = String::with_capacity(existing.len() + EXCLUDE_LINE.len() + 4);
    out.push_str(existing);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(line_ending);
    }
    out.push_str(EXCLUDE_LINE);
    out.push_str(line_ending);
    Some(out)
}

/// Checks whether `existing` `.git/info/exclude` content already excludes
/// `.soramux-attachments/`. Returns `Some(updated_content)` if an append is needed.
#[must_use]
pub fn ensure_attachments_exclude_content(existing: &str) -> Option<String> {
    let already_present = existing.lines().any(|line| {
        matches!(
            line.trim(),
            ".soramux-attachments"
                | ".soramux-attachments/"
                | "/.soramux-attachments"
                | "/.soramux-attachments/"
        )
    });
    if already_present {
        return None;
    }
    let line_ending = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut out = String::with_capacity(existing.len() + ATTACHMENTS_EXCLUDE_LINE.len() + 4);
    out.push_str(existing);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(line_ending);
    }
    out.push_str(ATTACHMENTS_EXCLUDE_LINE);
    out.push_str(line_ending);
    Some(out)
}

/// Pure check that `canonical_candidate` lies inside `canonical_root` with no `..` components.
///
/// Callers MUST canonicalize both paths (resolving symlinks) before calling this helper
/// (docs/SPEC.md §6.5).
#[must_use]
pub fn is_confined_path(canonical_root: &Path, canonical_candidate: &Path) -> bool {
    if canonical_candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    canonical_candidate.starts_with(canonical_root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_normalizes_titles() {
        assert_eq!(
            slugify("Fix  PTY resize (Windows)!").as_deref(),
            Some("fix-pty-resize-windows")
        );
        assert_eq!(slugify("日本語"), None);
        assert_eq!(slugify("CON"), None);
        assert!(slugify(&"a".repeat(100)).is_some_and(|s| s.len() == MAX_SLUG_LEN));
    }

    #[test]
    fn rejects_path_traversal_and_reserved_names() {
        assert!(worktree_path(Path::new("/repo"), "../etc").is_err());
        assert!(validate_slug("a--b").is_err());
        assert!(validate_slug("nul").is_err());
        assert_eq!(
            worktree_path(Path::new("/repo"), "feat-acp").unwrap(),
            PathBuf::from("/repo/.worktree/feat-acp")
        );
    }

    #[test]
    fn allocate_slug_handles_collisions_and_truncation() {
        let mut existing = BTreeSet::new();
        let long_title = "a".repeat(60);
        let first = allocate_slug(&long_title, "0193", &existing);
        assert_eq!(first.len(), MAX_SLUG_LEN);
        existing.insert(first);

        let second = allocate_slug(&long_title, "0193", &existing);
        assert!(second.ends_with("-2"));
        assert!(second.len() <= MAX_SLUG_LEN);
        assert!(validate_slug(&second).is_ok());

        let fallback = allocate_slug("日本語", "0193abcd-1234", &existing);
        assert_eq!(fallback, "session-0193abcd");
    }

    #[test]
    fn exclude_content_is_idempotent_and_preserves_line_endings() {
        assert_eq!(ensure_exclude_content(""), Some("/.worktree/\n".to_owned()));
        assert_eq!(
            ensure_exclude_content("# header\r\n*.log"),
            Some("# header\r\n*.log\r\n/.worktree/\r\n".to_owned())
        );
        assert_eq!(ensure_exclude_content("# header\n/.worktree/\n"), None);
        assert_eq!(ensure_exclude_content(".worktree/\n"), None);
        assert_eq!(
            ensure_attachments_exclude_content("# header\n"),
            Some("# header\n/.soramux-attachments/\n".to_owned())
        );
        assert_eq!(
            ensure_attachments_exclude_content("/.soramux-attachments/\n"),
            None
        );
    }

    #[test]
    fn confined_path_rejects_escapes() {
        let root = Path::new("/repo/.worktree/feat");
        assert!(is_confined_path(root, Path::new("/repo/.worktree/feat")));
        assert!(is_confined_path(
            root,
            Path::new("/repo/.worktree/feat/src/main.rs")
        ));
        assert!(!is_confined_path(
            root,
            Path::new("/repo/.worktree/feat-other/src/main.rs")
        ));
        assert!(!is_confined_path(root, Path::new("/etc/passwd")));
        assert!(!is_confined_path(
            root,
            Path::new("/repo/.worktree/feat/../other")
        ));
    }
}
