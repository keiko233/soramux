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
use crate::proto::{AgentProvider, AgentTransport, EffortOption, ModelOption};

/// Static model or reasoning-effort option entry for a built-in provider.
///
/// Serves as the pre-session catalog before a live ACP `session/new` response reports
/// dynamic `configOptions` for that provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticOption {
    /// Wire identifier passed in `model_id` / `reasoning_effort`.
    pub id: &'static str,
    /// Human-readable display label.
    pub name: &'static str,
    /// Optional short summary.
    pub description: &'static str,
}

impl StaticOption {
    /// Converts this entry into a wire [`ModelOption`].
    #[must_use]
    pub fn to_model_option(&self) -> ModelOption {
        ModelOption {
            id: self.id.to_owned(),
            name: self.name.to_owned(),
            description: self.description.to_owned(),
            ..Default::default()
        }
    }

    /// Converts this entry into a wire [`EffortOption`].
    #[must_use]
    pub fn to_effort_option(&self) -> EffortOption {
        EffortOption {
            id: self.id.to_owned(),
            name: self.name.to_owned(),
            description: self.description.to_owned(),
            ..Default::default()
        }
    }
}

/// How to launch a provider over each transport, plus static model/effort defaults.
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
    /// Static model hints shown before ACP reports live `configOptions`.
    pub models: &'static [StaticOption],
    /// Suggested default model id (empty = agent default).
    pub default_model_id: &'static str,
    /// Static reasoning/thought effort hints shown before ACP reports live `configOptions`.
    pub efforts: &'static [StaticOption],
    /// Suggested default reasoning effort (empty = agent default).
    pub default_reasoning_effort: &'static str,
}

const CLAUDE_MODELS: &[StaticOption] = &[
    StaticOption {
        id: "opus",
        name: "Opus",
        description: "Most capable, for complex work",
    },
    StaticOption {
        id: "sonnet",
        name: "Sonnet",
        description: "Balanced speed and quality",
    },
    StaticOption {
        id: "haiku",
        name: "Haiku",
        description: "Fastest, for quick edits",
    },
];

const CLAUDE_EFFORTS: &[StaticOption] = &[
    StaticOption {
        id: "low",
        name: "Low",
        description: "Minimal reasoning for fast responses",
    },
    StaticOption {
        id: "medium",
        name: "Medium",
        description: "Balanced reasoning depth",
    },
    StaticOption {
        id: "high",
        name: "High",
        description: "Deeper reasoning for complex changes",
    },
    StaticOption {
        id: "max",
        name: "Max",
        description: "Maximum reasoning budget",
    },
];

const CODEX_MODELS: &[StaticOption] = &[
    StaticOption {
        id: "gpt-5-codex",
        name: "GPT-5 Codex",
        description: "Flagship coding model",
    },
    StaticOption {
        id: "gpt-5",
        name: "GPT-5",
        description: "General-purpose reasoning model",
    },
    StaticOption {
        id: "o4-mini",
        name: "o4-mini",
        description: "Fast reasoning model",
    },
];

const CODEX_EFFORTS: &[StaticOption] = &[
    StaticOption {
        id: "low",
        name: "Low",
        description: "Fast responses with light reasoning",
    },
    StaticOption {
        id: "medium",
        name: "Medium",
        description: "Balanced reasoning depth",
    },
    StaticOption {
        id: "high",
        name: "High",
        description: "Deep reasoning for harder tasks",
    },
];

const ANTIGRAVITY_MODELS: &[StaticOption] = &[
    StaticOption {
        id: "gemini-2.5-pro",
        name: "Gemini 2.5 Pro",
        description: "Most capable reasoning and coding",
    },
    StaticOption {
        id: "gemini-2.5-flash",
        name: "Gemini 2.5 Flash",
        description: "Fast, low-latency responses",
    },
];

const ANTIGRAVITY_EFFORTS: &[StaticOption] = &[
    StaticOption {
        id: "low",
        name: "Low",
        description: "Light reasoning",
    },
    StaticOption {
        id: "medium",
        name: "Medium",
        description: "Balanced reasoning",
    },
    StaticOption {
        id: "high",
        name: "High",
        description: "Deeper reasoning",
    },
    StaticOption {
        id: "max",
        name: "Max",
        description: "Maximum reasoning budget",
    },
];

/// Built-in launch specs. Every entry is overridable in daemon config.
pub const DEFAULT_AGENTS: &[AgentLaunchSpec] = &[
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
        display_name: "Claude Code",
        // Adapter: npm `@agentclientprotocol/claude-agent-acp`.
        acp_command: Some(&["claude-agent-acp"]),
        tui_command: Some(&["claude"]),
        models: CLAUDE_MODELS,
        default_model_id: "sonnet",
        efforts: CLAUDE_EFFORTS,
        default_reasoning_effort: "high",
    },
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_CODEX,
        display_name: "Codex CLI",
        // Adapter: npm `@agentclientprotocol/codex-acp`.
        acp_command: Some(&["codex-acp"]),
        tui_command: Some(&["codex"]),
        models: CODEX_MODELS,
        default_model_id: "gpt-5-codex",
        efforts: CODEX_EFFORTS,
        default_reasoning_effort: "high",
    },
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
        display_name: "Antigravity",
        // Native ACP stdio server (`agy acp`); Google's agent CLI, superseding Gemini CLI.
        acp_command: Some(&["agy", "acp"]),
        tui_command: Some(&["agy"]),
        models: ANTIGRAVITY_MODELS,
        default_model_id: "",
        efforts: ANTIGRAVITY_EFFORTS,
        default_reasoning_effort: "high",
    },
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_OPENCODE,
        display_name: "OpenCode",
        acp_command: Some(&["opencode", "acp"]),
        tui_command: Some(&["opencode"]),
        models: &[],
        default_model_id: "",
        efforts: &[],
        default_reasoning_effort: "",
    },
    AgentLaunchSpec {
        provider: AgentProvider::AGENT_PROVIDER_CURSOR,
        display_name: "Cursor Agent",
        // ACP entrypoint unverified; configure explicitly until detection confirms it.
        acp_command: None,
        tui_command: Some(&["cursor-agent"]),
        models: &[],
        default_model_id: "",
        efforts: &[],
        default_reasoning_effort: "",
    },
];

