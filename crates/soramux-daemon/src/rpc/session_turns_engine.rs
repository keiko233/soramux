//! Zero-pollution Git turn snapshot/restore engine, cross-provider handoff digest synthesizer,
//! and auxiliary session text generator (ADR 0017).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use soramux_core::proto::{AcpUpdate, GenerateSessionTextResponse, GeneratedTextKind, Session};
use tokio::process::Command;

use crate::error::{DaemonError, DaemonResult};

/// Maximum single-file size (32 MiB) included in zero-pollution turn checkpoints (Spec 02 §2.1).
const MAX_CHECKPOINT_BLOB_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum character length of `SessionCheckpoint.prompt_excerpt`.
pub(crate) const PROMPT_EXCERPT_MAX_CHARS: usize = 160;
/// Maximum character budget for synthesized cross-provider handoff packets.
const MAX_HANDOFF_SUMMARY_CHARS: usize = 12_000;

/// Output of a zero-pollution Git tree + ref checkpoint capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitSnapshotOutcome {
    pub(crate) tree_oid: String,
    pub(crate) commit_oid: String,
    pub(crate) ref_name: String,
    pub(crate) files_changed: u32,
    pub(crate) insertions: u32,
    pub(crate) deletions: u32,
}

/// RAII cleanup guard ensuring temporary Git index files never linger on disk.
struct TempIndexGuard {
    path: PathBuf,
}

impl TempIndexGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempIndexGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let mut lock = self.path.as_os_str().to_os_string();
        lock.push(".lock");
        let _ = std::fs::remove_file(PathBuf::from(lock));
    }
}

/// Extracts the first [`PROMPT_EXCERPT_MAX_CHARS`] single-line characters of a prompt.
pub(crate) fn make_prompt_excerpt(raw: &str) -> String {
    let cleaned = strip_soramux_xml_blocks(raw);
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (count, ch) in collapsed.chars().enumerate() {
        if count >= PROMPT_EXCERPT_MAX_CHARS {
            break;
        }
        out.push(ch);
    }
    out
}

/// Strips internal `<soramux_context>...</soramux_context>` / `<soramux_fork_handoff>...</soramux_fork_handoff>` blocks.
pub(crate) fn strip_soramux_xml_blocks(raw: &str) -> String {
    let mut current = raw.to_owned();
    for tag in ["soramux_context", "soramux_fork_handoff"] {
        let open = format!("<{tag}");
        let close = format!("</{tag}>");
        while let Some(start) = current.find(&open) {
            if let Some(rel_end) = current[start..].find(&close) {
                let end = start + rel_end + close.len();
                current.replace_range(start..end, "");
            } else {
                break;
            }
        }
    }
    current.trim().to_owned()
}

async fn run_git(
    working_dir: &Path,
    temp_index: Option<&Path>,
    args: &[&str],
) -> DaemonResult<std::process::Output> {
    let mut cmd = Command::new("git");
    cmd.current_dir(working_dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "soramux")
        .env("GIT_AUTHOR_EMAIL", "checkpoint@soramux.local")
        .env("GIT_COMMITTER_NAME", "soramux")
        .env("GIT_COMMITTER_EMAIL", "checkpoint@soramux.local");
    if let Some(idx) = temp_index {
        cmd.env("GIT_INDEX_FILE", idx);
    }
    cmd.output()
        .await
        .map_err(|error| DaemonError::Internal(format!("git {}: {error}", args.join(" "))))
}

