//! Multi-account env isolation through the real `HostDriver` spawn path
//! (docs/architecture/runtime-isolation.md#multi-account-env-isolation).
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test helpers outside #[test] fns panic on setup failure"
)]

use std::collections::BTreeMap;
use std::path::Path;

use tokio::io::AsyncReadExt as _;

use soramux_core::proto::{AgentProvider, AgentTransport};
use soramux_core::runtime::{
    AccountEnvSpec, EMPTY_ENV, RuntimeDriver as _, SpawnSpec, build_sanitized_env,
};
use soramux_runtime::host::{HostDriver, HostProcess};

/// The daemon's ambient environment, including credentials that must never leak.
fn host_env(key: &str) -> Option<String> {
    match key {
        "PATH" => Some("/usr/bin:/bin".to_owned()),
        "HOME" => Some("/home/daemon".to_owned()),
        "ANTHROPIC_API_KEY" => Some("sk-ant-HOST-LEAK".to_owned()),
        "OPENAI_API_KEY" => Some("sk-openai-HOST-LEAK".to_owned()),
        "CLAUDE_CONFIG_DIR" => Some("/home/daemon/.claude".to_owned()),
        "CODEX_HOME" => Some("/home/daemon/.codex".to_owned()),
        "XDG_CONFIG_HOME" => Some("/home/daemon/.config".to_owned()),
        _ => None,
    }
}

/// Spawns `sh -c script` as an ACP-transport agent and returns its stdout.
async fn run_agent(env: BTreeMap<String, String>, cwd: &Path, script: &str) -> String {
    let driver = HostDriver::new();
    let spec = SpawnSpec {
        argv: vec!["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned()],
        cwd: cwd.to_path_buf(),
        env,
        transport: AgentTransport::AGENT_TRANSPORT_ACP,
        pty_size: (80, 24),
    };
    let HostProcess::Acp(mut proc) = driver.spawn_agent(spec).await.unwrap() else {
        panic!("expected ACP process");
    };
    let mut out = String::new();
    proc.stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .await
        .unwrap();
    assert!(proc.child.wait().await.unwrap().success());
    driver.teardown(HostProcess::Acp(proc)).await.unwrap();
    out
}

#[tokio::test]
async fn two_profiles_never_see_each_other_or_host_credentials() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("profiles/claude-work");
    let personal = tmp.path().join("profiles/codex-personal");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&personal).unwrap();
    std::fs::write(work.join(".credentials.json"), "WORK-CREDENTIAL").unwrap();
    std::fs::write(personal.join("auth.json"), "PERSONAL-CREDENTIAL").unwrap();

    let mut work_extra = BTreeMap::new();
    work_extra.insert("ANTHROPIC_API_KEY".to_owned(), "sk-ant-WORK".to_owned());
    let work_env = build_sanitized_env(
        &AccountEnvSpec {
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            isolated_config_dir: Some(&work),
            runner_env: &EMPTY_ENV,
            override_env: &EMPTY_ENV,
            extra_env: &work_extra,
            soramux_env: None,
            node_bin_dir: None,
            soramux_bin_dir: None,
            provider_slug: None,
            config_dir_env: None,
            is_macos: false,
        },
        host_env,
    );
    let mut personal_extra = BTreeMap::new();
    personal_extra.insert("OPENAI_API_KEY".to_owned(), "sk-openai-PERSONAL".to_owned());
    let personal_env = build_sanitized_env(
        &AccountEnvSpec {
            provider: AgentProvider::AGENT_PROVIDER_CODEX,
            isolated_config_dir: Some(&personal),
            runner_env: &EMPTY_ENV,
            override_env: &EMPTY_ENV,
            extra_env: &personal_extra,
            soramux_env: None,
            node_bin_dir: None,
            soramux_bin_dir: None,
            provider_slug: None,
            config_dir_env: None,
            is_macos: false,
        },
        host_env,
    );

    let script_work = r#"env; printf 'CRED=%s\n' "$(cat "$CLAUDE_CONFIG_DIR/.credentials.json")""#;
    let script_personal = r#"env; printf 'CRED=%s\n' "$(cat "$CODEX_HOME/auth.json")""#;
    let (work_out, personal_out) = tokio::join!(
        run_agent(work_env, tmp.path(), script_work),
        run_agent(personal_env, tmp.path(), script_personal),
    );

    let vars = |out: &str| -> BTreeMap<String, String> {
        out.lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    };
    let w = vars(&work_out);
    let p = vars(&personal_out);

    assert_eq!(w["CLAUDE_CONFIG_DIR"], work.to_string_lossy());
    assert_eq!(w["ANTHROPIC_API_KEY"], "sk-ant-WORK");
    assert_eq!(w["CRED"], "WORK-CREDENTIAL");
    assert!(!w.contains_key("OPENAI_API_KEY"));
    assert!(!w.contains_key("CODEX_HOME"));
    assert!(!w.contains_key("XDG_CONFIG_HOME"));

    assert_eq!(p["CODEX_HOME"], personal.to_string_lossy());
    assert_eq!(p["OPENAI_API_KEY"], "sk-openai-PERSONAL");
    assert_eq!(p["CRED"], "PERSONAL-CREDENTIAL");
    assert!(!p.contains_key("ANTHROPIC_API_KEY"));
    assert!(!p.contains_key("CLAUDE_CONFIG_DIR"));

    for (out, other_dir, other_secret) in [
        (&work_out, &personal, "PERSONAL"),
        (&personal_out, &work, "WORK"),
    ] {
        assert!(!out.contains("HOST-LEAK"), "{out}");
        assert!(!out.contains("/home/daemon/."), "{out}");
        assert!(!out.contains(&*other_dir.to_string_lossy()), "{out}");
        assert!(!out.contains(other_secret), "{out}");
    }
}
