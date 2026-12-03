//! `UsageScannerActor`: incremental provider log scanner and the `usage_turns` ledger writer.
//!
//! Phase 1 wires the ACP path: `SessionActor` forwards every ACP `usage_update` here and the
//! actor records per-turn cost deltas. Phase 2 adds incremental JSONL scanning for Claude Code
//! (`<profile>/projects/**/*.jsonl`) and Codex (`<profile>/sessions/**/*.jsonl`). Per-file byte
//! offsets live in [`UsageState`], so each scan reads only newly appended bytes; deterministic
//! `jsonl:<profile>:<rel_path>:<line_offset>` ids keep `insert_usage_turn` idempotent across
//! restarts.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use serde_json::Value;
use soramux_core::proto::AgentProvider;
use soramux_core::storage::{AccountStore as _, UsageStore as _, UsageTurnRecord};
use soramux_storage::SqliteStore;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, SeekFrom};

use crate::actors::account::AccountQuotaMsg;
use crate::context::{SharedCtx, now_ms, reply};

/// How often the background scanner checks for appended provider log records.
pub const USAGE_SCAN_INTERVAL: Duration = Duration::from_secs(60);

const CLAUDE_LOG_SUBDIR: &str = "projects";
const CODEX_LOG_SUBDIR: &str = "sessions";

/// One ACP `usage_update` observation.
#[derive(Debug, Clone)]
pub struct AcpUsageSample {
    /// soramux session id.
    pub session_id: String,
    /// Account profile the session runs under.
    pub profile_id: String,
    /// Agent provider.
    pub provider: AgentProvider,
    /// Context tokens in use (`used`).
    pub used_tokens: u64,
    /// Cumulative session cost in USD, if the agent reported one in USD.
    pub cumulative_usd: Option<f64>,
    /// Observation time (ms).
    pub unix_ms: i64,
}

/// Scanner status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScannerStatus {
    /// Whether ingestion is paused.
    pub paused: bool,
    /// Usage rows written since start.
    pub rows_written: u64,
}

/// Messages accepted by [`UsageScannerActor`].
#[derive(Debug)]
pub enum UsageScannerMsg {
    /// Ingest one ACP usage sample.
    AcpUsage(AcpUsageSample),
    /// Run an incremental log scan now; replies with rows written.
    ScanNow {
        /// Reply port.
        reply: RpcReplyPort<u64>,
    },
    /// Periodic scan tick from the actor's background timer.
    ScanTick,
    /// Pause or resume ingestion.
    SetPaused {
        /// New state.
        paused: bool,
    },
    /// Current status.
    Status {
        /// Reply port.
        reply: RpcReplyPort<ScannerStatus>,
    },
}

/// The usage scanner actor.
#[derive(Debug)]
pub struct UsageScannerActor;

/// Per-file incremental scan cursor.
#[derive(Debug, Clone, Copy, Default)]
struct FileCursor {
    /// Byte offset of the next unread line.
    offset: u64,
    /// Last cumulative Codex token totals observed in this file (for delta-only records).
    codex_total: Option<TokenTotals>,
}

/// Token totals used for Codex cumulative records and cost estimation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_field_names,
    reason = "field names mirror the provider usage payload keys"
)]
struct TokenTotals {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
}

impl TokenTotals {
    fn is_zero(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_read_tokens == 0
            && self.cache_write_tokens == 0
    }

    fn delta_from(&self, previous: Option<&Self>) -> Self {
        let previous = previous.copied().unwrap_or_default();
        Self {
            input_tokens: self.input_tokens.saturating_sub(previous.input_tokens),
            output_tokens: self.output_tokens.saturating_sub(previous.output_tokens),
            cache_read_tokens: self
                .cache_read_tokens
                .saturating_sub(previous.cache_read_tokens),
            cache_write_tokens: self
                .cache_write_tokens
                .saturating_sub(previous.cache_write_tokens),
        }
    }
}

