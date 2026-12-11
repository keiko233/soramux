//! Isolated-origin live dev-server preview tunnel RPC handlers (ADR 0018).

use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    ClosePreviewTunnelRequest, Empty, ListPreviewEndpointsRequest, ListPreviewEndpointsResponse,
    OpenPreviewTunnelRequest, PreviewEndpoint,
};

use crate::rpc::workspace::WorkspaceRpc;

#[allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "async seam signature preserved for ADR 0016-0021 PR implementations"
)]
impl WorkspaceRpc {
    pub(crate) async fn handle_list_preview_endpoints(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, ListPreviewEndpointsRequest>,
    ) -> ServiceResult<ListPreviewEndpointsResponse> {
        Self::require_operator(ctx)?;
        let _ = &self.ctx;
        Err(ConnectError::unimplemented(
            "ListPreviewEndpoints: pending ADR 0018",
        ))
    }

    pub(crate) async fn handle_open_preview_tunnel(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, OpenPreviewTunnelRequest>,
    ) -> ServiceResult<PreviewEndpoint> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "OpenPreviewTunnel: pending ADR 0018",
        ))
    }

    pub(crate) async fn handle_close_preview_tunnel(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, ClosePreviewTunnelRequest>,
    ) -> ServiceResult<Empty> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "ClosePreviewTunnel: pending ADR 0018",
        ))
    }
}
