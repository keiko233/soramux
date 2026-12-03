//! Dual-tier provider home preparation (ADR 0012 §4.1).
//!
//! A provider instance may share non-credential state (config, skills, rules, MCP settings) from
//! a host `provider_home_dir` while keeping credential artifacts strictly inside its dedicated
//! `isolated_config_dir`. Non-credential top-level entries are symlinked into the isolated home;
//! credential entries listed by [`soramux_core::runtime::provider_isolated_entry_names`] are never
//! linked, and existing isolated entries are never overwritten (including broken symlinks).

use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use soramux_core::proto::AgentProvider;
use soramux_core::runtime::provider_isolated_entry_names;
use tokio::io::AsyncWriteExt as _;

use crate::RuntimeError;

/// Mode applied to the isolated profile directory on Unix.
const PRIVATE_DIR_MODE: u32 = 0o700;

/// OS metadata files that are never shared.
const ALWAYS_SKIPPED_ENTRIES: &[&str] = &[".DS_Store"];

/// Antigravity keeps its configuration inside a `.gemini` directory.
const ANTIGRAVITY_GEMINI_DIR: &str = ".gemini";

/// Antigravity credential files nested inside `.gemini` that must never be symlinked (ADR 0012
/// §4.1).
const ANTIGRAVITY_CREDENTIAL_ENTRIES: &[&str] = &["oauth_creds.json", "google_accounts.json"];

/// Content written into a fresh Codex `config.toml` so credentials land in `auth.json` instead of
/// an OS keyring (ADR 0012 §4.1).
const CODEX_CONFIG_TOML: &str = "cli_auth_credentials_store = \"file\"\n";

/// Prepares `isolated_config_dir` for a provider instance using dual-tier home isolation
/// (ADR 0012 §4.1).
///
/// The directory is created if missing and chmod `0o700` on Unix. When `provider_home_dir` is a
/// non-empty existing directory different from `isolated_config_dir`, non-credential top-level
/// entries are symlinked into the isolated directory without overwriting anything that already
/// exists. A missing `provider_home_dir` is not an error (the isolated directory simply stays
/// empty). When both paths point at the same directory the call is a safe no-op (direct host-home
/// mode).
///
/// Codex profiles additionally receive a `config.toml` containing
/// `cli_auth_credentials_store = "file"` when none exists yet.
///
/// # Errors
/// Returns [`RuntimeError::Io`] when creating the isolated directory, reading the base directory,
/// or creating a symlink fails.
pub async fn prepare_isolated_profile_dir(
    provider: AgentProvider,
    isolated_config_dir: &Path,
    provider_home_dir: Option<&Path>,
) -> Result<(), RuntimeError> {
    prepare_isolated_profile_dir_with_home(
        provider,
        isolated_config_dir,
        provider_home_dir,
        env::var_os("HOME").as_deref(),
    )
    .await
}

async fn prepare_isolated_profile_dir_with_home(
    provider: AgentProvider,
    isolated_config_dir: &Path,
    provider_home_dir: Option<&Path>,
    home: Option<&OsStr>,
) -> Result<(), RuntimeError> {
    ensure_private_dir(isolated_config_dir).await?;

    if let Some(base) = provider_home_dir
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| expand_home_with(path, home))
        .filter(|path| path.is_dir())
        && !same_directory(&base, isolated_config_dir).await
    {
        let antigravity_gemini_dir = if provider == AgentProvider::AGENT_PROVIDER_ANTIGRAVITY {
            antigravity_gemini_dir(&base).await
        } else {
            None
        };
        if let Some(gemini_dir) = antigravity_gemini_dir {
            prepare_antigravity_gemini_dir(&gemini_dir, isolated_config_dir).await?;
        } else {
            link_top_level_entries(provider, &base, isolated_config_dir).await?;
        }
    }

    if provider == AgentProvider::AGENT_PROVIDER_CODEX {
        ensure_codex_config_toml(isolated_config_dir).await?;
    }

    Ok(())
}

/// Creates `path` (if needed) and tightens it to `0o700` on Unix.
async fn ensure_private_dir(path: &Path) -> Result<(), RuntimeError> {
    tokio::fs::create_dir_all(path)
        .await
        .map_err(|e| RuntimeError::io(format!("create dir `{}`", path.display()), e))?;
    set_private_permissions(path).await
}

#[cfg(unix)]
async fn set_private_permissions(path: &Path) -> Result<(), RuntimeError> {
    use std::os::unix::fs::PermissionsExt as _;

    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(PRIVATE_DIR_MODE))
        .await
        .map_err(|e| RuntimeError::io(format!("chmod `{}`", path.display()), e))
}

#[cfg(not(unix))]
fn set_private_permissions(path: &Path) -> Result<(), RuntimeError> {
    let _ = path;
    Ok(())
}