/// Actor state.
#[derive(Debug)]
pub struct UsageState {
    ctx: SharedCtx,
    paused: bool,
    rows_written: u64,
    /// Last cumulative USD cost seen per session (ACP reports running totals).
    last_cost: HashMap<String, f64>,
    /// Incremental byte offsets keyed by absolute JSONL path.
    offsets: HashMap<PathBuf, FileCursor>,
}

/// Per-million-token API pricing in USD.
#[derive(Debug, Clone, Copy)]
struct TokenPricing {
    input: f64,
    output: f64,
    cache_read: f64,
    cache_write: f64,
}

const PRICING_SONNET: TokenPricing = TokenPricing {
    input: 3.00,
    output: 15.00,
    cache_read: 0.30,
    cache_write: 3.75,
};
const PRICING_OPUS: TokenPricing = TokenPricing {
    input: 15.00,
    output: 75.00,
    cache_read: 1.50,
    cache_write: 18.75,
};
const PRICING_HAIKU: TokenPricing = TokenPricing {
    input: 1.00,
    output: 5.00,
    cache_read: 0.10,
    cache_write: 1.25,
};
const PRICING_GPT5: TokenPricing = TokenPricing {
    input: 1.25,
    output: 10.00,
    cache_read: 0.125,
    cache_write: 1.25,
};
const PRICING_GPT5_MINI: TokenPricing = TokenPricing {
    input: 0.25,
    output: 2.00,
    cache_read: 0.025,
    cache_write: 0.25,
};
const PRICING_GPT4O: TokenPricing = TokenPricing {
    input: 2.50,
    output: 10.00,
    cache_read: 1.25,
    cache_write: 2.50,
};
const PRICING_GEMINI_PRO: TokenPricing = TokenPricing {
    input: 1.25,
    output: 10.00,
    cache_read: 0.31,
    cache_write: 1.25,
};
const PRICING_GEMINI_FLASH: TokenPricing = TokenPricing {
    input: 0.30,
    output: 2.50,
    cache_read: 0.075,
    cache_write: 0.30,
};
const PRICING_FALLBACK: TokenPricing = PRICING_SONNET;

fn pricing_for(provider: AgentProvider, model: &str) -> TokenPricing {
    let model = model.to_ascii_lowercase();
    if provider == AgentProvider::AGENT_PROVIDER_CLAUDE_CODE || model.contains("claude") {
        if model.contains("opus") {
            return PRICING_OPUS;
        }
        if model.contains("haiku") {
            return PRICING_HAIKU;
        }
        return PRICING_SONNET;
    }
    if provider == AgentProvider::AGENT_PROVIDER_CODEX
        || model.contains("gpt")
        || model.contains("codex")
    {
        if model.contains("mini") {
            return PRICING_GPT5_MINI;
        }
        if model.contains("gpt-4") {
            return PRICING_GPT4O;
        }
        return PRICING_GPT5;
    }
    if provider == AgentProvider::AGENT_PROVIDER_ANTIGRAVITY || model.contains("gemini") {
        if model.contains("flash") {
            return PRICING_GEMINI_FLASH;
        }
        return PRICING_GEMINI_PRO;
    }
    PRICING_FALLBACK
}

/// Estimates the API-equivalent USD cost of one usage turn from the model pricing table.
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    reason = "token counts are converted to f64 for a USD estimate"
)]
pub fn estimate_api_usd(
    provider: AgentProvider,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
) -> f64 {
    let pricing = pricing_for(provider, model);
    let uncached_input = if provider == AgentProvider::AGENT_PROVIDER_CODEX {
        input_tokens.saturating_sub(cache_read_tokens)
    } else {
        input_tokens
    };
    (uncached_input as f64 * pricing.input
        + output_tokens as f64 * pricing.output
        + cache_read_tokens as f64 * pricing.cache_read
        + cache_write_tokens as f64 * pricing.cache_write)
        / 1_000_000.0
}

fn value_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_i64().and_then(|v| u64::try_from(v).ok())),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn u64_field(object: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| object.get(*key).and_then(value_u64))
}

