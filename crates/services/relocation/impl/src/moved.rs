//! What a source does after the switch and what it asks of the new server (plan D10, D11, D12):
//! the commit, retried until the new server confirms; the abort `move reopen` needs; and the
//! fallback deletion, bounded at 30 days whatever happens to the confirmation.
//!
//! Everything here reaches the database through [`Attempts`] and the target through the
//! protocol client; what only the app can delete (the stores, the plugin files, the database
//! outside `relocation`) is behind [`RetentionEnv`].

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_relocation_api::protocol::{CommitRequestV1, StateResponseV1};
use wrapt_relocation_api::{ReceiveState, Via};

use crate::client::{ClientError, Retry, TransportFactory};
use crate::crypto::hex_encode;
use crate::source::{Attempts, FALLBACK_DAYS, MovedMarker, plus_days, plus_hours, write_any};
use crate::wire::receive_path;

/// The pace of the moved server's background work.
#[derive(Debug, Clone, Copy)]
pub struct MovedTuning {
    /// The first wait between commit attempts (30 s).
    pub commit_base: Duration,
    /// The longest wait between commit attempts (10 minutes).
    pub commit_max: Duration,
    /// How often the fallback deletion looks at the clock (hourly).
    pub retention_tick: Duration,
}

impl Default for MovedTuning {
    fn default() -> Self {
        Self {
            commit_base: Duration::from_secs(30),
            commit_max: Duration::from_secs(600),
            retention_tick: Duration::from_secs(3600),
        }
    }
}

/// What one commit attempt came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitOutcome {
    /// The new server confirmed (`committed`); the confirmation is recorded.
    Acked,
    /// The new server answered that this move is over there (`discarded`, `aborted`): there is
    /// nothing to retry.
    Stopped(String),
    /// No confirmation yet: try again later.
    Retry(String),
}

pub(crate) fn one_try() -> Retry {
    Retry {
        attempts: 1,
        backoff: Duration::ZERO,
    }
}

/// Sends the commit of `attempt` once (MAC'd, sequenced; a pending commit is sent again
/// identically) and records a confirmation.
pub async fn send_commit(
    attempts: &Attempts,
    transports: &dyn TransportFactory,
    attempt: Uuid,
) -> CommitOutcome {
    let result = async {
        let row = attempts
            .get(attempt)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("no such attempt")?;
        let (Some(address), Some(receive), Some(bundle), Some(mac)) = (
            row.target_address.clone(),
            row.target_receive_id,
            row.bundle_id.clone(),
            row.ready_mac.clone(),
        ) else {
            return Err("the move has nothing to commit".to_owned());
        };
        let transport = transports
            .transport_via(&address, row.via_or_https())
            .map_err(|e| e.to_string())?;
        let (client, store) = attempts
            .client(attempt, transport, one_try())
            .await
            .map_err(|e| e.to_string())?;
        let body = serde_json::to_vec(&CommitRequestV1 {
            bundle_id: bundle,
            ready_mac: hex_encode(&mac),
        })
        .map_err(|e| e.to_string())?;
        let path = receive_path(&receive.to_string(), ":commit");
        match write_any(&client, &store, "POST", &path, Bytes::from(body)).await {
            Ok(reply) if reply.is_ok() => match reply.json::<StateResponseV1>().map(|s| s.state) {
                Ok(ReceiveState::Committed) => Ok(CommitOutcome::Acked),
                _ => Ok(CommitOutcome::Retry("unexpected_answer".to_owned())),
            },
            Ok(reply) => match reply.error_code().as_deref() {
                Some("committed") => Ok(CommitOutcome::Acked),
                Some(code @ ("discarded" | "aborted")) => {
                    Ok(CommitOutcome::Stopped(code.to_owned()))
                }
                Some(code) => Ok(CommitOutcome::Retry(code.to_owned())),
                None => Ok(CommitOutcome::Retry("refused".to_owned())),
            },
            Err(ClientError::Transport(_)) => Ok(CommitOutcome::Retry("unreachable".to_owned())),
            Err(other) => Ok(CommitOutcome::Retry(other.to_string())),
        }
    }
    .await;
    match result {
        Ok(CommitOutcome::Acked) => {
            if let Err(error) = attempts.commit_acknowledged(attempt).await {
                tracing::warn!(%error, "move: the new server's confirmation was not recorded");
                return CommitOutcome::Retry("not_recorded".to_owned());
            }
            // The way back: tell the computer the acknowledgement is recorded, so it stops
            // dialing. A lost answer is sent again by the commit loop.
            let _ = settle(attempts, transports, attempt).await;
            CommitOutcome::Acked
        }
        Ok(other) => other,
        Err(reason) => CommitOutcome::Retry(reason),
    }
}

