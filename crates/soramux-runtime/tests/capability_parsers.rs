//! Fixture tests for pure provider capability parsers.

use soramux_runtime::capability_parsers::{
    ParseError,
    codex::{parse_debug_models, parse_models_cache},
    opencode::parse_models,
};

const CACHE: &[u8] = include_bytes!("fixtures/capability/codex_models_cache.json");
const DEBUG: &[u8] = include_bytes!("fixtures/capability/codex_debug_models.json");
const OPENCODE: &str = include_str!("fixtures/capability/opencode_models.txt");

#[test]
fn codex_cache_keeps_visible_models_and_metadata() {
    let cache = parse_models_cache(CACHE).expect("fixture should parse");
    assert_eq!(cache.client_version.as_deref(), Some("0.172.0"));
    assert_eq!(
        cache.identity.as_deref(),
        Some("anonymized-fixture-identity")
    );
    assert_eq!(cache.catalog.models.len(), 2);

    let model = &cache.catalog.models[0];
    assert_eq!(model.id, "gpt-6-luna");
    assert_eq!(model.name, "GPT-6-Luna");
    assert_eq!(model.default_effort.as_deref(), Some("medium"));
    assert_eq!(model.supported_efforts.len(), 3);
    assert_eq!(model.supported_efforts[1].id, "medium");
    assert_eq!(model.supported_efforts[1].name, "medium");

    assert!(
        cache
            .catalog
            .models
            .iter()
            .all(|model| model.id != "anonymized/hidden-model")
    );
}

#[test]
fn codex_debug_models_ignores_unknown_fields_and_hidden_models() {
    let catalog = parse_debug_models(DEBUG).expect("fixture should parse");
    assert_eq!(catalog.models.len(), 1);
    let model = &catalog.models[0];
    assert_eq!(model.id, "gpt-6.2-sol");
    assert_eq!(
        model.description,
        "Fast, go-to model for coding and everyday work."
    );
    assert_eq!(
        model
            .supported_efforts
            .iter()
            .map(|effort| effort.id.as_str())
            .collect::<Vec<_>>(),
        ["low", "medium", "high", "xhigh"]
    );
}

#[test]
fn malformed_codex_payloads_are_errors() {
    assert!(matches!(parse_models_cache(b"{"), Err(ParseError::Json(_))));
    assert!(matches!(
        parse_debug_models(br#"{"models": [{"display_name": "missing slug"}]}"#),
        Err(ParseError::Json(_))
    ));
    assert!(matches!(
        parse_debug_models(br#"{"models": []}"#),
        Err(ParseError::NoModels)
    ));
    assert!(matches!(
        parse_debug_models(br#"{"models": [{"slug": "hidden", "visibility": "hide"}]}"#),
        Err(ParseError::NoModels)
    ));
}

#[test]
fn opencode_models_parses_provider_ids_and_ignores_noise() {
    let catalog = parse_models(OPENCODE).expect("fixture should parse");
    let ids = catalog
        .models
        .iter()
        .map(|model| model.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            "opencode/big-pickle",
            "anthropic/claude-sonnet-4",
            "openrouter/anthropic/claude-sonnet",
            "opencode/gpt-5.1-codex",
        ]
    );
    assert_eq!(catalog.models[1].name, "anthropic/claude-sonnet-4");
}

#[test]
fn opencode_models_requires_at_least_one_model() {
    assert!(matches!(
        parse_models("\n  \nFetching models...\n# none\ninvalid\n"),
        Err(ParseError::NoModels)
    ));
}
