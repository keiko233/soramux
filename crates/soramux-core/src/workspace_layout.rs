//! Pure validation for daemon-persisted workspace layout presets
//! (docs/architecture/flexible-multi-window-dock.md §2.3).

use crate::CoreError;

/// Maximum accepted `WorkspaceLayoutPreset.layout_json` size in bytes.
pub const MAX_LAYOUT_JSON_BYTES: usize = 256 * 1024;
/// Maximum accepted `WorkspaceLayoutPreset.name` length in characters.
pub const MAX_LAYOUT_NAME_CHARS: usize = 80;
/// Maximum accepted `WorkspaceLayoutPreset.preset_id` length in characters.
pub const MAX_LAYOUT_PRESET_ID_CHARS: usize = 64;

/// Scope applying to every project and session.
pub const WORKSPACE_LAYOUT_SCOPE_GLOBAL: &str = "global";

/// Client kind for the Soramux Web UI.
pub const WORKSPACE_LAYOUT_CLIENT_WEB: &str = "web";
/// Client kind for native desktop/mobile clients.
pub const WORKSPACE_LAYOUT_CLIENT_NATIVE: &str = "native";
/// Client kind for layouts portable across Web UI and native clients.
pub const WORKSPACE_LAYOUT_CLIENT_UNIVERSAL: &str = "universal";

/// Returns `true` for canonical preset ids (1..=64 ASCII letters, digits, `-`, `_`).
#[must_use]
pub fn is_valid_layout_preset_id(preset_id: &str) -> bool {
    !preset_id.is_empty()
        && preset_id.chars().count() <= MAX_LAYOUT_PRESET_ID_CHARS
        && preset_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// Returns `true` for `"global"`, `"project:<non-empty-id>"`, or `"session:<non-empty-id>"`.
#[must_use]
pub fn is_valid_layout_scope(scope: &str) -> bool {
    if scope == WORKSPACE_LAYOUT_SCOPE_GLOBAL {
        return true;
    }
    let Some(id) = scope
        .strip_prefix("project:")
        .or_else(|| scope.strip_prefix("session:"))
    else {
        return false;
    };
    !id.is_empty()
}

/// Returns `true` for `"web"`, `"native"`, or `"universal"`.
#[must_use]
pub fn is_valid_layout_client_kind(client_kind: &str) -> bool {
    matches!(
        client_kind,
        WORKSPACE_LAYOUT_CLIENT_WEB
            | WORKSPACE_LAYOUT_CLIENT_NATIVE
            | WORKSPACE_LAYOUT_CLIENT_UNIVERSAL
    )
}

/// Normalizes optional `(scope, client_kind)` filters: `None` means "all".
///
/// # Errors
/// Returns [`CoreError::InvalidArgument`] for a non-empty invalid scope or client kind.
pub fn validate_layout_filters<'a>(
    scope: &'a str,
    client_kind: &'a str,
) -> Result<(Option<&'a str>, Option<&'a str>), CoreError> {
    if !scope.is_empty() && !is_valid_layout_scope(scope) {
        return Err(CoreError::InvalidArgument(format!(
            "invalid workspace layout scope `{scope}`"
        )));
    }
    if !client_kind.is_empty() && !is_valid_layout_client_kind(client_kind) {
        return Err(CoreError::InvalidArgument(format!(
            "invalid workspace layout client_kind `{client_kind}`"
        )));
    }
    Ok((
        (!scope.is_empty()).then_some(scope),
        (!client_kind.is_empty()).then_some(client_kind),
    ))
}

