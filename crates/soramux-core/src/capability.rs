//! Pure domain types, field-level merge rules, staleness/backoff helpers, and
//! cache-store abstraction for dynamic agent capability discovery
//! (docs/architecture/agent-capability-discovery.md, ADR 0009).
//!
//! Zero I/O, zero async runtime, zero network dependencies.

use std::collections::HashMap;
use std::future::Future;

use crate::agent::{builtin_provider_id, is_builtin_provider_id};
use crate::orchestration::derive_model_short_name;
use crate::proto::{AgentProvider, CapabilitySource, EffortOption, ModelOption, RuntimeKind};

/// Current schema version for [`CachedCapabilityEnvelopeV1`].
pub const CAPABILITY_ENVELOPE_SCHEMA_VERSION: u32 = 1;

/// Soft TTL for probed capability entries (`acp_probe`, `cli_probe`, `local_cache`): 1 hour.
///
/// `acp_live` entries do not expire on a time TTL (invalidated only by binary/auth fingerprint
/// changes or explicit forced refresh).
pub const CAPABILITY_PROBE_SOFT_TTL_MS: i64 = 3_600_000;

/// Minimum interval between forced refreshes for the same `(profile_id, runtime_kind)` key: 15 s.
pub const CAPABILITY_REFRESH_FLOOR_MS: i64 = 15_000;

/// Initial failure backoff delay after the first consecutive probe failure: 30 s.
pub const CAPABILITY_FAILURE_BACKOFF_INITIAL_MS: i64 = 30_000;

/// Maximum exponential failure backoff delay: 30 min.
pub const CAPABILITY_FAILURE_BACKOFF_MAX_MS: i64 = 1_800_000;

/// Maximum UTF-8 byte length of [`CachedCapabilityEnvelopeV1::error_message`].
pub const CAPABILITY_ERROR_MAX_BYTES: usize = 512;

/// FNV-1a 64-bit offset basis for deterministic [`compute_catalog_hash`].
const FNV1A_64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime.
const FNV1A_64_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Returns the precedence rank of a [`CapabilitySource`] (spec §3.1).
///
/// Higher rank wins during field-level merges:
/// - `CAPABILITY_SOURCE_ACP_LIVE` => 4
/// - `CAPABILITY_SOURCE_ACP_PROBE` => 3
/// - `CAPABILITY_SOURCE_CLI_PROBE` => 2
/// - `CAPABILITY_SOURCE_LOCAL_CACHE` => 1
/// - `CAPABILITY_SOURCE_NONE` | `CAPABILITY_SOURCE_UNSPECIFIED` => 0
#[must_use]
pub const fn source_rank(source: CapabilitySource) -> u8 {
    match source {
        CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE => 4,
        CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE => 3,
        CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE => 2,
        CapabilitySource::CAPABILITY_SOURCE_LOCAL_CACHE => 1,
        CapabilitySource::CAPABILITY_SOURCE_NONE
        | CapabilitySource::CAPABILITY_SOURCE_UNSPECIFIED => 0,
    }
}

/// Maps a [`CapabilitySource`] to the legacy `AgentCapability.source` string (spec §3.1, §6).
#[must_use]
pub const fn source_legacy_str(source: CapabilitySource) -> &'static str {
    match source {
        CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE => "acp_live",
        CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE => "acp_probe",
        CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE => "cli_probe",
        CapabilitySource::CAPABILITY_SOURCE_LOCAL_CACHE => "local_cache",
        CapabilitySource::CAPABILITY_SOURCE_NONE
        | CapabilitySource::CAPABILITY_SOURCE_UNSPECIFIED => "none",
    }
}

/// Returns the higher-ranked of `models_source` and `efforts_source` (or `CAPABILITY_SOURCE_NONE`
/// when both have rank 0).
#[must_use]
pub const fn effective_source(
    models_source: CapabilitySource,
    efforts_source: CapabilitySource,
) -> CapabilitySource {
    let models_rank = source_rank(models_source);
    let efforts_rank = source_rank(efforts_source);
    if models_rank == 0 && efforts_rank == 0 {
        CapabilitySource::CAPABILITY_SOURCE_NONE
    } else if models_rank >= efforts_rank {
        models_source
    } else {
        efforts_source
    }
}

/// Canonical string suffix for a [`RuntimeKind`] in `capabilities_cache_v1` keys.
#[must_use]
pub const fn runtime_kind_key(runtime_kind: RuntimeKind) -> &'static str {
    match runtime_kind {
        RuntimeKind::RUNTIME_KIND_UNSPECIFIED => "RUNTIME_KIND_UNSPECIFIED",
        RuntimeKind::RUNTIME_KIND_HOST => "RUNTIME_KIND_HOST",
        RuntimeKind::RUNTIME_KIND_PODMAN => "RUNTIME_KIND_PODMAN",
        RuntimeKind::RUNTIME_KIND_DOCKER => "RUNTIME_KIND_DOCKER",
        RuntimeKind::RUNTIME_KIND_APPLE_CONTAINER => "RUNTIME_KIND_APPLE_CONTAINER",
        RuntimeKind::RUNTIME_KIND_WSL => "RUNTIME_KIND_WSL",
        RuntimeKind::RUNTIME_KIND_WIN_SANDBOX => "RUNTIME_KIND_WIN_SANDBOX",
        RuntimeKind::RUNTIME_KIND_KUBERNETES => "RUNTIME_KIND_KUBERNETES",
    }
}

/// Builds the canonical `redb` key for `capabilities_cache_v1` (ADR 0009, ADR 0010 §3.6.5).
///
/// Built-in providers (or an empty `provider_id`) retain the two-part key
/// `"{profile_id}:{runtime_kind}"` so existing entries require no migration; non-built-in
/// providers (`registry:*`, `custom:*`) use the three-part key
/// `"{profile_id}:{runtime_kind}:{provider_id}"`.
#[must_use]
pub fn capability_cache_key(
    profile_id: &str,
    runtime_kind: RuntimeKind,
    provider_id: &str,
) -> String {
    let runtime = runtime_kind_key(runtime_kind);
    if provider_id.is_empty() || is_builtin_provider_id(provider_id) {
        format!("{profile_id}:{runtime}")
    } else {
        format!("{profile_id}:{runtime}:{provider_id}")
    }
}

/// Builds the key prefix `"{profile_id}:"` used to sweep all runtime entries for a deleted profile.
#[must_use]
pub fn capability_cache_profile_prefix(profile_id: &str) -> String {
    format!("{profile_id}:")
}

/// Truncates a sanitized error message to at most [`CAPABILITY_ERROR_MAX_BYTES`] bytes on a valid
/// UTF-8 character boundary.
///
/// Callers must redact secrets **before** calling this helper (spec §7.4).
#[must_use]
pub fn truncate_error_message(message: &str) -> String {
    if message.len() <= CAPABILITY_ERROR_MAX_BYTES {
        return message.to_owned();
    }
    let mut end = CAPABILITY_ERROR_MAX_BYTES;
    while end > 0 && !message.is_char_boundary(end) {
        end -= 1;
    }
    message[..end].to_owned()
}

fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_64_PRIME);
    }
    hash
}

fn fnv1a_usize(hash: u64, value: usize) -> u64 {
    let value_u64 = u64::try_from(value).unwrap_or(u64::MAX);
    fnv1a_update(hash, &value_u64.to_le_bytes())
}

fn fnv1a_str(hash: u64, s: &str) -> u64 {
    let hash = fnv1a_usize(hash, s.len());
    fnv1a_update(hash, s.as_bytes())
}

fn fnv1a_efforts(mut hash: u64, efforts: &[EffortOption]) -> u64 {
    hash = fnv1a_usize(hash, efforts.len());
    for effort in efforts {
        hash = fnv1a_str(hash, &effort.id);
        hash = fnv1a_str(hash, &effort.name);
        hash = fnv1a_str(hash, &effort.description);
    }
    hash
}

