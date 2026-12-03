//! `AccountService` (admin; agent tokens are rejected by the middleware).

use connectrpc::{RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    AccountProfile, AccountStatus, AgentProvider, CheckAccountStatusRequest,
    CheckAllAccountStatusesRequest, CheckAllAccountStatusesResponse, CreateAccountProfileRequest,
    DeleteAccountProfileRequest, Empty, GetQuotaSnapshotsRequest, GetQuotaSnapshotsResponse,
    GetUsageSummaryRequest, ImportLocalProvidersRequest, ImportLocalProvidersResponse,
    ListAccountsRequest, ListAccountsResponse, QuotaSnapshot, RefreshQuotaRequest,
    UpdateAccountProfileRequest, UsageSummaryResponse,
};
use soramux_proto::connect::soramux::v1::AccountService;

use crate::actors::account::AccountQuotaMsg;
use crate::context::{SharedCtx, call};
use crate::error::DaemonError;
use crate::rpc::rpc;

/// `AccountService` implementation.
#[derive(Debug)]
pub struct AccountRpc {
    ctx: SharedCtx,
}

impl AccountRpc {
    pub(crate) fn new(ctx: &SharedCtx) -> Self {
        Self { ctx: ctx.clone() }
    }
}

#[allow(
    refining_impl_trait,
    reason = "handlers return owned response messages, which implement Encodable"
)]
impl AccountService for AccountRpc {
    async fn list_accounts(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ListAccountsRequest>,
    ) -> ServiceResult<ListAccountsResponse> {
        let provider_filter = request
            .to_owned_message()
            .provider_filter
            .as_known()
            .filter(|p| *p != AgentProvider::AGENT_PROVIDER_UNSPECIFIED);
        let result = async {
            let accounts = self.ctx.accounts()?;
            let accounts = call(
                &accounts,
                |r| AccountQuotaMsg::ListProfiles {
                    provider_filter,
                    reply: r,
                },
                None,
            )
            .await?;
            Ok(ListAccountsResponse {
                accounts,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    async fn create_account_profile(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CreateAccountProfileRequest>,
    ) -> ServiceResult<AccountProfile> {
        let request = request.to_owned_message();
        let result = async {
            let accounts = self.ctx.accounts()?;
            call(
                &accounts,
                |r| AccountQuotaMsg::CreateProfile { request, reply: r },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn update_account_profile(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, UpdateAccountProfileRequest>,
    ) -> ServiceResult<AccountProfile> {
        rpc(Err(DaemonError::Internal(
            "UpdateAccountProfile not yet wired (ADR 0012 Wave 1)".to_owned(),
        )))
    }

    async fn delete_account_profile(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, DeleteAccountProfileRequest>,
    ) -> ServiceResult<Empty> {
        let request = request.to_owned_message();
        let result = async {
            let accounts = self.ctx.accounts()?;
            call(
                &accounts,
                |r| AccountQuotaMsg::DeleteProfile {
                    profile_id: request.profile_id,
                    wipe_config_dir: request.wipe_config_dir,
                    reply: r,
                },
                None,
            )
            .await
            .map(|()| Empty::default())
        }
        .await;
        rpc(result)
    }

    async fn check_account_status(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, CheckAccountStatusRequest>,
    ) -> ServiceResult<AccountStatus> {
        rpc(Err(DaemonError::Internal(
            "CheckAccountStatus not yet wired (ADR 0012 Wave 1)".to_owned(),
        )))
    }

    async fn check_all_account_statuses(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, CheckAllAccountStatusesRequest>,
    ) -> ServiceResult<CheckAllAccountStatusesResponse> {
        rpc(Err(DaemonError::Internal(
            "CheckAllAccountStatuses not yet wired (ADR 0012 Wave 1)".to_owned(),
        )))
    }

    async fn import_local_providers(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, ImportLocalProvidersRequest>,
    ) -> ServiceResult<ImportLocalProvidersResponse> {
        rpc(Err(DaemonError::Internal(
            "ImportLocalProviders not yet wired (ADR 0012 Wave 1)".to_owned(),
        )))
    }

    async fn get_quota_snapshots(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetQuotaSnapshotsRequest>,
    ) -> ServiceResult<GetQuotaSnapshotsResponse> {
        let profile_ids = request.to_owned_message().profile_ids;
        let result = async {
            let accounts = self.ctx.accounts()?;
            let snapshots = call(
                &accounts,
                |r| AccountQuotaMsg::Snapshots {
                    profile_ids,
                    reply: r,
                },
                None,
            )
            .await?;
            Ok(GetQuotaSnapshotsResponse {
                snapshots,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    async fn refresh_quota(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, RefreshQuotaRequest>,
    ) -> ServiceResult<QuotaSnapshot> {
        let request = request.to_owned_message();
        let result = async {
            if request.profile_id.is_empty() {
                return Err(DaemonError::invalid("profile_id is required"));
            }
            let accounts = self.ctx.accounts()?;
            call(
                &accounts,
                |r| AccountQuotaMsg::Refresh {
                    profile_id: request.profile_id,
                    force: request.force,
                    reply: r,
                },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn get_usage_summary(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetUsageSummaryRequest>,
    ) -> ServiceResult<UsageSummaryResponse> {
        let request = request.to_owned_message();
        let result = async {
            let accounts = self.ctx.accounts()?;
            call(
                &accounts,
                |r| AccountQuotaMsg::UsageSummary {
                    from_unix_ms: request.from_unix_ms,
                    to_unix_ms: request.to_unix_ms,
                    profile_id: Some(request.profile_id).filter(|p| !p.is_empty()),
                    reply: r,
                },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }
}