fn string_field<'a>(object: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str))
}

fn timestamp_ms(value: Option<&Value>, fallback_unix_ms: i64) -> i64 {
    match value {
        Some(Value::String(text)) => text
            .parse::<jiff::Timestamp>()
            .map_or(fallback_unix_ms, jiff::Timestamp::as_millisecond),
        Some(Value::Number(number)) => match number.as_i64() {
            Some(raw) if raw.unsigned_abs() < 100_000_000_000 => raw.saturating_mul(1_000),
            Some(raw) => raw,
            None => fallback_unix_ms,
        },
        _ => fallback_unix_ms,
    }
}

fn make_record(
    provider: AgentProvider,
    profile_id: &str,
    model: &str,
    rel_path: &str,
    line_offset: u64,
    totals: TokenTotals,
    timestamp_unix_ms: i64,
) -> UsageTurnRecord {
    UsageTurnRecord {
        usage_turn_id: format!("jsonl:{profile_id}:{rel_path}:{line_offset}"),
        provider,
        profile_id: profile_id.to_owned(),
        model: model.to_owned(),
        input_tokens: totals.input_tokens,
        output_tokens: totals.output_tokens,
        cache_read_tokens: totals.cache_read_tokens,
        cache_write_tokens: totals.cache_write_tokens,
        estimated_api_usd: estimate_api_usd(
            provider,
            model,
            totals.input_tokens,
            totals.output_tokens,
            totals.cache_read_tokens,
            totals.cache_write_tokens,
        ),
        timestamp_unix_ms,
        source_path: Some(rel_path.to_owned()),
    }
}

fn parse_claude_line(
    line: &[u8],
    profile_id: &str,
    rel_path: &str,
    line_offset: u64,
    fallback_unix_ms: i64,
) -> Option<UsageTurnRecord> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let usage = value
        .get("usage")
        .filter(|usage| usage.is_object())
        .or_else(|| {
            value
                .pointer("/message/usage")
                .filter(|usage| usage.is_object())
        })?;
    let totals = TokenTotals {
        input_tokens: u64_field(usage, &["input_tokens"]).unwrap_or(0),
        output_tokens: u64_field(usage, &["output_tokens"]).unwrap_or(0),
        cache_read_tokens: u64_field(usage, &["cache_read_input_tokens"]).unwrap_or(0),
        cache_write_tokens: u64_field(usage, &["cache_creation_input_tokens"]).unwrap_or(0),
    };
    if totals.is_zero() {
        return None;
    }
    let model = value
        .pointer("/message/model")
        .and_then(Value::as_str)
        .or_else(|| string_field(&value, &["model"]))
        .unwrap_or("unknown");
    let timestamp = timestamp_ms(
        value
            .get("timestamp")
            .or_else(|| value.pointer("/message/timestamp")),
        fallback_unix_ms,
    );
    Some(make_record(
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
        profile_id,
        model,
        rel_path,
        line_offset,
        totals,
        timestamp,
    ))
}

fn totals_from(usage: &Value) -> TokenTotals {
    TokenTotals {
        input_tokens: u64_field(usage, &["input_tokens"]).unwrap_or(0),
        output_tokens: u64_field(usage, &["output_tokens"]).unwrap_or(0),
        cache_read_tokens: u64_field(usage, &["cached_input_tokens", "cache_read_input_tokens"])
            .unwrap_or(0),
        cache_write_tokens: u64_field(usage, &["cache_creation_input_tokens"]).unwrap_or(0),
    }
}

fn has_token_fields(value: &Value) -> bool {
    ["input_tokens", "output_tokens", "cached_input_tokens"]
        .iter()
        .any(|key| value.get(*key).is_some_and(|v| value_u64(v).is_some()))
}