fn expand_home_with(path: &Path, home: Option<&OsStr>) -> PathBuf {
    let Some(home) = home else {
        return path.to_path_buf();
    };
    match path.to_str() {
        Some("~") => PathBuf::from(home),
        Some(raw) => raw
            .strip_prefix("~/")
            .map_or_else(|| path.to_path_buf(), |rest| PathBuf::from(home).join(rest)),
        None => path.to_path_buf(),
    }
}

/// Returns `true` when `a` and `b` denote the same directory (canonicalizing when possible).
async fn same_directory(a: &Path, b: &Path) -> bool {
    let canonical_a = tokio::fs::canonicalize(a).await;
    let canonical_b = tokio::fs::canonicalize(b).await;
    match (canonical_a, canonical_b) {
        (Ok(canonical_a), Ok(canonical_b)) => canonical_a == canonical_b,
        _ => a == b,
    }
}

/// Finds the `.gemini` directory Antigravity state should be shared from: `base` itself when it
/// already is `.gemini`, or the `.gemini` child of a broader provider home.
async fn antigravity_gemini_dir(base: &Path) -> Option<PathBuf> {
    if base.file_name() == Some(OsStr::new(ANTIGRAVITY_GEMINI_DIR)) {
        return Some(base.to_path_buf());
    }
    let nested = base.join(ANTIGRAVITY_GEMINI_DIR);
    tokio::fs::metadata(&nested)
        .await
        .is_ok_and(|meta| meta.is_dir())
        .then_some(nested)
}

/// Symlinks non-credential top-level entries of `base` into `isolated_config_dir`.
async fn link_top_level_entries(
    provider: AgentProvider,
    base: &Path,
    isolated_config_dir: &Path,
) -> Result<(), RuntimeError> {
    let mut entries = tokio::fs::read_dir(base)
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", base.display()), e))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", base.display()), e))?
    {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if should_skip(provider, name) {
            continue;
        }
        let source = entry.path();
        if provider == AgentProvider::AGENT_PROVIDER_ANTIGRAVITY && name == ANTIGRAVITY_GEMINI_DIR {
            // Never share a whole `.gemini` directory wholesale: its credential files are nested
            // inside it. Share only its non-credential children.
            if tokio::fs::metadata(&source)
                .await
                .is_ok_and(|meta| meta.is_dir())
            {
                prepare_antigravity_gemini_dir(&source, isolated_config_dir).await?;
            }
            continue;
        }
        link_entry(&source, &isolated_config_dir.join(name)).await?;
    }
    Ok(())
}

/// Creates `isolated_config_dir/.gemini` and symlinks the non-credential entries of
/// `gemini_dir` inside it (ADR 0012 §4.1).
async fn prepare_antigravity_gemini_dir(
    gemini_dir: &Path,
    isolated_config_dir: &Path,
) -> Result<(), RuntimeError> {
    let target_dir = isolated_config_dir.join(ANTIGRAVITY_GEMINI_DIR);
    ensure_private_dir(&target_dir).await?;
    let mut entries = tokio::fs::read_dir(gemini_dir)
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", gemini_dir.display()), e))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| RuntimeError::io(format!("read dir `{}`", gemini_dir.display()), e))?
    {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if should_skip(AgentProvider::AGENT_PROVIDER_ANTIGRAVITY, name)
            || ANTIGRAVITY_CREDENTIAL_ENTRIES.contains(&name)
        {
            continue;
        }
        link_entry(&entry.path(), &target_dir.join(name)).await?;
    }
    Ok(())
}

/// Returns `true` for entries that must never be shared into an isolated home.
fn should_skip(provider: AgentProvider, name: &str) -> bool {
    ALWAYS_SKIPPED_ENTRIES.contains(&name)
        || provider_isolated_entry_names(provider).contains(&name)
}

/// Creates `target` as a symlink to `source` unless `target` already exists (including as a
/// broken symlink). Non-Unix platforms skip symlinking gracefully.
async fn link_entry(source: &Path, target: &Path) -> Result<(), RuntimeError> {
    match tokio::fs::symlink_metadata(target).await {
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(RuntimeError::io(format!("stat `{}`", target.display()), e));
        }
    }

    #[cfg(unix)]
    {
        match tokio::fs::symlink(source, target).await {
            Ok(()) => Ok(()),
            // A concurrent preparation may have won the race; never overwrite it.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(RuntimeError::io(
                format!("symlink `{}` -> `{}`", target.display(), source.display()),
                e,
            )),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = source;
        Ok(())
    }
}

