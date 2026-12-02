//! Fixture tests for pure provider capability parsers and outcome conversion.

use soramux_core::proto::CapabilitySource;
use soramux_runtime::capability::parsers::{
    ParseError, ParsedCatalog, ParsedEffort, ParsedModel,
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

#[test]
fn parsed_catalog_converts_models_efforts_and_default_into_probe_outcome() {
    let cache = parse_models_cache(CACHE).expect("fixture should parse");
    let outcome = cache
        .catalog
        .into_probe_outcome(CapabilitySource::CAPABILITY_SOURCE_LOCAL_CACHE);

    assert_eq!(
        outcome.source,
        CapabilitySource::CAPABILITY_SOURCE_LOCAL_CACHE
    );
    assert_eq!(outcome.default_model_id, "");
    assert_eq!(outcome.efforts, Vec::new());
    assert_eq!(outcome.default_reasoning_effort, "");
    assert!(!outcome.supports_live_model_switch);
    assert!(!outcome.auth_required);
    assert_eq!(outcome.error_message, "");
    assert_eq!(outcome.models.len(), 2);

    let luna = &outcome.models[0];
    assert_eq!(luna.id, "gpt-6-luna");
    assert_eq!(luna.name, "GPT-6-Luna");
    assert_eq!(luna.default_effort, "medium");
    assert_eq!(luna.supported_efforts.len(), 3);
    assert_eq!(luna.supported_efforts[0].id, "low");
    assert_eq!(
        luna.supported_efforts[1].description,
        "Balances speed and reasoning depth for everyday tasks"
    );

    let routing = &outcome.models[1];
    assert_eq!(routing.id, "anonymized/routing/model");
    assert_eq!(routing.default_effort, "");
    assert_eq!(routing.supported_efforts, Vec::new());
}

#[test]
fn parsed_catalog_default_model_mirrors_efforts_from_explicit_or_flag_default() {
    let flagged_catalog = ParsedCatalog {
        models: vec![
            ParsedModel {
                id: "m-1".to_owned(),
                name: "Model 1".to_owned(),
                description: "First".to_owned(),
                supported_efforts: vec![ParsedEffort {
                    id: "low".to_owned(),
                    name: "Low".to_owned(),
                    description: "Light".to_owned(),
                }],
                default_effort: Some("low".to_owned()),
                is_default: false,
            },
            ParsedModel {
                id: "m-2".to_owned(),
                name: "Model 2".to_owned(),
                description: "Second".to_owned(),
                supported_efforts: vec![
                    ParsedEffort {
                        id: "medium".to_owned(),
                        name: "Medium".to_owned(),
                        description: "Balanced".to_owned(),
                    },
                    ParsedEffort {
                        id: "high".to_owned(),
                        name: "High".to_owned(),
                        description: "Deep".to_owned(),
                    },
                ],
                default_effort: Some("high".to_owned()),
                is_default: true,
            },
        ],
        default_model_id: None,
    };

    let from_flag = flagged_catalog.to_probe_outcome(CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE);
    assert_eq!(from_flag.default_model_id, "m-2");
    assert_eq!(from_flag.default_reasoning_effort, "high");
    assert_eq!(from_flag.efforts.len(), 2);
    assert_eq!(from_flag.efforts[1].id, "high");

    let mut explicit_catalog = flagged_catalog;
    explicit_catalog.default_model_id = Some("m-1".to_owned());
    let from_explicit =
        explicit_catalog.into_probe_outcome(CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE);
    assert_eq!(from_explicit.default_model_id, "m-1");
    assert_eq!(from_explicit.default_reasoning_effort, "low");
    assert_eq!(from_explicit.efforts.len(), 1);
    assert_eq!(from_explicit.efforts[0].id, "low");
}