/// Fills empty [`ModelOption::short_name`] values from [`ModelOption::name`] using
/// [`derive_model_short_name`], and trims provider-supplied values.
///
/// This is the single normalization point for every capability source (ACP live/probe, CLI
/// probe, and hydrated `redb` cache): [`CachedCapabilityEnvelopeV1::recompute_catalog_hash`]
/// calls it before hashing, so persisted envelopes and projected `AgentCapability` rows always
/// carry a display-ready short name (ADR 0011 §2.4).
pub fn normalize_model_short_names(models: &mut [ModelOption]) {
    for model in models {
        let trimmed = model.short_name.trim();
        if trimmed.is_empty() {
            model.short_name = derive_model_short_name(&model.name);
        } else if trimmed.len() != model.short_name.len() {
            model.short_name = trimmed.to_owned();
        }
    }
}

/// Computes a deterministic 64-bit hash over `(models, default_model_id, efforts,
/// default_reasoning_effort, auth_required)` (spec §4.1).
///
/// Each model contributes its `id`, `name`, `description`, `short_name`, `priority`,
/// `default_effort`, and per-model efforts so UI caches refresh when provider metadata (or the
/// derived short name / priority sort) changes.
///
/// Stable across processes, Rust versions, and platforms so persisted `catalog_hash` values in
/// `redb` can be compared directly on startup and across updates.
#[must_use]
pub fn compute_catalog_hash(
    models: &[ModelOption],
    default_model_id: &str,
    efforts: &[EffortOption],
    default_reasoning_effort: &str,
    auth_required: bool,
) -> u64 {
    let mut hash = FNV1A_64_OFFSET;
    hash = fnv1a_usize(hash, models.len());
    for model in models {
        hash = fnv1a_str(hash, &model.id);
        hash = fnv1a_str(hash, &model.name);
        hash = fnv1a_str(hash, &model.description);
        hash = fnv1a_str(hash, &model.short_name);
        hash = fnv1a_update(hash, &model.priority.to_le_bytes());
        hash = fnv1a_str(hash, &model.default_effort);
        hash = fnv1a_efforts(hash, &model.supported_efforts);
    }
    hash = fnv1a_str(hash, default_model_id);
    hash = fnv1a_efforts(hash, efforts);
    hash = fnv1a_str(hash, default_reasoning_effort);
    fnv1a_update(hash, &[u8::from(auth_required)])
}

/// Versioned persistent capability cache envelope stored in `redb` (`capabilities_cache_v1`,
/// spec §4.1).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CachedCapabilityEnvelopeV1 {
    /// Envelope schema version (always [`CAPABILITY_ENVELOPE_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Agent provider implied by `profile_id` (`AGENT_PROVIDER_CUSTOM` for non-built-ins).
    pub provider: AgentProvider,
    /// Canonical `provider_id` (`"claude_code"`, `"registry:<id>"`, `"custom:<slug>"`; ADR 0010 §3.6.5).
    ///
    /// Legacy pre-ADR-0010 entries deserialize with `""` and are normalized on decode via
    /// [`Self::normalize_provider_id`].
    #[serde(default)]
    pub provider_id: String,
    /// Resolved `ProfileId` UUID (never the literal `"default"`).
    pub profile_id: String,
    /// Runtime kind this entry applies to (`HOST`, `PODMAN`, `DOCKER`, `WSL`, …).
    pub runtime_kind: RuntimeKind,
    /// Monotonic compare-and-swap counter per `(profile_id, runtime_kind)` key.
    pub generation: u64,
    /// Discovered models, each carrying its own `supported_efforts` and `default_effort`.
    pub models: Vec<ModelOption>,
    /// Baseline default model id (empty = agent default).
    pub default_model_id: String,
    /// Reasoning effort options for `default_model_id` (convenience mirror).
    pub efforts: Vec<EffortOption>,
    /// Baseline default reasoning effort id (empty = agent default).
    pub default_reasoning_effort: String,
    /// Whether live model switching (`SetSessionModel`) is supported on ACP sessions.
    pub supports_live_model_switch: bool,
    /// Provenance of `models`.
    pub models_source: CapabilitySource,
    /// Provenance of per-model / default `efforts`.
    pub efforts_source: CapabilitySource,
    /// Host binary fingerprint (`<canonical_path>:<size>:<mtime_ns>`); empty for non-host runtimes.
    pub binary_fingerprint: String,
    /// Profile auth fingerprint (`<artifact>:<size>:<mtime_ns>` + credential env keys hash).
    pub auth_fingerprint: String,
    /// Deterministic hash of `(models, default_model_id, efforts, default_reasoning_effort, auth_required)`.
    pub catalog_hash: u64,
    /// Unix timestamp in milliseconds when capabilities were last observed/probed (`0` if never).
    pub fetched_unix_ms: i64,
    /// Whether probing failed because authentication is missing or expired.
    pub auth_required: bool,
    /// Sanitized error message truncated to at most [`CAPABILITY_ERROR_MAX_BYTES`] bytes.
    pub error_message: String,
    /// Consecutive failed probe attempts (drives exponential backoff).
    pub consecutive_failures: u32,
    /// Earliest Unix timestamp in milliseconds when the next background probe is allowed (`0` if none).
    pub next_allowed_probe_unix_ms: i64,
}

impl Default for CachedCapabilityEnvelopeV1 {
    fn default() -> Self {
        let mut envelope = Self {
            schema_version: CAPABILITY_ENVELOPE_SCHEMA_VERSION,
            provider: AgentProvider::AGENT_PROVIDER_UNSPECIFIED,
            provider_id: String::new(),
            profile_id: String::new(),
            runtime_kind: RuntimeKind::RUNTIME_KIND_UNSPECIFIED,
            generation: 0,
            models: Vec::new(),
            default_model_id: String::new(),
            efforts: Vec::new(),
            default_reasoning_effort: String::new(),
            supports_live_model_switch: false,
            models_source: CapabilitySource::CAPABILITY_SOURCE_NONE,
            efforts_source: CapabilitySource::CAPABILITY_SOURCE_NONE,
            binary_fingerprint: String::new(),
            auth_fingerprint: String::new(),
            catalog_hash: 0,
            fetched_unix_ms: 0,
            auth_required: false,
            error_message: String::new(),
            consecutive_failures: 0,
            next_allowed_probe_unix_ms: 0,
        };
        envelope.recompute_catalog_hash();
        envelope
    }
}

impl CachedCapabilityEnvelopeV1 {
    /// Creates an empty, unprobed envelope for `(provider, profile_id, runtime_kind)`,
    /// automatically setting `provider_id` for built-in providers.
    #[must_use]
    pub fn new(
        provider: AgentProvider,
        profile_id: impl Into<String>,
        runtime_kind: RuntimeKind,
    ) -> Self {
        Self {
            provider,
            provider_id: builtin_provider_id(provider).unwrap_or_default().to_owned(),
            profile_id: profile_id.into(),
            runtime_kind,
            ..Self::default()
        }
    }

    /// Creates an empty, unprobed envelope with an explicit canonical `provider_id` (e.g.
    /// `"registry:<id>"` or `"custom:<slug>"`).
    #[must_use]
    pub fn new_for_provider_id(
        provider: AgentProvider,
        provider_id: impl Into<String>,
        profile_id: impl Into<String>,
        runtime_kind: RuntimeKind,
    ) -> Self {
        let mut envelope = Self {
            provider,
            provider_id: provider_id.into(),
            profile_id: profile_id.into(),
            runtime_kind,
            ..Self::default()
        };
        envelope.normalize_provider_id();
        envelope
    }

    /// Normalizes an empty `provider_id` (e.g. deserialized from a legacy pre-ADR-0010 cache row)
    /// to the canonical built-in id for [`Self::provider`], if any (ADR 0010 §3.6.5).
    pub fn normalize_provider_id(&mut self) {
        if self.provider_id.is_empty()
            && let Some(id) = builtin_provider_id(self.provider)
        {
            id.clone_into(&mut self.provider_id);
        }
    }

    /// Normalizes model short names and recomputes [`Self::catalog_hash`] from the current fields.
    ///
    /// Normalization happens here (rather than at each projection site) so every envelope that is
    /// merged, persisted, or hydrated has display-ready `ModelOption.short_name` values and a hash
    /// that reflects them (ADR 0011 §2.4).
    pub fn recompute_catalog_hash(&mut self) {
        normalize_model_short_names(&mut self.models);
        self.catalog_hash = compute_catalog_hash(
            &self.models,
            &self.default_model_id,
            &self.efforts,
            &self.default_reasoning_effort,
            self.auth_required,
        );
    }