fn parse_codex_line(
    line: &[u8],
    profile_id: &str,
    rel_path: &str,
    line_offset: u64,
    fallback_unix_ms: i64,
    total_state: &mut Option<TokenTotals>,
) -> Option<UsageTurnRecord> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let payload = value.get("payload");
    let info = payload.and_then(|payload| payload.get("info"));
    let last_usage = info
        .and_then(|info| info.get("last_token_usage"))
        .filter(|usage| usage.is_object());
    let total_usage = info
        .and_then(|info| info.get("total_token_usage"))
        .filter(|usage| usage.is_object());
    let direct_usage = value
        .get("usage")
        .filter(|usage| usage.is_object())
        .or_else(|| {
            payload
                .and_then(|payload| payload.get("usage"))
                .filter(|usage| usage.is_object())
        })
        .or_else(|| has_token_fields(&value).then_some(&value));

    let totals = if let Some(usage) = last_usage {
        if let Some(total) = total_usage {
            *total_state = Some(totals_from(total));
        }
        totals_from(usage)
    } else if let Some(usage) = direct_usage {
        totals_from(usage)
    } else {
        let total = total_usage?;
        let latest = totals_from(total);
        let delta = latest.delta_from(total_state.as_ref());
        *total_state = Some(latest);
        if delta.is_zero() {
            return None;
        }
        delta
    };
    if totals.is_zero() {
        return None;
    }
    let model = payload
        .and_then(|payload| string_field(payload, &["model"]))
        .or_else(|| string_field(&value, &["model"]))
        .or_else(|| info.and_then(|info| string_field(info, &["model"])))
        .unwrap_or("unknown");
    let timestamp = timestamp_ms(
        value
            .get("timestamp")
            .or_else(|| payload.and_then(|payload| payload.get("timestamp"))),
        fallback_unix_ms,
    );
    Some(make_record(
        AgentProvider::AGENT_PROVIDER_CODEX,
        profile_id,
        model,
        rel_path,
        line_offset,
        totals,
        timestamp,
    ))
}

fn parse_usage_line(
    provider: AgentProvider,
    line: &[u8],
    profile_id: &str,
    rel_path: &str,
    line_offset: u64,
    fallback_unix_ms: i64,
    total_state: &mut Option<TokenTotals>,
) -> Option<UsageTurnRecord> {
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => {
            parse_claude_line(line, profile_id, rel_path, line_offset, fallback_unix_ms)
        }
        AgentProvider::AGENT_PROVIDER_CODEX => parse_codex_line(
            line,
            profile_id,
            rel_path,
            line_offset,
            fallback_unix_ms,
            total_state,
        ),
        _ => None,
    }
}

/// Extracts a Codex `rate_limits` observation from one JSONL line.
fn parse_codex_rate_limits(
    line: &[u8],
    fallback_unix_ms: i64,
) -> Option<(Vec<soramux_core::proto::QuotaWindow>, i64)> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let observed = timestamp_ms(
        value
            .get("timestamp")
            .or_else(|| value.pointer("/payload/timestamp")),
        fallback_unix_ms,
    );
    let windows = crate::quota::codex::windows_from_event(&value, observed)?;
    (!windows.is_empty()).then_some((windows, observed))
}

fn collect_jsonl_files<'a>(
    dir: &'a Path,
    out: &'a mut Vec<PathBuf>,
) -> Pin<Box<dyn Future<Output = std::io::Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let mut entries = match tokio::fs::read_dir(dir).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        while let Some(entry) = entries.next_entry().await? {
            let file_type = entry.file_type().await?;
            let path = entry.path();
            if file_type.is_dir() {
                collect_jsonl_files(&path, out).await?;
            } else if file_type.is_file()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("jsonl"))
            {
                out.push(path);
            }
        }
        Ok(())
    })
}

fn relative_log_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