/// Validates a save request payload, returning the trimmed name.
///
/// # Errors
/// Returns [`CoreError::InvalidArgument`] for an invalid preset id, name, scope, client kind,
/// schema version, or layout JSON (including oversized payloads).
pub fn validate_layout_save(
    preset_id: &str,
    name: &str,
    scope: &str,
    client_kind: &str,
    schema_version: u32,
    layout_json: &str,
) -> Result<(), CoreError> {
    if !preset_id.is_empty() && !is_valid_layout_preset_id(preset_id) {
        return Err(CoreError::InvalidArgument(format!(
            "invalid workspace layout preset_id `{preset_id}`"
        )));
    }
    let name = name.trim();
    if name.is_empty() {
        return Err(CoreError::InvalidArgument(
            "workspace layout name is required".to_owned(),
        ));
    }
    if name.chars().count() > MAX_LAYOUT_NAME_CHARS {
        return Err(CoreError::InvalidArgument(format!(
            "workspace layout name exceeds {MAX_LAYOUT_NAME_CHARS} characters"
        )));
    }
    if !is_valid_layout_scope(scope) {
        return Err(CoreError::InvalidArgument(format!(
            "invalid workspace layout scope `{scope}`"
        )));
    }
    if !is_valid_layout_client_kind(client_kind) {
        return Err(CoreError::InvalidArgument(format!(
            "invalid workspace layout client_kind `{client_kind}`"
        )));
    }
    if schema_version == 0 {
        return Err(CoreError::InvalidArgument(
            "workspace layout schema_version must be >= 1".to_owned(),
        ));
    }
    if layout_json.len() > MAX_LAYOUT_JSON_BYTES {
        return Err(CoreError::InvalidArgument(format!(
            "workspace layout JSON exceeds {MAX_LAYOUT_JSON_BYTES} bytes"
        )));
    }
    serde_json::from_str::<serde_json::Value>(layout_json).map_err(|error| {
        CoreError::InvalidArgument(format!("workspace layout JSON is invalid: {error}"))
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_and_client_kind_validation_is_exact() {
        for scope in [
            "global",
            "project:proj-1",
            "session:0199c0de-0000-7000-8000-000000000001",
        ] {
            assert!(is_valid_layout_scope(scope), "{scope}");
        }
        for scope in ["", "Global", "project:", "session:", "workspace:x"] {
            assert!(!is_valid_layout_scope(scope), "{scope}");
        }
        for kind in ["web", "native", "universal"] {
            assert!(is_valid_layout_client_kind(kind), "{kind}");
        }
        for kind in ["", "Web", "desktop", "universal "] {
            assert!(!is_valid_layout_client_kind(kind), "{kind}");
        }
    }

    #[test]
    fn preset_id_is_bounded_ascii_slug() {
        assert!(is_valid_layout_preset_id("default"));
        assert!(is_valid_layout_preset_id("user_layout-1"));
        let long = "a".repeat(MAX_LAYOUT_PRESET_ID_CHARS);
        assert!(is_valid_layout_preset_id(&long));
        let too_long = "a".repeat(MAX_LAYOUT_PRESET_ID_CHARS + 1);
        assert!(!is_valid_layout_preset_id(&too_long));
        for id in ["", "with space", "slash/", "unicode-é"] {
            assert!(!is_valid_layout_preset_id(id), "{id}");
        }
    }

    #[test]
    fn save_validation_checks_name_json_size_and_schema() {
        assert!(
            validate_layout_save("", "My layout", "global", "web", 1, r#"{"grid":{}}"#).is_ok()
        );
        assert!(validate_layout_save("", "   ", "global", "web", 1, "{}").is_err());
        assert!(
            validate_layout_save(
                "",
                &"n".repeat(MAX_LAYOUT_NAME_CHARS + 1),
                "global",
                "web",
                1,
                "{}"
            )
            .is_err()
        );
        assert!(validate_layout_save("", "x", "global", "web", 0, "{}").is_err());
        assert!(validate_layout_save("", "x", "global", "web", 1, "not json").is_err());
        let oversized = format!(r#"{{"padding":"{}"}}"#, "x".repeat(MAX_LAYOUT_JSON_BYTES));
        assert!(validate_layout_save("", "x", "global", "web", 1, &oversized).is_err());
    }

    #[test]
    fn filters_normalize_empty_to_none() {
        assert_eq!(validate_layout_filters("", "").unwrap(), (None, None));
        assert_eq!(
            validate_layout_filters("global", "native").unwrap(),
            (Some("global"), Some("native"))
        );
        assert!(validate_layout_filters("bogus", "").is_err());
        assert!(validate_layout_filters("", "bogus").is_err());
    }
}