/// Writes the Codex file-credential-store configuration when `config.toml` is absent.
async fn ensure_codex_config_toml(isolated_config_dir: &Path) -> Result<(), RuntimeError> {
    let config_path = isolated_config_dir.join("config.toml");
    match tokio::fs::symlink_metadata(&config_path).await {
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(RuntimeError::io(
                format!("stat `{}`", config_path.display()),
                e,
            ));
        }
    }

    match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&config_path)
        .await
    {
        Ok(mut file) => {
            file.write_all(CODEX_CONFIG_TOML.as_bytes())
                .await
                .map_err(|e| RuntimeError::io(format!("write `{}`", config_path.display()), e))?;
            file.flush()
                .await
                .map_err(|e| RuntimeError::io(format!("write `{}`", config_path.display()), e))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(RuntimeError::io(
            format!("create `{}`", config_path.display()),
            e,
        )),
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(
        clippy::unwrap_used,
        reason = "unit-test helpers outside #[test] fns panic on setup failure"
    )]

    use super::*;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    fn write(path: &Path, contents: &str) {
        std::fs::write(path, contents).unwrap();
    }

    fn symlink_target(path: &Path) -> PathBuf {
        std::fs::read_link(path).unwrap()
    }

    #[tokio::test]
    async fn links_non_credential_entries_only() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(base.join("skills")).unwrap();
        std::fs::create_dir_all(&isolated).unwrap();
        write(&base.join("config.toml"), "model = \"shared\"\n");
        write(&base.join("auth.json"), "{\"token\":\"secret\"}");
        std::fs::create_dir_all(base.join("sessions")).unwrap();
        write(&base.join("sessions").join("s1.jsonl"), "{}");
        write(&base.join(".DS_Store"), "junk");

        prepare_isolated_profile_dir(AgentProvider::AGENT_PROVIDER_CODEX, &isolated, Some(&base))
            .await
            .unwrap();

        assert_eq!(
            symlink_target(&isolated.join("config.toml")),
            base.join("config.toml")
        );
        assert_eq!(
            symlink_target(&isolated.join("skills")),
            base.join("skills")
        );
        assert!(!isolated.join("auth.json").exists());
        assert!(!isolated.join("sessions").exists());
        assert!(!isolated.join(".DS_Store").exists());
    }

    #[tokio::test]
    async fn claude_never_links_credentials_or_projects() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("claude");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(base.join("projects")).unwrap();
        std::fs::create_dir_all(&isolated).unwrap();
        write(&base.join("settings.json"), "{}");
        write(&base.join(".credentials.json"), "{}");
        write(&base.join(".claude.json"), "{}");
        write(&base.join("projects").join("p.jsonl"), "{}");

        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &isolated,
            Some(&base),
        )
        .await
        .unwrap();

        assert!(isolated.join("settings.json").is_symlink());
        assert!(!isolated.join(".credentials.json").exists());
        assert!(!isolated.join(".claude.json").exists());
        assert!(!isolated.join("projects").exists());
    }

    #[tokio::test]
    async fn never_overwrites_existing_entries_or_broken_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&isolated).unwrap();
        write(&base.join("settings.json"), "shared");
        write(&base.join("notes.txt"), "shared");
        write(&isolated.join("settings.json"), "local");
        let broken_target = tmp.path().join("missing");
        symlink(&broken_target, isolated.join("notes.txt")).unwrap();

        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &isolated,
            Some(&base),
        )
        .await
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(isolated.join("settings.json")).unwrap(),
            "local"
        );
        assert!(!isolated.join("settings.json").is_symlink());
        assert_eq!(symlink_target(&isolated.join("notes.txt")), broken_target);
    }

    #[tokio::test]
    async fn same_base_and_isolated_is_a_safe_no_op() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("codex-home");
        std::fs::create_dir_all(&home).unwrap();
        write(&home.join("config.toml"), "model = \"o3\"\n");
        write(&home.join("auth.json"), "{\"token\":\"secret\"}");
        write(&home.join("settings.json"), "{}");

        prepare_isolated_profile_dir(AgentProvider::AGENT_PROVIDER_CODEX, &home, Some(&home))
            .await
            .unwrap();

        assert!(!home.join("settings.json").is_symlink());
        assert!(home.join("auth.json").is_file());
        assert_eq!(
            std::fs::read_to_string(home.join("config.toml")).unwrap(),
            "model = \"o3\"\n"
        );
    }

    #[tokio::test]
    async fn missing_base_is_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let isolated = tmp.path().join("isolated");
        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_CODEX,
            &isolated,
            Some(&tmp.path().join("does-not-exist")),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(isolated.join("config.toml")).unwrap(),
            CODEX_CONFIG_TOML
        );
    }

    #[tokio::test]
    async fn codex_config_toml_is_created_once_and_never_clobbered() {
        let tmp = tempfile::tempdir().unwrap();
        let isolated = tmp.path().join("isolated");

        prepare_isolated_profile_dir(AgentProvider::AGENT_PROVIDER_CODEX, &isolated, None)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(isolated.join("config.toml")).unwrap(),
            CODEX_CONFIG_TOML
        );

        write(&isolated.join("config.toml"), "model = \"custom\"\n");
        prepare_isolated_profile_dir(AgentProvider::AGENT_PROVIDER_CODEX, &isolated, None)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(isolated.join("config.toml")).unwrap(),
            "model = \"custom\"\n"
        );
    }

    #[tokio::test]
    async fn antigravity_shares_gemini_entries_but_not_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        let gemini = tmp.path().join(".gemini");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(gemini.join("skills")).unwrap();
        write(&gemini.join("settings.json"), "{}");
        write(
            &gemini.join("oauth_creds.json"),
            "{\"access_token\":\"secret\"}",
        );
        write(
            &gemini.join("google_accounts.json"),
            "{\"active\":\"user@example.com\"}",
        );

        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &isolated,
            Some(&gemini),
        )
        .await
        .unwrap();

        let shared = isolated.join(ANTIGRAVITY_GEMINI_DIR);
        assert!(shared.is_dir());
        assert_eq!(
            symlink_target(&shared.join("settings.json")),
            gemini.join("settings.json")
        );
        assert_eq!(
            symlink_target(&shared.join("skills")),
            gemini.join("skills")
        );
        assert!(!shared.join("oauth_creds.json").exists());
        assert!(!shared.join("google_accounts.json").exists());
        assert!(!isolated.join("settings.json").exists());
    }

    #[tokio::test]
    async fn antigravity_base_directory_uses_nested_gemini_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("host-home");
        let gemini = home.join(".gemini");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(gemini.join("extensions")).unwrap();
        std::fs::create_dir_all(home.join("other")).unwrap();
        write(&gemini.join("settings.json"), "{}");
        write(
            &gemini.join("oauth_creds.json"),
            "{\"access_token\":\"secret\"}",
        );
        write(
            &gemini.join("google_accounts.json"),
            "{\"active\":\"a@b.c\"}",
        );

        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &isolated,
            Some(&home),
        )
        .await
        .unwrap();

        let shared = isolated.join(ANTIGRAVITY_GEMINI_DIR);
        assert!(shared.join("settings.json").is_symlink());
        assert!(shared.join("extensions").is_symlink());
        assert!(!shared.join("oauth_creds.json").exists());
        assert!(!shared.join("google_accounts.json").exists());
        assert!(!isolated.join("other").exists());
    }

    #[tokio::test]
    async fn antigravity_base_without_gemini_dir_links_top_level_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("agy-state");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(&base).unwrap();
        write(&base.join("settings.json"), "{}");
        write(&base.join("oauth_creds.json"), "{}");

        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &isolated,
            Some(&base),
        )
        .await
        .unwrap();

        assert!(isolated.join("settings.json").is_symlink());
        assert!(!isolated.join("oauth_creds.json").exists());
        assert!(!isolated.join(ANTIGRAVITY_GEMINI_DIR).exists());
    }

    #[tokio::test]
    async fn empty_provider_home_dir_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let isolated = tmp.path().join("isolated");
        prepare_isolated_profile_dir(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &isolated,
            Some(Path::new("")),
        )
        .await
        .unwrap();
        assert!(isolated.is_dir());
    }

    #[tokio::test]
    async fn tilde_prefixed_base_is_expanded_via_home() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let base = home.join(".claude");
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(&base).unwrap();
        write(&base.join("settings.json"), "{}");

        prepare_isolated_profile_dir_with_home(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &isolated,
            Some(Path::new("~/.claude")),
            Some(home.as_os_str()),
        )
        .await
        .unwrap();
        assert_eq!(
            symlink_target(&isolated.join("settings.json")),
            base.join("settings.json")
        );
    }

    #[tokio::test]
    async fn isolated_dir_is_private() {
        let tmp = tempfile::tempdir().unwrap();
        let isolated = tmp.path().join("isolated");
        std::fs::create_dir_all(&isolated).unwrap();
        std::fs::set_permissions(&isolated, std::fs::Permissions::from_mode(0o755)).unwrap();

        prepare_isolated_profile_dir(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE, &isolated, None)
            .await
            .unwrap();

        let mode = std::fs::metadata(&isolated).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn expands_leading_tilde_with_home() {
        let home = OsStr::new("/home/soramux");
        assert_eq!(
            expand_home_with(Path::new("~/.codex"), Some(home)),
            PathBuf::from("/home/soramux/.codex")
        );
        assert_eq!(
            expand_home_with(Path::new("~"), Some(home)),
            PathBuf::from("/home/soramux")
        );
        assert_eq!(
            expand_home_with(Path::new("/absolute/.codex"), Some(home)),
            PathBuf::from("/absolute/.codex")
        );
        assert_eq!(
            expand_home_with(Path::new("~/x"), None),
            PathBuf::from("~/x")
        );
    }
}
