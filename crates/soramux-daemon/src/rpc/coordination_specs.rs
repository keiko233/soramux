//! Shared `TaskSpec` DAG orchestration, cross-provider review, and parallel `RaceGroup` mode (ADR 0020).

use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    ExecuteTaskSpecRequest, GetRaceGroupRequest, GetTaskSpecRequest, ListRaceGroupsRequest,
    ListRaceGroupsResponse, ListTaskSpecsRequest, ListTaskSpecsResponse, RaceGroup,
    SelectRaceWinnerRequest, StartRaceRequest, TaskSpec, UpsertTaskSpecRequest,
};

use crate::rpc::Caller;
use crate::rpc::coordination::CoordinationRpc;

#[allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "async seam signature preserved for ADR 0016-0021 PR implementations"
)]
impl CoordinationRpc {
    fn require_operator_for_race(ctx: &RequestContext) -> Result<(), ConnectError> {
        match Caller::of(ctx) {
            Caller::Operator | Caller::Peer(_) => Ok(()),
            Caller::Agent(_) | Caller::PairingPeer { .. } => Err(ConnectError::permission_denied(
                "race mode is restricted to operators",
            )),
        }
    }

    pub(crate) async fn handle_upsert_task_spec(
        &self,
        _ctx: &RequestContext,
        _request: ServiceRequest<'_, UpsertTaskSpecRequest>,
    ) -> ServiceResult<TaskSpec> {
        let _ = &self.ctx;
        Err(ConnectError::unimplemented(
            "UpsertTaskSpec: pending ADR 0020",
        ))
    }

    pub(crate) async fn handle_get_task_spec(
        &self,
        _ctx: &RequestContext,
        _request: ServiceRequest<'_, GetTaskSpecRequest>,
    ) -> ServiceResult<TaskSpec> {
        Err(ConnectError::unimplemented("GetTaskSpec: pending ADR 0020"))
    }

    pub(crate) async fn handle_list_task_specs(
        &self,
        _ctx: &RequestContext,
        _request: ServiceRequest<'_, ListTaskSpecsRequest>,
    ) -> ServiceResult<ListTaskSpecsResponse> {
        Err(ConnectError::unimplemented(
            "ListTaskSpecs: pending ADR 0020",
        ))
    }

    pub(crate) async fn handle_execute_task_spec(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, ExecuteTaskSpecRequest>,
    ) -> ServiceResult<TaskSpec> {
        Self::require_operator_for_race(ctx)?;
        Err(ConnectError::unimplemented(
            "ExecuteTaskSpec: pending ADR 0020",
        ))
    }

    pub(crate) async fn handle_start_race(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, StartRaceRequest>,
    ) -> ServiceResult<RaceGroup> {
        Self::require_operator_for_race(ctx)?;
        Err(ConnectError::unimplemented("StartRace: pending ADR 0020"))
    }

    pub(crate) async fn handle_get_race_group(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, GetRaceGroupRequest>,
    ) -> ServiceResult<RaceGroup> {
        Self::require_operator_for_race(ctx)?;
        Err(ConnectError::unimplemented(
            "GetRaceGroup: pending ADR 0020",
        ))
    }

    pub(crate) async fn handle_list_race_groups(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, ListRaceGroupsRequest>,
    ) -> ServiceResult<ListRaceGroupsResponse> {
        Self::require_operator_for_race(ctx)?;
        Err(ConnectError::unimplemented(
            "ListRaceGroups: pending ADR 0020",
        ))
    }

    pub(crate) async fn handle_select_race_winner(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, SelectRaceWinnerRequest>,
    ) -> ServiceResult<RaceGroup> {
        Self::require_operator_for_race(ctx)?;
        Err(ConnectError::unimplemented(
            "SelectRaceWinner: pending ADR 0020",
        ))
    }
}
