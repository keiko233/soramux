//! `RootSupervisor` (`OneForOne`): starts the root-level actors, restarts any that fail
//! without touching their siblings, and runs the ordered shutdown of
//! docs/architecture/actor-supervision.md#shutdown-ordering.
//!
//! Children are registered under per-daemon names (see [`crate::context::Ctx::actor_name`]),
//! so callers always resolve the current incarnation of a restarted child.

use std::sync::Arc;

use ractor::{Actor, ActorCell, ActorProcessingErr, ActorRef, RpcReplyPort, SupervisionEvent};
use soramux_core::agent::AgentCatalog;
use soramux_runtime::capability::CapabilityProbe;
use tokio::sync::watch;

use crate::actors::account::AccountQuotaActor;
use crate::actors::capability::{CapabilityRegistryActor, CapabilityRegistryArgs};
use crate::actors::catalog::{AgentCatalogActor, AgentCatalogArgs};
use crate::actors::coordination::CoordinationActor;
use crate::actors::event_bus::EventBusActor;
use crate::actors::peer::PeerRegistryActor;
use crate::actors::session_supervisor::SessionSupervisor;
use crate::actors::usage::UsageScannerActor;
use crate::actors::worktree::WorktreeManagerActor;
use crate::context::{ActorKind, SharedCtx, reply};

/// Order in which root children are stopped (sessions are stopped first, separately;
/// `AgentCatalog` stops after `CapabilityRegistry`, ADR 0010 §3.2).
const STOP_ORDER: [ActorKind; 9] = [
    ActorKind::SessionSupervisor,
    ActorKind::Worktree,
    ActorKind::UsageScanner,
    ActorKind::CapabilityRegistry,
    ActorKind::AgentCatalog,
    ActorKind::AccountQuota,
    ActorKind::Coordination,
    ActorKind::PeerRegistry,
    ActorKind::EventBus,
];

/// Messages accepted by [`RootSupervisor`].
#[derive(Debug)]
pub enum RootMsg {
    /// Stop every child in shutdown order, then stop the root.
    Shutdown {
        /// Replies once every child has stopped.
        reply: RpcReplyPort<()>,
    },
}

/// The root supervisor.
#[derive(Debug)]
pub struct RootSupervisor {
    capability_probe: Arc<dyn CapabilityProbe>,
    catalog_publisher: watch::Sender<Arc<AgentCatalog>>,
}

impl RootSupervisor {
    /// Constructs the root supervisor with the injected [`CapabilityProbe`] and shared catalog
    /// `watch::Sender` (retained across `OneForOne` restarts of `AgentCatalogActor`, ADR 0010 §3.2).
    #[must_use]
    pub fn new(
        capability_probe: Arc<dyn CapabilityProbe>,
        catalog_publisher: watch::Sender<Arc<AgentCatalog>>,
    ) -> Self {
        Self {
            capability_probe,
            catalog_publisher,
        }
    }
}

/// Actor state.
#[derive(Debug)]
pub struct RootState {
    ctx: SharedCtx,
    capability_probe: Arc<dyn CapabilityProbe>,
    catalog_publisher: watch::Sender<Arc<AgentCatalog>>,
    shutting_down: bool,
}