    /// Returns the higher-ranked provenance across `models_source` and `efforts_source`.
    #[must_use]
    pub const fn effective_source(&self) -> CapabilitySource {
        effective_source(self.models_source, self.efforts_source)
    }

    /// Returns the canonical `redb` key for this envelope (two-part for built-ins, three-part for
    /// non-built-ins).
    #[must_use]
    pub fn cache_key(&self) -> String {
        capability_cache_key(&self.profile_id, self.runtime_kind, &self.provider_id)
    }
}

/// Outcome returned by a capability probe or extracted from live ACP `configOptions`.
#[derive(Debug, Clone, PartialEq)]
pub struct CapabilityProbeOutcome {
    /// Discovered models (each carrying its own `supported_efforts` and `default_effort`).
    pub models: Vec<ModelOption>,
    /// Default model id reported by this source (empty = unknown / agent default).
    pub default_model_id: String,
    /// Reasoning effort options observed for `active_model_id` (or `default_model_id`).
    pub efforts: Vec<EffortOption>,
    /// Default reasoning effort id observed for `active_model_id` (or `default_model_id`).
    pub default_reasoning_effort: String,
    /// Active model id that `efforts` / `default_reasoning_effort` belong to (e.g., the model
    /// active in a live ACP session reporting `thought_level` options). When `None`, falls back
    /// to `default_model_id`.
    pub active_model_id: Option<String>,
    /// Whether live model switching (`SetSessionModel`) is supported.
    pub supports_live_model_switch: bool,
    /// Provenance of this observation.
    pub source: CapabilitySource,
    /// Whether probing failed due to missing or expired authentication.
    pub auth_required: bool,
    /// Sanitized error message (already redacted; will be truncated to <= 512 bytes on merge).
    pub error_message: String,
}

impl Default for CapabilityProbeOutcome {
    fn default() -> Self {
        Self {
            models: Vec::new(),
            default_model_id: String::new(),
            efforts: Vec::new(),
            default_reasoning_effort: String::new(),
            active_model_id: None,
            supports_live_model_switch: false,
            source: CapabilitySource::CAPABILITY_SOURCE_NONE,
            auth_required: false,
            error_message: String::new(),
        }
    }
}

/// Context supplied alongside a [`CapabilityProbeOutcome`] when merging into a
/// [`CachedCapabilityEnvelopeV1`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityMergeContext {
    /// Current Unix timestamp in milliseconds.
    pub now_unix_ms: i64,
    /// Current host binary fingerprint (empty for non-host runtimes or when unknown on a live
    /// project session).
    pub binary_fingerprint: String,
    /// Current profile auth fingerprint.
    pub auth_fingerprint: String,
    /// `true` for pre-session probes and initial ACP `session/new` handshakes before soramux
    /// applies any `SetSessionModel` / `apply_initial_model_effort` override; `false` for
    /// mid-session updates so baseline `default_model_id` never drifts (spec §3.1).
    pub initial_handshake: bool,
    /// `true` when collected in an isolated scratch cwd (all pre-session probes and scratch
    /// sessions); `false` for project-scoped live sessions, which must not overwrite an existing
    /// profile baseline model catalog (spec §3.1).
    pub is_scratch: bool,
    /// `true` when triggered by `RefreshAgentCapabilities(force = true)` or after a binary/auth
    /// invalidation, allowing a lower-ranked non-empty catalog to replace a stale entry.
    pub force_replace: bool,
}

/// Output of [`merge_capability_outcome`].
#[derive(Debug, Clone, PartialEq)]
pub struct CapabilityMergeResult {
    /// Merged envelope with updated `catalog_hash` and bumped `generation` when modified.
    pub envelope: CachedCapabilityEnvelopeV1,
    /// `true` when observable capability state changed (`catalog_hash`, `auth_required`,
    /// `error_message`, `supports_live_model_switch`, `models_source`, or `efforts_source`).
    /// Callers persist and publish `DaemonEvent.capability_updated` only when `changed` (or
    /// `in_flight` transitions) occur (spec §4.2).
    pub changed: bool,
}

/// Output of [`merge_capability_outcome_cas`].
#[derive(Debug, Clone, PartialEq)]
pub enum CasMergeResult {
    /// Generation matched and the merge was applied.
    Applied(Box<CapabilityMergeResult>),
    /// A newer update advanced `generation` while the probe was in flight.
    StaleGeneration {
        /// Generation recorded before the probe started.
        expected: u64,
        /// Current generation of the envelope.
        actual: u64,
    },
}

/// Checks whether the current envelope's `generation` still equals `expected_generation`
/// (compare-and-swap precondition, spec §4.2).
#[must_use]
pub const fn check_generation_cas(
    current: Option<&CachedCapabilityEnvelopeV1>,
    expected_generation: u64,
) -> bool {
    match current {
        Some(env) => env.generation == expected_generation,
        None => expected_generation == 0,
    }
}

/// Applies [`merge_capability_outcome`] only if `existing.generation == expected_generation`.
#[must_use]
pub fn merge_capability_outcome_cas(
    existing: &CachedCapabilityEnvelopeV1,
    expected_generation: u64,
    outcome: &CapabilityProbeOutcome,
    ctx: &CapabilityMergeContext,
) -> CasMergeResult {
    if !check_generation_cas(Some(existing), expected_generation) {
        return CasMergeResult::StaleGeneration {
            expected: expected_generation,
            actual: existing.generation,
        };
    }
    CasMergeResult::Applied(Box::new(merge_capability_outcome(existing, outcome, ctx)))
}