async fn run_git_checked(
    working_dir: &Path,
    temp_index: Option<&Path>,
    args: &[&str],
) -> DaemonResult<String> {
    let output = run_git(working_dir, temp_index, args).await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(DaemonError::Internal(format!(
            "git {} failed: {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Resolves `<git_dir>` if `working_dir` is inside a valid Git working tree, else returns `None`.
pub(crate) async fn resolve_git_dir(working_dir: &Path) -> Option<PathBuf> {
    if !tokio::fs::metadata(working_dir)
        .await
        .is_ok_and(|meta| meta.is_dir())
    {
        return None;
    }
    let inside = run_git(working_dir, None, &["rev-parse", "--is-inside-work-tree"])
        .await
        .ok()?;
    if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
        return None;
    }
    let git_dir_out = run_git(working_dir, None, &["rev-parse", "--git-dir"])
        .await
        .ok()?;
    if !git_dir_out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&git_dir_out.stdout)
        .trim()
        .to_owned();
    if raw.is_empty() {
        return None;
    }
    let path = Path::new(&raw);
    if path.is_absolute() {
        Some(path.to_path_buf())
    } else {
        Some(working_dir.join(path))
    }
}

/// Finds untracked or modified working-tree files exceeding [`MAX_CHECKPOINT_BLOB_BYTES`] so they
/// can be excluded from `git add -A` on the temporary index.
async fn oversized_path_excludes(working_dir: &Path, temp_index: &Path) -> Vec<String> {
    let Ok(output) = run_git(
        working_dir,
        Some(temp_index),
        &["status", "--porcelain=v1", "-z", "-uall"],
    )
    .await
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let mut excludes = Vec::new();
    let entries: Vec<&[u8]> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|slice| !slice.is_empty())
        .collect();
    let mut idx = 0;
    while idx < entries.len() {
        let entry = entries[idx];
        idx += 1;
        if entry.len() < 4 {
            continue;
        }
        let status = &entry[..2];
        let rel = String::from_utf8_lossy(&entry[3..]).into_owned();
        if (status[0] == b'R' || status[0] == b'C') && idx < entries.len() {
            // In `-z` mode, rename/copy carries the original path in the next NUL field.
            idx += 1;
        }
        if rel.is_empty() || rel.starts_with(".worktree/") || rel == ".worktree" {
            continue;
        }
        let full = working_dir.join(&rel);
        if let Ok(meta) = tokio::fs::metadata(&full).await
            && meta.is_file()
            && meta.len() > MAX_CHECKPOINT_BLOB_BYTES
        {
            excludes.push(format!(":(exclude){rel}"));
        }
    }
    excludes
}

async fn prepare_temp_index(working_dir: &Path, git_dir: &Path) -> DaemonResult<TempIndexGuard> {
    let temp_path = git_dir.join(format!("soramux-ckpt-{}.idx", uuid::Uuid::now_v7()));
    let guard = TempIndexGuard::new(temp_path);
    let real_index = git_dir.join("index");
    if tokio::fs::metadata(&real_index)
        .await
        .is_ok_and(|meta| meta.is_file())
    {
        tokio::fs::copy(&real_index, guard.path())
            .await
            .map_err(|error| DaemonError::Internal(format!("copy git index: {error}")))?;
    } else {
        run_git_checked(working_dir, Some(guard.path()), &["read-tree", "--empty"]).await?;
    }
    Ok(guard)
}

/// Computes `(files_changed, insertions, deletions)` between two Git tree OIDs.
pub(crate) async fn diff_tree_numstat(
    working_dir: &Path,
    from_tree_oid: &str,
    to_tree_oid: &str,
) -> DaemonResult<(u32, u32, u32)> {
    if from_tree_oid.is_empty() || to_tree_oid.is_empty() || from_tree_oid == to_tree_oid {
        return Ok((0, 0, 0));
    }
    let out = run_git_checked(
        working_dir,
        None,
        &["diff-tree", "-r", "--numstat", from_tree_oid, to_tree_oid],
    )
    .await?;
    let mut files_changed: u32 = 0;
    let mut insertions: u32 = 0;
    let mut deletions: u32 = 0;
    for line in out.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let Some(ins_raw) = parts.next() else {
            continue;
        };
        let Some(del_raw) = parts.next() else {
            continue;
        };
        if parts.next().is_none() {
            continue;
        }
        files_changed = files_changed.saturating_add(1);
        if let Ok(ins) = ins_raw.parse::<u32>() {
            insertions = insertions.saturating_add(ins);
        }
        if let Ok(del) = del_raw.parse::<u32>() {
            deletions = deletions.saturating_add(del);
        }
    }
    Ok((files_changed, insertions, deletions))
}

