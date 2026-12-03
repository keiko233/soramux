//! Pure parsers and redaction helpers for agent capability discovery
//! (docs/architecture/agent-capability-discovery.md §3.2, §7).
//!
//! Provider CLI output and local cache formats are versioned upstream surfaces. Keeping the
//! parsers pure and fixture-tested lets the daemon reuse them without spawning processes.

pub mod antigravity;
pub mod codex;
pub mod opencode;
pub mod redact;

use soramux_core::capability::CapabilityProbeOutcome;
use soramux_core::capability::normalize_model_short_names;
use soramux_core::proto::{CapabilitySource, EffortOption, ModelOption};

/// One model advertised by a provider catalog source.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedModel {
    /// Provider-specific model identifier.
    pub id: String,
    /// Human-readable model name.
    pub name: String,
    /// Optional model description.
    pub description: String,
    /// Reasoning-effort levels accepted by this model.
    pub supported_efforts: Vec<ParsedEffort>,
    /// Provider-reported default reasoning effort for this model.
    pub default_effort: Option<String>,
    /// Whether the provider explicitly marks this model as the catalog default.
    pub is_default: bool,
    /// Compact provider-supplied label for the Thinking Level header, when available.
    pub short_name: Option<String>,
    /// Provider sort hint (ascending; `0` = unspecified).
    pub priority: i32,
}

/// One reasoning-effort level supported by a model.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedEffort {
    /// Provider-specific effort identifier.
    pub id: String,
    /// Human-readable effort name.
    pub name: String,
    /// Optional effort description.
    pub description: String,
}

/// A provider model catalog plus its default model marker, when one is exposed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedCatalog {
    /// Models visible to users.
    pub models: Vec<ParsedModel>,
    /// Provider-reported default model identifier, when available.
    pub default_model_id: Option<String>,
}

impl From<ParsedEffort> for EffortOption {
    fn from(effort: ParsedEffort) -> Self {
        Self {
            id: effort.id,
            name: effort.name,
            description: effort.description,
            ..Default::default()
        }
    }
}

impl From<ParsedModel> for ModelOption {
    fn from(model: ParsedModel) -> Self {
        Self {
            id: model.id,
            name: model.name,
            description: model.description,
            supported_efforts: model
                .supported_efforts
                .into_iter()
                .map(Into::into)
                .collect(),
            default_effort: model.default_effort.unwrap_or_default(),
            short_name: model.short_name.unwrap_or_default(),
            priority: model.priority,
            ..Default::default()
        }
    }
}

impl ParsedCatalog {
    /// Converts this parsed catalog into a [`CapabilityProbeOutcome`] attributed to `source`.
    ///
    /// Each [`ParsedModel`] maps to a [`ModelOption`] carrying its own `supported_efforts` and
    /// `default_effort`. `default_model_id` prefers [`Self::default_model_id`] when non-empty and
    /// otherwise falls back to the first model with `is_default == true`. When `default_model_id`
    /// matches a model with `supported_efforts`, those efforts are mirrored into
    /// `outcome.efforts` and `outcome.default_reasoning_effort`.
    #[must_use]
    pub fn into_probe_outcome(self, source: CapabilitySource) -> CapabilityProbeOutcome {
        let default_model_id = self
            .default_model_id
            .filter(|id| !id.is_empty())
            .or_else(|| {
                self.models
                    .iter()
                    .find(|model| model.is_default && !model.id.is_empty())
                    .map(|model| model.id.clone())
            })
            .unwrap_or_default();

        let mut models: Vec<ModelOption> = self.models.into_iter().map(Into::into).collect();
        normalize_model_short_names(&mut models);

        let (efforts, default_reasoning_effort) = if default_model_id.is_empty() {
            (Vec::new(), String::new())
        } else {
            models
                .iter()
                .find(|model| model.id == default_model_id)
                .map_or_else(
                    || (Vec::new(), String::new()),
                    |model| {
                        (
                            model.supported_efforts.clone(),
                            model.default_effort.clone(),
                        )
                    },
                )
        };

        CapabilityProbeOutcome {
            models,
            default_model_id,
            efforts,
            default_reasoning_effort,
            active_model_id: None,
            supports_live_model_switch: false,
            source,
            auth_required: false,
            error_message: String::new(),
        }
    }

    /// Clones and converts this parsed catalog into a [`CapabilityProbeOutcome`].
    #[must_use]
    pub fn to_probe_outcome(&self, source: CapabilitySource) -> CapabilityProbeOutcome {
        self.clone().into_probe_outcome(source)
    }
}

/// Why a provider capability payload could not be parsed.
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    /// The payload was not valid JSON with the expected model schema.
    #[error("invalid capability JSON: {0}")]
    Json(#[from] serde_json::Error),

    /// The payload had a valid shape but contained no usable model entries.
    #[error("capability payload contains no visible models")]
    NoModels,
}