/// What one settlement attempt came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettleOutcome {
    /// Nothing to settle: not the way back, or already settled.
    NotNeeded,
    /// The computer recorded it.
    Settled,
    /// No answer yet: try again later.
    Retry(String),
}

/// Tells the computer of the way back (`via = reverse`) that the commit's acknowledgement is
/// recorded: `POST receives/{id}:settled` (MAC'd, sequenced like every write; plan D8, review
/// M4). Harmless and skipped for every other move.
pub async fn settle(
    attempts: &Attempts,
    transports: &dyn TransportFactory,
    attempt: Uuid,
) -> SettleOutcome {
    let result = async {
        let row = attempts
            .get(attempt)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("no such attempt")?;
        if row.via_or_https() != Via::Reverse
            || attempts
                .is_settled(attempt)
                .await
                .map_err(|e| e.to_string())?
        {
            return Ok(SettleOutcome::NotNeeded);
        }
        let (Some(address), Some(receive)) = (row.target_address.clone(), row.target_receive_id)
        else {
            return Ok(SettleOutcome::NotNeeded);
        };
        let transport = transports
            .transport_via(&address, Via::Reverse)
            .map_err(|e| e.to_string())?;
        let (client, store) = attempts
            .client(attempt, transport, one_try())
            .await
            .map_err(|e| e.to_string())?;
        let path = receive_path(&receive.to_string(), ":settled");
        match write_any(&client, &store, "POST", &path, Bytes::new()).await {
            Ok(reply) if reply.is_ok() => Ok(SettleOutcome::Settled),
            Ok(reply) => Ok(SettleOutcome::Retry(
                reply.error_code().unwrap_or_else(|| "refused".to_owned()),
            )),
            Err(ClientError::Transport(_)) => Ok(SettleOutcome::Retry("unreachable".to_owned())),
            Err(other) => Ok(SettleOutcome::Retry(other.to_string())),
        }
    }
    .await;
    match result {
        Ok(SettleOutcome::Settled) => match attempts.mark_settled(attempt).await {
            Ok(()) => SettleOutcome::Settled,
            Err(error) => {
                tracing::warn!(%error, "move: the settlement was not recorded");
                SettleOutcome::Retry("not_recorded".to_owned())
            }
        },
        Ok(other) => other,
        Err(reason) => SettleOutcome::Retry(reason),
    }
}

/// The commit retry loop (plan D10): immediately, then after 30 s, doubling to 10 minutes, until
/// the new server confirms, answers that the move is over there, or the session keys are deleted
/// with the fallback (day 30 at the latest).
pub async fn commit_loop(
    attempts: Attempts,
    transports: Arc<dyn TransportFactory>,
    tuning: MovedTuning,
    token: CancellationToken,
) {
    let mut delay = tuning.commit_base;
    loop {
        let marker = match attempts.marker().await {
            Ok(Some(marker)) => marker,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(%error, "move: the commit loop could not read the marker");
                if wait(&token, delay).await {
                    return;
                }
                continue;
            }
        };
        if marker.fallback_deleted_at.is_some() {
            return;
        }
        if marker.commit_acked_at.is_some() {
            // Acknowledged: only the way back has more to do, until the computer has recorded
            // it (a restart between the acknowledgement and the settlement lands here).
            match settle(&attempts, transports.as_ref(), marker.attempt).await {
                SettleOutcome::NotNeeded | SettleOutcome::Settled => return,
                SettleOutcome::Retry(reason) => {
                    tracing::info!(%reason, "move: the computer has not recorded the commit yet");
                }
            }
            if wait(&token, delay).await {
                return;
            }
            delay = (delay * 2).min(tuning.commit_max);
            continue;
        }
        if attempts.session_keys(marker.attempt).await.is_err() {
            // The session is gone (deleted with the fallback): no commit can be sent.
            return;
        }
        match send_commit(&attempts, transports.as_ref(), marker.attempt).await {
            // Acknowledged: the next pass takes the settlement branch above, so a settlement
            // that failed is sent again with the same pace, not forgotten.
            CommitOutcome::Acked => continue,
            CommitOutcome::Stopped(code) => {
                let _ = attempts
                    .log(
                        marker.attempt,
                        "switch",
                        "commit_stopped",
                        serde_json::json!({"answer": code}),
                    )
                    .await;
                tracing::warn!(answer = %code, "move: the new server says this move is over there");
                return;
            }
            CommitOutcome::Retry(reason) => {
                tracing::info!(%reason, "move: the new server has not confirmed yet");
            }
        }
        if wait(&token, delay).await {
            return;
        }
        delay = (delay * 2).min(tuning.commit_max);
    }
}

