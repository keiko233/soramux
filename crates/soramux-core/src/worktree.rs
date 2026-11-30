//! The `.worktree/` standard (docs/SPEC.md §3, docs/architecture/worktree-management.md).
//!
//! Pure path/slug logic only; git operations live in `soramux-runtime`.

use std::path::{Path, PathBuf};

use crate::CoreError;

/// Directory (relative to the repo root) that holds every soramux-managed worktree.
pub const WORKTREE_DIR: &str = ".worktree";

/// Line appended to `<repo_root>/.git/info/exclude` (never to the tracked `.gitignore`).
pub const EXCLUDE_LINE: &str = "/.worktree/";

/// Maximum slug length in bytes.
pub const MAX_SLUG_LEN: usize = 48;

/// Validates a session slug: `[a-z0-9-]`, no leading/trailing/double `-`, 1..=48 bytes.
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
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Returns `<repo_root>/.worktree/<slug>` after validating `slug`.
///
/// # Errors
/// Returns [`CoreError::InvalidSlug`] if the slug is invalid.
pub fn worktree_path(repo_root: &Path, slug: &str) -> Result<PathBuf, CoreError> {
    validate_slug(slug)?;
    Ok(repo_root.join(WORKTREE_DIR).join(slug))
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
        assert!(slugify(&"a".repeat(100)).is_some_and(|s| s.len() == MAX_SLUG_LEN));
    }

    #[test]
    fn rejects_path_traversal() {
        assert!(worktree_path(Path::new("/repo"), "../etc").is_err());
        assert!(validate_slug("a--b").is_err());
        assert_eq!(
            worktree_path(Path::new("/repo"), "feat-acp").unwrap(),
            PathBuf::from("/repo/.worktree/feat-acp")
        );
    }
}