/// Merges an incoming [`CapabilityProbeOutcome`] into `existing` following the spec §3.1
/// field-level precedence, per-model effort, `default_model_id` stability, and project-override
/// protection rules.
#[must_use]
#[allow(
    clippy::too_many_lines,
    reason = "single cohesive state transition keeps every §3.1 merge invariant auditable in one place"
)]
pub fn merge_capability_outcome(
    existing: &CachedCapabilityEnvelopeV1,
    outcome: &CapabilityProbeOutcome,
    ctx: &CapabilityMergeContext,
) -> CapabilityMergeResult {
    let mut next = existing.clone();
    next.schema_version = CAPABILITY_ENVELOPE_SCHEMA_VERSION;

    let incoming_rank = source_rank(outcome.source);
    let existing_models_rank = source_rank(existing.models_source);
    let existing_efforts_rank = source_rank(existing.efforts_source);
    let has_catalog_data = !outcome.models.is_empty() || !outcome.efforts.is_empty();

    // Update fingerprints according to whether this is a scratch probe or a project session.
    if ctx.is_scratch {
        next.auth_fingerprint.clone_from(&ctx.auth_fingerprint);
        if next.runtime_kind == RuntimeKind::RUNTIME_KIND_HOST {
            next.binary_fingerprint.clone_from(&ctx.binary_fingerprint);
        } else {
            next.binary_fingerprint.clear();
        }
    } else {
        if !ctx.auth_fingerprint.is_empty() {
            next.auth_fingerprint.clone_from(&ctx.auth_fingerprint);
        }
        if next.runtime_kind == RuntimeKind::RUNTIME_KIND_HOST && !ctx.binary_fingerprint.is_empty()
        {
            next.binary_fingerprint.clone_from(&ctx.binary_fingerprint);
        }
    }

    // Pure failure / auth-required outcome with no discovered models or efforts.
    if !has_catalog_data && (outcome.auth_required || !outcome.error_message.is_empty()) {
        next.error_message = truncate_error_message(&outcome.error_message);
        next.consecutive_failures = existing.consecutive_failures.saturating_add(1);
        next.next_allowed_probe_unix_ms = ctx
            .now_unix_ms
            .saturating_add(next_backoff_ms(next.consecutive_failures));

        if outcome.auth_required {
            // Honest degradation when authentication is missing or revoked (spec §2.6).
            next.auth_required = true;
            next.models.clear();
            next.default_model_id.clear();
            next.efforts.clear();
            next.default_reasoning_effort.clear();
            next.supports_live_model_switch = false;
            next.models_source = CapabilitySource::CAPABILITY_SOURCE_NONE;
            next.efforts_source = CapabilitySource::CAPABILITY_SOURCE_NONE;
            next.fetched_unix_ms = ctx.now_unix_ms;
        } else if next.fetched_unix_ms == 0 {
            next.fetched_unix_ms = ctx.now_unix_ms;
        }

        return finalize_merge(existing, next);
    }

    // Clear error/auth/backoff state when a clean observation succeeds.
    if !outcome.auth_required && outcome.error_message.is_empty() {
        next.auth_required = false;
        next.error_message.clear();
        next.consecutive_failures = 0;
        next.next_allowed_probe_unix_ms = 0;
        next.fetched_unix_ms = ctx.now_unix_ms;
    } else {
        next.auth_required = outcome.auth_required;
        next.error_message = truncate_error_message(&outcome.error_message);
        if has_catalog_data {
            next.fetched_unix_ms = ctx.now_unix_ms;
        }
    }

    // 1. Model catalog merge (spec §3.1).
    let has_existing_baseline = !existing.models.is_empty();
    let blocked_by_project_scope = !ctx.is_scratch && has_existing_baseline;
    let can_replace_models = !outcome.models.is_empty()
        && !blocked_by_project_scope
        && (ctx.force_replace || incoming_rank >= existing_models_rank);

    if can_replace_models {
        let existing_by_id: HashMap<&str, &ModelOption> =
            existing.models.iter().map(|m| (m.id.as_str(), m)).collect();
        let mut any_incoming_model_efforts = false;

        let merged_models = outcome
            .models
            .iter()
            .map(|incoming| {
                let mut model = incoming.clone();
                if let Some(prev) = existing_by_id.get(model.id.as_str()) {
                    if model.supported_efforts.is_empty() && !prev.supported_efforts.is_empty() {
                        // Preserve per-model efforts learned from another source (field-level merge).
                        if !ctx.force_replace {
                            model.supported_efforts.clone_from(&prev.supported_efforts);
                            if model.default_effort.is_empty() {
                                model.default_effort.clone_from(&prev.default_effort);
                            }
                        }
                    } else if !model.supported_efforts.is_empty() {
                        if !ctx.force_replace
                            && !prev.supported_efforts.is_empty()
                            && existing_efforts_rank > incoming_rank
                        {
                            model.supported_efforts.clone_from(&prev.supported_efforts);
                            if !prev.default_effort.is_empty() {
                                model.default_effort.clone_from(&prev.default_effort);
                            }
                        } else {
                            any_incoming_model_efforts = true;
                        }
                    }
                } else if !model.supported_efforts.is_empty() {
                    any_incoming_model_efforts = true;
                }
                model
            })
            .collect();

        next.models = merged_models;
        next.models_source = outcome.source;
        if any_incoming_model_efforts
            && (ctx.force_replace || incoming_rank >= existing_efforts_rank)
        {
            next.efforts_source = outcome.source;
        }
    } else if !outcome.models.is_empty() {
        // Project-scoped or lower-ranked observation may still contribute per-model efforts
        // to models already present in the baseline catalog without replacing the model list.
        let incoming_by_id: HashMap<&str, &ModelOption> =
            outcome.models.iter().map(|m| (m.id.as_str(), m)).collect();
        let mut updated_any_effort = false;
        for model in &mut next.models {
            if let Some(inc) = incoming_by_id.get(model.id.as_str())
                && !inc.supported_efforts.is_empty()
                && (ctx.force_replace
                    || incoming_rank >= existing_efforts_rank
                    || model.supported_efforts.is_empty())
            {
                model.supported_efforts.clone_from(&inc.supported_efforts);
                if !inc.default_effort.is_empty()
                    && (ctx.initial_handshake
                        || model.default_effort.is_empty()
                        || ctx.force_replace)
                {
                    model.default_effort.clone_from(&inc.default_effort);
                }
                updated_any_effort = true;
            }
        }
        if updated_any_effort
            && (ctx.force_replace || incoming_rank >= source_rank(next.efforts_source))
        {
            next.efforts_source = outcome.source;
        }
    }

    // 2. Default model stability (spec §3.1): only updated on initial handshake / pre-session probe.
    let default_blocked_by_project = !ctx.is_scratch && !existing.default_model_id.is_empty();
    if ctx.initial_handshake && !default_blocked_by_project {
        if !outcome.default_model_id.is_empty()
            && (ctx.force_replace
                || existing.default_model_id.is_empty()
                || incoming_rank >= existing_models_rank)
        {
            next.default_model_id.clone_from(&outcome.default_model_id);
        } else if can_replace_models
            && ctx.force_replace
            && outcome.default_model_id.is_empty()
            && !next.default_model_id.is_empty()
            && !next.models.iter().any(|m| m.id == next.default_model_id)
        {
            next.default_model_id.clear();
        }
    }

    // 3. Per-model efforts merge from `outcome.efforts` / `outcome.default_reasoning_effort`.
    let fallback_target = if !outcome.default_model_id.is_empty() {
        Some(outcome.default_model_id.as_str())
    } else if !next.default_model_id.is_empty() {
        Some(next.default_model_id.as_str())
    } else {
        None
    };
    let target_model_id: Option<String> = outcome
        .active_model_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .or(fallback_target)
        .map(str::to_owned);

    if !outcome.efforts.is_empty() {
        let can_update_efforts = ctx.force_replace
            || incoming_rank >= existing_efforts_rank
            || existing.efforts.is_empty();

        if let Some(target_id) = target_model_id.as_deref()
            && let Some(model) = next.models.iter_mut().find(|m| m.id == target_id)
            && (ctx.force_replace
                || incoming_rank >= existing_efforts_rank
                || model.supported_efforts.is_empty())
        {
            model.supported_efforts.clone_from(&outcome.efforts);
            if !outcome.default_reasoning_effort.is_empty()
                && (ctx.initial_handshake || model.default_effort.is_empty() || ctx.force_replace)
            {
                model
                    .default_effort
                    .clone_from(&outcome.default_reasoning_effort);
            }
            if ctx.force_replace || incoming_rank >= source_rank(next.efforts_source) {
                next.efforts_source = outcome.source;
            }
        }

        let target_matches_default = next.default_model_id.is_empty()
            || target_model_id.as_deref() == Some(next.default_model_id.as_str());
        if target_matches_default && can_update_efforts {
            next.efforts.clone_from(&outcome.efforts);
            if !outcome.default_reasoning_effort.is_empty()
                && (ctx.initial_handshake
                    || next.default_reasoning_effort.is_empty()
                    || ctx.force_replace)
            {
                next.default_reasoning_effort
                    .clone_from(&outcome.default_reasoning_effort);
            }
            if ctx.force_replace || incoming_rank >= source_rank(next.efforts_source) {
                next.efforts_source = outcome.source;
            }
        }
    }

    // 4. Keep provider-level `efforts` convenience mirror synced with `default_model_id`
    // when the default model carries per-model `supported_efforts`.
    if !next.default_model_id.is_empty()
        && let Some(default_model) = next.models.iter().find(|m| m.id == next.default_model_id)
        && !default_model.supported_efforts.is_empty()
        && (next.efforts.is_empty()
            || can_replace_models
            || target_model_id.as_deref() == Some(next.default_model_id.as_str()))
    {
        next.efforts.clone_from(&default_model.supported_efforts);
        if !default_model.default_effort.is_empty()
            && (ctx.initial_handshake
                || next.default_reasoning_effort.is_empty()
                || ctx.force_replace)
        {
            next.default_reasoning_effort
                .clone_from(&default_model.default_effort);
        }
    }

    // 5. `supports_live_model_switch`: never let a lower-ranked non-ACP source clobber `true`.
    if outcome.supports_live_model_switch
        || ctx.force_replace
        || (incoming_rank >= existing_models_rank
            && incoming_rank >= source_rank(CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE))
    {
        next.supports_live_model_switch = outcome.supports_live_model_switch;
    }

    finalize_merge(existing, next)
}

fn finalize_merge(
    existing: &CachedCapabilityEnvelopeV1,
    mut next: CachedCapabilityEnvelopeV1,
) -> CapabilityMergeResult {
    next.recompute_catalog_hash();

    let changed = next.catalog_hash != existing.catalog_hash
        || next.auth_required != existing.auth_required
        || next.error_message != existing.error_message
        || next.supports_live_model_switch != existing.supports_live_model_switch
        || next.models_source != existing.models_source
        || next.efforts_source != existing.efforts_source;

    let any_state_changed = changed
        || existing.generation == 0
        || next.binary_fingerprint != existing.binary_fingerprint
        || next.auth_fingerprint != existing.auth_fingerprint
        || next.consecutive_failures != existing.consecutive_failures
        || next.next_allowed_probe_unix_ms != existing.next_allowed_probe_unix_ms;

    if any_state_changed {
        next.generation = existing.generation.saturating_add(1);
    }

    CapabilityMergeResult {
        envelope: next,
        changed,
    }
}