/// Waits `delay` or until `token` is cancelled; returns whether it was cancelled.
pub(crate) async fn wait(token: &CancellationToken, delay: Duration) -> bool {
    tokio::select! {
        () = token.cancelled() => true,
        () = tokio::time::sleep(delay) => false,
    }
}

/// What the new server said to an abort.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbortOutcome {
    /// It never served and now never will (`aborted`, or already `aborted` or `discarded`).
    Aborted,
    /// It committed: it serves, or served.
    Committed,
    /// No answer.
    Unreachable,
    /// Another refusal.
    Refused(String),
}

/// Asks the new server to abort the move (MAC'd, sequenced): what `move reopen` needs before it
/// may take the data back (plan D11).
pub async fn send_abort(
    attempts: &Attempts,
    transports: &dyn TransportFactory,
    attempt: Uuid,
) -> AbortOutcome {
    let result = async {
        let row = attempts
            .get(attempt)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("no such attempt")?;
        let via = row.via_or_https();
        let (Some(address), Some(receive)) = (row.target_address, row.target_receive_id) else {
            return Err("the move has no target".to_owned());
        };
        let transport = transports
            .transport_via(&address, via)
            .map_err(|e| e.to_string())?;
        let (client, store) = attempts
            .client(attempt, transport, one_try())
            .await
            .map_err(|e| e.to_string())?;
        let path = receive_path(&receive.to_string(), ":abort");
        Ok(write_any(&client, &store, "POST", &path, Bytes::new()).await)
    }
    .await;
    match result {
        Ok(Ok(reply)) if reply.is_ok() => match reply.json::<StateResponseV1>().map(|s| s.state) {
            Ok(ReceiveState::Aborted) => AbortOutcome::Aborted,
            _ => AbortOutcome::Refused("unexpected_answer".to_owned()),
        },
        Ok(Ok(reply)) => match reply.error_code().as_deref() {
            Some("committed") => AbortOutcome::Committed,
            Some("aborted" | "discarded") => AbortOutcome::Aborted,
            Some(code) => AbortOutcome::Refused(code.to_owned()),
            None => AbortOutcome::Refused("refused".to_owned()),
        },
        Ok(Err(ClientError::Transport(_))) => AbortOutcome::Unreachable,
        Ok(Err(other)) => AbortOutcome::Refused(other.to_string()),
        Err(reason) => AbortOutcome::Refused(reason),
    }
}

// ---- the fallback deletion (plan D12) ----

/// What only the app can delete. Each method is idempotent: a crash midway resumes at the next
/// tick by running them all again.
#[async_trait]
pub trait RetentionEnv: Send + Sync {
    /// Everything under `<prefix>-move/bundles/`.
    ///
    /// # Errors
    /// A message without personal data.
    async fn delete_bundle_parts(&self) -> Result<(), String>;
    /// Every object of every storage namespace of the inventory.
    ///
    /// # Errors
    /// A message without personal data.
    async fn delete_objects(&self) -> Result<(), String>;
    /// The plugin store's files; `recorded` is the directory the cutover recorded.
    ///
    /// # Errors
    /// A message without personal data.
    async fn delete_plugin_files(&self, recorded: Option<&str>) -> Result<(), String>;
    /// Every schema except `relocation`.
    ///
    /// # Errors
    /// A message without personal data.
    async fn empty_database(&self) -> Result<(), String>;
    /// Whether a confirmed runner has not yet acknowledged that Wrapt moved (OV4g, plan D5): a
    /// copy that is not kept waits for it. `false` for a server with nothing to hand off. A
    /// failure to count is `true`: the 24 hour bound ends the wait.
    async fn runner_handoffs_pending(&self) -> bool {
        false
    }
    /// Called once before the first deletion step: whatever still uses the copy's database (the
    /// moved server's runner notifier and its upgrade route) stops here, so nothing writes to or
    /// creates keys in a database that is about to be emptied.
    async fn before_delete(&self) {}
    /// An audit row (ids and codes only); a failure is logged by the implementation.
    async fn audit(&self, action: &str, details: serde_json::Value);
}

