//! `EventBusActor`: assigns the cluster-wide monotonic `seq`, persists every `DaemonEvent` to
//! the redb ring and fans events out to `WatchEvents` subscribers
//! (docs/protocols/connectrpc-and-pty.md#watchevents-cursor-semantics).
//!
//! Replay and live registration happen inside one message handler, and publications are
//! processed by the same mailbox, so a subscriber sees every retained event after its cursor
//! exactly once: no gap, no duplicate.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use buffa::Message as _;
use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::proto::__buffa::oneof::daemon_event::Payload;
use soramux_core::proto::DaemonEvent;
use soramux_core::storage::EventLog as _;
use tokio::sync::mpsc;

use crate::context::{SharedCtx, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Events per redb read while replaying a cursor.
const REPLAY_PAGE: usize = 1_000;
/// Upper bound on the ask→session / session→parent routing caches.
const ROUTING_CACHE_CAP: usize = 50_000;

/// Messages accepted by [`EventBusActor`].
#[derive(Debug)]
pub enum EventBusMsg {
    /// Persist and fan out one event; replies with its `seq` when a port is given.
    Publish {
        /// The event payload (`seq`, `cluster_id`, `unix_ms` are assigned here).
        payload: Payload,
        /// Optional reply with the assigned `seq`.
        reply: Option<RpcReplyPort<DaemonResult<u64>>>,
    },
    /// Replay retained events after `after_seq` (when non-zero) and register a live sink.
    /// The reply carries the replay batch; live events follow on `sink`.
    Subscribe {
        /// `0` = live only; otherwise replay `(after_seq, latest]` first.
        after_seq: u64,
        /// Session filter; empty = all sessions.
        session_ids: Vec<String>,
        /// Bounded live sink.
        sink: mpsc::Sender<DaemonEvent>,
        /// Set when the subscriber is dropped for falling behind.
        lagged: Arc<AtomicBool>,
        /// Replay batch, or `out_of_range` on cursor loss.
        reply: RpcReplyPort<DaemonResult<Vec<DaemonEvent>>>,
    },
    /// Latest assigned `seq` (`0` when empty).
    LatestSeq {
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<u64>>,
    },
}

/// The event bus actor.
#[derive(Debug)]
pub struct EventBusActor;

struct Subscriber {
    filter: HashSet<String>,
    sink: mpsc::Sender<DaemonEvent>,
    lagged: Arc<AtomicBool>,
}

/// Bounded map remembering insertion order so the oldest entries can be evicted.
#[derive(Default)]
struct BoundedMap {
    map: HashMap<String, String>,
    order: VecDeque<String>,
}

impl BoundedMap {
    fn insert(&mut self, key: String, value: String) {
        if self.map.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
            while self.order.len() > ROUTING_CACHE_CAP {
                if let Some(old) = self.order.pop_front() {
                    self.map.remove(&old);
                }
            }
        }
    }

    fn get(&self, key: &str) -> Option<&String> {
        self.map.get(key)
    }
}

/// Actor state.
pub struct EventBusState {
    ctx: SharedCtx,
    subscribers: HashMap<u64, Subscriber>,
    next_subscriber: u64,
    /// `ask_id → session_id`, learned from `ask_created` (resolutions carry no session id).
    ask_sessions: BoundedMap,
    /// `session_id → parent_session_id`, learned from `session_upserted`.
    session_parents: BoundedMap,
}

impl std::fmt::Debug for EventBusState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventBusState")
            .field("subscribers", &self.subscribers.len())
            .finish_non_exhaustive()
    }
}

