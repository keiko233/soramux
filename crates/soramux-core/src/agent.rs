//! Agent provider registry and transport resolution.
//!
//! soramux is **ACP-native** (docs/adr/0006-acp-native-agent-integration.md):
//! whenever a provider exposes an Agent Client Protocol entrypoint, soramuxd
//! drives it as an ACP client over stdio. The raw PTY/TUI transport is the
//! fallback for agents without ACP support and for custom commands.
//!
//! The defaults below are pure data; the daemon overlays user configuration and
//! detection results (`ClusterInfoResponse.detected_agents`) on top of them.

use crate::CoreError;
use crate::proto::{AgentProvider, AgentTransport};

/// How to launch a provider over each transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentLaunchSpec {
    /// Provider this spec belongs to.
    pub provider: AgentProvider,
    /// Human-readable name.
    pub display_name: &'static str,
    /// ACP entrypoint (program + args), if the provider speaks ACP natively or via an adapter.
    pub acp_command: Option<&'static [&'static str]>,
    /// Interactive TUI entrypoint for the PTY fallback.
    pub tui_command: Option<&'static [&'static str]>,
}

/// Built-in launch specs. Every entry is overridable in daemon config.
pub const DEFAULT_AGENTS: &[AgentLaunchSpec] = &[
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
        display_name: "Claude Code",
        // Adapter: npm `@agentclientprotocol/claude-agent-acp`.
        acp_command: Some(&["claude-agent-acp"]),
        tui_command: Some(&["claude"]),
    },
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_CODEX,
        display_name: "Codex CLI",
        // Adapter: npm `@agentclientprotocol/codex-acp`.
        acp_command: Some(&["codex-acp"]),
        tui_command: Some(&["codex"]),
    },
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
        display_name: "Antigravity",
        // Native ACP stdio server (`agy acp`); Google's agent CLI, superseding Gemini CLI.
        acp_command: Some(&["agy", "acp"]),
        tui_command: Some(&["agy"]),
    },
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_OPENCODE,
        display_name: "OpenCode",
        acp_command: Some(&["opencode", "acp"]),
        tui_command: Some(&["opencode"]),
    },
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_CURSOR,
        display_name: "Cursor Agent",
        // ACP entrypoint unverified; configure explicitly until detection confirms it.
        acp_command: None,
        tui_command: Some(&["cursor-agent"]),
    },
];

/// Looks up the built-in launch spec for `provider`.
#[must_use]
pub fn default_spec(provider: AgentProvider) -> Option<&'static AgentLaunchSpec> {
    DEFAULT_AGENTS.iter().find(|s| s.provider == provider)
}

impl AgentLaunchSpec {
    /// Resolves the transport for a new session: `UNSPECIFIED` prefers ACP and
    /// falls back to PTY; an explicit request must be satisfiable.
    ///
    /// # Errors
    /// Returns [`CoreError::TransportUnavailable`] if the requested (or any) transport is missing.
    pub fn resolve_transport(
        &self,
        requested: AgentTransport,
    ) -> Result<AgentTransport, CoreError> {
        let unavailable = |transport| CoreError::TransportUnavailable {
            provider: self.display_name,
            transport,
        };
        match requested {
            AgentTransport::AGENT_TRANSPORT_ACP => self
                .acp_command
                .map(|_| AgentTransport::AGENT_TRANSPORT_ACP)
                .ok_or_else(|| unavailable("ACP")),
            AgentTransport::AGENT_TRANSPORT_PTY => self
                .tui_command
                .map(|_| AgentTransport::AGENT_TRANSPORT_PTY)
                .ok_or_else(|| unavailable("PTY")),
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED => {
                match (self.acp_command, self.tui_command) {
                    (Some(_), _) => Ok(AgentTransport::AGENT_TRANSPORT_ACP),
                    (None, Some(_)) => Ok(AgentTransport::AGENT_TRANSPORT_PTY),
                    (None, None) => Err(unavailable("ACP or PTY")),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unspecified_prefers_acp() {
        let spec = default_spec(AgentProvider::AGENT_PROVIDER_ANTIGRAVITY).unwrap();
        assert_eq!(
            spec.resolve_transport(AgentTransport::AGENT_TRANSPORT_UNSPECIFIED),
            Ok(AgentTransport::AGENT_TRANSPORT_ACP)
        );
    }

    #[test]
    fn falls_back_to_pty_without_acp() {
        let spec = default_spec(AgentProvider::AGENT_PROVIDER_CURSOR).unwrap();
        assert_eq!(
            spec.resolve_transport(AgentTransport::AGENT_TRANSPORT_UNSPECIFIED),
            Ok(AgentTransport::AGENT_TRANSPORT_PTY)
        );
        assert!(
            spec.resolve_transport(AgentTransport::AGENT_TRANSPORT_ACP)
                .is_err()
        );
    }

    #[test]
    fn every_builtin_provider_is_launchable() {
        for spec in DEFAULT_AGENTS {
            assert!(
                spec.resolve_transport(AgentTransport::AGENT_TRANSPORT_UNSPECIFIED)
                    .is_ok(),
                "{}",
                spec.display_name
            );
        }
    }
}