#[expect(
    clippy::too_many_arguments,
    reason = "scan context is threaded through the per-file helper to keep the actor loop flat"
)]
async fn scan_file(
    path: &Path,
    root: &Path,
    profile: &soramux_core::proto::AccountProfile,
    provider: AgentProvider,
    offsets: &mut HashMap<PathBuf, FileCursor>,
    sqlite: &SqliteStore,
    quota: Option<&ActorRef<AccountQuotaMsg>>,
    fallback_unix_ms: i64,
) -> Result<u64, crate::error::DaemonError> {
    let mut cursor = offsets.get(path).copied().unwrap_or_default();
    let length = tokio::fs::metadata(path)
        .await
        .map_err(|error| {
            crate::error::DaemonError::Internal(format!("stat `{}`: {error}", path.display()))
        })?
        .len();
    if length < cursor.offset {
        cursor = FileCursor::default();
    }
    if length == cursor.offset {
        return Ok(0);
    }

    let mut file = tokio::fs::File::open(path).await.map_err(|error| {
        crate::error::DaemonError::Internal(format!("open `{}`: {error}", path.display()))
    })?;
    file.seek(SeekFrom::Start(cursor.offset))
        .await
        .map_err(|error| {
            crate::error::DaemonError::Internal(format!("seek `{}`: {error}", path.display()))
        })?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).await.map_err(|error| {
        crate::error::DaemonError::Internal(format!("read `{}`: {error}", path.display()))
    })?;
    let Some(last_newline) = bytes.iter().rposition(|byte| *byte == b'\n') else {
        // Keep the cursor before the partial line: the next scan re-reads it once complete.
        return Ok(0);
    };
    let complete = &bytes[..=last_newline];
    let relative = relative_log_path(root, path);
    let mut records = Vec::new();
    let mut quota_observations = Vec::new();
    let mut line_start = 0usize;
    for (index, byte) in complete.iter().enumerate() {
        if *byte != b'\n' {
            continue;
        }
        let mut line = &complete[line_start..index];
        while line.first().is_some_and(u8::is_ascii_whitespace) {
            line = &line[1..];
        }
        while line.last().is_some_and(u8::is_ascii_whitespace) {
            line = &line[..line.len() - 1];
        }
        if !line.is_empty() {
            let line_offset = cursor
                .offset
                .saturating_add(u64::try_from(line_start).unwrap_or(u64::MAX));
            if let Some(record) = parse_usage_line(
                provider,
                line,
                &profile.profile_id,
                &relative,
                line_offset,
                fallback_unix_ms,
                &mut cursor.codex_total,
            ) {
                records.push(record);
            }
            if provider == AgentProvider::AGENT_PROVIDER_CODEX
                && let Some((windows, observed)) = parse_codex_rate_limits(line, fallback_unix_ms)
            {
                quota_observations.push((windows, observed));
            }
        }
        line_start = index + 1;
    }
    let mut written = 0u64;
    for record in &records {
        sqlite.insert_usage_turn(record).await?;
        written = written.saturating_add(1);
    }
    if let Some(quota) = quota
        && let Some((windows, observed)) = quota_observations.into_iter().next_back()
        && let Err(error) = quota.send_message(AccountQuotaMsg::RecordObservedQuota {
            profile_id: profile.profile_id.clone(),
            windows,
            observed_unix_ms: observed,
            source: "codex-jsonl".to_owned(),
        })
    {
        tracing::warn!(
            profile_id = %profile.profile_id,
            %error,
            "could not forward Codex rate limits to AccountQuotaActor"
        );
    }
    cursor.offset = cursor
        .offset
        .saturating_add(u64::try_from(complete.len()).unwrap_or(u64::MAX));
    offsets.insert(path.to_path_buf(), cursor);
    Ok(written)
}

