//! Read-only workspace helpers backing `WorkspaceService.ListDirectory` / `ReadFile` /
//! `GetGitDiff` / `GetPrStatus`, confined to the session `working_dir` like ACP `fs/*`.

use std::io::{ErrorKind, Read as _};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use soramux_core::proto::{DirEntry, GetGitDiffResponse, GetPrStatusResponse, ReadFileResponse};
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
}