/// Result of mapping `model_id` / `reasoning_effort` onto PTY CLI arguments for a built-in
/// provider.
///
/// Only used for the PTY fallback where soramux builds argv directly. ACP sessions apply
/// model and effort through ACP `session/set_config_option` instead.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PtyModelArgs {
    /// Additional CLI arguments to append to the provider's TUI command.
    pub args: Vec<String>,
    /// Whether `model_id` was non-empty and mapped onto a CLI flag.
    pub model_applied: bool,
    /// Whether `reasoning_effort` was non-empty and mapped onto a CLI flag.
    pub effort_applied: bool,
}

/// Validates a model id or reasoning-effort value supplied over RPC.
///
/// Empty values are valid (meaning "agent default"). Non-empty values must not contain ASCII
/// whitespace or control characters (including NUL/newlines) and must not start with `-`
/// (preventing flag injection on the PTY fallback path).
#[must_use]
pub fn is_valid_option_value(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    !value.starts_with('-')
        && !value
            .chars()
            .any(|ch| ch.is_ascii_whitespace() || ch.is_control())
}

/// Maps `model_id` and `reasoning_effort` to CLI flags for built-in PTY providers.
///
/// Custom / unknown providers always return empty args (`model_applied = false`,
/// `effort_applied = false`); callers log a warning when a requested value is unmapped.
#[must_use]
pub fn pty_model_effort_args(
    provider: AgentProvider,
    model_id: &str,
    reasoning_effort: &str,
) -> PtyModelArgs {
    let mut out = PtyModelArgs::default();
    let model = model_id.trim();
    let effort = reasoning_effort.trim();
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE | AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => {
            if !model.is_empty() {
                out.args.push("--model".to_owned());
                out.args.push(model.to_owned());
                out.model_applied = true;
            }
            if !effort.is_empty() {
                out.args.push("--effort".to_owned());
                out.args.push(effort.to_owned());
                out.effort_applied = true;
            }
        }
        AgentProvider::AGENT_PROVIDER_CODEX => {
            if !model.is_empty() {
                out.args.push("--model".to_owned());
                out.args.push(model.to_owned());
                out.model_applied = true;
            }
            if !effort.is_empty() {
                out.args.push("-c".to_owned());
                out.args.push(format!("model_reasoning_effort={effort}"));
                out.effort_applied = true;
            }
        }
        AgentProvider::AGENT_PROVIDER_OPENCODE | AgentProvider::AGENT_PROVIDER_CURSOR => {
            if !model.is_empty() {
                out.args.push("--model".to_owned());
                out.args.push(model.to_owned());
                out.model_applied = true;
            }
        }
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => {}
    }
    out
}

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

    #[test]
    fn pty_model_effort_args_maps_builtin_providers_and_skips_custom() {
        let claude =
            pty_model_effort_args(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE, "opus", "max");
        assert_eq!(claude.args, ["--model", "opus", "--effort", "max"]);
        assert!(claude.model_applied && claude.effort_applied);

        let codex =
            pty_model_effort_args(AgentProvider::AGENT_PROVIDER_CODEX, "gpt-5-codex", "high");
        assert_eq!(
            codex.args,
            [
                "--model",
                "gpt-5-codex",
                "-c",
                "model_reasoning_effort=high"
            ]
        );
        assert!(codex.model_applied && codex.effort_applied);

        let agy = pty_model_effort_args(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            "gemini-2.5-pro",
            "medium",
        );
        assert_eq!(
            agy.args,
            ["--model", "gemini-2.5-pro", "--effort", "medium"]
        );
        assert!(agy.model_applied && agy.effort_applied);

        let cursor = pty_model_effort_args(AgentProvider::AGENT_PROVIDER_CURSOR, "auto", "high");
        assert_eq!(cursor.args, ["--model", "auto"]);
        assert!(cursor.model_applied && !cursor.effort_applied);

        let custom = pty_model_effort_args(AgentProvider::AGENT_PROVIDER_CUSTOM, "opus", "high");
        assert_eq!(custom.args, Vec::<String>::new());
        assert!(!custom.model_applied && !custom.effort_applied);
    }

    #[test]
    fn option_value_validation_rejects_flag_injection_and_control_chars() {
        assert!(is_valid_option_value(""));
        assert!(is_valid_option_value("claude-opus-4-5"));
        assert!(is_valid_option_value("openrouter/anthropic/claude-sonnet"));
        assert!(is_valid_option_value("gpt-5.1-codex"));
        assert!(is_valid_option_value("anthropic/claude-sonnet-4"));
        assert!(!is_valid_option_value("--dangerously-skip-permissions"));
        assert!(!is_valid_option_value("-m"));
        assert!(!is_valid_option_value("opus --evil"));
        assert!(!is_valid_option_value("opus\t--evil"));
        assert!(!is_valid_option_value("opus\n--evil"));
        assert!(!is_valid_option_value("opus\r--evil"));
        assert!(!is_valid_option_value("opus\0"));
    }
}
