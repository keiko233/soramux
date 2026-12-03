//! Fixture tests for pure provider capability parsers and outcome conversion.

use soramux_core::proto::CapabilitySource;
use soramux_runtime::capability::CLI_PROBE_MAX_OUTPUT_BYTES;
use soramux_runtime::capability::parsers::{
    ParseError, ParsedCatalog, ParsedEffort, ParsedModel,
    antigravity::{AntigravityModels, parse_models as parse_antigravity_models},
    codex::{parse_debug_models, parse_models_cache},
    opencode::parse_models,
};

const CACHE: &[u8] = include_bytes!("fixtures/capability/codex_models_cache.json");
const DEBUG: &[u8] = include_bytes!("fixtures/capability/codex_debug_models.json");
const DEBUG_PRIORITY: &[u8] =
    include_bytes!("fixtures/capability/codex_debug_models_priority.json");
const OPENCODE: &str = include_str!("fixtures/capability/opencode_models.txt");
const AGY: &[u8] = include_bytes!("fixtures/capability/antigravity_models.json");
const AGY_UNAUTHENTICATED: &[u8] =
    include_bytes!("fixtures/capability/antigravity_models_unauthenticated.json");
const AGY_MALFORMED: &[u8] =
    include_bytes!("fixtures/capability/antigravity_models_malformed.json");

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
fn cli_probe_output_cap_is_four_mib() {
    assert_eq!(CLI_PROBE_MAX_OUTPUT_BYTES, 4 * 1024 * 1024);
}

#[test]
fn codex_debug_models_extracts_priority_and_sorts_ascending_stably() {
    let catalog = parse_debug_models(DEBUG_PRIORITY).expect("fixture should parse");
    let ids = catalog
        .models
        .iter()
        .map(|model| model.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            "gpt-priority-1",
            "gpt-priority-3",
            "gpt-unprioritized-a",
            "gpt-unprioritized-b"
        ]
    );
    assert_eq!(catalog.models[0].priority, 1);
    assert_eq!(catalog.models[1].priority, 3);
    assert_eq!(catalog.models[2].priority, 0);
    assert_eq!(catalog.models[3].priority, 0);
    assert_eq!(catalog.models[0].short_name.as_deref(), Some("Sol"));
}

#[test]
fn antigravity_models_parses_authenticated_catalog() {
    let parsed = parse_antigravity_models(AGY).expect("fixture should parse");
    let AntigravityModels::Catalog(catalog) = parsed else {
        panic!("expected authenticated catalog");
    };
    assert_eq!(catalog.models.len(), 2);
    let neon = &catalog.models[0];
    assert_eq!(neon.id, "gemini-4-neon");
    assert_eq!(neon.name, "Gemini 4 Neon");
    assert_eq!(neon.short_name.as_deref(), Some("4 Neon"));
    assert_eq!(neon.default_effort.as_deref(), Some("medium"));
    assert_eq!(
        neon.supported_efforts
            .iter()
            .map(|effort| effort.id.as_str())
            .collect::<Vec<_>>(),
        ["low", "medium", "high"]
    );
    let pro = &catalog.models[1];
    assert_eq!(pro.name, "Gemini 4 Pro");
    assert_eq!(pro.default_effort.as_deref(), Some("high"));
    assert_eq!(pro.supported_efforts[1].name, "High");
}

#[test]
fn antigravity_unauthenticated_and_malformed_payloads() {
    assert!(matches!(
        parse_antigravity_models(AGY_UNAUTHENTICATED).expect("auth payload should parse"),
        AntigravityModels::AuthRequired { message } if message.contains("sign in")
    ));
    assert!(matches!(
        parse_antigravity_models(AGY_MALFORMED),
        Err(ParseError::Json(_))
    ));
}

#[test]
fn antigravity_catalog_derives_short_names_and_unwraps_efforts() {
    let parsed = parse_antigravity_models(AGY).expect("fixture should parse");
    let AntigravityModels::Catalog(catalog) = parsed else {
        panic!("expected authenticated catalog");
    };
    let outcome = catalog.into_probe_outcome(CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE);
    assert_eq!(
        outcome.source,
        CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE
    );
    assert_eq!(outcome.models.len(), 2);
    // Provider-supplied short name wins; when absent it is derived from `name`.
    assert_eq!(outcome.models[0].short_name, "4 Neon");
    assert_eq!(outcome.models[1].short_name, "4 Pro");
    assert_eq!(outcome.models[0].supported_efforts.len(), 3);
}

#[test]
fn codex_and_opencode_models_get_derived_short_names() {
    let catalog = parse_debug_models(DEBUG).expect("fixture should parse");
    let outcome = catalog.into_probe_outcome(CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE);
    assert_eq!(outcome.models[0].short_name, "6.2-Sol");

    let catalog = parse_models(OPENCODE).expect("fixture should parse");
    let outcome = catalog.into_probe_outcome(CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE);
    assert_eq!(
        outcome.models[0].short_name,
        outcome.models[0].name.trim().to_owned()
    );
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
                short_name: None,
                priority: 0,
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
                short_name: Some("2".to_owned()),
                priority: 0,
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
