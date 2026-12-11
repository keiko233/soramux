//! Client configuration and endpoint resolution.

use std::fmt;
#[cfg(unix)]
use std::path::PathBuf;

use soramux_core::ids::ClusterId;
use soramux_transport::{LocalEndpoint, LocalProtocol, default_endpoint};

use crate::SdkError;

/// Environment variable holding the daemon endpoint (docs/standards/agent-prompt-template.md).
pub const SOCKET_ENV: &str = "SORAMUX_SOCKET";
/// Environment variable holding the target cluster id.
pub const CLUSTER_ENV: &str = "SORAMUX_CLUSTER_ID";
/// Environment variable holding the scoped session token.
pub const TOKEN_ENV: &str = "SORAMUX_SESSION_TOKEN";

/// Configuration for [`crate::SoramuxClient`].
///
/// The session token is stored privately and redacted from [`fmt::Debug`].
#[derive(Clone)]
pub struct SoramuxClientConfig {
    endpoint: LocalEndpoint,
    cluster_id: ClusterId,
    session_token: Option<String>,
    protocol: LocalProtocol,
}

impl SoramuxClientConfig {
    /// Creates a configuration for `endpoint` targeting the local cluster.
    #[must_use]
    pub fn new(endpoint: LocalEndpoint) -> Self {
        Self {
            endpoint,
            cluster_id: ClusterId::local(),
            session_token: None,
            protocol: LocalProtocol::Http1,
        }
    }

    /// Creates a configuration from a `--socket` / `SORAMUX_SOCKET` value.
    #[must_use]
    pub fn from_socket_arg(value: impl Into<String>) -> Self {
        Self::new(endpoint_from_socket_arg(value))
    }

    /// Returns a configuration resolved from the environment.
    ///
    /// `SORAMUX_SOCKET` overrides the platform default endpoint; missing
    /// `SORAMUX_CLUSTER_ID` means `"local"`.
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] when the cluster id is malformed,
    /// and [`SdkError::Unavailable`] when no default endpoint can be
    /// determined on this host.
    pub fn from_env() -> Result<Self, SdkError> {
        let endpoint = match std::env::var(SOCKET_ENV) {
            Ok(value) if !value.trim().is_empty() => endpoint_from_socket_arg(value),
            _ => default_endpoint(|key| std::env::var(key).ok()).map_err(SdkError::from)?,
        };
        let cluster = std::env::var(CLUSTER_ENV).unwrap_or_else(|_| "local".to_owned());
        let cluster_id = ClusterId::parse(&cluster)
            .map_err(|error| SdkError::InvalidArgument(error.to_string()))?;
        let session_token = std::env::var(TOKEN_ENV)
            .ok()
            .map(|token| token.trim().to_owned())
            .filter(|token| !token.is_empty());
        Ok(Self {
            endpoint,
            cluster_id,
            session_token,
            protocol: LocalProtocol::Http1,
        })
    }

    /// Sets the target cluster id sent as `x-cluster-id`.
    #[must_use]
    pub fn with_cluster_id(mut self, cluster_id: ClusterId) -> Self {
        self.cluster_id = cluster_id;
        self
    }

    /// Sets the session token sent as `Authorization: Bearer <token>`.
    #[must_use]
    pub fn with_session_token(mut self, token: impl Into<String>) -> Self {
        self.session_token = Some(token.into());
        self
    }

    /// Sets the local IPC wire protocol.
    #[must_use]
    pub fn with_protocol(mut self, protocol: LocalProtocol) -> Self {
        self.protocol = protocol;
        self
    }

    /// The daemon endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &LocalEndpoint {
        &self.endpoint
    }

    /// The target cluster id.
    #[must_use]
    pub fn cluster_id(&self) -> &ClusterId {
        &self.cluster_id
    }

    /// The scoped session token, if configured.
    #[must_use]
    pub fn session_token(&self) -> Option<&str> {
        self.session_token.as_deref()
    }

    /// The local IPC wire protocol.
    #[must_use]
    pub fn protocol(&self) -> LocalProtocol {
        self.protocol
    }
}

impl fmt::Debug for SoramuxClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SoramuxClientConfig")
            .field("endpoint", &self.endpoint)
            .field("cluster_id", &self.cluster_id)
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .field("protocol", &self.protocol)
            .finish()
    }
}

/// Converts a `--socket` / `SORAMUX_SOCKET` value into a platform endpoint.
///
/// On Unix the value is a filesystem path; on Windows it is a named-pipe name
/// such as `\\.\pipe\soramux-alice`.
#[cfg(unix)]
#[must_use]
pub fn endpoint_from_socket_arg(value: impl Into<String>) -> LocalEndpoint {
    LocalEndpoint::Unix(PathBuf::from(value.into()))
}

/// Converts a `--socket` / `SORAMUX_SOCKET` value into a platform endpoint.
///
/// On Unix the value is a filesystem path; on Windows it is a named-pipe name
/// such as `\\.\pipe\soramux-alice`.
#[cfg(windows)]
#[must_use]
pub fn endpoint_from_socket_arg(value: impl Into<String>) -> LocalEndpoint {
    LocalEndpoint::NamedPipe(value.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_the_session_token() {
        let config = SoramuxClientConfig::from_socket_arg("/tmp/soramux.sock")
            .with_session_token("super-secret");
        let rendered = format!("{config:?}");
        assert!(rendered.contains("<redacted>"));
        assert!(!rendered.contains("super-secret"));
    }

    #[test]
    fn socket_arg_maps_to_platform_endpoint() {
        let endpoint = endpoint_from_socket_arg("/tmp/soramux.sock");
        #[cfg(unix)]
        assert_eq!(
            endpoint,
            LocalEndpoint::Unix(PathBuf::from("/tmp/soramux.sock"))
        );
        #[cfg(windows)]
        assert_eq!(
            endpoint,
            LocalEndpoint::NamedPipe("/tmp/soramux.sock".into())
        );
    }
}
