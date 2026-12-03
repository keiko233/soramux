//! Phase 2 Workstream 4: quota cache/backoff and incremental usage-log scanning
//! (docs/SPEC.md §2.2, §5, §8).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests panic on unexpected failures"
)]

mod common;

use std::io::Write as _;
use std::path::Path;

use common::TestDaemon;
use connectrpc::ErrorCode;
use soramux_proto::v1::{
    AccountProfile, AgentProvider, CreateAccountProfileRequest, GetUsageSummaryRequest,
    ListAccountsRequest, RefreshQuotaRequest, UpdateAccountProfileRequest,
};

use common::assert_code;

async fn create_profile(
    daemon: &TestDaemon,
    name: &str,
    provider: AgentProvider,
) -> AccountProfile {
    daemon
        .account(None)
        .create_account_profile(CreateAccountProfileRequest {
            name: name.to_owned(),
            provider: provider.into(),
            ..Default::default()
        })
        .await
        .expect("CreateAccountProfile")
        .into_owned()
}

fn append_lines(path: &Path, lines: &[&str]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
}

const FROM_UNIX_MS: i64 = 1_700_000_000_000;
const TO_UNIX_MS: i64 = 1_800_000_000_000;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn incremental_claude_and_codex_scanning_and_usage_summary() {
    let daemon = TestDaemon::start().await;
    let claude = create_profile(&daemon, "claude", AgentProvider::AGENT_PROVIDER_CLAUDE_CODE).await;
    let claude_file = Path::new(&claude.isolated_config_dir)
        .join("projects")
        .join("-tmp-project")
        .join("session.jsonl");

    append_lines(
        &claude_file,
        &[
            r#"{"uuid":"turn-1","timestamp":"2026-01-01T00:00:00Z","message":{"model":"claude-sonnet-4-5","usage":{"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":10,"cache_creation_input_tokens":5}}}"#,
            r#"{"uuid":"turn-2","timestamp":"2026-01-01T00:05:00Z","message":{"model":"claude-sonnet-4-5","usage":{"input_tokens":200,"output_tokens":100,"cache_read_input_tokens":20,"cache_creation_input_tokens":10}}}"#,
        ],
    );
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 2);
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 0);

    // A partial trailing line must not be parsed or consumed until its newline arrives.
    let partial = r#"{"uuid":"turn-3","timestamp":"2026-01-01T00:10:00Z","message":{"model":"claude-sonnet-4-5","usage":{"input_tokens":300,"output_tokens":150,"cache_read_input_tokens":30,"cache_creation_input_tokens":15}}}"#;
    {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&claude_file)
            .unwrap();
        write!(file, "{partial}").unwrap();
    }
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 0);
    {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&claude_file)
            .unwrap();
        writeln!(file).unwrap();
    }
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 1);

    let summary = daemon
        .account(None)
        .get_usage_summary(GetUsageSummaryRequest {
            from_unix_ms: FROM_UNIX_MS,
            to_unix_ms: TO_UNIX_MS,
            profile_id: claude.profile_id.clone(),
            ..Default::default()
        })
        .await
        .expect("GetUsageSummary (Claude)")
        .into_owned();
    assert_eq!(summary.rows.len(), 1);
    let row = summary.rows.first().expect("Claude usage row");
    assert_eq!(row.model, "claude-sonnet-4-5");
    assert_eq!(row.input_tokens, 600);
    assert_eq!(row.output_tokens, 300);
    assert_eq!(row.cache_read_tokens, 60);
    assert_eq!(row.cache_write_tokens, 30);
    let expected_claude_usd =
        (600.0 * 3.0 + 300.0 * 15.0 + 60.0 * 0.30 + 30.0 * 3.75) / 1_000_000.0;
    assert!(
        (summary.total_estimated_api_usd - expected_claude_usd).abs() < 1e-9,
        "Claude total {} != {expected_claude_usd}",
        summary.total_estimated_api_usd
    );

    let codex = create_profile(&daemon, "codex", AgentProvider::AGENT_PROVIDER_CODEX).await;
    let codex_file = Path::new(&codex.isolated_config_dir)
        .join("sessions")
        .join("2026")
        .join("01")
        .join("rollout.jsonl");
    append_lines(
        &codex_file,
        &[
            r#"{"timestamp":"2026-01-02T00:00:00Z","model":"gpt-5-codex","input_tokens":1000,"cached_input_tokens":400,"output_tokens":500}"#,
            r#"{"timestamp":"2026-01-02T00:05:00Z","model":"gpt-5-codex","input_tokens":500,"cached_input_tokens":100,"output_tokens":250}"#,
        ],
    );
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 2);
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 0);

    let codex_summary = daemon
        .account(None)
        .get_usage_summary(GetUsageSummaryRequest {
            from_unix_ms: FROM_UNIX_MS,
            to_unix_ms: TO_UNIX_MS,
            profile_id: codex.profile_id.clone(),
            ..Default::default()
        })
        .await
        .expect("GetUsageSummary (Codex)")
        .into_owned();
    assert_eq!(codex_summary.rows.len(), 1);
    let row = codex_summary.rows.first().expect("Codex usage row");
    assert_eq!(row.model, "gpt-5-codex");
    assert_eq!(row.input_tokens, 1500);
    assert_eq!(row.output_tokens, 750);
    assert_eq!(row.cache_read_tokens, 500);
    let expected_codex_usd = (1000.0 * 1.25 + 500.0 * 0.125 + 750.0 * 10.0) / 1_000_000.0;
    assert!(
        (codex_summary.total_estimated_api_usd - expected_codex_usd).abs() < 1e-9,
        "Codex total {} != {expected_codex_usd}",
        codex_summary.total_estimated_api_usd
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paused_scanner_suppresses_scans_until_resumed() {
    let daemon = TestDaemon::start().await;
    let profile =
        create_profile(&daemon, "claude", AgentProvider::AGENT_PROVIDER_CLAUDE_CODE).await;
    let file = Path::new(&profile.isolated_config_dir)
        .join("projects")
        .join("p")
        .join("session.jsonl");
    append_lines(
        &file,
        &[
            r#"{"timestamp":"2026-01-01T00:00:00Z","message":{"model":"claude-sonnet-4-5","usage":{"input_tokens":10,"output_tokens":5}}}"#,
        ],
    );

    daemon.handle().set_usage_scan_paused(true).unwrap();
    let status = daemon.handle().usage_scan_status().await.unwrap();
    assert!(status.paused);
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 0);

    append_lines(
        &file,
        &[
            r#"{"timestamp":"2026-01-01T00:01:00Z","message":{"model":"claude-sonnet-4-5","usage":{"input_tokens":20,"output_tokens":10}}}"#,
        ],
    );
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 0);

    daemon.handle().set_usage_scan_paused(false).unwrap();
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 2);
    let status = daemon.handle().usage_scan_status().await.unwrap();
    assert!(!status.paused);
    assert_eq!(status.rows_written, 2);

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn usage_access_disabled_profiles_are_not_scanned() {
    let daemon = TestDaemon::start().await;
    let profile =
        create_profile(&daemon, "claude", AgentProvider::AGENT_PROVIDER_CLAUDE_CODE).await;
    let file = Path::new(&profile.isolated_config_dir)
        .join("projects")
        .join("p")
        .join("session.jsonl");
    append_lines(
        &file,
        &[
            r#"{"timestamp":"2026-01-01T00:00:00Z","message":{"model":"claude-sonnet-4-5","usage":{"input_tokens":10,"output_tokens":5}}}"#,
        ],
    );
    let _ = daemon
        .account(None)
        .update_account_profile(UpdateAccountProfileRequest {
            profile_id: profile.profile_id.clone(),
            usage_access_enabled: Some(false),
            ..Default::default()
        })
        .await
        .expect("disable usage access");
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 0);

    let _ = daemon
        .account(None)
        .update_account_profile(UpdateAccountProfileRequest {
            profile_id: profile.profile_id.clone(),
            usage_access_enabled: Some(true),
            ..Default::default()
        })
        .await
        .expect("enable usage access");
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 1);

    let _ = daemon
        .account(None)
        .update_account_profile(UpdateAccountProfileRequest {
            profile_id: profile.profile_id.clone(),
            enabled: Some(false),
            ..Default::default()
        })
        .await
        .expect("disable profile");
    append_lines(
        &file,
        &[
            r#"{"timestamp":"2026-01-01T00:01:00Z","message":{"model":"claude-sonnet-4-5","usage":{"input_tokens":20,"output_tokens":10}}}"#,
        ],
    );
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 0);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_probe_reports_ledger_windows_and_updates_auth_ready() {
    let daemon = TestDaemon::start().await;
    let profile =
        create_profile(&daemon, "claude", AgentProvider::AGENT_PROVIDER_CLAUDE_CODE).await;
    let profile_dir = Path::new(&profile.isolated_config_dir);
    std::fs::create_dir_all(profile_dir).unwrap();
    std::fs::write(profile_dir.join(".credentials.json"), "{}").unwrap();
    let file = profile_dir.join("projects").join("p").join("session.jsonl");
    let now = jiff::Timestamp::now().to_string();
    let line = format!(
        r#"{{"timestamp":"{now}","message":{{"model":"claude-sonnet-4-5","usage":{{"input_tokens":1000000,"output_tokens":0}}}}}}"#
    );
    append_lines(&file, &[&line]);
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 1);

    let refresh = |force| RefreshQuotaRequest {
        profile_id: profile.profile_id.clone(),
        force,
        ..Default::default()
    };
    let snapshot = daemon
        .account(None)
        .refresh_quota(refresh(false))
        .await
        .expect("RefreshQuota")
        .into_owned();
    assert_eq!(snapshot.source, "local-ledger");
    assert_eq!(snapshot.windows.len(), 3);
    assert_eq!(snapshot.windows[0].window_name, "5h_session");
    assert!(snapshot.windows[0].used_percent > 0.0);

    assert_code(
        daemon.account(None).refresh_quota(refresh(true)).await,
        ErrorCode::ResourceExhausted,
    );
    let cached = daemon
        .account(None)
        .refresh_quota(refresh(false))
        .await
        .expect("cached RefreshQuota")
        .into_owned();
    assert_eq!(cached.fetched_unix_ms, snapshot.fetched_unix_ms);

    let accounts = daemon
        .account(None)
        .list_accounts(ListAccountsRequest::default())
        .await
        .expect("ListAccounts")
        .into_owned();
    let stored = accounts
        .accounts
        .iter()
        .find(|account| account.profile_id == profile.profile_id)
        .expect("stored profile");
    assert!(stored.auth_ready);

    daemon.stop().await;
}