/// Returns `true` when `envelope` is stale and eligible for background re-probing (spec §4.2).
///
/// Invalidation rules:
/// - On [`RuntimeKind::RUNTIME_KIND_HOST`], any change to `binary_fingerprint` marks the entry
///   stale. Non-host runtimes (Podman, Docker, Apple Container, WSL, …) skip host binary
///   fingerprint invalidation.
/// - Any change to `auth_fingerprint` marks the entry stale (including auth recovery or logout).
/// - Entries that have never been fetched (`fetched_unix_ms <= 0`) or have effective source `NONE`
///   are stale.
/// - `acp_live` model catalogs (`models_source == CAPABILITY_SOURCE_ACP_LIVE`) never expire on a
///   time TTL.
/// - All probed entries (`acp_probe`, `cli_probe`, `local_cache`) expire after
///   [`CAPABILITY_PROBE_SOFT_TTL_MS`] (1 hour).
#[must_use]
pub fn is_stale(
    envelope: &CachedCapabilityEnvelopeV1,
    now_ms: i64,
    current_binary_fp: &str,
    current_auth_fp: &str,
) -> bool {
    if envelope.runtime_kind == RuntimeKind::RUNTIME_KIND_HOST
        && envelope.binary_fingerprint != current_binary_fp
    {
        return true;
    }

    if envelope.auth_fingerprint != current_auth_fp {
        return true;
    }

    if envelope.fetched_unix_ms <= 0
        || envelope.effective_source() == CapabilitySource::CAPABILITY_SOURCE_NONE
    {
        return true;
    }

    if envelope.models_source == CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE {
        return false;
    }

    now_ms.saturating_sub(envelope.fetched_unix_ms) >= CAPABILITY_PROBE_SOFT_TTL_MS
}

/// Computes exponential failure backoff in milliseconds for `consecutive_failures` (spec §4.2):
/// `0 => 0`, `1 => 30 s`, `2 => 60 s`, `3 => 120 s`, …, capped at [`CAPABILITY_FAILURE_BACKOFF_MAX_MS`] (30 min).
#[must_use]
pub const fn next_backoff_ms(consecutive_failures: u32) -> i64 {
    if consecutive_failures == 0 {
        return 0;
    }
    let shift = consecutive_failures.saturating_sub(1);
    if shift >= 16 {
        return CAPABILITY_FAILURE_BACKOFF_MAX_MS;
    }
    let delay = CAPABILITY_FAILURE_BACKOFF_INITIAL_MS.saturating_mul(1_i64 << shift);
    if delay > CAPABILITY_FAILURE_BACKOFF_MAX_MS {
        CAPABILITY_FAILURE_BACKOFF_MAX_MS
    } else {
        delay
    }
}

/// Returns `true` when `envelope` is currently in failure backoff at `now_ms`.
#[must_use]
pub const fn is_in_backoff(envelope: &CachedCapabilityEnvelopeV1, now_ms: i64) -> bool {
    envelope.consecutive_failures > 0 && now_ms < envelope.next_allowed_probe_unix_ms
}

/// Returns `true` when `now_ms` is within the per-key [`CAPABILITY_REFRESH_FLOOR_MS`] (15 s)
/// forced-refresh cooldown after the last fetch.
#[must_use]
pub const fn is_within_refresh_floor(envelope: &CachedCapabilityEnvelopeV1, now_ms: i64) -> bool {
    envelope.fetched_unix_ms > 0
        && now_ms.saturating_sub(envelope.fetched_unix_ms) < CAPABILITY_REFRESH_FLOOR_MS
}