/// Captures a zero-pollution Git tree + commit snapshot pinned under
/// `refs/soramux/checkpoints/<session_id>/...` without touching `HEAD`, user index, or `git stash`.
pub(crate) async fn capture_git_snapshot(
    working_dir: &Path,
    session_id: &str,
    turn_number: u32,
    phase: &str,
    prev_tree_oid: Option<&str>,
    prev_commit_oid: Option<&str>,
    now_unix_ms: i64,
) -> DaemonResult<Option<GitSnapshotOutcome>> {
    let Some(git_dir) = resolve_git_dir(working_dir).await else {
        return Ok(None);
    };
    let guard = prepare_temp_index(working_dir, &git_dir).await?;
    let oversized = oversized_path_excludes(working_dir, guard.path()).await;

    let mut add_args: Vec<String> = vec![
        "add".to_owned(),
        "-A".to_owned(),
        "--".to_owned(),
        ".".to_owned(),
        ":(exclude).worktree".to_owned(),
        ":(exclude).soramux-attachments".to_owned(),
    ];
    add_args.extend(oversized);
    let add_refs: Vec<&str> = add_args.iter().map(String::as_str).collect();
    run_git_checked(working_dir, Some(guard.path()), &add_refs).await?;

    let tree_oid = run_git_checked(working_dir, Some(guard.path()), &["write-tree"]).await?;
    let message = format!("soramux checkpoint {session_id} turn {turn_number} ({phase})");
    let commit_oid = if let Some(parent) = prev_commit_oid.filter(|oid| !oid.is_empty()) {
        run_git_checked(
            working_dir,
            Some(guard.path()),
            &["commit-tree", &tree_oid, "-p", parent, "-m", &message],
        )
        .await?
    } else {
        run_git_checked(
            working_dir,
            Some(guard.path()),
            &["commit-tree", &tree_oid, "-m", &message],
        )
        .await?
    };

    let ref_leaf = if phase == "pre_rewind" {
        format!("{turn_number}-pre_rewind-{now_unix_ms}")
    } else {
        format!("{turn_number}-{phase}")
    };
    let ref_name = format!("refs/soramux/checkpoints/{session_id}/{ref_leaf}");
    run_git_checked(working_dir, None, &["update-ref", &ref_name, &commit_oid]).await?;

    let (files_changed, insertions, deletions) = match prev_tree_oid {
        Some(prev) if !prev.is_empty() => diff_tree_numstat(working_dir, prev, &tree_oid).await?,
        _ => (0, 0, 0),
    };

    Ok(Some(GitSnapshotOutcome {
        tree_oid,
        commit_oid,
        ref_name,
        files_changed,
        insertions,
        deletions,
    }))
}

/// Restores `working_dir` from `current_tree_oid` to `target_tree_oid` using an isolated temporary
/// index (`git read-tree <current>` -> `git read-tree --reset -u <target>`), preserving `.git/`,
/// `.worktree/`, `.soramux-attachments/`, `.gitignore`d caches, `HEAD`, and the user's real index.
pub(crate) async fn restore_git_tree(
    working_dir: &Path,
    current_tree_oid: &str,
    target_tree_oid: &str,
) -> DaemonResult<()> {
    if target_tree_oid.trim().is_empty() {
        return Err(DaemonError::precondition(
            "target checkpoint does not contain a Git tree snapshot",
        ));
    }
    let git_dir = resolve_git_dir(working_dir).await.ok_or_else(|| {
        DaemonError::precondition("session working_dir is not a Git repository or worktree")
    })?;
    let temp_path = git_dir.join(format!("soramux-restore-{}.idx", uuid::Uuid::now_v7()));
    let guard = TempIndexGuard::new(temp_path);

    if current_tree_oid.trim().is_empty() {
        run_git_checked(working_dir, Some(guard.path()), &["read-tree", "--empty"]).await?;
    } else {
        run_git_checked(
            working_dir,
            Some(guard.path()),
            &["read-tree", current_tree_oid],
        )
        .await?;
    }
    run_git_checked(
        working_dir,
        Some(guard.path()),
        &["read-tree", "--reset", "-u", target_tree_oid],
    )
    .await?;
    Ok(())
}

