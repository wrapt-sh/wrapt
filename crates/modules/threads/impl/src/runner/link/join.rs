//! The joiner (OV4d2 D5): Wrapt dials a server that waits for it with a one-time token and runs
//! the token form of the pairing handshake (`pair.v2-token`), then records the pairing.
//!
//! Only the holder of the dialer's lock joins: [`reconcile`] is called from `dial::hold`, and
//! the join tasks are aborted where the dial groups are.
//!
//! * **Candidates** ([`join::candidates`]): *fresh* tokens (sealed, address set, unused,
//!   unexpired) and *re-join* tokens (used by a join, the pairing still `pending`, `wrapt_dials`,
//!   its link not connected, token unexpired, sealed value present): a machine that forgot a
//!   pairing Wrapt recorded goes back to waiting with the same token and is joined again with the
//!   recorded pairing id (D2's recovery). A re-join waits one backoff period first, so a link that
//!   is about to connect is not disturbed.
//! * **One task per token**, backoff 5 s doubling to 60 s with jitter, stopped when the row
//!   leaves the set. A sealed value that does not open is logged once and left alone.
//! * **State** (`join_state`): written on transitions only, at most once per 10 s per token for
//!   repeated failures (the hub's clock); `joined` is never held back. Only a fresh join writes
//!   it: a re-join that fails leaves `joined`, the link's own state tells the rest.
//!
//! The token is never logged or audited.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use uuid::Uuid;
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_runner_link::Backoff;
use wrapt_runner_pairing::client::{PairError, pair_with_token};
use wrapt_runner_pairing::{
    HandshakeError, LinkDirection, LinkInfo, PairingToken, VerifiedMachine,
};
use wrapt_threads_api::{RunnerPairingMethod, ThreadsError};

use super::Hub;
use crate::SCHEMA;
use crate::runner::join::{self, Candidate};
use crate::runner::pairing::{
    NewLink, NewPairing, TokenState, audit_refused, check_claim_metadata, create_account, judge,
    name_conflict, record_pending, revoke_account, token_by_id,
};
use crate::sandbox::system;
use crate::service::{Failure, Service};

/// The least time between two writes of one token's join state while attempts keep failing.
const WRITE_EVERY_MS: u64 = 10_000;
/// The default backoff: 5 s doubling to 60 s.
const BACKOFF: (u64, u64) = (5_000, 60_000);