async fn scan_once(
    ctx: &SharedCtx,
    offsets: &mut HashMap<PathBuf, FileCursor>,
    fallback_unix_ms: i64,
) -> u64 {
    let profiles = match ctx.sqlite.list_profiles(None).await {
        Ok(profiles) => profiles,
        Err(error) => {
            tracing::warn!(%error, "usage scanner could not list account profiles");
            return 0;
        }
    };
    let mut written = 0u64;
    let quota = match ctx.accounts() {
        Ok(quota) => Some(quota),
        Err(error) => {
            tracing::debug!(
                %error,
                "usage scanner could not reach AccountQuotaActor; skipping quota observations"
            );
            None
        }
    };
    for profile in profiles {
        if !profile.enabled || !profile.usage_access_enabled {
            continue;
        }
        let Some(provider) = profile.provider.as_known() else {
            continue;
        };
        let subdir = match provider {
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => CLAUDE_LOG_SUBDIR,
            AgentProvider::AGENT_PROVIDER_CODEX => CODEX_LOG_SUBDIR,
            _ => continue,
        };
        let root = PathBuf::from(&profile.isolated_config_dir).join(subdir);
        let mut files = Vec::new();
        if let Err(error) = collect_jsonl_files(&root, &mut files).await {
            tracing::warn!(profile_id = %profile.profile_id, %error, "usage scanner could not walk logs");
            continue;
        }
        files.sort();
        for path in files {
            match scan_file(
                &path,
                &root,
                &profile,
                provider,
                offsets,
                &ctx.sqlite,
                quota.as_ref(),
                fallback_unix_ms,
            )
            .await
            {
                Ok(rows) => written = written.saturating_add(rows),
                Err(error) => {
                    tracing::warn!(file = %path.display(), %error, "usage scan failed for file");
                }
            }
        }
    }
    written
}

impl Actor for UsageScannerActor {
    type Msg = UsageScannerMsg;
    type State = UsageState;
    type Arguments = SharedCtx;

