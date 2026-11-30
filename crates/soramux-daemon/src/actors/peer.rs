//! `PeerRegistryActor`: federated peer records and health (docs/architecture/multi-cluster-mesh.md).
//!
//! Phase 1 persists and lists peers; Ed25519 pairing, health probes and HTTP/2 pools arrive
//! with `ClusterRouterLayer` in Phase 3. Peer auth tokens are stored but never logged.

use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::ids::ClusterId;
use soramux_core::proto::{ClusterRef, PeerNode, RegisterPeerRequest};
use soramux_core::storage::ClusterStore as _;

use crate::context::{SharedCtx, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Messages accepted by [`PeerRegistryActor`].
#[derive(Debug)]
pub enum PeerRegistryMsg {
    /// Add or update a peer.
    Register {
        /// The request.
        request: RegisterPeerRequest,
        /// Reply with the stored peer.
        reply: RpcReplyPort<DaemonResult<PeerNode>>,
    },
    /// Forget a peer.
    Remove {
        /// Peer cluster id.
        cluster_id: String,
        /// Reply port (`not_found` if unknown).
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// List known peers.
    List {
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<PeerNode>>>,
    },
    /// Whether `cluster_id` is a registered peer.
    IsKnown {
        /// Peer cluster id.
        cluster_id: String,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<bool>>,
    },
    /// Record a health observation (fed by Phase 3 probes).
    #[expect(dead_code, reason = "fed by the Phase 3 peer health prober")]
    RecordHealth {
        /// Peer cluster id.
        cluster_id: String,
        /// Round-trip time.
        rtt_ms: u32,
        /// Whether the probe succeeded.
        online: bool,
    },
}

/// The peer registry actor.
#[derive(Debug)]
pub struct PeerRegistryActor;

/// Derives a peer cluster id: the alias when given, else a fingerprint prefix of the key.
fn peer_cluster_id(request: &RegisterPeerRequest) -> DaemonResult<String> {
    let raw = if request.alias.is_empty() {
        let fingerprint: String = request
            .ed25519_pubkey
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(16)
            .collect();
        format!("peer-{fingerprint}")
    } else {
        request.alias.clone()
    };
    let id = ClusterId::parse(&raw)?;
    if id.is_local() {
        return Err(DaemonError::invalid(
            "a peer cannot use the reserved id `local`",
        ));
    }
    Ok(id.as_str().to_owned())
}

impl Actor for PeerRegistryActor {
    type Msg = PeerRegistryMsg;
    type State = SharedCtx;
    type Arguments = SharedCtx;

    fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        ctx: SharedCtx,
    ) -> impl Future<Output = Result<Self::State, ActorProcessingErr>> + Send {
        std::future::ready(Ok(ctx))
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        ctx: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            PeerRegistryMsg::Register {
                request,
                reply: port,
            } => {
                let result = async {
                    if request.endpoint_url.is_empty() || request.ed25519_pubkey.is_empty() {
                        return Err(DaemonError::invalid(
                            "endpoint_url and ed25519_pubkey are required",
                        ));
                    }
                    let cluster_id = peer_cluster_id(&request)?;
                    let peer = PeerNode {
                        r#ref: ClusterRef {
                            cluster_id,
                            display_name: request.alias.clone(),
                            ..Default::default()
                        }
                        .into(),
                        endpoint_url: request.endpoint_url.clone(),
                        ed25519_pubkey: request.ed25519_pubkey.clone(),
                        ..Default::default()
                    };
                    let token = Some(request.auth_token.as_str()).filter(|t| !t.is_empty());
                    ctx.sqlite.upsert_peer(&peer, token, now_ms()).await?;
                    Ok(peer)
                }
                .await;
                reply(port, result);
            }
            PeerRegistryMsg::Remove {
                cluster_id,
                reply: port,
            } => {
                let result = match ctx.sqlite.remove_peer(&cluster_id).await {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(DaemonError::not_found(format!(
                        "peer `{cluster_id}` not found"
                    ))),
                    Err(e) => Err(e.into()),
                };
                reply(port, result);
            }
            PeerRegistryMsg::List { reply: port } => {
                reply(port, ctx.sqlite.list_peers().await.map_err(Into::into));
            }
            PeerRegistryMsg::IsKnown {
                cluster_id,
                reply: port,
            } => {
                let result = ctx
                    .sqlite
                    .list_peers()
                    .await
                    .map(|peers| {
                        peers.iter().any(|p| {
                            p.r#ref
                                .as_option()
                                .is_some_and(|r| r.cluster_id == cluster_id)
                        })
                    })
                    .map_err(Into::into);
                reply(port, result);
            }
            PeerRegistryMsg::RecordHealth {
                cluster_id,
                rtt_ms,
                online,
            } => {
                if let Err(error) = ctx
                    .sqlite
                    .update_peer_health(&cluster_id, online, rtt_ms, now_ms())
                    .await
                {
                    tracing::warn!(%cluster_id, %error, "failed to record peer health");
                }
            }
        }
        Ok(())
    }
}
