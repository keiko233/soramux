//! Remote SSH peer bootstrap, mobile QR pairing, and VAPID Web Push subscriptions (ADR 0021).

use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    BootstrapSshPeerRequest, CreateMobilePairingInviteRequest, Empty, ListPairedDevicesResponse,
    MobilePairingInvite, PeerNode, RegisterPushSubscriptionRequest, RevokePairedDeviceRequest,
    UnregisterPushSubscriptionRequest, VapidPublicKeyResponse,
};

use crate::rpc::Caller;
use crate::rpc::cluster::ClusterRpc;

#[allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "async seam signature preserved for ADR 0016-0021 PR implementations"
)]
impl ClusterRpc {
    fn require_operator_for_remote(ctx: &RequestContext) -> Result<(), ConnectError> {
        match Caller::of(ctx) {
            Caller::Operator | Caller::Peer(_) => Ok(()),
            Caller::Agent(_) | Caller::PairingPeer { .. } => Err(ConnectError::permission_denied(
                "procedure is restricted to operators",
            )),
        }
    }

    pub(crate) async fn handle_bootstrap_ssh_peer(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, BootstrapSshPeerRequest>,
    ) -> ServiceResult<PeerNode> {
        Self::require_operator_for_remote(ctx)?;
        let _ = &self.ctx;
        Err(ConnectError::unimplemented(
            "BootstrapSshPeer: pending ADR 0021",
        ))
    }

    pub(crate) async fn handle_create_mobile_pairing_invite(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, CreateMobilePairingInviteRequest>,
    ) -> ServiceResult<MobilePairingInvite> {
        Self::require_operator_for_remote(ctx)?;
        Err(ConnectError::unimplemented(
            "CreateMobilePairingInvite: pending ADR 0021",
        ))
    }

    pub(crate) async fn handle_list_paired_devices(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListPairedDevicesResponse> {
        Self::require_operator_for_remote(ctx)?;
        Err(ConnectError::unimplemented(
            "ListPairedDevices: pending ADR 0021",
        ))
    }

    pub(crate) async fn handle_revoke_paired_device(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, RevokePairedDeviceRequest>,
    ) -> ServiceResult<Empty> {
        Self::require_operator_for_remote(ctx)?;
        Err(ConnectError::unimplemented(
            "RevokePairedDevice: pending ADR 0021",
        ))
    }

    pub(crate) async fn handle_get_vapid_public_key(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<VapidPublicKeyResponse> {
        Self::require_operator_for_remote(ctx)?;
        Err(ConnectError::unimplemented(
            "GetVapidPublicKey: pending ADR 0021",
        ))
    }

    pub(crate) async fn handle_register_push_subscription(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, RegisterPushSubscriptionRequest>,
    ) -> ServiceResult<Empty> {
        Self::require_operator_for_remote(ctx)?;
        Err(ConnectError::unimplemented(
            "RegisterPushSubscription: pending ADR 0021",
        ))
    }

    pub(crate) async fn handle_unregister_push_subscription(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, UnregisterPushSubscriptionRequest>,
    ) -> ServiceResult<Empty> {
        Self::require_operator_for_remote(ctx)?;
        Err(ConnectError::unimplemented(
            "UnregisterPushSubscription: pending ADR 0021",
        ))
    }
}