/// Materializes `target_tree_oid` into a freshly created worktree (`working_dir`) by capturing
/// its current tree on a temporary index first, then resetting to `target_tree_oid`.
pub(crate) async fn seed_worktree_from_tree(
    working_dir: &Path,
    session_id: &str,
    target_tree_oid: &str,
    now_unix_ms: i64,
) -> DaemonResult<()> {
    if target_tree_oid.trim().is_empty() {
        return Ok(());
    }
    let current = capture_git_snapshot(
        working_dir,
        session_id,
        0,
        "fork_seed",
        None,
        None,
        now_unix_ms,
    )
    .await?;
    let current_oid = current
        .as_ref()
        .map_or("", |snapshot| snapshot.tree_oid.as_str());
    restore_git_tree(working_dir, current_oid, target_tree_oid).await
}

#[derive(Debug, Default)]
struct ParsedTranscriptDigest {
    user_prompts: Vec<String>,
    assistant_messages: Vec<String>,
    plan_items: Vec<String>,
    touched_files: BTreeSet<String>,
}

fn extract_chunk_text(value: &serde_json::Value) -> Option<String> {
    let content = value.get("content")?;
    if content.get("type")?.as_str()? == "text" {
        content.get("text")?.as_str().map(str::to_owned)
    } else {
        None
    }
}

