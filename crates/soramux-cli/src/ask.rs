//! Blocking `soramux ask` support.
//!
//! Blocking asks use the unary `AskHuman(blocking = true, wait_timeout_ms)` RPC.
//! The daemon parks a server-side waiter; scoped agent tokens never need the
//! operator-only `SessionService.WatchEvents` stream (ADR 0015 §4.2).

use soramux_sdk::{
    SdkError, SoramuxClient,
    v1::{AskHumanRequest, AskRequest, AskResolution},
};

/// Posts `request` and waits server-side until it is resolved or the deadline elapses.
///
/// # Errors
/// Returns a typed [`SdkError`] when the ask cannot be posted.
pub async fn ask_and_wait(
    client: &SoramuxClient,
    request: AskHumanRequest,
) -> Result<AskRequest, SdkError> {
    client.ask_human_blocking(request).await
}

/// Extracts the resolution from a resolved ask, if present.
#[must_use]
pub fn resolution_of(ask: &AskRequest) -> Option<&AskResolution> {
    if ask.resolved {
        ask.resolution.as_option()
    } else {
        None
    }
}

/// Converts `--timeout-secs N` to `wait_timeout_ms` (`0` = unbounded), saturating.
#[must_use]
pub fn timeout_secs_to_millis(timeout_secs: Option<u64>) -> u32 {
    timeout_secs.map_or(0, |secs| {
        u32::try_from(secs.saturating_mul(1000)).unwrap_or(u32::MAX)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use soramux_sdk::v1::AskResolution;

    #[test]
    fn timeout_secs_maps_to_wait_timeout_ms_without_overflow() {
        assert_eq!(timeout_secs_to_millis(None), 0);
        assert_eq!(timeout_secs_to_millis(Some(0)), 0);
        assert_eq!(timeout_secs_to_millis(Some(1)), 1_000);
        assert_eq!(timeout_secs_to_millis(Some(45)), 45_000);
        assert_eq!(
            timeout_secs_to_millis(Some(u64::MAX)),
            u32::MAX,
            "saturates instead of wrapping"
        );
        assert_eq!(
            timeout_secs_to_millis(Some(u64::from(u32::MAX) + 1)),
            u32::MAX
        );
    }

    #[test]
    fn unresolved_ask_has_no_resolution() {
        let ask = AskRequest {
            ask_id: "ask-1".to_owned(),
            resolved: false,
            ..Default::default()
        };
        assert!(resolution_of(&ask).is_none());
    }

    #[test]
    fn resolved_ask_exposes_the_resolution() {
        let ask = AskRequest {
            ask_id: "ask-1".to_owned(),
            resolved: true,
            resolution: Some(AskResolution {
                answer: "yes".to_owned(),
                cancelled: false,
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        let resolution = resolution_of(&ask).expect("resolution");
        assert_eq!(resolution.answer, "yes");
    }
}
