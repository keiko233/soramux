//! Parser for `agy --output-format json models` output.
//!
//! The exact schema is an upstream surface and varies between releases, so the parser is
//! deliberately lenient: it accepts a top-level model array or an object with a `models` array,
//! ignores unknown fields, and accepts `snake_case` / `camelCase` aliases for every field it
//! reads.
//! Unauthenticated responses are reported separately from malformed payloads so the probe can
//! surface `auth_required` instead of silently falling back to ACP (ADR 0011 §2.1).

use serde_json::{Map, Value};

use super::{ParseError, ParsedCatalog, ParsedEffort, ParsedModel};

/// Leniently parsed `agy --output-format json models` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AntigravityModels {
    /// Authenticated catalog (possibly empty when the account exposes no models).
    Catalog(ParsedCatalog),
    /// The CLI asked the user to sign in (or returned a structured JSON error).
    AuthRequired {
        /// Human-readable, non-secret diagnostic for `AgentCapability.error_message`.
        message: String,
    },
}

/// Parses `agy --output-format json models` output.
///
/// # Errors
/// Returns [`ParseError::Json`] when the payload is neither a model catalog nor a recognizable
/// sign-in prompt / JSON error.
#[must_use = "the parsed catalog or auth state must be used or surfaced to the user"]
pub fn parse_models(input: &[u8]) -> Result<AntigravityModels, ParseError> {
    let value: Value = match serde_json::from_slice(input) {
        Ok(value) => value,
        Err(json_err) => {
            if let Ok(text) = std::str::from_utf8(input)
                && let Some(message) = auth_prompt_text(text)
            {
                return Ok(AntigravityModels::AuthRequired { message });
            }
            return Err(ParseError::Json(json_err));
        }
    };

    match value {
        Value::Array(items) => Ok(AntigravityModels::Catalog(ParsedCatalog {
            models: parse_model_array(items),
            default_model_id: None,
        })),
        Value::Object(mut object) => {
            if let Some(message) = json_error_message(&object) {
                return Ok(AntigravityModels::AuthRequired { message });
            }
            let models = object
                .remove("models")
                .and_then(|value| value.as_array().cloned())
                .map_or_else(Vec::new, parse_model_array);
            Ok(AntigravityModels::Catalog(ParsedCatalog {
                models,
                default_model_id: None,
            }))
        }
        _ => Err(ParseError::NoModels),
    }
}

fn parse_model_array(items: Vec<Value>) -> Vec<ParsedModel> {
    items
        .into_iter()
        .filter_map(|item| {
            let Value::Object(object) = item else {
                return None;
            };
            parse_model(&object)
        })
        .collect()
}

fn parse_model(object: &Map<String, Value>) -> Option<ParsedModel> {
    let id = first_string(object, &["id", "model", "slug"])?;
    let name = first_string(object, &["name", "display_name", "displayName"])
        .unwrap_or_else(|| id.clone());
    let description = first_string(object, &["description"]).unwrap_or_default();
    let supported_efforts = first_array(
        object,
        &["supported_efforts", "thought_levels", "thoughtLevels"],
    )
    .map_or_else(Vec::new, parse_efforts);
    let default_effort = first_string(
        object,
        &[
            "default_effort",
            "defaultThoughtLevel",
            "default_thought_level",
        ],
    );
    let short_name = first_string(object, &["short_name", "shortName"]);
    Some(ParsedModel {
        id,
        name,
        description,
        supported_efforts,
        default_effort,
        is_default: object.get("is_default").and_then(Value::as_bool) == Some(true),
        short_name,
        priority: 0,
    })
}

fn parse_efforts(items: &[Value]) -> Vec<ParsedEffort> {
    items
        .iter()
        .filter_map(|item| match item {
            Value::String(id) => Some(ParsedEffort {
                id: id.clone(),
                name: id.clone(),
                description: String::new(),
            }),
            Value::Object(object) => {
                let id = first_string(object, &["id", "name", "display_name", "displayName"])?;
                let name = first_string(object, &["name", "display_name", "displayName"])
                    .unwrap_or_else(|| id.clone());
                let description = first_string(object, &["description"]).unwrap_or_default();
                Some(ParsedEffort {
                    id,
                    name,
                    description,
                })
            }
            _ => None,
        })
        .collect()
}

fn json_error_message(object: &Map<String, Value>) -> Option<String> {
    if object.get("auth_required").and_then(Value::as_bool) == Some(true) {
        return Some(
            first_string(object, &["error", "message", "detail"])
                .unwrap_or_else(|| "authentication required".to_owned()),
        );
    }
    let error = object.get("error")?;
    let message = match error {
        Value::String(message) => message.clone(),
        Value::Object(error) => first_string(error, &["message", "detail", "error"])
            .unwrap_or_else(|| {
                serde_json::to_string(error).unwrap_or_else(|_| "JSON error".to_owned())
            }),
        other => other.to_string(),
    };
    Some(message.trim().to_owned()).filter(|message| !message.is_empty())
}

fn auth_prompt_text(text: &str) -> Option<String> {
    const AUTH_PROMPTS: &[&str] = &[
        "please sign in",
        "sign in to view",
        "sign in to continue",
        "not signed in",
        "not logged in",
        "login required",
        "log in required",
        "authentication required",
        "unauthenticated",
    ];
    text.lines().find_map(|line| {
        let lower = line.to_ascii_lowercase();
        AUTH_PROMPTS
            .iter()
            .any(|prompt| lower.contains(prompt))
            .then(|| line.trim().to_owned())
    })
}

fn first_string(object: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        object
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

fn first_array<'a>(object: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a [Value]> {
    keys.iter().find_map(|key| {
        object
            .get(*key)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_top_level_array_with_aliases() {
        let parsed = parse_models(
            br#"[
                {"id": "gemini-4-neon", "displayName": "Gemini 4 Neon",
                 "thoughtLevels": ["low", {"id": "high", "name": "High", "description": "Deep"}],
                 "defaultThoughtLevel": "high", "shortName": "4 Neon"}
            ]"#,
        )
        .unwrap();
        let AntigravityModels::Catalog(catalog) = parsed else {
            panic!("expected catalog");
        };
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].id, "gemini-4-neon");
        assert_eq!(catalog.models[0].name, "Gemini 4 Neon");
        assert_eq!(catalog.models[0].default_effort.as_deref(), Some("high"));
        assert_eq!(catalog.models[0].short_name.as_deref(), Some("4 Neon"));
        assert_eq!(catalog.models[0].supported_efforts.len(), 2);
        assert_eq!(catalog.models[0].supported_efforts[1].id, "high");
    }

    #[test]
    fn detects_sign_in_prompts_and_json_errors_as_auth_required() {
        assert!(matches!(
            parse_models(b"Please sign in to view available models\n").unwrap(),
            AntigravityModels::AuthRequired { .. }
        ));
        assert!(matches!(
            parse_models(br#"{"error": {"message": "OAuth token expired"}}"#).unwrap(),
            AntigravityModels::AuthRequired { .. }
        ));
    }

    #[test]
    fn malformed_non_auth_payloads_are_errors() {
        assert!(matches!(
            parse_models(b"not json at all"),
            Err(ParseError::Json(_))
        ));
        assert!(matches!(
            parse_models(br#""just a string""#),
            Err(ParseError::NoModels)
        ));
    }
}
