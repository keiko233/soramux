//! `PeerRegistryActor`: federated peer records, Ed25519 keys, health and connection pools
//! (docs/architecture/multi-cluster-mesh.md#peerregistryactor).
//!
//! - **Pairing (operator `RegisterPeer`)**: fetch the peer's TLS key (or pin `--pubkey`, refusing
//!   a mismatch), register *this* daemon on the peer over signed mTLS with the pairing token,
//!   learn the peer's cluster id with a signed `Ping`, then persist it. Network work runs in a
//!   spawned task so the registry keeps answering `ResolvePeer` meanwhile.
//! - **Accepting (peer `RegisterPeer`)**: a new key needs the configured pairing token; a known
//!   cluster id may only re-register with the **same** key (key changes require `RemovePeer`
//!   and a fresh pairing).
//! - **Routing**: `ResolvePeer` hands `ClusterRouterLayer` the pinned [`PeerClient`] (one pooled
//!   HTTP/2 connection per peer); unknown ids are `not_found`, offline peers `unavailable`.
//! - **Health**: a periodic `ClusterService.Ping` prober records online state and RTT; failures
//!   mark the peer offline and evict its pooled connection.
//!
//! Pairing tokens are compared in constant time and never logged or persisted.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use connectrpc::client::CallOptions;
use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::ids::ClusterId;
use soramux_core::proto::{ClusterRef, PeerNode, PingRequest, RegisterPeerRequest};
use soramux_core::storage::ClusterStore as _;
use soramux_proto::connect::soramux::v1::ClusterServiceClient;
use soramux_transport::peer::validate_peer_endpoint;
use soramux_transport::{PeerClient, PeerPublicKey};
use tokio::task::JoinHandle;