async fn spawn_child(
    ctx: &SharedCtx,
    capability_probe: &Arc<dyn CapabilityProbe>,
    catalog_publisher: &watch::Sender<Arc<AgentCatalog>>,
    kind: ActorKind,
    supervisor: ActorCell,
) -> Result<(), ActorProcessingErr> {
    let name = Some(ctx.actor_name(kind));
    let ctx = Arc::clone(ctx);
    match kind {
        ActorKind::EventBus => {
            Actor::spawn_linked(name, EventBusActor, ctx, supervisor).await?;
        }
        ActorKind::PeerRegistry => {
            Actor::spawn_linked(name, PeerRegistryActor, ctx, supervisor).await?;
        }
        ActorKind::AccountQuota => {
            Actor::spawn_linked(name, AccountQuotaActor::default(), ctx, supervisor).await?;
        }
        ActorKind::AgentCatalog => {
            let args = AgentCatalogArgs {
                ctx,
                publisher: catalog_publisher.clone(),
                verify_cursor_on_start: true,
            };
            Actor::spawn_linked(name, AgentCatalogActor, args, supervisor).await?;
        }
        ActorKind::CapabilityRegistry => {
            let args = CapabilityRegistryArgs::production(ctx, Arc::clone(capability_probe));
            Actor::spawn_linked(name, CapabilityRegistryActor, args, supervisor).await?;
        }
        ActorKind::UsageScanner => {
            Actor::spawn_linked(name, UsageScannerActor, ctx, supervisor).await?;
        }
        ActorKind::Worktree => {
            Actor::spawn_linked(name, WorktreeManagerActor, ctx, supervisor).await?;
        }
        ActorKind::Coordination => {
            Actor::spawn_linked(name, CoordinationActor, ctx, supervisor).await?;
        }
        ActorKind::SessionSupervisor => {
            Actor::spawn_linked(name, SessionSupervisor, ctx, supervisor).await?;
        }
        ActorKind::Root => {}
    }
    Ok(())
}

impl RootState {
    fn kind_of(&self, cell: &ActorCell) -> Option<ActorKind> {
        let name = cell.get_name()?;
        ActorKind::CHILDREN
            .into_iter()
            .find(|kind| self.ctx.actor_name(*kind) == name)
    }

    async fn restart(&self, myself: &ActorRef<RootMsg>, cell: &ActorCell, why: &str) {
        if self.shutting_down {
            return;
        }
        let Some(kind) = self.kind_of(cell) else {
            return;
        };
        tracing::error!(actor = kind.as_str(), %why, "root child terminated; restarting (OneForOne)");
        if let Err(error) = spawn_child(
            &self.ctx,
            &self.capability_probe,
            &self.catalog_publisher,
            kind,
            myself.get_cell(),
        )
        .await
        {
            tracing::error!(actor = kind.as_str(), %error, "failed to restart root child");
        }
    }
}

impl Actor for RootSupervisor {
    type Msg = RootMsg;
    type State = RootState;
    type Arguments = SharedCtx;

    async fn pre_start(
        &self,
        myself: ActorRef<Self::Msg>,
        ctx: SharedCtx,
    ) -> Result<Self::State, ActorProcessingErr> {
        for kind in ActorKind::CHILDREN {
            spawn_child(
                &ctx,
                &self.capability_probe,
                &self.catalog_publisher,
                kind,
                myself.get_cell(),
            )
            .await?;
        }
        Ok(RootState {
            ctx,
            capability_probe: Arc::clone(&self.capability_probe),
            catalog_publisher: self.catalog_publisher.clone(),
            shutting_down: false,
        })
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            RootMsg::Shutdown { reply: port } => {
                state.shutting_down = true;
                let grace = state.ctx.tunables.shutdown_grace;
                for kind in STOP_ORDER {
                    if let Some(cell) = ractor::registry::where_is(state.ctx.actor_name(kind))
                        && let Err(error) = cell.stop_and_wait(None, Some(grace)).await
                    {
                        tracing::warn!(actor = kind.as_str(), %error, "actor did not stop in time");
                    }
                }
                reply(port, ());
                myself.stop(None);
            }
        }
        Ok(())
    }

    async fn handle_supervisor_evt(
        &self,
        myself: ActorRef<Self::Msg>,
        event: SupervisionEvent,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match event {
            SupervisionEvent::ActorTerminated(cell, _, reason) => {
                let why = reason.unwrap_or_else(|| "stopped".to_owned());
                state.restart(&myself, &cell, &why).await;
            }
            SupervisionEvent::ActorFailed(cell, error) => {
                state.restart(&myself, &cell, &error.to_string()).await;
            }
            _ => {}
        }
        Ok(())
    }
}
