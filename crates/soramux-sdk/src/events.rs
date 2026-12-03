//! Reconnecting, cursor-resumable daemon event streams.

use std::time::Duration;

use soramux_proto::v1::{
    __buffa::oneof::daemon_event::Payload, AdapterInstallEvent, AdapterInstallState, DaemonEvent,
    InstallAgentAdapterRequest, WatchEventsRequest,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{SdkError, SoramuxClient};

/// Reconnection and cursor settings for [`spawn_event_stream`].
#[derive(Debug, Clone)]
pub struct EventStreamConfig {
    /// Event sequence to resume after. Zero means live events only.
    pub after_seq: u64,
    /// Initial reconnect delay.
    pub min_backoff: Duration,
    /// Maximum reconnect delay.
    pub max_backoff: Duration,
    /// Cancels the driver and any active stream.
    pub cancellation: CancellationToken,
    /// Optional session filter.
    pub session_ids: Vec<String>,
}

impl Default for EventStreamConfig {
    fn default() -> Self {
        Self {
            after_seq: 0,
            min_backoff: Duration::from_millis(200),
            max_backoff: Duration::from_secs(15),
            cancellation: CancellationToken::new(),
            session_ids: Vec::new(),
        }
    }
}

/// Signals emitted by the reconnecting event stream.
#[derive(Debug, Clone, PartialEq)]
pub enum EventStreamSignal {
    /// A `WatchEvents` RPC is active.
    Connected,
    /// A daemon event, including its original protobuf fields.
    Event(DaemonEvent),
    /// The requested cursor was evicted and a fresh live subscription began.
    ResyncRequired { reason: String },
    /// A connection ended and will be retried.
    Disconnected { error: String },
}

/// Starts a background `WatchEvents` reconnect loop and returns its receiver.
/// Dropping the receiver stops the loop.
#[must_use]
pub fn spawn_event_stream(
    client: SoramuxClient,
    config: EventStreamConfig,
) -> mpsc::Receiver<EventStreamSignal> {
    let (sender, receiver) = mpsc::channel(128);
    tokio::spawn(run_event_stream(client, config, sender));
    receiver
}

async fn run_event_stream(
    client: SoramuxClient,
    config: EventStreamConfig,
    sender: mpsc::Sender<EventStreamSignal>,
) {
    let mut cursor = config.after_seq;
    let mut delay = config.min_backoff.max(Duration::from_millis(1));
    let max_delay = config.max_backoff.max(delay);
    loop {
        if config.cancellation.is_cancelled() || sender.is_closed() {
            break;
        }
        let request = WatchEventsRequest {
            after_seq: cursor,
            session_ids: config.session_ids.clone(),
            ..Default::default()
        };
        let mut stream = match client.watch_events(request).await {
            Ok(stream) => stream,
            Err(error) => {
                if is_out_of_range(&error) && cursor != 0 {
                    (cursor, _) = reset_evicted_cursor(cursor);
                    if send(
                        &sender,
                        EventStreamSignal::ResyncRequired {
                            reason: error.to_string(),
                        },
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                    continue;
                }
                tracing::warn!(%error, "WatchEvents connection failed");
                if send(
                    &sender,
                    EventStreamSignal::Disconnected {
                        error: error.to_string(),
                    },
                )
                .await
                .is_err()
                {
                    break;
                }
                if wait_backoff(&config.cancellation, &sender, jitter(delay)).await {
                    break;
                }
                delay = next_backoff(delay, max_delay);
                continue;
            }
        };
        if send(&sender, EventStreamSignal::Connected).await.is_err() {
            break;
        }
        let failed = loop {
            tokio::select! {
                () = config.cancellation.cancelled() => return,
                message = stream.message::<DaemonEvent>() => match message {
                    Ok(Some(message)) => {
                        let event = message.to_owned_message();
                        cursor = cursor.max(event.seq);
                        if send(&sender, EventStreamSignal::Event(event)).await.is_err() { return; }
                    }
                    Ok(None) => break Some("event stream ended".to_owned()),
                    Err(error) => {
                        if error.code == connectrpc::ErrorCode::OutOfRange {
                            (cursor, _) = reset_evicted_cursor(cursor);
                            if send(&sender, EventStreamSignal::ResyncRequired { reason: error.to_string() }).await.is_err() { return; }
                            break None;
                        }
                        break Some(error.to_string());
                    }
                }
            }
        };
        if let Some(error) = failed {
            tracing::warn!(%error, "WatchEvents disconnected");
            if send(&sender, EventStreamSignal::Disconnected { error })
                .await
                .is_err()
            {
                break;
            }
        }
        if wait_backoff(&config.cancellation, &sender, jitter(delay)).await {
            break;
        }
        delay = next_backoff(delay, max_delay);
    }
}

fn is_out_of_range(error: &SdkError) -> bool {
    matches!(error, SdkError::OutOfRange(_))
}

fn reset_evicted_cursor(cursor: u64) -> (u64, bool) {
    if cursor == 0 { (0, false) } else { (0, true) }
}

fn next_backoff(current: Duration, maximum: Duration) -> Duration {
    current.saturating_mul(2).min(maximum)
}

fn jitter(delay: Duration) -> Duration {
    use std::sync::atomic::{AtomicU32, Ordering};
    static JITTER_SEQUENCE: AtomicU32 = AtomicU32::new(0);
    let factor = 750 + (JITTER_SEQUENCE.fetch_add(1, Ordering::Relaxed) % 501);
    delay.mul_f64(f64::from(factor) / 1000.0)
}

async fn wait_backoff(
    cancellation: &CancellationToken,
    sender: &mpsc::Sender<EventStreamSignal>,
    duration: Duration,
) -> bool {
    tokio::select! {
        () = cancellation.cancelled() => true,
        () = sender.closed() => true,
        () = tokio::time::sleep(duration) => false,
    }
}

async fn send(
    sender: &mpsc::Sender<EventStreamSignal>,
    signal: EventStreamSignal,
) -> Result<(), ()> {
    sender.send(signal).await.map_err(|_| ())
}

/// Returns `true` once an install job reached a terminal state.
#[must_use]
pub fn adapter_install_finished(event: &AdapterInstallEvent) -> bool {
    matches!(
        event.state.as_known(),
        Some(
            AdapterInstallState::ADAPTER_INSTALL_STATE_COMPLETED
                | AdapterInstallState::ADAPTER_INSTALL_STATE_FAILED
        )
    )
}

/// Starts `InstallAgentAdapter` and follows `adapter_install_updated` events for that job until
/// it reaches `COMPLETED` or `FAILED`.
///
/// `on_progress` is called for the initial `QUEUED` event and every subsequent status update, so
/// the CLI and UI can render live progress without polling. The event stream is opened before
/// the RPC is issued to avoid missing an early `COMPLETED` on fast installs.
///
/// # Errors
/// Returns a typed [`SdkError`] when the install cannot be started, the event stream fails, or
/// the stream ends before the job finishes. `Ok` carries the terminal event, including
/// [`AdapterInstallState::ADAPTER_INSTALL_STATE_FAILED`] (callers decide how to surface it).
pub async fn install_agent_adapter_and_wait<F>(
    client: &SoramuxClient,
    request: InstallAgentAdapterRequest,
    mut on_progress: F,
) -> Result<AdapterInstallEvent, SdkError>
where
    F: FnMut(&AdapterInstallEvent) + Send,
{
    let mut stream = client
        .session()
        .watch_events(WatchEventsRequest {
            after_seq: 0,
            ..Default::default()
        })
        .await
        .map_err(SdkError::from)?;
    let response = client.install_agent_adapter(request).await?;
    let initial = response
        .job
        .as_option()
        .cloned()
        .ok_or_else(|| SdkError::Rpc {
            code: "protocol".to_owned(),
            message: "InstallAgentAdapter returned no job".to_owned(),
        })?;
    let job_id = initial.job_id.clone();
    on_progress(&initial);
    if adapter_install_finished(&initial) {
        return Ok(initial);
    }

    loop {
        match stream.message::<DaemonEvent>().await {
            Ok(Some(message)) => {
                let event = message.to_owned_message();
                if let Some(Payload::AdapterInstallUpdated(update)) = event.payload
                    && update.job_id == job_id
                {
                    on_progress(&update);
                    if adapter_install_finished(&update) {
                        return Ok(*update);
                    }
                }
            }
            Ok(None) => {
                return Err(SdkError::Unavailable(format!(
                    "event stream ended before adapter install job {job_id} finished"
                )));
            }
            Err(error) => return Err(SdkError::from(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(
            next_backoff(Duration::from_millis(100), Duration::from_secs(1)),
            Duration::from_millis(200)
        );
        assert_eq!(
            next_backoff(Duration::from_millis(800), Duration::from_secs(1)),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn jitter_stays_within_quarter_of_delay() {
        let base = Duration::from_secs(4);
        let value = jitter(base);
        assert!(value >= Duration::from_secs(3));
        assert!(value <= Duration::from_millis(5004));
    }

    #[test]
    fn evicted_cursor_resets_to_live_mode() {
        assert_eq!(reset_evicted_cursor(42), (0, true));
        assert_eq!(reset_evicted_cursor(0), (0, false));
    }

    #[test]
    fn only_completed_and_failed_installs_are_terminal() {
        for (state, finished) in [
            (
                AdapterInstallState::ADAPTER_INSTALL_STATE_UNSPECIFIED,
                false,
            ),
            (AdapterInstallState::ADAPTER_INSTALL_STATE_QUEUED, false),
            (
                AdapterInstallState::ADAPTER_INSTALL_STATE_DOWNLOADING,
                false,
            ),
            (AdapterInstallState::ADAPTER_INSTALL_STATE_VERIFYING, false),
            (AdapterInstallState::ADAPTER_INSTALL_STATE_EXTRACTING, false),
            (
                AdapterInstallState::ADAPTER_INSTALL_STATE_INSTALLING_DEPS,
                false,
            ),
            (AdapterInstallState::ADAPTER_INSTALL_STATE_COMPLETED, true),
            (AdapterInstallState::ADAPTER_INSTALL_STATE_FAILED, true),
        ] {
            let event = AdapterInstallEvent {
                state: state.into(),
                ..Default::default()
            };
            assert_eq!(adapter_install_finished(&event), finished, "{state:?}");
        }
    }
}
