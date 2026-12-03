//! Parsers for Codex's local `models_cache.json` and `codex debug models` JSON output.
//!
//! Both formats wrap an array of model objects. The cache adds profile-scoped metadata used by
//! the daemon to reject stale or cross-account entries before exposing a catalog.

use serde::Deserialize;

use super::{ParseError, ParsedCatalog, ParsedEffort, ParsedModel};

/// Codex's local model cache plus the metadata needed to validate it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexModelsCache {
    /// Visible model catalog parsed from the cache.
    pub catalog: ParsedCatalog,
    /// Codex version that wrote the cache, when present.
    pub client_version: Option<String>,
    /// Cache fetch timestamp as emitted by Codex, when present.
    pub fetched_at: Option<String>,
    /// Opaque account identity hash used to reject cross-profile cache entries, when present.
    pub identity: Option<String>,
}

/// Parses a Codex `models_cache.json` payload.
///
/// Unknown fields (including embedded model prompt templates) are ignored, and only models
/// whose `visibility` is exactly `list` are retained.
///
/// # Errors
/// Returns [`ParseError::Json`] when the payload is not valid JSON or does not match the model
/// schema.
#[must_use = "the parsed cache must be validated before use"]
pub fn parse_models_cache(input: &[u8]) -> Result<CodexModelsCache, ParseError> {
    let envelope: CacheEnvelope = serde_json::from_slice(input)?;
    Ok(CodexModelsCache {
        catalog: catalog_from_models(envelope.models)?,
        client_version: non_empty(envelope.client_version),
        fetched_at: non_empty(envelope.fetched_at),
        identity: non_empty(envelope.identity),
    })
}

/// Parses `codex debug models` JSON output.
///
/// This command prints the same model schema as the local cache, without cache metadata.
///
/// # Errors
/// Returns [`ParseError::Json`] when the payload is not valid JSON or does not match the model
/// schema, and [`ParseError::NoModels`] when no visible model remains.
#[must_use = "the parsed catalog must be used or surfaced to the user"]
pub fn parse_debug_models(input: &[u8]) -> Result<ParsedCatalog, ParseError> {
    let envelope: ModelsEnvelope = serde_json::from_slice(input)?;
    Ok(sort_by_priority(catalog_from_models(envelope.models)?))
}

#[derive(Debug, Deserialize)]
struct CacheEnvelope {
    #[serde(default)]
    client_version: Option<String>,
    #[serde(default)]
    fetched_at: Option<String>,
    #[serde(default)]
    identity: Option<String>,
    models: Vec<RawModel>,
}

#[derive(Debug, Deserialize)]
struct ModelsEnvelope {
    models: Vec<RawModel>,
}

#[derive(Debug, Deserialize)]
struct RawModel {
    slug: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    default_reasoning_level: Option<String>,
    #[serde(default)]
    supported_reasoning_levels: Vec<RawEffort>,
    #[serde(default)]
    visibility: Option<String>,
    #[serde(default)]
    priority: i32,
    #[serde(default, alias = "shortName")]
    short_name: String,
}

#[derive(Debug, Deserialize)]
struct RawEffort {
    effort: String,
    #[serde(default)]
    description: String,
}

fn catalog_from_models(raw_models: Vec<RawModel>) -> Result<ParsedCatalog, ParseError> {
    let models: Vec<ParsedModel> = raw_models
        .into_iter()
        .filter(|model| model.visibility.as_deref() == Some("list"))
        .map(|model| ParsedModel {
            name: if model.display_name.is_empty() {
                model.slug.clone()
            } else {
                model.display_name
            },
            id: model.slug,
            description: model.description,
            supported_efforts: model
                .supported_reasoning_levels
                .into_iter()
                .map(|effort| ParsedEffort {
                    name: effort.effort.clone(),
                    id: effort.effort,
                    description: effort.description,
                })
                .collect(),
            default_effort: non_empty(model.default_reasoning_level),
            is_default: false,
            short_name: non_empty(Some(model.short_name)),
            priority: model.priority,
        })
        .collect();

    if models.is_empty() {
        return Err(ParseError::NoModels);
    }
    Ok(ParsedCatalog {
        models,
        default_model_id: None,
    })
}

/// Stable-sorts models ascending by [`ParsedModel::priority`] when any model carries a non-zero
/// priority. Models with priority `0` (unspecified) keep their relative order at the end.
#[must_use]
pub fn sort_by_priority(mut catalog: ParsedCatalog) -> ParsedCatalog {
    if catalog.models.iter().any(|model| model.priority != 0) {
        catalog
            .models
            .sort_by_key(|model| (model.priority == 0, model.priority));
    }
    catalog
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty())
}
