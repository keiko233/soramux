//! Parser for `opencode models` line output.

use super::{ParseError, ParsedCatalog, ParsedModel};

/// Parses `opencode models` output.
///
/// Each usable line is a `<provider>/<model>` identifier, where the model portion may contain
/// additional slashes. Blank lines, comments, log lines containing whitespace, and other noise
/// are ignored. Duplicate identifiers are collapsed in first-seen order.
///
/// # Errors
/// Returns [`ParseError::NoModels`] when no line contains a usable model identifier.
#[must_use = "the parsed catalog must be used or surfaced to the user"]
pub fn parse_models(input: &str) -> Result<ParsedCatalog, ParseError> {
    let mut models = Vec::new();
    for line in input.lines() {
        let Some(id) = parse_model_line(line) else {
            continue;
        };
        if models.iter().any(|model: &ParsedModel| model.id == id) {
            continue;
        }
        models.push(ParsedModel {
            name: id.clone(),
            id,
            ..Default::default()
        });
    }

    if models.is_empty() {
        return Err(ParseError::NoModels);
    }
    Ok(ParsedCatalog {
        models,
        default_model_id: None,
    })
}

fn parse_model_line(line: &str) -> Option<String> {
    let id = line.trim();
    if id.is_empty()
        || id.starts_with('#')
        || id
            .chars()
            .any(|ch| ch.is_ascii_whitespace() || ch.is_control())
    {
        return None;
    }
    let (provider, model) = id.split_once('/')?;
    if provider.is_empty()
        || model.is_empty()
        || !provider
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        || model.starts_with('-')
    {
        return None;
    }
    Some(id.to_owned())
}
