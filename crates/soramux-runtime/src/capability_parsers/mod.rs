//! Pure parsers and redaction helpers for agent capability discovery
//! (docs/architecture/agent-capability-discovery.md §3.2, §7).
//!
//! Provider CLI output and local cache formats are versioned upstream surfaces. Keeping the
//! parsers pure and fixture-tested lets the daemon reuse them without spawning processes or
//! depending on protocol types.

pub mod codex;
pub mod opencode;
pub mod redact;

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