/// How long after the new server's confirmation a copy that is not kept still waits for runners
/// that have not acknowledged the move (plan D5).
pub const HANDOFF_WAIT_HOURS: i64 = 24;

/// Whether the copy is due for deletion now (plan D12): at `fallback_delete_at`; when the admin
/// chose not to keep a copy, as soon as the new server confirmed and no runner hand-off is
/// pending (`handoffs_pending`), or 24 hours after the confirmation whatever the runners did; at
/// day 30 after the cutover at the latest in every case.
#[must_use]
pub fn deletion_due(
    marker: &MovedMarker,
    now: wrapt_core::time::Timestamp,
    handoffs_pending: bool,
) -> bool {
    if marker.fallback_deleted_at.is_some() {
        return false;
    }
    let bound = plus_days(marker.cutover_at, FALLBACK_DAYS);
    if now >= bound {
        return true;
    }
    if marker.keep_fallback {
        return marker.fallback_delete_at.is_some_and(|at| now >= at);
    }
    marker
        .commit_acked_at
        .is_some_and(|acked| !handoffs_pending || now >= plus_hours(acked, HANDOFF_WAIT_HOURS))
}

/// Whether [`deletion_due`] needs to know about runner hand-offs now: only a copy that is not
/// kept, whose confirmation arrived and whose bound has not passed, depends on them.
#[must_use]
pub fn deletion_asks_runners(marker: &MovedMarker, now: wrapt_core::time::Timestamp) -> bool {
    marker.fallback_deleted_at.is_none()
        && !marker.keep_fallback
        && marker.commit_acked_at.is_some_and(|acked| {
            now < plus_hours(acked, HANDOFF_WAIT_HOURS)
                && now < plus_days(marker.cutover_at, FALLBACK_DAYS)
        })
}

/// Deletes the copy this computer keeps: the bundle's parts, the data key, every object, the
/// plugin files, the database outside `relocation`, then the session keys (no commit can be sent
/// afterwards), and sets the marker's `fallback_deleted_at`.
///
/// # Errors
/// A message without personal data; the next run resumes.
pub async fn delete_fallback(
    attempts: &Attempts,
    env: &dyn RetentionEnv,
    attempt: Uuid,
) -> Result<(), String> {
    let step = |what: &'static str| move |e: String| format!("{what}: {e}");
    env.before_delete().await;
    env.delete_bundle_parts()
        .await
        .map_err(step("the bundle"))?;
    attempts
        .delete_data_key(attempt)
        .await
        .map_err(|e| e.to_string())?;
    env.delete_objects().await.map_err(step("the files"))?;
    let plugins = attempts
        .recorded_plugins_dir(attempt)
        .await
        .map_err(|e| e.to_string())?;
    env.delete_plugin_files(plugins.as_deref())
        .await
        .map_err(step("the plugin files"))?;
    env.empty_database().await.map_err(step("the database"))?;
    attempts
        .delete_session_keys(attempt)
        .await
        .map_err(|e| e.to_string())?;
    attempts
        .fallback_deleted(attempt)
        .await
        .map_err(|e| e.to_string())?;
    env.audit(
        "move.fallback_deleted",
        serde_json::json!({"attempt_id": attempt.to_string()}),
    )
    .await;
    Ok(())
}

/// One look at the clock: deletes the copy when it is due. Returns whether it deleted.
///
/// # Errors
/// A message without personal data; the next tick resumes.
pub async fn retention_tick(attempts: &Attempts, env: &dyn RetentionEnv) -> Result<bool, String> {
    let Some(marker) = attempts.marker().await.map_err(|e| e.to_string())? else {
        return Ok(false);
    };
    let now = attempts.clock().now();
    let pending = deletion_asks_runners(&marker, now) && env.runner_handoffs_pending().await;
    if !deletion_due(&marker, now, pending) {
        return Ok(false);
    }
    delete_fallback(attempts, env, marker.attempt).await?;
    Ok(true)
}

/// The retention timer: at start and then every `tuning.retention_tick`.
pub async fn retention_loop(
    attempts: Attempts,
    env: Arc<dyn RetentionEnv>,
    tuning: MovedTuning,
    token: CancellationToken,
) {
    loop {
        match retention_tick(&attempts, env.as_ref()).await {
            Ok(true) => return,
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, "move: the fallback deletion will resume"),
        }
        if wait(&token, tuning.retention_tick).await {
            return;
        }
    }
}

