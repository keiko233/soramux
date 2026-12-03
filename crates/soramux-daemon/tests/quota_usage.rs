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
use soramux_proto::v1::__buffa::oneof::daemon_event::Payload;
use soramux_proto::v1::{
    AccountProfile, AgentProvider, CreateAccountProfileRequest, GetUsageSummaryRequest,
    ListAccountsRequest, RefreshAllQuotasRequest, RefreshQuotaRequest, UpdateAccountProfileRequest,
    WatchEventsRequest,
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

fn write_profile_file(profile: &AccountProfile, relative: &str, contents: &[u8]) {
    let path = Path::new(&profile.isolated_config_dir).join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, contents).unwrap();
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
async fn api_key_profile_reports_no_synthetic_windows_and_updates_auth_ready() {
    let daemon = TestDaemon::start().await;
    let profile =
        create_profile(&daemon, "claude", AgentProvider::AGENT_PROVIDER_CLAUDE_CODE).await;
    let profile_dir = Path::new(&profile.isolated_config_dir);
    std::fs::create_dir_all(profile_dir).unwrap();
    std::fs::write(profile_dir.join(".claude.json"), "{}").unwrap();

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
    assert_eq!(snapshot.source, "unauthenticated");
    assert_eq!(snapshot.windows, Vec::new());
    assert!(snapshot.next_allowed_probe_unix_ms > snapshot.fetched_unix_ms);

    let cached = daemon
        .account(None)
        .refresh_quota(refresh(true))
        .await
        .expect("floored manual RefreshQuota")
        .into_owned();
    assert_eq!(cached.fetched_unix_ms, snapshot.fetched_unix_ms);
    assert_eq!(
        cached.next_allowed_probe_unix_ms,
        snapshot.next_allowed_probe_unix_ms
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_rate_limits_are_ingested_from_jsonl_and_refresh_all_is_throttled() {
    let daemon = TestDaemon::start().await;
    let mut events = daemon
        .session(None)
        .watch_events(WatchEventsRequest::default())
        .await
        .expect("WatchEvents");
    let codex = create_profile(&daemon, "codex", AgentProvider::AGENT_PROVIDER_CODEX).await;
    write_profile_file(
        &codex,
        "sessions/2026/12/03/rollout.jsonl",
        include_bytes!("fixtures/quota/codex_rate_limits.jsonl"),
    );
    assert_eq!(daemon.handle().scan_usage_now().await.unwrap(), 0);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let snapshots = daemon
        .account(None)
        .refresh_all_quotas(RefreshAllQuotasRequest {
            force: false,
            profile_ids: vec![codex.profile_id.clone()],
            ..Default::default()
        })
        .await
        .expect("RefreshAllQuotas")
        .into_owned();
    assert_eq!(snapshots.snapshots.len(), 1);
    let snapshot = snapshots.snapshots.first().unwrap();
    assert_eq!(snapshot.source, "codex-jsonl");
    assert_eq!(snapshot.windows.len(), 2);
    assert_eq!(snapshot.windows[0].window_name, "5h_session");
    assert!((snapshot.windows[0].used_percent - 21.5).abs() < f64::EPSILON);
    assert_eq!(snapshot.windows[1].window_name, "7d_weekly");
    assert!((snapshot.windows[1].used_percent - 45.0).abs() < f64::EPSILON);
    assert!(snapshot.next_allowed_probe_unix_ms >= snapshot.fetched_unix_ms);
    let (event, _) = common::wait_for(&mut events, |event| {
        matches!(
            &event.payload,
            Some(Payload::QuotaUpdated(quota))
                if quota.profile_id == codex.profile_id && quota.source == "codex-jsonl"
        )
    })
    .await;
    assert!(matches!(
        event.payload,
        Some(Payload::QuotaUpdated(quota)) if quota.windows.len() == 2
    ));

    let cached = daemon
        .account(None)
        .refresh_all_quotas(RefreshAllQuotasRequest {
            force: false,
            profile_ids: vec![codex.profile_id.clone()],
            ..Default::default()
        })
        .await
        .expect("cached RefreshAllQuotas")
        .into_owned();
    assert_eq!(
        cached.snapshots[0].fetched_unix_ms,
        snapshot.fetched_unix_ms
    );

    assert_code(
        daemon
            .account(None)
            .refresh_all_quotas(RefreshAllQuotasRequest {
                force: false,
                profile_ids: vec!["missing-profile".to_owned()],
                ..Default::default()
            })
            .await,
        ErrorCode::NotFound,
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn update_account_profile_preserves_unset_fields_and_normalizes_badge() {
    let daemon = TestDaemon::start().await;
    let profile =
        create_profile(&daemon, "claude", AgentProvider::AGENT_PROVIDER_CLAUDE_CODE).await;

    let updated = daemon
        .account(None)
        .update_account_profile(UpdateAccountProfileRequest {
            profile_id: profile.profile_id.clone(),
            name: Some("renamed".to_owned()),
            short_badge: Some(" a-u!xyz ".to_owned()),
            ..Default::default()
        })
        .await
        .expect("UpdateAccountProfile")
        .into_owned();
    assert_eq!(updated.name, "renamed");
    assert_eq!(updated.short_badge, "AUXY");

    let preserved = daemon
        .account(None)
        .update_account_profile(UpdateAccountProfileRequest {
            profile_id: profile.profile_id.clone(),
            ..Default::default()
        })
        .await
        .expect("no-op UpdateAccountProfile")
        .into_owned();
    assert_eq!(preserved.name, "renamed");
    assert_eq!(preserved.short_badge, "AUXY");

    assert_code(
        daemon
            .account(None)
            .update_account_profile(UpdateAccountProfileRequest {
                profile_id: profile.profile_id,
                name: Some("  ".to_owned()),
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );
    assert_code(
        daemon
            .account(None)
            .update_account_profile(UpdateAccountProfileRequest {
                profile_id: "0192d4c4-1234-7000-8000-000000000001".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::NotFound,
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn create_profile_persists_normalized_short_badge() {
    let daemon = TestDaemon::start().await;
    let profile = daemon
        .account(None)
        .create_account_profile(CreateAccountProfileRequest {
            name: "badge".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
            short_badge: " c-x!987 ".to_owned(),
            ..Default::default()
        })
        .await
        .expect("CreateAccountProfile")
        .into_owned();
    assert_eq!(profile.short_badge, "CX98");
    daemon.stop().await;
}
