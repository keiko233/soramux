//! Minimal `git` CLI runner shared by the worktree manager and workspace helpers.
//!
//! These are daemon-side management commands (not agent helpers), so they inherit the
//! daemon environment but never prompt (`GIT_TERMINAL_PROMPT=0`) and use a stable locale.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::RuntimeError;

/// Upper bound for a single git invocation.
const GIT_TIMEOUT: Duration = Duration::from_secs(300);

/// Output of a successful git invocation.
pub(crate) struct GitOutput {
    pub(crate) stdout: String,
}

/// Runs `git -C <dir> <args…>` and returns stdout, failing on a non-zero exit.
pub(crate) async fn git<I, S>(dir: &Path, args: I) -> Result<GitOutput, RuntimeError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<std::ffi::OsString> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    let display = args
        .iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(&args)
        .env("GIT_TERMINAL_PROMPT", "0")
        // Read-only analysis (analyze/prune dry-run) must not refresh index stat caches.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(GIT_TIMEOUT, cmd.output())
        .await
        .map_err(|_| RuntimeError::Timeout(GIT_TIMEOUT))?
        .map_err(|e| RuntimeError::io(format!("spawn `git {display}`"), e))?;
    if !output.status.success() {
        return Err(RuntimeError::Git {
            args: display,
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(GitOutput {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
    })
}