/// Why `move delete-fallback` refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DeleteRefused {
    /// This computer did not move.
    #[error("this Wrapt did not move to another server")]
    NotMoved,
    /// The copy is already deleted.
    #[error("the copy was already deleted")]
    AlreadyDeleted,
    /// The new server has not confirmed the move.
    #[error(
        "the new server has not confirmed the move yet; the copy may be the only one. \
         Run it again with --without-confirmation to delete it anyway"
    )]
    NotConfirmed,
    /// Something failed.
    #[error("{0}")]
    Failed(String),
}

/// `wrapt-server move delete-fallback`: deletes the copy now. Refuses before the new server's
/// confirmation unless `without_confirmation`.
///
/// # Errors
/// [`DeleteRefused`].
pub async fn delete_fallback_now(
    attempts: &Attempts,
    env: &dyn RetentionEnv,
    without_confirmation: bool,
) -> Result<(), DeleteRefused> {
    let marker = attempts
        .marker()
        .await
        .map_err(|e| DeleteRefused::Failed(e.to_string()))?
        .ok_or(DeleteRefused::NotMoved)?;
    if marker.fallback_deleted_at.is_some() {
        return Err(DeleteRefused::AlreadyDeleted);
    }
    if marker.commit_acked_at.is_none() && !without_confirmation {
        return Err(DeleteRefused::NotConfirmed);
    }
    delete_fallback(attempts, env, marker.attempt)
        .await
        .map_err(DeleteRefused::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_core::time::Timestamp;

    const DAY: i64 = 86_400_000_000;
    const HOUR: i64 = 3_600_000_000;

    fn at(micros: i64) -> Timestamp {
        Timestamp::from_microsecond(micros).unwrap()
    }

    fn marker(keep: bool, acked_after_hours: Option<i64>) -> MovedMarker {
        let cut = 1_000 * DAY;
        MovedMarker {
            attempt: Uuid::nil(),
            moved_to: "https://new.example".to_owned(),
            cutover_at: at(cut),
            fallback_delete_at: keep.then(|| at(cut + 30 * DAY)),
            commit_acked_at: acked_after_hours.map(|h| at(cut + h * HOUR)),
            fallback_deleted_at: None,
            keep_fallback: keep,
        }
    }

    #[test]
    fn a_kept_copy_goes_after_30_days_whatever_the_runners_do() {
        let m = marker(true, Some(1));
        let cut = 1_000 * DAY;
        assert!(!deletion_due(&m, at(cut + 29 * DAY), true));
        assert!(!deletion_due(&m, at(cut + 29 * DAY), false));
        assert!(deletion_due(&m, at(cut + 30 * DAY), true));
    }

    #[test]
    fn without_a_copy_nothing_goes_before_the_confirmation() {
        let m = marker(false, None);
        let cut = 1_000 * DAY;
        assert!(!deletion_due(&m, at(cut + 10 * DAY), false));
        // Never later than 30 days after the cutover, confirmed or not.
        assert!(deletion_due(&m, at(cut + 30 * DAY), false));
    }

    #[test]
    fn without_a_copy_it_waits_for_runners_up_to_24_hours_after_the_confirmation() {
        let m = marker(false, Some(2));
        let cut = 1_000 * DAY;
        // Confirmed, no runner left to hand off: at once.
        assert!(deletion_due(&m, at(cut + 2 * HOUR), false));
        // A runner has not acknowledged: held.
        assert!(!deletion_due(&m, at(cut + 2 * HOUR), true));
        assert!(!deletion_due(&m, at(cut + 25 * HOUR), true));
        // 24 hours after the confirmation: due whatever the runner did.
        assert!(deletion_due(&m, at(cut + 26 * HOUR), true));
    }

    #[test]
    fn the_runners_are_only_asked_when_the_answer_can_matter() {
        let cut = 1_000 * DAY;
        assert!(!deletion_asks_runners(
            &marker(true, Some(1)),
            at(cut + HOUR)
        ));
        assert!(!deletion_asks_runners(&marker(false, None), at(cut + HOUR)));
        assert!(deletion_asks_runners(
            &marker(false, Some(1)),
            at(cut + 2 * HOUR)
        ));
        assert!(!deletion_asks_runners(
            &marker(false, Some(1)),
            at(cut + 26 * HOUR)
        ));
    }

    #[test]
    fn a_deleted_copy_is_never_due_again() {
        let mut m = marker(false, Some(1));
        m.fallback_deleted_at = Some(at(1_000 * DAY));
        assert!(!deletion_due(&m, at(2_000 * DAY), false));
    }
}
