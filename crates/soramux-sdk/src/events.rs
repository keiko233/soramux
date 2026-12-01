//! Reconnecting, cursor-resumable daemon event streams.

use std::time::Duration;

use soramux_proto::v1::{DaemonEvent, WatchEventsRequest};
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
}
