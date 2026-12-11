//! `AccountService` (admin; agent tokens are rejected by the middleware).

use connectrpc::{RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    AccountProfile, AccountStatus, AgentProvider, ApplyProviderIntegrationRequest,
    CheckAccountStatusRequest, CheckAllAccountStatusesRequest, CheckAllAccountStatusesResponse,
    CreateAccountProfileRequest, DeleteAccountProfileRequest, Empty, GetProviderIntegrationRequest,
    GetQuotaSnapshotsRequest, GetQuotaSnapshotsResponse, GetUsageSummaryRequest,
    ImportLocalProvidersRequest, ImportLocalProvidersResponse, ListAccountsRequest,
    ListAccountsResponse, ProviderIntegrationStatus, QuotaSnapshot, RefreshAllQuotasRequest,
    RefreshQuotaRequest, UpdateAccountProfileRequest, UsageSummaryResponse,
};
use soramux_proto::connect::soramux::v1::AccountService;

use crate::actors::account::AccountQuotaMsg;
use crate::context::{SharedCtx, call};
use crate::error::DaemonError;
use crate::rpc::rpc;

/// `AccountService` implementation.
#[derive(Debug)]
pub struct AccountRpc {
    pub(crate) ctx: SharedCtx,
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
    async fn get_account_failover_policies(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_core::proto::GetAccountFailoverPoliciesResponse> {
        self.handle_get_account_failover_policies(&ctx, request)
            .await
    }

    async fn set_account_failover_policy(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::AccountFailoverPolicy>,
    ) -> ServiceResult<soramux_core::proto::AccountFailoverPolicy> {
        self.handle_set_account_failover_policy(&ctx, request).await
    }

    async fn list_accounts(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ListAccountsRequest>,
    ) -> ServiceResult<ListAccountsResponse> {
        let request = request.to_owned_message();
        let provider_filter = request
            .provider_filter
            .as_known()
            .filter(|p| *p != AgentProvider::AGENT_PROVIDER_UNSPECIFIED);
        let provider_id_filter = Some(request.provider_id_filter).filter(|p| !p.trim().is_empty());
        let result = async {
            let accounts = self.ctx.accounts()?;
            let accounts = call(
                &accounts,
                |r| AccountQuotaMsg::ListProfiles {
                    provider_filter,
                    provider_id_filter,
                    enabled_only: request.enabled_only,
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
        request: ServiceRequest<'_, UpdateAccountProfileRequest>,
    ) -> ServiceResult<AccountProfile> {
        let request = request.to_owned_message();
        let result = async {
            let accounts = self.ctx.accounts()?;
            call(
                &accounts,
                |r| AccountQuotaMsg::UpdateProfile { request, reply: r },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn get_provider_integration(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetProviderIntegrationRequest>,
    ) -> ServiceResult<ProviderIntegrationStatus> {
        let request = request.to_owned_message();
        let result = async {
            let accounts = self.ctx.accounts()?;
            call(
                &accounts,
                |r| AccountQuotaMsg::GetProviderIntegration { request, reply: r },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn apply_provider_integration(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ApplyProviderIntegrationRequest>,
    ) -> ServiceResult<ProviderIntegrationStatus> {
        let request = request.to_owned_message();
        let result = async {
            let accounts = self.ctx.accounts()?;
            call(
                &accounts,
                |r| AccountQuotaMsg::ApplyProviderIntegration { request, reply: r },
                None,
            )
            .await
        }
        .await;
        rpc(result)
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
        request: ServiceRequest<'_, CheckAccountStatusRequest>,
    ) -> ServiceResult<AccountStatus> {
        let request = request.to_owned_message();
        let result = async {
            if request.profile_id.is_empty() {
                return Err(DaemonError::invalid("profile_id is required"));
            }
            let accounts = self.ctx.accounts()?;
            call(
                &accounts,
                |r| AccountQuotaMsg::CheckStatus {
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

    async fn check_all_account_statuses(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CheckAllAccountStatusesRequest>,
    ) -> ServiceResult<CheckAllAccountStatusesResponse> {
        let request = request.to_owned_message();
        let result = async {
            let accounts = self.ctx.accounts()?;
            let statuses = call(
                &accounts,
                |r| AccountQuotaMsg::CheckAllStatuses {
                    profile_ids: request.profile_ids,
                    force: request.force,
                    reply: r,
                },
                None,
            )
            .await?;
            Ok(CheckAllAccountStatusesResponse {
                statuses,
                checked_unix_ms: crate::context::now_ms(),
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    async fn import_local_providers(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ImportLocalProvidersRequest>,
    ) -> ServiceResult<ImportLocalProvidersResponse> {
        let request = request.to_owned_message();
        let result = async {
            let accounts = self.ctx.accounts()?;
            call(
                &accounts,
                |r| AccountQuotaMsg::ImportLocalProviders {
                    dry_run: request.dry_run,
                    reply: r,
                },
                None,
            )
            .await
        }
        .await;
        rpc(result)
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

    async fn refresh_all_quotas(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, RefreshAllQuotasRequest>,
    ) -> ServiceResult<GetQuotaSnapshotsResponse> {
        let request = request.to_owned_message();
        let result = async {
            let accounts = self.ctx.accounts()?;
            let snapshots = call(
                &accounts,
                |r| AccountQuotaMsg::RefreshAll {
                    force: request.force,
                    profile_ids: request.profile_ids,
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
}