use crate::context::{SharedCtx, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Deadline of one health probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Deadline of each RPC in the pairing ceremony.
const PAIR_RPC_TIMEOUT: Duration = Duration::from_secs(20);

/// Everything `ClusterRouterLayer` needs to forward to a peer.
#[derive(Debug, Clone)]
pub struct ResolvedPeer {
    /// The peer's canonical cluster id (what it calls itself).
    pub cluster_id: String,
    /// The peer's federation endpoint.
    pub endpoint_url: String,
    /// Pinned, pooled client signing as this daemon.
    pub client: PeerClient,
}

/// Messages accepted by [`PeerRegistryActor`].
#[derive(Debug)]
pub enum PeerRegistryMsg {
    /// Operator pairing: contact the peer, register this daemon there and record it.
    Pair {
        /// The request (`ed25519_pubkey` optional: empty means fetch and display).
        request: RegisterPeerRequest,
        /// Reply with the stored peer.
        reply: RpcReplyPort<DaemonResult<PeerNode>>,
    },
    /// A peer registering itself over the federation listener (key already proven by mTLS
    /// and the header signature).
    Accept {
        /// The peer's self-declared cluster id (= its `x-soramux-peer-id`).
        cluster_id: String,
        /// The proven key.
        key: PeerPublicKey,
        /// Its advertised endpoint (empty: outbound-only peer).
        endpoint_url: String,
        /// Presented pairing token (never logged).
        auth_token: String,
        /// Reply with the stored peer.
        reply: RpcReplyPort<DaemonResult<PeerNode>>,
    },
    /// Internal: persist a completed outbound pairing.
    CommitPair {
        /// The paired peer.
        paired: Box<Paired>,
        /// Reply port of the original `Pair`.
        reply: RpcReplyPort<DaemonResult<PeerNode>>,
    },
    /// Forget a peer.
    Remove {
        /// Peer cluster id or alias.
        cluster_id: String,
        /// Reply port (`not_found` if unknown).
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// List known peers.
    List {
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<PeerNode>>>,
    },
    /// Resolve a routing target (cluster id or alias) for `ClusterRouterLayer`.
    Resolve {
        /// Target cluster id or alias.
        cluster_id: String,
        /// `not_found` (unknown) or `unavailable` (offline / no endpoint).
        reply: RpcReplyPort<DaemonResult<ResolvedPeer>>,
    },
    /// The registered key of an exact peer cluster id (federation request authentication).
    KeyOf {
        /// Claimed `x-soramux-peer-id`.
        cluster_id: String,
        /// `None` when no such peer is paired.
        reply: RpcReplyPort<Option<PeerPublicKey>>,
    },
    /// Record a health observation.
    RecordHealth {
        /// Peer cluster id.
        cluster_id: String,
        /// Round-trip time.
        rtt_ms: u32,
        /// Whether the peer answered.
        online: bool,
    },
    /// Internal tick: probe every peer with an endpoint.
    ProbeAll,
}

/// A completed outbound pairing, before it is committed.
#[derive(Debug)]
pub struct Paired {
    cluster_id: String,
    alias: String,
    key: PeerPublicKey,
    client: PeerClient,
    rtt_ms: u32,
}

#[derive(Debug)]
struct PeerEntry {
    node: PeerNode,
    key: PeerPublicKey,
    client: Option<PeerClient>,
}

/// The peer registry actor.
#[derive(Debug)]
pub struct PeerRegistryActor;

/// Actor state.
#[derive(Debug)]
pub struct PeerRegistryState {
    ctx: SharedCtx,
    peers: HashMap<String, PeerEntry>,
    probing: HashSet<String>,
    prober: Option<JoinHandle<()>>,
}

fn rtt_ms(started: Instant) -> u32 {
    u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX)
}

/// Validates a peer cluster id: well-formed, not `local`, and not this daemon.
fn peer_cluster_id(ctx: &SharedCtx, raw: &str) -> DaemonResult<String> {
    let id = ClusterId::parse(raw)?;
    if id.is_local() || raw.is_empty() {
        return Err(DaemonError::invalid(
            "a peer needs a routable cluster id (not `local`)",
        ));
    }
    if ctx.is_local_cluster(id.as_str()) || id.as_str() == ctx.peer_id() {
        return Err(DaemonError::invalid("a daemon cannot pair with itself"));
    }
    Ok(id.as_str().to_owned())
}

fn client_for(
    ctx: &SharedCtx,
    endpoint_url: &str,
    key: PeerPublicKey,
) -> DaemonResult<Option<PeerClient>> {
    if endpoint_url.is_empty() {
        return Ok(None);
    }
    PeerClient::new(
        endpoint_url,
        key,
        Arc::clone(&ctx.federation.identity),
        ctx.peer_id(),
        ctx.federation.pq_policy,
    )
    .map(Some)
    .map_err(|e| DaemonError::invalid(e.to_string()))
}

/// The outbound pairing ceremony (runs outside the actor).
async fn pair(ctx: SharedCtx, request: RegisterPeerRequest) -> DaemonResult<Paired> {
    let endpoint = validate_peer_endpoint(&request.endpoint_url)
        .map_err(|e| DaemonError::invalid(e.to_string()))?;
    if !request.alias.is_empty() {
        ClusterId::parse(&request.alias)?;
    }
    let pinned = if request.ed25519_pubkey.trim().is_empty() {
        None
    } else {
        Some(
            PeerPublicKey::decode(&request.ed25519_pubkey)
                .map_err(|e| DaemonError::invalid(e.to_string()))?,
        )
    };
    // Observe the key the peer proves in a real mTLS handshake, then pin it.
    let observed = PeerClient::fetch_server_key(
        &endpoint,
        &ctx.federation.identity,
        ctx.federation.pq_policy,
    )
    .await
    .map_err(|e| DaemonError::unavailable(format!("cannot reach peer: {e}")))?;
    if let Some(pinned) = pinned
        && pinned != observed
    {
        return Err(DaemonError::Unauthenticated(format!(
            "peer key mismatch: expected {} but the peer presented {}",
            pinned.short_fingerprint(),
            observed.short_fingerprint()
        )));
    }
    if pinned.is_none() {
        tracing::info!(endpoint = %endpoint, fingerprint = %observed.short_fingerprint(), "pairing with an unpinned peer key; verify the fingerprint out of band");
    }
    let client = client_for(&ctx, &endpoint, observed)?
        .ok_or_else(|| DaemonError::invalid("endpoint_url is required"))?;
    let cluster = ClusterServiceClient::new(client.clone(), client.client_config());
    let options = || CallOptions::default().with_timeout(PAIR_RPC_TIMEOUT);
    cluster
        .register_peer_with_options(
            RegisterPeerRequest {
                alias: ctx.peer_id(),
                endpoint_url: ctx.federation.advertise_url.clone().unwrap_or_default(),
                ed25519_pubkey: ctx.federation.identity.public_key().encode(),
                auth_token: request.auth_token,
                ..Default::default()
            },
            options(),
        )
        .await
        .map_err(|e| DaemonError::from_peer(&e))?;
    let started = Instant::now();
    let pong = cluster
        .ping_with_options(
            PingRequest {
                client_unix_ms: now_ms(),
                ..Default::default()
            },
            options(),
        )
        .await
        .map_err(|e| DaemonError::from_peer(&e))?
        .into_owned();
    let rtt_ms = rtt_ms(started);
    let cluster_id = peer_cluster_id(&ctx, &pong.cluster_id)?;
    Ok(Paired {
        cluster_id,
        alias: request.alias,
        key: observed,
        client,
        rtt_ms,
    })
}

/// One `ClusterService.Ping` health probe.
async fn probe(myself: ActorRef<PeerRegistryMsg>, cluster_id: String, client: PeerClient) {
    let cluster = ClusterServiceClient::new(client.clone(), client.client_config());
    let started = Instant::now();
    let options = CallOptions::default()
        .with_timeout(PROBE_TIMEOUT)
        .with_header(crate::rpc::CLUSTER_HEADER, cluster_id.clone());
    let request = PingRequest {
        client_unix_ms: now_ms(),
        ..Default::default()
    };
    let result =
        tokio::time::timeout(PROBE_TIMEOUT, cluster.ping_with_options(request, options)).await;
    let online = match result {
        Ok(Ok(pong)) => {
            let same = pong.into_owned().cluster_id == cluster_id;
            if !same {
                tracing::warn!(%cluster_id, "peer answered Ping with a different cluster id");
            }
            same
        }
        Ok(Err(error)) => {
            tracing::debug!(%cluster_id, %error, "peer health probe failed");
            false
        }
        Err(_) => {
            tracing::debug!(%cluster_id, "peer health probe timed out");
            false
        }
    };
    if !online {
        client.evict().await;
    }
    let _ = myself.send_message(PeerRegistryMsg::RecordHealth {
        cluster_id,
        rtt_ms: if online { rtt_ms(started) } else { 0 },
        online,
    });
}

impl PeerRegistryState {
    /// Finds a peer by exact cluster id, then by alias.
    fn find(&self, id_or_alias: &str) -> Option<&PeerEntry> {
        self.peers.get(id_or_alias).or_else(|| {
            self.peers.values().find(|p| {
                p.node
                    .r#ref
                    .as_option()
                    .is_some_and(|r| !r.display_name.is_empty() && r.display_name == id_or_alias)
            })
        })
    }

    fn check_alias(&self, cluster_id: &str, alias: &str) -> DaemonResult<()> {
        if alias.is_empty() || alias == cluster_id {
            return Ok(());
        }
        if self.ctx.is_local_cluster(alias) {
            return Err(DaemonError::invalid("alias collides with this daemon's id"));
        }
        let taken = self.peers.iter().any(|(id, p)| {
            id != cluster_id
                && (id == alias
                    || p.node
                        .r#ref
                        .as_option()
                        .is_some_and(|r| r.display_name == alias))
        });
        if taken {
            return Err(DaemonError::AlreadyExists(format!(
                "alias `{alias}` is already used by another peer"
            )));
        }
        Ok(())
    }

    fn check_key(&self, cluster_id: &str, key: PeerPublicKey) -> DaemonResult<()> {
        match self.peers.get(cluster_id) {
            Some(existing) if existing.key != key => Err(DaemonError::precondition(format!(
                "peer `{cluster_id}` is paired with key {}; refusing key {} (remove and re-pair to rotate keys)",
                existing.key.short_fingerprint(),
                key.short_fingerprint()
            ))),
            _ => Ok(()),
        }
    }

    async fn store(
        &mut self,
        cluster_id: String,
        alias: String,
        key: PeerPublicKey,
        endpoint_url: String,
        client: Option<PeerClient>,
        rtt_ms: u32,
    ) -> DaemonResult<PeerNode> {
        let now = now_ms();
        let node = PeerNode {
            r#ref: ClusterRef {
                cluster_id: cluster_id.clone(),
                display_name: alias,
                ..Default::default()
            }
            .into(),
            endpoint_url,
            ed25519_pubkey: key.encode(),
            online: client.is_some(),
            last_seen_unix_ms: now,
            rtt_ms,
            ..Default::default()
        };
        // Pairing tokens are single-use credentials: never persisted.
        self.ctx.sqlite.upsert_peer(&node, None, now).await?;
        self.peers.insert(
            cluster_id,
            PeerEntry {
                node: node.clone(),
                key,
                client,
            },
        );
        Ok(node)
    }

    async fn accept(
        &mut self,
        cluster_id: &str,
        key: PeerPublicKey,
        endpoint_url: &str,
        auth_token: &str,
    ) -> DaemonResult<PeerNode> {
        let cluster_id = peer_cluster_id(&self.ctx, cluster_id)?;
        self.check_key(&cluster_id, key)?;
        let known = self.peers.contains_key(&cluster_id);
        if !known {
            match &self.ctx.federation.pairing_token {
                None => {
                    return Err(DaemonError::PermissionDenied(
                        "this daemon accepts no new peers (no pairing token configured)".into(),
                    ));
                }
                Some(token) if !token.verify(auth_token) => {
                    return Err(DaemonError::Unauthenticated(
                        "pairing token is missing or invalid".into(),
                    ));
                }
                Some(_) => {}
            }
        }
        let endpoint_url = if endpoint_url.is_empty() {
            String::new()
        } else {
            validate_peer_endpoint(endpoint_url).map_err(|e| DaemonError::invalid(e.to_string()))?
        };
        let alias = self
            .peers
            .get(&cluster_id)
            .and_then(|p| p.node.r#ref.as_option().map(|r| r.display_name.clone()))
            .unwrap_or_default();
        let client = client_for(&self.ctx, &endpoint_url, key)?;
        tracing::info!(%cluster_id, fingerprint = %key.short_fingerprint(), re_pair = known, "peer registered with this daemon");
        self.store(cluster_id, alias, key, endpoint_url, client, 0)
            .await
    }

    async fn commit(&mut self, paired: Paired) -> DaemonResult<PeerNode> {
        self.check_key(&paired.cluster_id, paired.key)?;
        self.check_alias(&paired.cluster_id, &paired.alias)?;
        let endpoint = paired.client.endpoint_url().to_owned();
        tracing::info!(cluster_id = %paired.cluster_id, fingerprint = %paired.key.short_fingerprint(), "paired with peer");
        self.store(
            paired.cluster_id,
            paired.alias,
            paired.key,
            endpoint,
            Some(paired.client),
            paired.rtt_ms,
        )
        .await
    }

    fn resolve(&self, target: &str) -> DaemonResult<ResolvedPeer> {
        let entry = self
            .find(target)
            .ok_or_else(|| DaemonError::not_found(format!("unknown cluster `{target}`")))?;
        let cluster_id = entry
            .node
            .r#ref
            .as_option()
            .map_or_default(|r| r.cluster_id.clone());
        let Some(client) = entry.client.clone() else {
            return Err(DaemonError::unavailable(format!(
                "peer `{cluster_id}` has no reachable endpoint"
            )));
        };
        if !entry.node.online {
            return Err(DaemonError::unavailable(format!(
                "peer `{cluster_id}` is offline"
            )));
        }
        Ok(ResolvedPeer {
            cluster_id,
            endpoint_url: entry.node.endpoint_url.clone(),
            client,
        })
    }

    async fn record_health(&mut self, cluster_id: &str, rtt_ms: u32, online: bool) {
        self.probing.remove(cluster_id);
        let Some(entry) = self.peers.get_mut(cluster_id) else {
            return;
        };
        if entry.node.online != online {
            tracing::info!(%cluster_id, online, "peer health changed");
        }
        entry.node.online = online;
        entry.node.rtt_ms = rtt_ms;
        let seen = if online {
            now_ms()
        } else {
            entry.node.last_seen_unix_ms
        };
        entry.node.last_seen_unix_ms = seen;
        if !online && let Some(client) = &entry.client {
            client.evict().await;
        }
        if let Err(error) = self
            .ctx
            .sqlite
            .update_peer_health(cluster_id, online, rtt_ms, seen)
            .await
        {
            tracing::warn!(%cluster_id, %error, "failed to record peer health");
        }
    }
}

impl Actor for PeerRegistryActor {
    type Msg = PeerRegistryMsg;
    type State = PeerRegistryState;
    type Arguments = SharedCtx;

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        ctx: SharedCtx,
    ) -> Result<Self::State, ActorProcessingErr> {
        let mut peers = HashMap::new();
        for node in ctx.sqlite.list_peers().await? {
            let cluster_id = node
                .r#ref
                .as_option()
                .map_or_default(|r| r.cluster_id.clone());
            let Ok(key) = PeerPublicKey::decode(&node.ed25519_pubkey) else {
                tracing::warn!(%cluster_id, "ignoring a stored peer with an invalid Ed25519 key; re-pair it");
                continue;
            };
            let client = match client_for(&ctx, &node.endpoint_url, key) {
                Ok(client) => client,
                Err(error) => {
                    tracing::warn!(%cluster_id, %error, "ignoring a stored peer endpoint");
                    None
                }
            };
            peers.insert(cluster_id, PeerEntry { node, key, client });
        }
        Ok(PeerRegistryState {
            ctx,
            peers,
            probing: HashSet::new(),
            prober: None,
        })
    }

    fn post_start(
        &self,
        myself: ActorRef<Self::Msg>,
        state: &mut Self::State,
    ) -> impl Future<Output = Result<(), ActorProcessingErr>> + Send {
        let interval = state.ctx.federation.probe_interval;
        let shutdown = state.ctx.shutdown.clone();
        state.prober = Some(tokio::spawn(async move {
            let mut ticks =
                tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    _ = ticks.tick() => {
                        if myself.send_message(PeerRegistryMsg::ProbeAll).is_err() {
                            break;
                        }
                    }
                }
            }
        }));
        std::future::ready(Ok(()))
    }

    fn post_stop(
        &self,
        _myself: ActorRef<Self::Msg>,
        state: &mut Self::State,
    ) -> impl Future<Output = Result<(), ActorProcessingErr>> + Send {
        if let Some(prober) = state.prober.take() {
            prober.abort();
        }
        std::future::ready(Ok(()))
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            PeerRegistryMsg::Pair {
                request,
                reply: port,
            } => {
                let ctx = state.ctx.clone();
                tokio::spawn(async move {
                    match pair(ctx, request).await {
                        Ok(paired) => {
                            if let Err(error) = myself.send_message(PeerRegistryMsg::CommitPair {
                                paired: Box::new(paired),
                                reply: port,
                            }) {
                                tracing::warn!(%error, "peer registry stopped during pairing");
                            }
                        }
                        Err(error) => reply(port, Err(error)),
                    }
                });
            }
            PeerRegistryMsg::CommitPair {
                paired,
                reply: port,
            } => {
                reply(port, state.commit(*paired).await);
            }
            PeerRegistryMsg::Accept {
                cluster_id,
                key,
                endpoint_url,
                auth_token,
                reply: port,
            } => {
                let result = state
                    .accept(&cluster_id, key, &endpoint_url, &auth_token)
                    .await;
                reply(port, result);
            }
            PeerRegistryMsg::Remove {
                cluster_id,
                reply: port,
            } => {
                let id = state
                    .find(&cluster_id)
                    .and_then(|p| p.node.r#ref.as_option().map(|r| r.cluster_id.clone()))
                    .unwrap_or(cluster_id);
                let result = match state.ctx.sqlite.remove_peer(&id).await {
                    Ok(true) => {
                        state.peers.remove(&id);
                        Ok(())
                    }
                    Ok(false) => Err(DaemonError::not_found(format!("peer `{id}` not found"))),
                    Err(e) => Err(e.into()),
                };
                reply(port, result);
            }
            PeerRegistryMsg::List { reply: port } => {
                reply(
                    port,
                    state.ctx.sqlite.list_peers().await.map_err(Into::into),
                );
            }
            PeerRegistryMsg::Resolve {
                cluster_id,
                reply: port,
            } => reply(port, state.resolve(&cluster_id)),
            PeerRegistryMsg::KeyOf {
                cluster_id,
                reply: port,
            } => reply(port, state.peers.get(&cluster_id).map(|p| p.key)),
            PeerRegistryMsg::RecordHealth {
                cluster_id,
                rtt_ms,
                online,
            } => state.record_health(&cluster_id, rtt_ms, online).await,
            PeerRegistryMsg::ProbeAll => {
                for (cluster_id, entry) in &state.peers {
                    let Some(client) = entry.client.clone() else {
                        continue;
                    };
                    if !state.probing.insert(cluster_id.clone()) {
                        continue;
                    }
                    tokio::spawn(probe(myself.clone(), cluster_id.clone(), client));
                }
            }
        }
        Ok(())
    }
}
