//! Pure request-shaping helpers for provider-id-aware SDK calls.

use soramux_proto::v1::{AgentTransport, CreateSessionRequest, DelegateTaskRequest};

/// Applies a canonical `provider_id` and transport to a `CreateSessionRequest`.
///
/// `provider_id` takes precedence over the legacy `provider` enum. Pass `""` to leave provider
/// selection to the request's existing fields; `transport` may be
/// [`AgentTransport::AGENT_TRANSPORT_UNSPECIFIED`] to use the catalog entry's default.
#[must_use]
pub fn create_session_request_with_provider(
    request: CreateSessionRequest,
    provider_id: &str,
    transport: AgentTransport,
) -> CreateSessionRequest {
    CreateSessionRequest {
        provider_id: provider_id.to_owned(),
        transport: transport.into(),
        ..request
    }
}

/// Applies a canonical `provider_id` to a `DelegateTaskRequest`.
///
/// A non-empty value is never overridden by the parent's provider (ADR 0010 §6).
#[must_use]
pub fn delegate_request_with_provider(
    request: DelegateTaskRequest,
    provider_id: &str,
) -> DelegateTaskRequest {
    DelegateTaskRequest {
        provider_id: provider_id.to_owned(),
        ..request
    }
}

#[cfg(test)]
mod tests {
    use soramux_proto::v1::AgentProvider;

    use super::*;

    #[test]
    fn create_session_provider_id_and_transport_override_legacy_fields() {
        let request = create_session_request_with_provider(
            CreateSessionRequest {
                provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                provider_id: "ignored".to_owned(),
                ..Default::default()
            },
            "custom:reviewer",
            AgentTransport::AGENT_TRANSPORT_TERMINAL,
        );
        assert_eq!(request.provider_id, "custom:reviewer");
        assert_eq!(request.transport, AgentTransport::AGENT_TRANSPORT_TERMINAL);
        assert_eq!(
            request.provider.as_known(),
            Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE)
        );
    }

    #[test]
    fn delegate_provider_id_is_copied_verbatim() {
        let request = delegate_request_with_provider(
            DelegateTaskRequest {
                prompt: "review".to_owned(),
                ..Default::default()
            },
            "registry:goose",
        );
        assert_eq!(request.provider_id, "registry:goose");
        assert_eq!(request.prompt, "review");

        let cleared = delegate_request_with_provider(request, "");
        assert!(cleared.provider_id.is_empty());
    }
}