fn parse_transcript_digest(updates: &[AcpUpdate]) -> ParsedTranscriptDigest {
    let mut digest = ParsedTranscriptDigest::default();
    let mut last_kind = String::new();
    let mut last_msg_id = String::new();

    for update in updates {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&update.update_json) else {
            continue;
        };
        let kind = val
            .get("sessionUpdate")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(update.kind.as_str());
        match kind {
            "user_message_chunk" => {
                let Some(text) = extract_chunk_text(&val) else {
                    continue;
                };
                let msg_id = val
                    .get("messageId")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if last_kind == "user" && !msg_id.is_empty() && last_msg_id == msg_id {
                    if let Some(prev) = digest.user_prompts.last_mut() {
                        prev.push_str(&text);
                    }
                } else {
                    digest.user_prompts.push(text);
                }
                "user".clone_into(&mut last_kind);
                msg_id.clone_into(&mut last_msg_id);
            }
            "agent_message_chunk" => {
                let Some(text) = extract_chunk_text(&val) else {
                    continue;
                };
                let msg_id = val
                    .get("messageId")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if last_kind == "assistant" && (msg_id.is_empty() || last_msg_id == msg_id) {
                    if let Some(prev) = digest.assistant_messages.last_mut() {
                        prev.push_str(&text);
                    }
                } else {
                    digest.assistant_messages.push(text);
                }
                "assistant".clone_into(&mut last_kind);
                msg_id.clone_into(&mut last_msg_id);
            }
            "plan" => {
                if let Some(entries) = val.get("entries").and_then(serde_json::Value::as_array) {
                    digest.plan_items.clear();
                    for entry in entries {
                        let status = entry
                            .get("status")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("pending");
                        let content = entry
                            .get("content")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        if !content.trim().is_empty() {
                            digest
                                .plan_items
                                .push(format!("[{status}] {}", content.trim()));
                        }
                    }
                }
            }
            "tool_call" | "tool_call_update" => {
                if let Some(locations) = val.get("locations").and_then(serde_json::Value::as_array)
                {
                    for loc in locations {
                        if let Some(path) = loc.get("path").and_then(serde_json::Value::as_str)
                            && !path.trim().is_empty()
                        {
                            digest.touched_files.insert(path.trim().to_owned());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    digest
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// Synthesizes a portable cross-provider handoff summary packet from a source session's transcript
/// up to an optional checkpoint boundary (ADR 0017 §4).
pub(crate) async fn synthesize_handoff_summary(
    source: &Session,
    updates: &[AcpUpdate],
    checkpoint_id: &str,
    is_side_chat: bool,
) -> String {
    let digest = parse_transcript_digest(updates);
    let working_dir = Path::new(&source.working_dir);
    let git_status = if resolve_git_dir(working_dir).await.is_some() {
        run_git_checked(working_dir, None, &["status", "--short"])
            .await
            .unwrap_or_default()
    } else {
        String::new()
    };

    let mut sections = Vec::new();
    sections.push(format!(
        "<soramux_fork_handoff source_session_id=\"{}\" source_provider=\"{}\" checkpoint_id=\"{}\" side_chat=\"{}\">",
        source.session_id,
        if source.provider_id.is_empty() {
            "agent"
        } else {
            source.provider_id.as_str()
        },
        checkpoint_id,
        is_side_chat
    ));
    if is_side_chat {
        sections.push(
            "## Mode: Ephemeral Read-Only /side Thread\nAnswer questions and inspect context without modifying workspace files."
                .to_owned(),
        );
    }
    sections.push(format!(
        "## Source Session\n- Title: {}\n- Branch: {}",
        source.title,
        if source.git_branch.is_empty() {
            "(default)"
        } else {
            source.git_branch.as_str()
        }
    ));

    if !digest.user_prompts.is_empty() || !digest.assistant_messages.is_empty() {
        let mut turns = String::from("## Conversation Summary");
        let max_turns = digest
            .user_prompts
            .len()
            .max(digest.assistant_messages.len());
        let start = max_turns.saturating_sub(6);
        for idx in start..max_turns {
            if let Some(user) = digest.user_prompts.get(idx) {
                let cleaned = strip_soramux_xml_blocks(user);
                if !cleaned.is_empty() {
                    let _ = write!(
                        turns,
                        "\n- User (Turn {}): {}",
                        idx + 1,
                        truncate_chars(&cleaned, 600)
                    );
                }
            }
            if let Some(assistant) = digest.assistant_messages.get(idx) {
                let trimmed = assistant.trim();
                if !trimmed.is_empty() {
                    let _ = write!(
                        turns,
                        "\n- Assistant (Turn {}): {}",
                        idx + 1,
                        truncate_chars(trimmed, 800)
                    );
                }
            }
        }
        sections.push(turns);
    }

    if !digest.plan_items.is_empty() {
        sections.push(format!(
            "## Latest Plan\n{}",
            digest
                .plan_items
                .iter()
                .map(|item| format!("- {item}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }

    if !digest.touched_files.is_empty() {
        let files: Vec<String> = digest
            .touched_files
            .iter()
            .take(25)
            .map(|p| format!("- {p}"))
            .collect();
        sections.push(format!("## Referenced Files\n{}", files.join("\n")));
    }

    if !git_status.trim().is_empty() {
        sections.push(format!(
            "## Workspace Git Status\n```\n{}\n```",
            truncate_chars(git_status.trim(), 1_500)
        ));
    }

    sections.push("</soramux_fork_handoff>".to_owned());
    let joined = sections.join("\n\n");
    truncate_chars(&joined, MAX_HANDOFF_SUMMARY_CHARS)
}

/// Checks whether the latest assistant transcript message emitted the `/goal` completion marker.
pub(crate) fn transcript_signals_goal_complete(updates: &[AcpUpdate]) -> bool {
    let digest = parse_transcript_digest(updates);
    digest.assistant_messages.last().is_some_and(|msg| {
        let upper = msg.to_ascii_uppercase();
        upper.contains("[GOAL_COMPLETE]") || upper.contains("<GOAL_COMPLETE>")
    })
}

fn infer_change_prefix(intent: &str) -> &'static str {
    let lower = intent.to_ascii_lowercase();
    let has_word = |candidates: &[&str]| {
        lower
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .any(|token| candidates.contains(&token))
    };
    if has_word(&[
        "fix",
        "bug",
        "bugfix",
        "crash",
        "error",
        "regression",
        "hotfix",
    ]) {
        "fix"
    } else if has_word(&["refactor", "cleanup", "restructure", "simplify"]) {
        "refactor"
    } else if has_word(&["doc", "docs", "readme", "adr"]) {
        "docs"
    } else if has_word(&["test", "tests", "coverage"]) {
        "test"
    } else {
        "feat"
    }
}

fn sanitize_slug(input: &str, max_len: usize) -> String {
    let mut slug = String::new();
    let mut prev_dash = true;
    for ch in input.chars() {
        if slug.len() >= max_len {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "session-changes".to_owned()
    } else {
        slug
    }
}

fn clean_intent_phrase(raw: &str) -> String {
    let stripped = strip_soramux_xml_blocks(raw);
    let first_line = stripped
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let mut words = Vec::new();
    for token in first_line.split_whitespace() {
        if token.starts_with("[Image:") || token.starts_with("[File:") {
            continue;
        }
        let cleaned = token.trim_matches(|ch: char| matches!(ch, '#' | '*' | '`' | '"' | '\''));
        if !cleaned.is_empty() {
            words.push(cleaned);
        }
    }
    words.join(" ")
}

fn parse_porcelain_paths(porcelain: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for line in porcelain.lines() {
        let raw_path = if line.as_bytes().get(2) == Some(&b' ') {
            line.get(3..).unwrap_or_default().trim()
        } else if let Some((_, rest)) = line.trim_start().split_once(' ') {
            rest.trim()
        } else {
            continue;
        };
        let path = raw_path
            .rsplit_once(" -> ")
            .map_or(raw_path, |(_, dst)| dst)
            .trim_matches('"');
        if !path.is_empty() && !path.starts_with(".worktree/") {
            paths.push(path.to_owned());
        }
    }
    paths
}

fn infer_commit_scope(changed_paths: &[String]) -> Option<String> {
    let mut scopes = BTreeSet::new();
    for path in changed_paths {
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() >= 2 && (parts[0] == "crates" || parts[0] == "packages") {
            let scope = parts[1].trim_start_matches("soramux-");
            if !scope.is_empty() {
                scopes.insert(scope.to_owned());
            }
        } else if parts.first() == Some(&"docs") {
            scopes.insert("docs".to_owned());
        } else if parts.first() == Some(&"proto") {
            scopes.insert("proto".to_owned());
        }
    }
    if scopes.len() == 1 {
        scopes.into_iter().next()
    } else {
        None
    }
}

/// Deterministic + Git-backed auxiliary generator for `SESSION_TITLE`, `COMMIT_MESSAGE`,
/// `PR_DESCRIPTION`, and `BRANCH_NAME` (ADR 0017 §5.1).
#[expect(
    clippy::too_many_lines,
    reason = "single dispatch table over the four GeneratedTextKind variants sharing git/transcript context"
)]
pub(crate) async fn generate_session_text(
    session: &Session,
    updates: &[AcpUpdate],
    kind: GeneratedTextKind,
) -> DaemonResult<GenerateSessionTextResponse> {
    if kind == GeneratedTextKind::GENERATED_TEXT_KIND_UNSPECIFIED {
        return Err(DaemonError::invalid(
            "kind must be one of SESSION_TITLE, COMMIT_MESSAGE, PR_DESCRIPTION, or BRANCH_NAME",
        ));
    }

    let digest = parse_transcript_digest(updates);
    let primary_prompt = digest
        .user_prompts
        .first()
        .map(|s| clean_intent_phrase(s))
        .filter(|s| !s.is_empty());
    let latest_prompt = digest
        .user_prompts
        .last()
        .map(|s| clean_intent_phrase(s))
        .filter(|s| !s.is_empty());
    let intent = latest_prompt
        .or_else(|| primary_prompt.clone())
        .or_else(|| {
            let t = clean_intent_phrase(&session.title);
            (!t.is_empty()).then_some(t)
        })
        .unwrap_or_else(|| "update workspace changes".to_owned());

    let working_dir = Path::new(&session.working_dir);
    let is_git = resolve_git_dir(working_dir).await.is_some();
    let porcelain = if is_git {
        run_git(working_dir, None, &["status", "--porcelain=v1", "-uall"])
            .await
            .ok()
            .filter(|o| o.status.success())
            .map_or_default(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim_end_matches(['\r', '\n'])
                    .to_owned()
            })
    } else {
        String::new()
    };
    let diff_stat = if is_git {
        run_git(working_dir, None, &["diff", "HEAD", "--stat"])
            .await
            .ok()
            .filter(|o| o.status.success())
            .map_or_default(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    } else {
        String::new()
    };
    let recent_commits = if is_git {
        run_git(working_dir, None, &["log", "--oneline", "-n", "5"])
            .await
            .ok()
            .filter(|o| o.status.success())
            .map_or_default(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    } else {
        String::new()
    };

    let changed_paths = parse_porcelain_paths(&porcelain);
    let prefix = infer_change_prefix(&intent);
    let scope = infer_commit_scope(&changed_paths);

    match kind {
        GeneratedTextKind::GENERATED_TEXT_KIND_SESSION_TITLE => {
            let base = primary_prompt.unwrap_or_else(|| {
                if changed_paths.is_empty() {
                    intent.clone()
                } else {
                    format!(
                        "Update {}",
                        changed_paths
                            .iter()
                            .take(2)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            });
            let mut chars = base.chars();
            let capitalized = match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => "Untitled session".to_owned(),
            };
            Ok(GenerateSessionTextResponse {
                title: truncate_chars(capitalized.trim_end_matches('.'), 60),
                body: String::new(),
                ..Default::default()
            })
        }
        GeneratedTextKind::GENERATED_TEXT_KIND_BRANCH_NAME => {
            let stripped_intent = intent
                .trim_start_matches(|c: char| !c.is_ascii_alphabetic())
                .split_whitespace()
                .skip_while(|word| {
                    matches!(
                        word.to_ascii_lowercase().as_str(),
                        "feat" | "fix" | "refactor" | "docs" | "test" | "please" | "can" | "you"
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            let slug_source = if stripped_intent.is_empty() {
                &intent
            } else {
                &stripped_intent
            };
            let slug = sanitize_slug(slug_source, 44);
            Ok(GenerateSessionTextResponse {
                title: format!("{prefix}/{slug}"),
                body: String::new(),
                ..Default::default()
            })
        }
        GeneratedTextKind::GENERATED_TEXT_KIND_COMMIT_MESSAGE => {
            let summary_raw = intent.trim_end_matches('.').to_ascii_lowercase();
            let header_prefix = match &scope {
                Some(s) => format!("{prefix}({s}): "),
                None => format!("{prefix}: "),
            };
            let budget = 72_usize.saturating_sub(header_prefix.len()).max(20);
            let subject = format!("{header_prefix}{}", truncate_chars(&summary_raw, budget));

            let mut body_lines = Vec::new();
            if !changed_paths.is_empty() {
                body_lines.push("Changed files:".to_owned());
                for path in changed_paths.iter().take(12) {
                    body_lines.push(format!("- {path}"));
                }
            }
            if !diff_stat.is_empty() {
                if !body_lines.is_empty() {
                    body_lines.push(String::new());
                }
                body_lines.push(diff_stat);
            }
            Ok(GenerateSessionTextResponse {
                title: subject,
                body: body_lines.join("\n"),
                ..Default::default()
            })
        }
        GeneratedTextKind::GENERATED_TEXT_KIND_PR_DESCRIPTION => {
            let summary_raw = intent.trim_end_matches('.');
            let title = match &scope {
                Some(s) => format!("{prefix}({s}): {}", truncate_chars(summary_raw, 56)),
                None => format!("{prefix}: {}", truncate_chars(summary_raw, 62)),
            };
            let mut body_parts = vec![format!("## Summary\n\n- {intent}")];
            if let Some(last_assistant) = digest.assistant_messages.last() {
                let excerpt = truncate_chars(last_assistant.trim(), 500);
                if !excerpt.is_empty() {
                    body_parts.push(format!("## Implementation Notes\n\n{excerpt}"));
                }
            }
            if !changed_paths.is_empty() {
                let files = changed_paths
                    .iter()
                    .take(15)
                    .map(|p| format!("- `{p}`"))
                    .collect::<Vec<_>>()
                    .join("\n");
                body_parts.push(format!("## Changed Files\n\n{files}"));
            } else if !diff_stat.is_empty() {
                body_parts.push(format!("## Diff Stat\n\n```\n{diff_stat}\n```"));
            }
            if !recent_commits.is_empty() {
                body_parts.push(format!("## Recent Commits\n\n```\n{recent_commits}\n```"));
            }
            Ok(GenerateSessionTextResponse {
                title,
                body: body_parts.join("\n\n"),
                ..Default::default()
            })
        }
        GeneratedTextKind::GENERATED_TEXT_KIND_UNSPECIFIED => unreachable!("checked above"),
    }
}