/// Hot capability cache store (`redb` `capabilities_cache_v1`, spec §4.1, §5).
///
/// Concrete implementation lives in `soramux-storage` (`HotStore`). Mirrors the style of
/// [`crate::storage::QuotaCacheStore`].
pub trait CapabilityCacheStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Fetches the cached capability envelope for `(profile_id, runtime_kind, provider_id)`.
    fn get_capability_cache(
        &self,
        profile_id: &str,
        runtime_kind: RuntimeKind,
        provider_id: &str,
    ) -> impl Future<Output = Result<Option<CachedCapabilityEnvelopeV1>, Self::Error>> + Send;

    /// Inserts or replaces the cached capability envelope keyed by
    /// `(entry.profile_id, entry.runtime_kind)`.
    fn put_capability_cache(
        &self,
        entry: &CachedCapabilityEnvelopeV1,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Deletes all cached capability envelopes for `profile_id` across every runtime kind.
    fn delete_capabilities_cache_for_profile(
        &self,
        profile_id: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Lists all cached capability envelopes persisted in the store.
    fn list_capability_cache(
        &self,
    ) -> impl Future<Output = Result<Vec<CachedCapabilityEnvelopeV1>, Self::Error>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn effort(id: &str, name: &str) -> EffortOption {
        EffortOption {
            id: id.to_owned(),
            name: name.to_owned(),
            description: String::new(),
            ..Default::default()
        }
    }

    fn model(
        id: &str,
        name: &str,
        efforts: Vec<EffortOption>,
        default_effort: &str,
    ) -> ModelOption {
        ModelOption {
            id: id.to_owned(),
            name: name.to_owned(),
            description: String::new(),
            supported_efforts: efforts,
            default_effort: default_effort.to_owned(),
            ..Default::default()
        }
    }

    fn scratch_ctx(now_ms: i64) -> CapabilityMergeContext {
        CapabilityMergeContext {
            now_unix_ms: now_ms,
            binary_fingerprint: "/usr/bin/codex:1024:99".to_owned(),
            auth_fingerprint: "auth.json:64:10".to_owned(),
            initial_handshake: true,
            is_scratch: true,
            force_replace: false,
        }
    }

    #[test]
    fn source_rank_and_legacy_strings_match_spec() {
        assert_eq!(
            source_rank(CapabilitySource::CAPABILITY_SOURCE_UNSPECIFIED),
            0
        );
        assert_eq!(source_rank(CapabilitySource::CAPABILITY_SOURCE_NONE), 0);
        assert_eq!(
            source_rank(CapabilitySource::CAPABILITY_SOURCE_LOCAL_CACHE),
            1
        );
        assert_eq!(
            source_rank(CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE),
            2
        );
        assert_eq!(
            source_rank(CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE),
            3
        );
        assert_eq!(source_rank(CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE), 4);

        assert_eq!(
            source_legacy_str(CapabilitySource::CAPABILITY_SOURCE_UNSPECIFIED),
            "none"
        );
        assert_eq!(
            source_legacy_str(CapabilitySource::CAPABILITY_SOURCE_NONE),
            "none"
        );
        assert_eq!(
            source_legacy_str(CapabilitySource::CAPABILITY_SOURCE_LOCAL_CACHE),
            "local_cache"
        );
        assert_eq!(
            source_legacy_str(CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE),
            "cli_probe"
        );
        assert_eq!(
            source_legacy_str(CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE),
            "acp_probe"
        );
        assert_eq!(
            source_legacy_str(CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE),
            "acp_live"
        );
    }

    #[test]
    fn cache_key_and_prefix_format() {
        // Built-in or empty provider_id uses the legacy two-part key (ADR 0010 §3.6.5).
        assert_eq!(
            capability_cache_key("prof-uuid-1", RuntimeKind::RUNTIME_KIND_HOST, ""),
            "prof-uuid-1:RUNTIME_KIND_HOST"
        );
        assert_eq!(
            capability_cache_key("prof-uuid-1", RuntimeKind::RUNTIME_KIND_HOST, "codex"),
            "prof-uuid-1:RUNTIME_KIND_HOST"
        );
        assert_eq!(
            capability_cache_key(
                "prof-uuid-1",
                RuntimeKind::RUNTIME_KIND_PODMAN,
                "claude_code"
            ),
            "prof-uuid-1:RUNTIME_KIND_PODMAN"
        );
        // Non-built-in provider ids use the three-part key.
        assert_eq!(
            capability_cache_key(
                "prof-uuid-1",
                RuntimeKind::RUNTIME_KIND_HOST,
                "registry:goose"
            ),
            "prof-uuid-1:RUNTIME_KIND_HOST:registry:goose"
        );
        assert_eq!(
            capability_cache_key(
                "prof-uuid-1",
                RuntimeKind::RUNTIME_KIND_HOST,
                "custom:my-agent"
            ),
            "prof-uuid-1:RUNTIME_KIND_HOST:custom:my-agent"
        );
        let prefix = capability_cache_profile_prefix("prof-uuid-1");
        assert!(
            capability_cache_key("prof-uuid-1", RuntimeKind::RUNTIME_KIND_HOST, "codex")
                .starts_with(&prefix)
        );
        assert!(
            capability_cache_key(
                "prof-uuid-1",
                RuntimeKind::RUNTIME_KIND_HOST,
                "custom:my-agent"
            )
            .starts_with(&prefix)
        );
    }

    #[test]
    fn envelope_serde_json_round_trip_and_legacy_normalization() {
        let mut env = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CODEX,
            "01950000-0000-7000-8000-000000000001",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        assert_eq!(env.provider_id, "codex");
        assert_eq!(
            env.cache_key(),
            "01950000-0000-7000-8000-000000000001:RUNTIME_KIND_HOST"
        );
        env.models = vec![model(
            "gpt-5.3-codex",
            "GPT-5.3 Codex",
            vec![effort("low", "Low"), effort("high", "High")],
            "high",
        )];
        env.default_model_id = "gpt-5.3-codex".to_owned();
        env.efforts = vec![effort("low", "Low"), effort("high", "High")];
        env.default_reasoning_effort = "high".to_owned();
        env.models_source = CapabilitySource::CAPABILITY_SOURCE_LOCAL_CACHE;
        env.efforts_source = CapabilitySource::CAPABILITY_SOURCE_LOCAL_CACHE;
        env.generation = 7;
        env.fetched_unix_ms = 1_700_000_000_000;
        env.recompute_catalog_hash();

        let json = serde_json::to_vec(&env).unwrap();
        let decoded: CachedCapabilityEnvelopeV1 = serde_json::from_slice(&json).unwrap();
        assert_eq!(decoded, env);

        // Pre-ADR-0010 JSON without `provider_id` still deserializes with schema_version 1
        // and normalizes to the canonical built-in provider_id.
        let mut value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        value.as_object_mut().unwrap().remove("provider_id");
        let legacy_json = serde_json::to_vec(&value).unwrap();
        let mut legacy: CachedCapabilityEnvelopeV1 = serde_json::from_slice(&legacy_json).unwrap();
        assert_eq!(legacy.schema_version, CAPABILITY_ENVELOPE_SCHEMA_VERSION);
        assert_eq!(legacy.provider_id, "");
        legacy.normalize_provider_id();
        assert_eq!(legacy.provider_id, "codex");
        assert_eq!(legacy, env);

        // Custom / registry envelopes keep their explicit provider_id and three-part cache key.
        let custom = CachedCapabilityEnvelopeV1::new_for_provider_id(
            AgentProvider::AGENT_PROVIDER_CUSTOM,
            "custom:my-agent",
            "prof-custom",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        assert_eq!(custom.provider_id, "custom:my-agent");
        assert_eq!(
            custom.cache_key(),
            "prof-custom:RUNTIME_KIND_HOST:custom:my-agent"
        );
    }

    #[test]
    fn catalog_hash_is_deterministic_and_sensitive_to_per_model_efforts() {
        let m1 = vec![model("m-a", "Model A", vec![effort("low", "Low")], "low")];
        let m2 = vec![model(
            "m-a",
            "Model A",
            vec![effort("low", "Low"), effort("high", "High")],
            "high",
        )];

        let h1 = compute_catalog_hash(&m1, "m-a", &[], "", false);
        let h1_repeat = compute_catalog_hash(&m1, "m-a", &[], "", false);
        let h2 = compute_catalog_hash(&m2, "m-a", &[], "", false);
        let h3 = compute_catalog_hash(&m1, "m-a", &[], "", true);

        assert_eq!(h1, h1_repeat);
        assert_ne!(h1, h2);
        assert_ne!(h1, h3);
    }

    #[test]
    fn catalog_hash_reflects_short_name_and_priority() {
        let mut base = ModelOption {
            id: "m-a".to_owned(),
            name: "Gemini 4 Neon".to_owned(),
            ..Default::default()
        };
        normalize_model_short_names(std::slice::from_mut(&mut base));
        assert_eq!(base.short_name, "4 Neon");
        let h1 = compute_catalog_hash(std::slice::from_ref(&base), "m-a", &[], "", false);

        let mut renamed_short = base.clone();
        renamed_short.short_name = "Neon".to_owned();
        let h2 = compute_catalog_hash(std::slice::from_ref(&renamed_short), "m-a", &[], "", false);
        assert_ne!(h1, h2);

        let mut prioritized = base.clone();
        prioritized.priority = 2;
        let h3 = compute_catalog_hash(std::slice::from_ref(&prioritized), "m-a", &[], "", false);
        assert_ne!(h1, h3);
    }

    #[test]
    fn envelope_normalizes_missing_short_names() {
        let mut env = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            "prof-1",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        env.models = vec![
            ModelOption {
                id: "claude-opus-5.5".to_owned(),
                name: "Claude Opus 5.5".to_owned(),
                ..Default::default()
            },
            ModelOption {
                id: "custom-m".to_owned(),
                name: "  Custom Model  ".to_owned(),
                short_name: "  ".to_owned(),
                ..Default::default()
            },
        ];
        env.recompute_catalog_hash();
        assert_eq!(env.models[0].short_name, "Opus 5.5");
        assert_eq!(env.models[1].short_name, "Custom Model");
        assert_ne!(env.catalog_hash, 0);
    }

    #[test]
    fn merge_respects_source_precedence_and_preserves_per_model_efforts() {
        let base = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CODEX,
            "prof-1",
            RuntimeKind::RUNTIME_KIND_HOST,
        );

        // Step 1: CLI probe discovers two models with per-model efforts.
        let cli_outcome = CapabilityProbeOutcome {
            models: vec![
                model(
                    "m1",
                    "Model 1",
                    vec![effort("low", "Low"), effort("med", "Med")],
                    "med",
                ),
                model("m2", "Model 2", vec![effort("high", "High")], "high"),
            ],
            default_model_id: "m1".to_owned(),
            source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
            ..Default::default()
        };
        let res1 = merge_capability_outcome(&base, &cli_outcome, &scratch_ctx(1_000));
        assert!(res1.changed);
        assert_eq!(res1.envelope.generation, 1);
        assert_eq!(
            res1.envelope.models_source,
            CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE
        );
        // Provider-level mirror synced from default model m1.
        assert_eq!(res1.envelope.efforts.len(), 2);
        assert_eq!(res1.envelope.default_reasoning_effort, "med");

        // Step 2: Lower-ranked local_cache cannot overwrite CLI_PROBE model catalog.
        let local_outcome = CapabilityProbeOutcome {
            models: vec![model("old-model", "Old", vec![], "")],
            default_model_id: "old-model".to_owned(),
            source: CapabilitySource::CAPABILITY_SOURCE_LOCAL_CACHE,
            ..Default::default()
        };
        let res2 = merge_capability_outcome(&res1.envelope, &local_outcome, &scratch_ctx(2_000));
        assert!(!res2.changed);
        assert_eq!(res2.envelope.models.len(), 2);
        assert_eq!(res2.envelope.models[0].id, "m1");
        assert_eq!(res2.envelope.default_model_id, "m1");

        // Step 3: Higher-ranked ACP_LIVE observes efforts for m2 only (empty model list) ->
        // updates m2.supported_efforts without wiping m1 or replacing model catalog.
        let acp_efforts_only = CapabilityProbeOutcome {
            models: vec![],
            efforts: vec![
                effort("low", "Low"),
                effort("high", "High"),
                effort("max", "Max"),
            ],
            default_reasoning_effort: "high".to_owned(),
            active_model_id: Some("m2".to_owned()),
            supports_live_model_switch: true,
            source: CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE,
            ..Default::default()
        };
        let res3 = merge_capability_outcome(&res1.envelope, &acp_efforts_only, &scratch_ctx(3_000));
        assert!(res3.changed);
        assert_eq!(res3.envelope.generation, 2);
        assert_eq!(
            res3.envelope.models_source,
            CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE
        );
        assert_eq!(
            res3.envelope.efforts_source,
            CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE
        );
        assert!(res3.envelope.supports_live_model_switch);
        // m1 untouched, m2 updated, provider-level mirror (for default m1) still reflects m1!
        assert_eq!(res3.envelope.models[0].supported_efforts.len(), 2);
        assert_eq!(res3.envelope.models[1].supported_efforts.len(), 3);
        assert_eq!(res3.envelope.efforts.len(), 2);

        // Step 4: ACP_PROBE returns full model list without per-model efforts on m2 ->
        // replaces model list (rank 3 >= 2) while preserving m2's higher-ranked ACP_LIVE efforts!
        let acp_probe_models = CapabilityProbeOutcome {
            models: vec![
                model("m1", "Model 1", vec![], ""),
                model("m2", "Model 2", vec![], ""),
                model("m3", "Model 3", vec![], ""),
            ],
            default_model_id: "m1".to_owned(),
            supports_live_model_switch: true,
            source: CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE,
            ..Default::default()
        };
        let res4 = merge_capability_outcome(&res3.envelope, &acp_probe_models, &scratch_ctx(4_000));
        assert!(res4.changed);
        assert_eq!(res4.envelope.models.len(), 3);
        assert_eq!(res4.envelope.models[0].supported_efforts.len(), 2);
        assert_eq!(res4.envelope.models[1].supported_efforts.len(), 3);
        assert_eq!(
            res4.envelope.efforts_source,
            CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE
        );
    }

    #[test]
    fn mid_session_updates_never_drift_default_model_id() {
        let base = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            "prof-claude",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        let init_outcome = CapabilityProbeOutcome {
            models: vec![
                model("sonnet", "Sonnet", vec![effort("high", "High")], "high"),
                model("opus", "Opus", vec![], ""),
            ],
            default_model_id: "sonnet".to_owned(),
            efforts: vec![effort("high", "High")],
            default_reasoning_effort: "high".to_owned(),
            active_model_id: Some("sonnet".to_owned()),
            supports_live_model_switch: true,
            source: CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE,
            ..Default::default()
        };
        let init = merge_capability_outcome(&base, &init_outcome, &scratch_ctx(1_000));
        assert_eq!(init.envelope.default_model_id, "sonnet");

        // User calls SetSessionModel(model="opus", effort="max") -> initial_handshake = false.
        let mid_session_ctx = CapabilityMergeContext {
            initial_handshake: false,
            ..scratch_ctx(2_000)
        };
        let mid_outcome = CapabilityProbeOutcome {
            models: vec![
                model("sonnet", "Sonnet", vec![], ""),
                model("opus", "Opus", vec![], ""),
            ],
            default_model_id: "opus".to_owned(),
            efforts: vec![effort("high", "High"), effort("max", "Max")],
            default_reasoning_effort: "max".to_owned(),
            active_model_id: Some("opus".to_owned()),
            supports_live_model_switch: true,
            source: CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE,
            ..Default::default()
        };
        let mid = merge_capability_outcome(&init.envelope, &mid_outcome, &mid_session_ctx);
        // Baseline default_model_id MUST stay "sonnet".
        assert_eq!(mid.envelope.default_model_id, "sonnet");
        assert_eq!(mid.envelope.default_reasoning_effort, "high");
        // Opus still learns its supported efforts.
        let opus = mid.envelope.models.iter().find(|m| m.id == "opus").unwrap();
        assert_eq!(opus.supported_efforts.len(), 2);
    }

    #[test]
    fn project_scoped_session_does_not_overwrite_existing_baseline_models() {
        let base = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_OPENCODE,
            "prof-oc",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        let baseline = merge_capability_outcome(
            &base,
            &CapabilityProbeOutcome {
                models: vec![
                    model("provider/a", "A", vec![], ""),
                    model("provider/b", "B", vec![], ""),
                ],
                default_model_id: "provider/a".to_owned(),
                source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
                ..Default::default()
            },
            &scratch_ctx(1_000),
        );

        let project_ctx = CapabilityMergeContext {
            now_unix_ms: 2_000,
            binary_fingerprint: String::new(),
            auth_fingerprint: String::new(),
            initial_handshake: true,
            is_scratch: false,
            force_replace: false,
        };
        let project_outcome = CapabilityProbeOutcome {
            models: vec![model(
                "project-only/custom",
                "Project Custom",
                vec![effort("low", "Low")],
                "low",
            )],
            default_model_id: "project-only/custom".to_owned(),
            efforts: vec![effort("low", "Low"), effort("high", "High")],
            default_reasoning_effort: "high".to_owned(),
            active_model_id: Some("provider/b".to_owned()),
            supports_live_model_switch: true,
            source: CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE,
            ..Default::default()
        };

        let merged = merge_capability_outcome(&baseline.envelope, &project_outcome, &project_ctx);
        // Baseline model catalog and default model preserved!
        assert_eq!(merged.envelope.models.len(), 2);
        assert_eq!(merged.envelope.default_model_id, "provider/a");
        // Existing fingerprints were not clobbered by empty strings on non-scratch session.
        assert_eq!(
            merged.envelope.binary_fingerprint,
            baseline.envelope.binary_fingerprint
        );
        assert_eq!(
            merged.envelope.auth_fingerprint,
            baseline.envelope.auth_fingerprint
        );
        // Known model provider/b still learned its supported_efforts!
        let b = merged
            .envelope
            .models
            .iter()
            .find(|m| m.id == "provider/b")
            .unwrap();
        assert_eq!(b.supported_efforts.len(), 2);
    }

    #[test]
    fn force_replace_allows_lower_ranked_probe_to_replace_stale_catalog() {
        let base = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CODEX,
            "prof-1",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        let live = merge_capability_outcome(
            &base,
            &CapabilityProbeOutcome {
                models: vec![model("old-live", "Old Live", vec![], "")],
                default_model_id: "old-live".to_owned(),
                supports_live_model_switch: true,
                source: CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE,
                ..Default::default()
            },
            &scratch_ctx(1_000),
        );

        let forced_ctx = CapabilityMergeContext {
            force_replace: true,
            ..scratch_ctx(20_000)
        };
        let cli_fresh = CapabilityProbeOutcome {
            models: vec![model(
                "new-cli",
                "New CLI",
                vec![effort("high", "High")],
                "high",
            )],
            default_model_id: "new-cli".to_owned(),
            supports_live_model_switch: false,
            source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
            ..Default::default()
        };
        let replaced = merge_capability_outcome(&live.envelope, &cli_fresh, &forced_ctx);
        assert!(replaced.changed);
        assert_eq!(replaced.envelope.models.len(), 1);
        assert_eq!(replaced.envelope.models[0].id, "new-cli");
        assert_eq!(replaced.envelope.default_model_id, "new-cli");
        assert_eq!(
            replaced.envelope.models_source,
            CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE
        );
        assert!(!replaced.envelope.supports_live_model_switch);
    }

    #[test]
    fn cas_rejects_stale_probe_after_live_observation() {
        let base = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            "prof-1",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        assert!(check_generation_cas(None, 0));
        assert!(!check_generation_cas(None, 1));
        assert!(check_generation_cas(Some(&base), 0));

        // Probe started at generation 0; meanwhile an acp_live session updated generation to 1.
        let expected_gen = base.generation;
        let live_update = merge_capability_outcome(
            &base,
            &CapabilityProbeOutcome {
                models: vec![model("live-m", "Live", vec![], "")],
                default_model_id: "live-m".to_owned(),
                source: CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE,
                ..Default::default()
            },
            &scratch_ctx(1_000),
        );
        assert_eq!(live_update.envelope.generation, 1);

        let slow_probe = CapabilityProbeOutcome {
            models: vec![model("slow-m", "Slow", vec![], "")],
            source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
            ..Default::default()
        };
        assert_eq!(
            merge_capability_outcome_cas(
                &live_update.envelope,
                expected_gen,
                &slow_probe,
                &scratch_ctx(2_000),
            ),
            CasMergeResult::StaleGeneration {
                expected: 0,
                actual: 1,
            }
        );

        // Matching generation succeeds.
        let applied = merge_capability_outcome_cas(
            &live_update.envelope,
            1,
            &slow_probe,
            &scratch_ctx(2_000),
        );
        assert!(matches!(applied, CasMergeResult::Applied(_)));
    }

    #[test]
    fn failure_and_auth_required_semantics() {
        let base = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CODEX,
            "prof-1",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        let populated = merge_capability_outcome(
            &base,
            &CapabilityProbeOutcome {
                models: vec![model("m1", "M1", vec![], "")],
                default_model_id: "m1".to_owned(),
                source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
                ..Default::default()
            },
            &scratch_ctx(10_000),
        );

        // Transient error preserves existing models and sets exponential backoff.
        let transient = merge_capability_outcome(
            &populated.envelope,
            &CapabilityProbeOutcome {
                error_message: "probe timed out".to_owned(),
                ..Default::default()
            },
            &scratch_ctx(20_000),
        );
        assert!(transient.changed);
        assert_eq!(transient.envelope.models.len(), 1);
        assert!(!transient.envelope.auth_required);
        assert_eq!(transient.envelope.consecutive_failures, 1);
        assert_eq!(transient.envelope.next_allowed_probe_unix_ms, 50_000);
        assert_eq!(transient.envelope.fetched_unix_ms, 10_000);
        assert!(is_in_backoff(&transient.envelope, 49_999));
        assert!(!is_in_backoff(&transient.envelope, 50_000));

        // Second identical error doubles backoff to 60 s without flagging observable catalog change.
        let transient2 = merge_capability_outcome(
            &transient.envelope,
            &CapabilityProbeOutcome {
                error_message: "probe timed out".to_owned(),
                ..Default::default()
            },
            &scratch_ctx(60_000),
        );
        assert!(!transient2.changed);
        assert_eq!(transient2.envelope.consecutive_failures, 2);
        assert_eq!(transient2.envelope.next_allowed_probe_unix_ms, 120_000);

        // Auth-required failure degrades honestly to empty models + auth_required = true.
        let mut logout_ctx = scratch_ctx(130_000);
        logout_ctx.auth_fingerprint = String::new();
        let auth_fail = merge_capability_outcome(
            &transient2.envelope,
            &CapabilityProbeOutcome {
                auth_required: true,
                error_message: "please run codex login".to_owned(),
                ..Default::default()
            },
            &logout_ctx,
        );
        assert!(auth_fail.changed);
        assert!(auth_fail.envelope.auth_required);
        assert_eq!(auth_fail.envelope.models, Vec::<ModelOption>::new());
        assert_eq!(
            auth_fail.envelope.models_source,
            CapabilitySource::CAPABILITY_SOURCE_NONE
        );
        assert_eq!(auth_fail.envelope.auth_fingerprint, "");
        assert_eq!(auth_fail.envelope.consecutive_failures, 3);
        assert_eq!(auth_fail.envelope.next_allowed_probe_unix_ms, 250_000);
    }

    #[test]
    fn staleness_rules_for_ttl_fingerprints_and_runtimes() {
        let mut host_env = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CODEX,
            "prof-1",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        // Never fetched => stale.
        assert!(is_stale(&host_env, 1_000, "", ""));

        host_env.models_source = CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE;
        host_env.binary_fingerprint = "/bin/codex:100:1".to_owned();
        host_env.auth_fingerprint = "auth.json:50:1".to_owned();
        host_env.fetched_unix_ms = 1_000_000;

        // Fresh within 1h TTL.
        assert!(!is_stale(
            &host_env,
            1_000_000 + CAPABILITY_PROBE_SOFT_TTL_MS - 1,
            "/bin/codex:100:1",
            "auth.json:50:1",
        ));
        // Expired at 1h TTL.
        assert!(is_stale(
            &host_env,
            1_000_000 + CAPABILITY_PROBE_SOFT_TTL_MS,
            "/bin/codex:100:1",
            "auth.json:50:1",
        ));
        // Host binary fingerprint change invalidates immediately.
        assert!(is_stale(
            &host_env,
            1_000_001,
            "/bin/codex:200:2",
            "auth.json:50:1",
        ));
        // Auth fingerprint change invalidates immediately.
        assert!(is_stale(
            &host_env,
            1_000_001,
            "/bin/codex:100:1",
            "auth.json:60:2",
        ));

        // acp_live does NOT expire on time TTL, but still invalidates on binary/auth change.
        host_env.models_source = CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE;
        assert!(!is_stale(
            &host_env,
            1_000_000 + 100 * CAPABILITY_PROBE_SOFT_TTL_MS,
            "/bin/codex:100:1",
            "auth.json:50:1",
        ));
        assert!(is_stale(
            &host_env,
            1_000_001,
            "/bin/codex:200:2",
            "auth.json:50:1",
        ));

        // Non-host container runtime skips host binary fingerprint invalidation, keeps auth check.
        let mut podman_env = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CODEX,
            "prof-1",
            RuntimeKind::RUNTIME_KIND_PODMAN,
        );
        podman_env.models_source = CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE;
        podman_env.auth_fingerprint = "auth.json:50:1".to_owned();
        podman_env.fetched_unix_ms = 1_000_000;
        assert!(!is_stale(
            &podman_env,
            1_000_000 + 50 * CAPABILITY_PROBE_SOFT_TTL_MS,
            "/host/binary/changed:999:9",
            "auth.json:50:1",
        ));
        assert!(is_stale(
            &podman_env,
            1_000_001,
            "/host/binary/changed:999:9",
            "auth.json:99:2",
        ));
    }

    #[test]
    fn backoff_and_refresh_floor_progression() {
        assert_eq!(next_backoff_ms(0), 0);
        assert_eq!(next_backoff_ms(1), 30_000);
        assert_eq!(next_backoff_ms(2), 60_000);
        assert_eq!(next_backoff_ms(3), 120_000);
        assert_eq!(next_backoff_ms(4), 240_000);
        assert_eq!(next_backoff_ms(5), 480_000);
        assert_eq!(next_backoff_ms(6), 960_000);
        assert_eq!(next_backoff_ms(7), CAPABILITY_FAILURE_BACKOFF_MAX_MS);
        assert_eq!(next_backoff_ms(100), CAPABILITY_FAILURE_BACKOFF_MAX_MS);
        assert_eq!(next_backoff_ms(u32::MAX), CAPABILITY_FAILURE_BACKOFF_MAX_MS);

        let mut env = CachedCapabilityEnvelopeV1::default();
        assert!(!is_within_refresh_floor(&env, 1_000));
        env.fetched_unix_ms = 10_000;
        assert!(is_within_refresh_floor(&env, 24_999));
        assert!(!is_within_refresh_floor(&env, 25_000));
    }

    #[test]
    fn truncate_error_message_respects_utf8_boundaries() {
        let short = "short error";
        assert_eq!(truncate_error_message(short), short);

        // 200 × 3-byte char = 600 bytes; must truncate cleanly to <= 512 bytes (170 × 3 = 510).
        let multi_byte = "あ".repeat(200);
        let truncated = truncate_error_message(&multi_byte);
        assert!(truncated.len() <= CAPABILITY_ERROR_MAX_BYTES);
        assert_eq!(truncated.len(), 510);
    }

    #[test]
    fn identical_reobservation_does_not_flag_changed() {
        let base = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            "prof-1",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        let outcome = CapabilityProbeOutcome {
            models: vec![model(
                "sonnet",
                "Sonnet",
                vec![effort("high", "High")],
                "high",
            )],
            default_model_id: "sonnet".to_owned(),
            efforts: vec![effort("high", "High")],
            default_reasoning_effort: "high".to_owned(),
            active_model_id: Some("sonnet".to_owned()),
            supports_live_model_switch: true,
            source: CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE,
            ..Default::default()
        };

        let first = merge_capability_outcome(&base, &outcome, &scratch_ctx(1_000));
        assert!(first.changed);
        let second = merge_capability_outcome(&first.envelope, &outcome, &scratch_ctx(5_000));
        assert!(!second.changed);
        assert_eq!(second.envelope.generation, first.envelope.generation);
    }
}