    fn pre_start(
        &self,
        myself: ActorRef<Self::Msg>,
        ctx: SharedCtx,
    ) -> impl Future<Output = Result<Self::State, ActorProcessingErr>> + Send {
        myself.send_interval(USAGE_SCAN_INTERVAL, || UsageScannerMsg::ScanTick);
        std::future::ready(Ok(UsageState {
            ctx,
            paused: false,
            rows_written: 0,
            last_cost: HashMap::new(),
            offsets: HashMap::new(),
        }))
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            UsageScannerMsg::AcpUsage(sample) => {
                if state.paused {
                    return Ok(());
                }
                let Some(total) = sample.cumulative_usd else {
                    return Ok(());
                };
                let previous = state
                    .last_cost
                    .insert(sample.session_id.clone(), total)
                    .unwrap_or(0.0);
                let delta = total - previous;
                if delta <= 0.0 {
                    return Ok(());
                }
                let record = UsageTurnRecord {
                    usage_turn_id: format!("acp:{}:{}", sample.session_id, sample.unix_ms),
                    provider: sample.provider,
                    profile_id: sample.profile_id,
                    model: "acp".to_owned(),
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    estimated_api_usd: delta,
                    timestamp_unix_ms: sample.unix_ms,
                    source_path: Some(format!("acp:usage_update:{}", sample.used_tokens)),
                };
                match state.ctx.sqlite.insert_usage_turn(&record).await {
                    Ok(()) => state.rows_written = state.rows_written.saturating_add(1),
                    Err(error) => tracing::warn!(%error, "failed to record ACP usage"),
                }
            }
            UsageScannerMsg::ScanNow { reply: port } => {
                if state.paused || state.ctx.shutdown.is_cancelled() {
                    reply(port, 0);
                    return Ok(());
                }
                let written = scan_once(&state.ctx, &mut state.offsets, now_ms()).await;
                state.rows_written = state.rows_written.saturating_add(written);
                reply(port, written);
            }
            UsageScannerMsg::ScanTick => {
                if state.paused || state.ctx.shutdown.is_cancelled() {
                    return Ok(());
                }
                let written = scan_once(&state.ctx, &mut state.offsets, now_ms()).await;
                state.rows_written = state.rows_written.saturating_add(written);
                if written > 0 {
                    tracing::debug!(written, "periodic usage scan wrote rows");
                }
            }
            UsageScannerMsg::SetPaused { paused } => state.paused = paused,
            UsageScannerMsg::Status { reply: port } => reply(
                port,
                ScannerStatus {
                    paused: state.paused,
                    rows_written: state.rows_written,
                },
            ),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_message_usage() {
        let line = br#"{"uuid":"turn-1","timestamp":"2026-01-01T00:00:00Z","message":{"model":"claude-sonnet-4-5","usage":{"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":10,"cache_creation_input_tokens":5}}}"#;
        let record =
            parse_claude_line(line, "profile-1", "projects/p/session.jsonl", 42, 0).unwrap();
        assert_eq!(
            record.usage_turn_id,
            "jsonl:profile-1:projects/p/session.jsonl:42"
        );
        assert_eq!(record.input_tokens, 100);
        assert_eq!(record.output_tokens, 50);
        assert_eq!(record.cache_read_tokens, 10);
        assert_eq!(record.cache_write_tokens, 5);
        assert_eq!(record.model, "claude-sonnet-4-5");
        assert_eq!(record.timestamp_unix_ms, 1_767_225_600_000);
        let expected = (100.0 * 3.0 + 50.0 * 15.0 + 10.0 * 0.30 + 5.0 * 3.75) / 1_000_000.0;
        assert!((record.estimated_api_usd - expected).abs() < 1e-12);
    }

    #[test]
    fn parses_codex_last_usage_and_total_deltas() {
        let mut total_state = None;
        let first = br#"{"timestamp":"2026-01-01T00:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"output_tokens":50,"cached_input_tokens":10}}}}"#;
        let record = parse_codex_line(
            first,
            "profile-1",
            "sessions/s.jsonl",
            0,
            0,
            &mut total_state,
        )
        .unwrap();
        assert_eq!(record.input_tokens, 100);
        assert_eq!(record.output_tokens, 50);
        assert_eq!(record.cache_read_tokens, 10);
        assert_eq!(record.model, "unknown");

        let second = br#"{"timestamp":"2026-01-01T00:01:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":300,"output_tokens":150,"cached_input_tokens":30}}}}"#;
        let record = parse_codex_line(
            second,
            "profile-1",
            "sessions/s.jsonl",
            100,
            0,
            &mut total_state,
        )
        .unwrap();
        assert_eq!(record.input_tokens, 200);
        assert_eq!(record.output_tokens, 100);
        assert_eq!(record.cache_read_tokens, 20);

        let last = br#"{"timestamp":"2026-01-01T00:02:00Z","payload":{"type":"token_count","model":"gpt-5-codex","info":{"last_token_usage":{"input_tokens":7,"output_tokens":3,"cached_input_tokens":1}}}}"#;
        let record = parse_codex_line(
            last,
            "profile-1",
            "sessions/s.jsonl",
            200,
            0,
            &mut total_state,
        )
        .unwrap();
        assert_eq!(record.input_tokens, 7);
        assert_eq!(record.output_tokens, 3);
        assert_eq!(record.cache_read_tokens, 1);
        assert_eq!(record.model, "gpt-5-codex");
    }

    #[test]
    fn estimates_cost_from_the_model_table() {
        assert!(
            (estimate_api_usd(
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
                "claude-sonnet-4-5",
                1_000_000,
                1_000_000,
                0,
                0,
            ) - 18.0)
                .abs()
                < 1e-12
        );
        assert!(
            (estimate_api_usd(
                AgentProvider::AGENT_PROVIDER_CODEX,
                "gpt-5-codex",
                2_000_000,
                1_000_000,
                0,
                0,
            ) - 12.5)
                .abs()
                < 1e-12
        );
        assert!(
            (estimate_api_usd(
                AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
                "gemini-2.5-flash",
                1_000_000,
                1_000_000,
                0,
                0,
            ) - 2.8)
                .abs()
                < 1e-12
        );
        assert!(
            (estimate_api_usd(
                AgentProvider::AGENT_PROVIDER_CUSTOM,
                "unknown-model",
                1_000_000,
                0,
                0,
                0,
            ) - 3.0)
                .abs()
                < 1e-12
        );
    }
}
