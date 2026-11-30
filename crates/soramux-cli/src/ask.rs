//! Blocking `soramux ask` support.
//!
//! The v1 contract has no long-poll RPC for ask resolution, and polling is
//! prohibited. Blocking asks subscribe to `SessionService.WatchEvents` first,
//! then post the ask, and wait for the matching `ask_resolved` event.

use soramux_sdk::{
    SdkError, SoramuxClient,
    v1::__buffa::oneof::daemon_event::Payload,
    v1::{AskHumanRequest, AskRequest, AskResolution, DaemonEvent, WatchEventsRequest},
};

/// Posts `request` and waits for the human to resolve it.
///
/// # Errors
/// Returns a typed [`SdkError`] when the ask cannot be posted or the event
/// stream ends or fails before the ask is resolved.
pub async fn ask_and_wait(
    client: &SoramuxClient,
    request: AskHumanRequest,
) -> Result<(AskRequest, AskResolution), SdkError> {
    let session_id = request.session_id.clone();
    let mut stream = client
        .session()
        .watch_events(WatchEventsRequest {
            after_seq: 0,
            session_ids: vec![session_id],
            ..Default::default()
        })
        .await
        .map_err(SdkError::from)?;

    let ask = client.ask_human(request).await?;
    let ask_id = ask.ask_id.clone();

    loop {
        match stream.message::<DaemonEvent>().await {
            Ok(Some(message)) => {
                let event = message.to_owned_message();
                if let Some(Payload::AskResolved(resolution)) = event.payload
                    && resolution.ask_id == ask_id
                {
                    return Ok((ask, *resolution));
                }
            }
            Ok(None) => {
                return Err(SdkError::Unavailable(format!(
                    "event stream ended before ask {ask_id} was resolved"
                )));
            }
            Err(error) => return Err(SdkError::from(error)),
        }
    }
}
