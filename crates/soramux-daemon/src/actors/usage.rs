//! `UsageScannerActor`: the usage ledger writer (`usage_turns`).
//!
//! Phase 1 wires the ACP path: `SessionActor` forwards every ACP `usage_update` here and the
//! actor records per-turn cost deltas. Incremental provider log scanning (JSONL/SQLite) plugs
//! into [`UsageScannerMsg::ScanNow`] in Phase 2.

use std::collections::HashMap;

use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::proto::AgentProvider;
use soramux_core::storage::{UsageStore as _, UsageTurnRecord};

use crate::context::{SharedCtx, reply};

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
    /// Run a log scan now (Phase 2 provider scanners); replies with rows written.
    #[expect(
        dead_code,
        reason = "admin control for the Phase 2 provider log scanners"
    )]
    ScanNow {
        /// Reply port.
        reply: RpcReplyPort<u64>,
    },
    /// Pause or resume ingestion.
    #[expect(
        dead_code,
        reason = "admin control for the Phase 2 provider log scanners"
    )]
    SetPaused {
        /// New state.
        paused: bool,
    },
    /// Current status.
    #[expect(
        dead_code,
        reason = "admin control for the Phase 2 provider log scanners"
    )]
    Status {
        /// Reply port.
        reply: RpcReplyPort<ScannerStatus>,
    },
}

/// The usage scanner actor.
#[derive(Debug)]
pub struct UsageScannerActor;

/// Actor state.
#[derive(Debug)]
pub struct UsageState {
    ctx: SharedCtx,
    paused: bool,
    rows_written: u64,
    /// Last cumulative USD cost seen per session (ACP reports running totals).
    last_cost: HashMap<String, f64>,
}

impl Actor for UsageScannerActor {
    type Msg = UsageScannerMsg;
    type State = UsageState;
    type Arguments = SharedCtx;

    fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        ctx: SharedCtx,
    ) -> impl Future<Output = Result<Self::State, ActorProcessingErr>> + Send {
        std::future::ready(Ok(UsageState {
            ctx,
            paused: false,
            rows_written: 0,
            last_cost: HashMap::new(),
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
                    Ok(()) => state.rows_written += 1,
                    Err(error) => tracing::warn!(%error, "failed to record ACP usage"),
                }
            }
            UsageScannerMsg::ScanNow { reply: port } => reply(port, 0),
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
