//! Telling the target of a cancelled move to let go. The cancel does not wait for it: the
//! attempt's row says that it is still to be done (`target_release_pending`), and this Wrapt goes
//! on with it in every mode it serves in, also after a later move went to another server.
//!
//! * A server is asked until it confirms ([`release_loop`], [`recover_releases`]).
//! * A computer that dials (the way back) is told over the connection it makes, and only when it
//!   makes one ([`crate::reverse`]). It dials until it has let go, so nobody has to ask it: if its
//!   answer is lost it has let go and does not come back.

use std::sync::Arc;

use bytes::Bytes;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_relocation_api::AttemptState;
use wrapt_relocation_api::protocol::{DiscardRequestV1, DiscardThen};

use crate::client::{Retry, TransportFactory};
use crate::moved::{MovedTuning, one_try, wait};
use crate::source::{AttemptRow, Attempts, write_any};
use crate::wire::receive_path;

/// Tells the target to discard what it holds. A target that already is over (`discarded`,
/// `aborted`) counts as done.
///
/// # Errors
/// The target's refusal or why it was not reached, without personal data.
pub async fn discard(
    attempts: &Attempts,
    transports: &dyn TransportFactory,
    retry: Retry,
    row: &AttemptRow,
    then: DiscardThen,
) -> Result<(), String> {
    let (Some(address), Some(receive)) = (row.target_address.clone(), row.target_receive_id) else {
        return Ok(());
    };
    let transport = transports
        .transport_via(&address, row.via_or_https())
        .map_err(|e| e.to_string())?;
    let (client, store) = attempts
        .client(row.id, transport, retry)
        .await
        .map_err(|e| e.to_string())?;
    let body = serde_json::to_vec(&DiscardRequestV1 { then }).map_err(|e| e.to_string())?;
    let path = receive_path(&receive.to_string(), ":discard");
    let reply = write_any(&client, &store, "POST", &path, Bytes::from(body))
        .await
        .map_err(|e| e.to_string())?;
    if reply.is_ok() {
        return Ok(());
    }
    match reply.error_code().as_deref() {
        Some("discarded" | "aborted") => Ok(()),
        other => Err(other.unwrap_or("refused").to_owned()),
    }
}

/// Tells the target of the cancelled `row` to release, once, and records that it confirmed. `Ok`
/// when nothing is left to do.
///
/// # Errors
/// Why the target has not confirmed, without personal data.
pub async fn tell(
    attempts: &Attempts,
    transports: &dyn TransportFactory,
    row: &AttemptRow,
) -> Result<(), String> {
    if row.state != AttemptState::Cancelled || !row.target_release_pending {
        return Ok(());
    }
    match discard(attempts, transports, one_try(), row, DiscardThen::Release).await {
        Ok(()) => {}
        // Its operator accepted the copy (`move accept --source-gone`): it will not empty itself
        // any more, however often it is asked.
        Err(reason) if reason == "committed" => {
            tracing::warn!("move: the server of the cancelled move was opened by its operator");
        }
        Err(reason) => return Err(reason),
    }
    attempts
        .set_target_release_pending(row.id, false)
        .await
        .map_err(|e| e.to_string())
}

/// Asks the server of the cancelled `attempt` to release: at once, then with a growing pause,
/// until it confirms or there is nobody to ask any more ([`Attempts::releases_pending`]). The pause
/// stays short: until the server has heard, it refuses another move.
pub async fn release_loop(
    attempts: Attempts,
    transports: Arc<dyn TransportFactory>,
    pace: MovedTuning,
    attempt: Uuid,
    token: CancellationToken,
) {
    let mut pause = pace.commit_base;
    loop {
        let told = match attempts.releases_pending().await {
            Ok(rows) => match rows.iter().find(|row| row.id == attempt) {
                Some(row) => tell(&attempts, transports.as_ref(), row).await,
                None => return,
            },
            Err(error) => Err(error.to_string()),
        };
        match told {
            Ok(()) => return,
            Err(reason) => {
                tracing::info!(%reason, "move: the new server has not confirmed the release yet");
            }
        }
        if wait(&token, pause).await {
            return;
        }
        pause = (pause * 2).min(pace.commit_base * 4).min(pace.commit_max);
    }
}

/// Goes on with every release that a start of this Wrapt finds unconfirmed, in the normal mode
/// and after it moved.
pub async fn recover_releases(
    attempts: Attempts,
    transports: Arc<dyn TransportFactory>,
    pace: MovedTuning,
    token: CancellationToken,
) {
    let rows = loop {
        match attempts.releases_pending().await {
            Ok(rows) => break rows,
            Err(error) => {
                tracing::warn!(%error, "move: the releases to go on with could not be read");
                if wait(&token, pace.commit_base).await {
                    return;
                }
            }
        }
    };
    for row in rows {
        tokio::spawn(release_loop(
            attempts.clone(),
            transports.clone(),
            pace,
            row.id,
            token.clone(),
        ));
    }
}