/// Which sessions an event concerns; `None` means "cannot tell" (delivered to every filter).
fn concerned_sessions(
    ask_sessions: &mut BoundedMap,
    session_parents: &mut BoundedMap,
    payload: &Payload,
) -> Option<Vec<String>> {
    let parent_of = |id: &str| session_parents.get(id).cloned();
    match payload {
        Payload::SessionUpserted(s) => {
            if !s.parent_session_id.is_empty() {
                session_parents.insert(s.session_id.clone(), s.parent_session_id.clone());
            }
            Some(vec![s.session_id.clone(), s.parent_session_id.clone()])
        }
        Payload::SessionRemovedId(id) => Some(vec![id.clone()]),
        Payload::AskCreated(a) => {
            ask_sessions.insert(a.ask_id.clone(), a.session_id.clone());
            Some(vec![a.session_id.clone()])
        }
        Payload::AskResolved(r) => ask_sessions.get(&r.ask_id).map(|s| vec![s.clone()]),
        Payload::MessagePosted(m) => Some(vec![m.from_session_id.clone(), m.to_session_id.clone()]),
        Payload::QuotaUpdated(_) => Some(Vec::new()),
        Payload::TaskReported(t) => {
            let mut ids = vec![t.session_id.clone()];
            ids.extend(parent_of(&t.session_id));
            Some(ids)
        }
        Payload::AcpUpdate(u) => Some(vec![u.session_id.clone()]),
        Payload::TurnEnded(t) => Some(vec![t.session_id.clone()]),
        Payload::WorkspaceInvalidated(w) => Some(vec![w.session_id.clone()]),
        Payload::DelegatedTaskUpdated(t) => Some(vec![
            t.parent_session_id.clone(),
            t.child_session_id.clone(),
        ]),
        Payload::CheckpointCreated(c) => Some(vec![c.session_id.clone()]),
        Payload::PromptQueueUpdated(q) => Some(vec![q.session_id.clone()]),
        Payload::PreviewEndpointUpdated(p) => Some(vec![p.session_id.clone()]),
        Payload::ProjectActionUpdated(a) => Some(vec![a.session_id.clone()]),
        Payload::QuotaFailoverTriggered(f) => Some(vec![f.session_id.clone()]),
        Payload::AutomationRunUpdated(r) if !r.session_id.is_empty() => {
            Some(vec![r.session_id.clone()])
        }
        Payload::CapabilityUpdated(_)
        | Payload::AdapterInstallUpdated(_)
        | Payload::AccountStatusUpdated(_)
        | Payload::WorkspaceLayoutChanged(_)
        | Payload::AutomationRunUpdated(_)
        | Payload::TaskSpecUpdated(_)
        | Payload::RaceGroupUpdated(_) => None,
    }
}

fn matches(filter: &HashSet<String>, concerns: Option<&[String]>) -> bool {
    if filter.is_empty() {
        return true;
    }
    concerns.is_none_or(|ids| ids.iter().any(|id| filter.contains(id)))
}

impl EventBusState {
    async fn publish(&mut self, payload: Payload) -> DaemonResult<u64> {
        let mut event = DaemonEvent {
            cluster_id: self.ctx.cluster.cluster_id.clone(),
            unix_ms: now_ms(),
            payload: Some(payload),
            ..Default::default()
        };
        // `seq` is the redb key; the stored bytes omit it and replay restores it.
        let seq = self.ctx.hot.append(event.encode_to_vec()).await?;
        event.seq = seq;
        let concerns = event
            .payload
            .as_ref()
            .and_then(|p| concerned_sessions(&mut self.ask_sessions, &mut self.session_parents, p));
        self.subscribers.retain(|id, sub| {
            if !matches(&sub.filter, concerns.as_deref()) {
                return true;
            }
            match sub.sink.try_send(event.clone()) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        subscriber = id,
                        "WatchEvents subscriber lagged; dropping it"
                    );
                    sub.lagged.store(true, Ordering::Release);
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            }
        });
        Ok(seq)
    }

    async fn replay(
        &mut self,
        after_seq: u64,
        filter: &HashSet<String>,
    ) -> DaemonResult<Vec<DaemonEvent>> {
        let latest = self.ctx.hot.latest_seq().await?;
        if after_seq > latest {
            return Err(DaemonError::OutOfRange(format!(
                "after_seq {after_seq} is ahead of the latest seq {latest}; re-snapshot and resume from latest_event_seq"
            )));
        }
        let mut out = Vec::new();
        let mut cursor = after_seq;
        loop {
            let Some(batch) = self.ctx.hot.replay_after(cursor, REPLAY_PAGE).await? else {
                return Err(DaemonError::OutOfRange(format!(
                    "after_seq {after_seq} is older than the retained event window; re-snapshot and resume from latest_event_seq"
                )));
            };
            let Some(&(last, _)) = batch.last() else {
                return Ok(out);
            };
            for (seq, bytes) in batch {
                let mut event = DaemonEvent::decode_from_slice(&bytes).map_err(|e| {
                    DaemonError::Internal(format!("corrupt event {seq} in the ring: {e}"))
                })?;
                event.seq = seq;
                let concerns = event.payload.as_ref().and_then(|p| {
                    concerned_sessions(&mut self.ask_sessions, &mut self.session_parents, p)
                });
                if matches(filter, concerns.as_deref()) {
                    out.push(event);
                }
            }
            cursor = last;
        }
    }
}