struct Shared {
    candidate: Mutex<Candidate>,
    kick: Notify,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Task {
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

/// The join tasks of one dialer lock holder.
#[derive(Default)]
pub(super) struct Joins {
    tasks: HashMap<Uuid, Task>,
    /// Tokens whose sealed value does not open: not tried again while they stay candidates.
    unopenable: HashSet<Uuid>,
}

impl Joins {
    /// Stops every task (the lock is lost or the hub stops).
    pub(super) fn abort_all(&mut self, hub: &Hub) {
        for (_, task) in self.tasks.drain() {
            task.task.abort();
        }
        self.unopenable.clear();
        hub.joins.store(0, Ordering::SeqCst);
    }
}

/// Sweeps the sealed tokens that are no longer needed, reads the candidates and keeps one task
/// per token. `kick` (a wake) makes the tasks of fresh tokens try again at once.
pub(super) async fn reconcile(hub: &Arc<Hub>, joins: &mut Joins, kick: bool) {
    if let Err(error) = join::sweep(&hub.deps).await {
        tracing::warn!(?error, "sweeping the sealed join tokens failed");
    }
    let found = match join::candidates(&hub.deps).await {
        Ok(found) => found,
        Err(error) => {
            tracing::warn!(?error, "reading the join tokens failed");
            return;
        }
    };
    // A pairing that has a live link needs no re-join.
    let wanted: Vec<Candidate> = found
        .into_iter()
        .filter(|c| !(c.rejoin && c.row.pairing_id.is_some_and(|id| hub.has_live_link(id))))
        .collect();
    let ids: HashSet<Uuid> = wanted.iter().map(|c| c.row.id).collect();
    joins.tasks.retain(|id, task| {
        let keep = ids.contains(id);
        if !keep {
            task.task.abort();
        }
        keep
    });
    joins.unopenable.retain(|id| ids.contains(id));
    for candidate in wanted {
        let id = candidate.row.id;
        if let Some(task) = joins.tasks.get(&id) {
            let changed = {
                let mut current = lock(&task.shared.candidate);
                let changed = current.row.address != candidate.row.address;
                let rejoin = candidate.rejoin;
                *current = candidate;
                changed || (kick && !rejoin)
            };
            if changed {
                task.shared.kick.notify_one();
            }
            continue;
        }
        if joins.unopenable.contains(&id) {
            continue;
        }
        let Some(token) = join::open_join_token(&hub.deps, &candidate.row) else {
            joins.unopenable.insert(id);
            continue;
        };
        let shared = Arc::new(Shared {
            candidate: Mutex::new(candidate),
            kick: Notify::new(),
        });
        let task = tokio::spawn(join_task(hub.clone(), shared.clone(), token));
        joins.tasks.insert(id, Task { shared, task });
    }
    hub.joins.store(joins.tasks.len(), Ordering::SeqCst);
}

/// What one attempt came to.
enum Outcome {
    /// A transition of the join state to record (fresh joins only).
    State(&'static str, Option<String>),
    /// Joined (a pairing was recorded, or a re-join succeeded): nothing more to say.
    Joined,
    /// A transient failure with nothing to record.
    Retry,
}

/// The state writes of one task: transitions only, throttled per token.
struct Writes {
    written: Option<(&'static str, Option<String>)>,
    last_ms: Option<u64>,
    held: Option<(&'static str, Option<String>)>,
}

impl Writes {
    async fn note(&mut self, hub: &Hub, id: Uuid, state: &'static str, detail: Option<String>) {
        let now = hub.clock.now_ms();
        if self.written.as_ref() == Some(&(state, detail.clone())) {
            self.held = None;
            return;
        }
        let due = state == "joined"
            || self
                .last_ms
                .is_none_or(|at| now.saturating_sub(at) >= WRITE_EVERY_MS);
        if due {
            self.held = None;
            self.write(hub, id, state, detail, now).await;
        } else {
            self.held = Some((state, detail));
        }
    }

    /// Writes a held-back transition that is due.
    async fn flush(&mut self, hub: &Hub, id: Uuid) {
        let now = hub.clock.now_ms();
        let due = self
            .last_ms
            .is_none_or(|at| now.saturating_sub(at) >= WRITE_EVERY_MS);
        if due && let Some((state, detail)) = self.held.take() {
            self.write(hub, id, state, detail, now).await;
        }
    }

    async fn write(
        &mut self,
        hub: &Hub,
        id: Uuid,
        state: &'static str,
        detail: Option<String>,
        now: u64,
    ) {
        self.last_ms = Some(now);
        self.written = Some((state, detail.clone()));
        if let Err(error) = join::write_join_state(&hub.deps, id, state, detail.as_deref()).await {
            tracing::warn!(?error, "writing a join state failed");
        }
    }
}

async fn join_task(hub: Arc<Hub>, shared: Arc<Shared>, token: PairingToken) {
    let (base, cap) = hub.timing.backoff_millis.unwrap_or(BACKOFF);
    let mut backoff = Backoff::with_millis(base, cap, u64::MAX);
    let id = lock(&shared.candidate).row.id;
    let mut writes = Writes {
        written: None,
        last_ms: None,
        held: None,
    };
    // A re-join first lets the link that is about to connect do so.
    let mut waited = !lock(&shared.candidate).rejoin;
    loop {
        if !waited {
            waited = true;
            let delay = backoff.next_delay(&mut rand::thread_rng());
            wait(&shared, delay).await;
            continue;
        }
        writes.flush(&hub, id).await;
        let mut candidate = lock(&shared.candidate).clone();
        // The row may have changed since the reconcile (this task's own join, say): a used token
        // is only ever joined again under its recorded pairing id.
        match join::row_alone(&hub.deps, id).await {
            Ok(Some(row)) => {
                // A new address resets the persisted state behind this task's back: what the
                // row says wins over the last write remembered here.
                if writes.written.as_ref().is_some_and(|(state, detail)| {
                    row.state.as_deref() != Some(*state) || row.detail != *detail
                }) {
                    writes.written = None;
                }
                candidate.rejoin = row.used_at.is_some();
                candidate.row = row;
            }
            Ok(None) => {
                wait(&shared, std::time::Duration::from_millis(base)).await;
                continue;
            }
            Err(error) => {
                tracing::warn!(?error, "reading a join token failed");
                wait(&shared, std::time::Duration::from_millis(base)).await;
                continue;
            }
        }
        let skip = candidate
            .row
            .pairing_id
            .is_some_and(|p| candidate.rejoin && hub.has_live_link(p));
        if !skip {
            match attempt(&hub, &candidate, &token).await {
                Outcome::State(state, detail) => {
                    if !candidate.rejoin {
                        writes.note(&hub, id, state, detail).await;
                    }
                }
                Outcome::Joined => {
                    if !candidate.rejoin {
                        writes.note(&hub, id, "joined", None).await;
                    }
                    // The machine now serves the link: wait before looking at it again.
                    waited = false;
                    backoff.reset();
                    continue;
                }
                Outcome::Retry => {}
            }
        }
        let delay = backoff.next_delay(&mut rand::thread_rng());
        wait(&shared, delay).await;
    }
}

async fn wait(shared: &Shared, delay: std::time::Duration) {
    tokio::select! {
        () = sleep(delay) => {}
        () = shared.kick.notified() => {}
    }
}

fn refused(detail: &str) -> Outcome {
    Outcome::State("refused", Some(detail.to_owned()))
}

/// One dial of the waiting server.
async fn attempt(hub: &Arc<Hub>, candidate: &Candidate, token: &PairingToken) -> Outcome {
    let Some(address) = candidate.row.address.clone() else {
        return Outcome::Retry;
    };
    let http = match hub.deps.pairing.http() {
        Ok(http) => http,
        Err(error) => {
            tracing::warn!(?error, "no HTTP client for the join");
            return Outcome::Retry;
        }
    };
    let pairing_id = match (candidate.rejoin, candidate.row.pairing_id) {
        (true, Some(id)) => id,
        // Used, but by no join that recorded a pairing: nothing to join again.
        (true, None) => return Outcome::Retry,
        (false, _) => Uuid::now_v7(),
    };
    let link = LinkInfo {
        direction: LinkDirection::WraptDials,
        wrapt_key: hub.key.public_line().to_owned(),
    };
    let verified =
        match pair_with_token(&http, &address, token, &pairing_id.to_string(), link).await {
            Ok(verified) => verified,
            Err(error) => return failed(&error),
        };
    if candidate.rejoin {
        return rejoin(hub, candidate, &verified, &address).await;
    }
    record(hub, candidate, &verified, pairing_id, &address).await
}

/// A failed dial by what failed. Nothing here carries the token.
fn failed(error: &PairError) -> Outcome {
    match error {
        PairError::Unreachable(text) => {
            let text = text.to_ascii_lowercase();
            let detail = if text.contains("timed out") || text.contains("timeout") {
                "timeout"
            } else {
                "connect"
            };
            Outcome::State("unreachable", Some(detail.to_owned()))
        }
        PairError::RateLimited => Outcome::State("unreachable", Some("busy".to_owned())),
        PairError::CodeInvalid | PairError::CodeExpired => refused("token_invalid"),
        PairError::WraptKeyMismatch => refused("wrapt_key_mismatch"),
        PairError::ProtocolMismatch => refused("protocol_mismatch"),
        PairError::Protocol(_) => refused("unexpected_answer"),
        PairError::Handshake(HandshakeError::MacInvalid) => refused("machine_mac_invalid"),
        PairError::Handshake(HandshakeError::SignatureInvalid) => {
            refused("machine_signature_invalid")
        }
        PairError::Handshake(_) => refused("handshake_invalid"),
    }
}

/// A machine that went back to waiting is joined again under the pairing id Wrapt recorded: its
/// key must be the one recorded; nothing is recorded.
async fn rejoin(
    hub: &Arc<Hub>,
    candidate: &Candidate,
    verified: &VerifiedMachine,
    address: &str,
) -> Outcome {
    if candidate.row.key_fingerprint.as_deref() != Some(verified.fingerprint.as_str()) {
        let cx = system(&hub.deps);
        audit_refused(
            &hub.deps,
            &cx,
            "token",
            "rejoin_key_changed",
            candidate.row.profile.as_deref(),
            Some(address),
        )
        .await;
        return Outcome::Retry;
    }
    // The machine serves the link again: the dialer should not wait for its backoff.
    hub.wake();
    Outcome::Joined
}

/// A fresh join: the account, then the pairing and the token's use in one transaction, in the
/// order a claim takes its locks.
async fn record(
    hub: &Arc<Hub>,
    candidate: &Candidate,
    verified: &VerifiedMachine,
    pairing_id: Uuid,
    address: &str,
) -> Outcome {
    let deps = &hub.deps;
    let cx = system(deps);
    let row = &candidate.row;
    if let Err(error) = check_claim_metadata(&verified.metadata) {
        let reason = error.reason().unwrap_or("metadata_invalid");
        audit_refused(
            deps,
            &cx,
            "token",
            reason,
            row.profile.as_deref(),
            Some(address),
        )
        .await;
        return refused(reason);
    }
    let (account_id, account_name) = match create_account(deps, pairing_id).await {
        Ok(account) => account,
        Err(error) => {
            tracing::warn!(?error, "creating the account of a join failed");
            return Outcome::Retry;
        }
    };
    let new = NewPairing {
        id: pairing_id,
        method: RunnerPairingMethod::Token,
        name: row.profile.clone().filter(|_| !row.adopt),
        adopt: row.profile.clone().filter(|_| row.adopt),
        public_key: verified.public_key_line.clone(),
        fingerprint: verified.fingerprint.clone(),
        metadata: verified.metadata.clone(),
        address: Some(address.to_owned()),
        by: row.created_by,
        account_id,
        account_name,
        server_token: Some(row.id),
        link: Some(NewLink {
            direction: LinkDirection::WraptDials,
            address: Some(address.to_owned()),
            wrapt_key_fingerprint: hub.key.fingerprint().to_owned(),
            versions: verified.metadata.link.clone(),
        }),
    };
    let service = Service::new(deps.clone());
    let token_id = row.id;
    let fingerprint = verified.fingerprint.clone();
    let outcome = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (service, cx, new, fingerprint) = (
            service.clone(),
            cx.clone(),
            new.clone(),
            fingerprint.clone(),
        );
        Box::pin(async move {
            // The server this token belongs to is locked before the token row, in the order a
            // destroy takes them (OV4d).
            crate::runner::cloud::members::enter(
                tx,
                &fingerprint,
                &new.metadata.backend_identity,
                Some(token_id),
            )
            .await?;
            let current = token_by_id(tx, token_id, true).await?;
            match judge(current, &fingerprint, cx.now()) {
                TokenState::Refused => Ok::<_, Failure>(Recorded::Refused),
                TokenState::Repeat(_) => Ok(Recorded::Repeat),
                TokenState::Fresh(_) => {
                    let recorded = record_pending(&service, tx, &cx, &new).await?;
                    sqlx::query(
                        "UPDATE threads.runner_pairing_token
                         SET used_at = $2, pairing_id = $3, key_fingerprint = $4,
                             join_state = 'joined', join_detail = NULL, join_changed_at = $2
                         WHERE id = $1",
                    )
                    .bind(token_id)
                    .bind(cx.now())
                    .bind(recorded.id)
                    .bind(&fingerprint)
                    .execute(&mut **tx)
                    .await?;
                    Ok(Recorded::Done)
                }
            }
        })
    })
    .await;
    match outcome {
        Ok(Recorded::Done) => {
            // The dialer dials the new pairing at once.
            hub.wake();
            Outcome::Joined
        }
        Ok(Recorded::Repeat) => {
            // Another join of this token won: ours made an account nobody needs.
            revoke_account(deps, account_id).await;
            Outcome::Joined
        }
        Ok(Recorded::Refused) => {
            revoke_account(deps, account_id).await;
            Outcome::Retry
        }
        Err(error) => {
            revoke_account(deps, account_id).await;
            match name_conflict(error) {
                ThreadsError::Unavailable => Outcome::Retry,
                error => {
                    let reason = error.reason().unwrap_or("join_failed");
                    audit_refused(
                        deps,
                        &cx,
                        "token",
                        reason,
                        row.profile.as_deref(),
                        Some(address),
                    )
                    .await;
                    refused(reason)
                }
            }
        }
    }
}

enum Recorded {
    Done,
    Repeat,
    Refused,
}
