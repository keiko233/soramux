// SPDX-License-Identifier: AGPL-3.0-or-later

//! Process-level checks for the fail-closed managed-agent auth guard.
//!
//! ADR 0015 §4.2: when `SORAMUX_MANAGED_AGENT` or `SORAMUX_SESSION_ID` is
//! non-empty and no session token is available, the CLI must exit `3`
//! (`Unauthenticated`) before opening any connection.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration-test harness: panic immediately on a broken fixture"
)]

use std::process::{Command, Output};

fn run(args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_soramux"));
    command.args(args);
    for key in [
        "SORAMUX_MANAGED_AGENT",
        "SORAMUX_SESSION_ID",
        "SORAMUX_SESSION_TOKEN",
        "SORAMUX_SOCKET",
        "SORAMUX_OUTPUT",
        "SORAMUX_CLUSTER_ID",
    ] {
        command.env_remove(key);
    }
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().expect("spawn soramux")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn managed_agent_without_token_exits_three() {
    let output = run(
        &["--socket", "/tmp/soramux-missing.sock", "msg", "list"],
        &[("SORAMUX_MANAGED_AGENT", "1"), ("SORAMUX_SESSION_ID", "s1")],
    );
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("session token expired"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn session_id_alone_without_token_exits_three() {
    let output = run(
        &["--socket", "/tmp/soramux-missing.sock", "ask", "why?"],
        &[("SORAMUX_SESSION_ID", "s1")],
    );
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
}

#[test]
fn cluster_pair_cleared_token_still_fails_closed() {
    // `cluster pair` clears `options.token`; managed agents must not pair over the
    // anonymous operator socket.
    let output = run(
        &[
            "--socket",
            "/tmp/soramux-missing.sock",
            "cluster",
            "pair",
            "--endpoint",
            "https://peer.invalid",
        ],
        &[("SORAMUX_MANAGED_AGENT", "1")],
    );
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
}

#[test]
fn unauthenticated_operator_falls_through_to_transport_error() {
    // No managed markers: the guard allows the operator socket path, then the
    // missing daemon maps to the shipped unreachable exit code `9`.
    let output = run(
        &["--socket", "/tmp/soramux-missing.sock", "msg", "list"],
        &[],
    );
    assert_ne!(output.status.code(), Some(3), "{}", stderr(&output));
}

#[test]
fn invalid_input_json_exits_two_before_connecting() {
    let output = run(
        &[
            "--socket",
            "/tmp/soramux-missing.sock",
            "delegate",
            "--input-json",
            "{not json}",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));

    let output = run(
        &[
            "--socket",
            "/tmp/soramux-missing.sock",
            "ask",
            "--input-json",
            r#"{"question": 7}"#,
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
}

#[test]
fn input_json_from_stdin_is_accepted() {
    // Parse succeeds; the command then fails at the transport boundary (not 2).
    let mut command = Command::new(env!("CARGO_BIN_EXE_soramux"));
    command.args([
        "--socket",
        "/tmp/soramux-missing.sock",
        "delegate",
        "--input-json",
        "-",
        "--session",
        "session-1",
    ]);
    command.env_remove("SORAMUX_MANAGED_AGENT");
    command.env_remove("SORAMUX_SESSION_ID");
    command.env_remove("SORAMUX_SESSION_TOKEN");
    command.env_remove("SORAMUX_SOCKET");
    command.stdin(std::process::Stdio::piped());
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    let mut child = command.spawn().expect("spawn soramux");
    {
        use std::io::Write as _;
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(br#"{"prompt":"from stdin"}"#)
            .expect("write stdin");
    }
    let output = child.wait_with_output().expect("wait");
    assert_ne!(output.status.code(), Some(2), "{}", stderr(&output));
    assert_ne!(output.status.code(), Some(3), "{}", stderr(&output));
}