impl Actor for EventBusActor {
    type Msg = EventBusMsg;
    type State = EventBusState;
    type Arguments = SharedCtx;

    fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        ctx: SharedCtx,
    ) -> impl Future<Output = Result<Self::State, ActorProcessingErr>> + Send {
        std::future::ready(Ok(EventBusState {
            ctx,
            subscribers: HashMap::new(),
            next_subscriber: 1,
            ask_sessions: BoundedMap::default(),
            session_parents: BoundedMap::default(),
        }))
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            EventBusMsg::Publish {
                payload,
                reply: port,
            } => {
                let result = state.publish(payload).await;
                match port {
                    Some(port) => reply(port, result),
                    None => {
                        if let Err(error) = result {
                            tracing::error!(%error, "failed to persist DaemonEvent");
                        }
                    }
                }
            }
            EventBusMsg::Subscribe {
                after_seq,
                session_ids,
                sink,
                lagged,
                reply: port,
            } => {
                let filter: HashSet<String> =
                    session_ids.into_iter().filter(|s| !s.is_empty()).collect();
                let replay = if after_seq == 0 {
                    Ok(Vec::new())
                } else {
                    state.replay(after_seq, &filter).await
                };
                if replay.is_ok() {
                    let id = state.next_subscriber;
                    state.next_subscriber += 1;
                    state.subscribers.insert(
                        id,
                        Subscriber {
                            filter,
                            sink,
                            lagged,
                        },
                    );
                }
                reply(port, replay);
            }
            EventBusMsg::LatestSeq { reply: port } => {
                let latest = state.ctx.hot.latest_seq().await.map_err(DaemonError::from);
                reply(port, latest);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use soramux_core::proto::{
        WorkspaceInvalidated, WorkspaceInvalidationKind, WorkspaceLayoutChanged,
    };

    use super::*;

    #[test]
    fn workspace_invalidation_routes_to_its_session_and_layouts_broadcast_globally() {
        let mut ask_sessions = BoundedMap::default();
        let mut session_parents = BoundedMap::default();
        assert_eq!(
            concerned_sessions(
                &mut ask_sessions,
                &mut session_parents,
                &Payload::WorkspaceInvalidated(Box::new(WorkspaceInvalidated {
                    session_id: "s-1".to_owned(),
                    kinds: vec![
                        WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_FILES.into()
                    ],
                    ..Default::default()
                }))
            ),
            Some(vec!["s-1".to_owned()])
        );
        assert_eq!(
            concerned_sessions(
                &mut ask_sessions,
                &mut session_parents,
                &Payload::WorkspaceLayoutChanged(Box::new(WorkspaceLayoutChanged {
                    preset_id: "default".to_owned(),
                    ..Default::default()
                }))
            ),
            None
        );
    }
}
