//! The target's side of the move: the receive row, the seams the app (and Group D2) implement, and
//! the helpers a restore pipeline reports progress through (plan D1, D3, D6, D10, D11).
//!
//! The protocol server ([`crate::protocol`]) owns the sequencing and the answers; this module owns
//! what a receive *is* in the database and what leaves a receive: [`TargetHost`] (what only the
//! app can say about this server), [`PartStore`] (the staged parts in the `<prefix>-move` bucket),
//! [`RestorePipeline`] and [`DiscardHooks`] (Group D2's restore and emptying), and [`Reexec`] (the
//! restart into the next server mode, D8).

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use sqlx::Row;
use tokio_util::task::TaskTracker;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_relocation_api::protocol::TargetFactsV1;
use wrapt_relocation_api::{FailureReason, ReceiveState, Step};

use crate::crypto::{Key32, SessionKeys};
use crate::mode::MODE_CHANNEL;
use crate::state::{ReceiveEvent, receive_next};
use crate::{RelocationError, SCHEMA};

/// How long a committed receive still answers its commit retries: 35 days (plan D12: the source
/// retries for at most 30, ADR-0019 backups at most 35).
pub const COMMITTED_RETENTION_DAYS: i64 = 35;

/// Whether this server may take a move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Freshness {
    /// Setup pending, no admin, no local owner, no object in any namespace.
    Fresh,
    /// Something is in the way; the text names what, without personal data.
    NotFresh(String),
}

/// A live setup token as the target stores it: only its hash, which is the handshake key `K` and
/// what the claim's proof is checked against ([`crate::crypto::verify_claim_proof`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupTokenRef {
    /// The token row.
    pub id: Uuid,
    /// `SHA-256(code)` for a copied code, or a move key's hash
    /// ([`crate::crypto::move_key_hash`]) for a server a move created.
    pub hash: [u8; 32],
}

/// A one-time link the target issued.
#[derive(Clone)]
pub struct IssuedLink {
    /// The reset row's id (what revokes it).
    pub id: Uuid,
    /// The person.
    pub user_id: Uuid,
    /// The link, with the target's origin. Never logged.
    pub url: String,
    /// When it stops working.
    pub expires_at: Timestamp,
}

impl std::fmt::Debug for IssuedLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedLink")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .finish_non_exhaustive()
    }
}

/// What only the app can say about this server (identity, storage, the binary).
#[async_trait]
pub trait TargetHost: Send + Sync {
    /// `identity.public_origin`, without a trailing slash.
    fn origin(&self) -> String;
    /// This build's release.
    fn release(&self) -> String;
    /// `files.bucket_prefix`.
    fn bucket_prefix(&self) -> String;
    /// The highest migration version this binary embeds for `schema`; `None` for a schema it does
    /// not have.
    fn embedded_max(&self, schema: &str) -> Option<i64>;
    /// Whether the server is fresh (the relocation tables are checked by the protocol itself).
    ///
    /// # Errors
    /// A message without personal data.
    async fn fresh(&self) -> Result<Freshness, String>;
    /// The live (unused, unexpired) setup tokens.
    ///
    /// # Errors
    /// A message without personal data.
    async fn setup_tokens(&self) -> Result<Vec<SetupTokenRef>, String>;
    /// Claims the server with a setup token: atomically (under the setup lock) checks that the
    /// server is still fresh and the token still live, then burns the setup tokens. `Ok(false)`
    /// when the server is no longer fresh or the token is expired or used; nothing changed.
    ///
    /// # Errors
    /// A message without personal data.
    async fn consume_setup_token(&self, id: Uuid) -> Result<bool, String>;
    /// The target's configuration-level sign-in settings and file-configured providers.
    ///
    /// # Errors
    /// A message without personal data.
    async fn facts(&self) -> Result<TargetFactsV1, String>;
    /// The way runners work with this server (OV4g): `runner_dials` with the address they dial
    /// when its link hub can run, else `wrapt_dials`. `None` for a host that does not say: the
    /// hello answer then omits the field, as an earlier target does.
    async fn runner_links(&self) -> Option<wrapt_relocation_api::protocol::RunnerLinksV1> {
        None
    }
    /// The computer this server runs on. `None` for a host that runs no plugins or does not say.
    async fn computer(&self) -> Option<wrapt_relocation_api::protocol::ComputerV1> {
        None
    }
    /// Issues the one-time links of a move for `users` with this server's own origin (plan D6
    /// step 10): the admin reset-link kind, 24 hours.
    ///
    /// # Errors
    /// A message without personal data.
    async fn issue_move_links(&self, users: &[Uuid]) -> Result<Vec<IssuedLink>, String> {
        let _ = users;
        Err("this server cannot issue one-time links".to_owned())
    }
    /// Revokes links issued by [`TargetHost::issue_move_links`], by their ids.
    ///
    /// # Errors
    /// A message without personal data.
    async fn revoke_move_links(&self, ids: &[Uuid]) -> Result<(), String> {
        let _ = ids;
        Ok(())
    }
    /// Records an audit row (`move.claimed`, `move.committed`, `move.discarded`, ...): ids and
    /// reason codes only. Best effort: a failure is logged by the caller, never fatal.
    async fn audit(&self, action: &str, details: serde_json::Value);
}

/// The staged parts of a bundle, in the `<prefix>-move` bucket (encrypted at rest by the store).
#[async_trait]
pub trait PartStore: Send + Sync {
    /// Stores `bytes` under `key`.
    ///
    /// # Errors
    /// A message without personal data.
    async fn put(&self, key: &str, bytes: Bytes) -> Result<(), String>;
    /// The bytes under `key`, if any.
    ///
    /// # Errors
    /// A message without personal data.
    async fn get(&self, key: &str) -> Result<Option<Bytes>, String>;
    /// The keys under `prefix`.
    ///
    /// # Errors
    /// A message without personal data.
    async fn list(&self, prefix: &str) -> Result<Vec<String>, String>;
    /// Deletes every key under `prefix`; returns how many.
    ///
    /// # Errors
    /// A message without personal data.
    async fn delete_prefix(&self, prefix: &str) -> Result<u64, String>;
}

/// What the restore pipeline is given when `:finish` arrives.
#[derive(Debug, Clone)]
pub struct RestoreJob {
    /// The receive.
    pub receive_id: Uuid,
    /// The bundle.
    pub bundle_id: String,
    /// How many parts it has (all staged under [`crate::wire::part_key`]).
    pub part_count: u32,
    /// The session keys (`k_confirm` makes the ready MAC).
    pub session: SessionKeys,
    /// The data key, unwrapped.
    pub dk: Key32,
    /// The database, for the pipeline's progress records.
    pub db: Db,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// Work that goes on when the restore is stopped, such as files that are being written. Start
    /// it here: what empties the target waits for it, so nothing arrives afterwards.
    pub tasks: TaskTracker,
}

impl RestoreJob {
    /// [`advance`], refused when this run was superseded (the receive holds another bundle).
    ///
    /// # Errors
    /// As [`advance`], or [`RelocationError::Invalid`] for a superseded run.
    pub async fn advance(&self, event: ReceiveEvent) -> Result<ReceiveState, RelocationError> {
        advance_for(
            &self.db,
            &self.clock,
            self.receive_id,
            Some(&self.bundle_id),
            event,
        )
        .await
    }

    /// [`fail_with`], refused when this run was superseded.
    ///
    /// # Errors
    /// As [`fail_with`], or [`RelocationError::Invalid`] for a superseded run.
    pub async fn fail(
        &self,
        step: Step,
        reason: &FailureReason,
        detail: &str,
    ) -> Result<(), RelocationError> {
        fail_for(
            &self.db,
            &self.clock,
            self.receive_id,
            Some(&self.bundle_id),
            step,
            reason.as_str(),
            detail,
        )
        .await
    }

    /// [`mark_ready`], refused when this run was superseded.
    ///
    /// # Errors
    /// As [`mark_ready`], or [`RelocationError::Invalid`] for a superseded run.
    pub async fn mark_ready(
        &self,
        manifest_hash: &[u8; 32],
        ready_mac: &[u8; 32],
    ) -> Result<(), RelocationError> {
        mark_ready_for(
            &self.db,
            &self.clock,
            self.receive_id,
            Some(&self.bundle_id),
            manifest_hash,
            ready_mac,
        )
        .await
    }

    /// [`store_manifest`], refused when this run was superseded.
    ///
    /// # Errors
    /// As [`store_manifest`], or [`RelocationError::Invalid`] for a superseded run.
    pub async fn store_manifest(
        &self,
        manifest: &serde_json::Value,
    ) -> Result<(), RelocationError> {
        store_manifest_for(
            &self.db,
            &self.clock,
            self.receive_id,
            Some(&self.bundle_id),
            manifest,
        )
        .await
    }

    /// [`seal_imported_keys`], refused when this run was superseded.
    ///
    /// # Errors
    /// As [`seal_imported_keys`], or [`RelocationError::Invalid`] for a superseded run.
    pub async fn seal_imported_keys(
        &self,
        sealer: &crate::crypto::Sealer,
        purpose: &str,
        table: &str,
        keys: &[(&str, &str)],
    ) -> Result<(), RelocationError> {
        seal_imported_keys_for(
            &self.db,
            &self.clock,
            sealer,
            purpose,
            table,
            self.receive_id,
            Some(&self.bundle_id),
            keys,
        )
        .await
    }
}

/// Group D2's restore: decrypt, check the manifest, empty the database, restore, verify, and
/// report through [`advance`], [`fail`] and [`mark_ready`]. Called in a background task after
/// `:finish` committed (`restoring`). An interrupted run is found by startup (`failed{interrupted}`).
#[async_trait]
pub trait RestorePipeline: Send + Sync {
    /// Runs the restore of `job`.
    async fn run(&self, job: RestoreJob);
}

/// Group D2's emptying: delete every object of every namespace except the move bucket, empty the
/// database except `relocation`, clear the plugin store files the restore wrote. Idempotent. The
/// protocol itself deletes the staged parts and the imported keys and changes the state.
#[async_trait]
pub trait DiscardHooks: Send + Sync {
    /// Empties what the restore wrote.
    ///
    /// # Errors
    /// A message without personal data; the discard is then not recorded and can be sent again.
    async fn empty(&self, receive_id: Uuid) -> Result<(), String>;
}

/// Why the process wants to start again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReexecReason {
    /// A claim was accepted: start the fenced server.
    Claimed,
    /// A commit: start the normal server.
    Committed,
    /// A release or an abort: a fresh instance again.
    Released,
    /// The source switched: start the moved server.
    Moved,
    /// The source reopened.
    Reopened,
}

/// A request to replace the process with a fresh one of the same command (plan D8). The server
/// stops serving, drains and calls `exec`; tests observe the request instead.
pub trait Reexec: Send + Sync {
    /// Asks for the restart; returns at once.
    fn request(&self, why: ReexecReason);
}

/// A [`Reexec`] that ignores the request (a process that is not a server, or a test).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoReexec;

impl Reexec for NoReexec {
    fn request(&self, _why: ReexecReason) {}
}

/// A [`PartStore`] that keeps nothing: a server without a store.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPartStore;

#[async_trait]
impl PartStore for NoPartStore {
    async fn put(&self, _key: &str, _bytes: Bytes) -> Result<(), String> {
        Err("no object store is available".to_owned())
    }
    async fn get(&self, _key: &str) -> Result<Option<Bytes>, String> {
        Ok(None)
    }
    async fn list(&self, _prefix: &str) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    async fn delete_prefix(&self, _prefix: &str) -> Result<u64, String> {
        Ok(0)
    }
}

/// The stand-in restore: records that it was called (Group D2 replaces it).
#[derive(Debug, Clone, Default)]
pub struct RecordingRestore {
    calls: Arc<std::sync::Mutex<Vec<RestoreJob>>>,
}

impl RecordingRestore {
    /// The jobs it was given, in order.
    #[must_use]
    pub fn calls(&self) -> Vec<RestoreJob> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl RestorePipeline for RecordingRestore {
    async fn run(&self, job: RestoreJob) {
        tracing::info!(receive = %job.receive_id, "move: the restore pipeline is not installed (stub)");
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(job);
    }
}

/// The stand-in emptying: nothing to empty yet (Group D2 replaces it).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoEmpty;

#[async_trait]
impl DiscardHooks for NoEmpty {
    async fn empty(&self, _receive_id: Uuid) -> Result<(), String> {
        Ok(())
    }
}

/// One `relocation.receive` row.
#[derive(Debug, Clone)]
pub struct ReceiveRow {
    /// The receive.
    pub id: Uuid,
    /// Its state.
    pub state: ReceiveState,
    /// The source's public origin recorded at claim.
    pub source_origin: String,
    /// The source's release.
    pub source_release: String,
    /// The session keys, sealed.
    pub session_keys: crate::crypto::Sealed,
    /// The transcript hash of the hello.
    pub transcript_hash: Vec<u8>,
    /// The number of the last applied write.
    pub last_write_seq: u64,
    /// The request hash of that write.
    pub last_write_hash: Option<Vec<u8>>,
    /// Its status.
    pub last_write_status: Option<u16>,
    /// Its answer body.
    pub last_write_response: Option<Vec<u8>>,
    /// The bundle the source announced.
    pub bundle_id: Option<String>,
    /// How many parts it has.
    pub bundle_part_count: Option<u32>,
    /// How many parts are staged.
    pub parts_received: u32,
    /// The wrapped data key, sealed.
    pub wrapped_dk: Option<crate::crypto::Sealed>,
    /// The hash of the bundle's manifest.
    pub manifest_hash: Option<Vec<u8>>,
    /// The ready MAC.
    pub ready_mac: Option<Vec<u8>>,
    /// The step that failed.
    pub failed_step: Option<Step>,
    /// Why.
    pub failure_reason: Option<String>,
    /// Redacted detail.
    pub failure_detail: Option<String>,
    /// When it was claimed.
    pub claimed_at: Timestamp,
    /// When it committed.
    pub committed_at: Option<Timestamp>,
}

const SELECT: &str = "SELECT id, state, source_origin, source_release, session_keys_sealed, \
    session_keys_nonce, transcript_hash, last_write_seq, last_write_hash, last_write_status, \
    last_write_response, bundle_id, bundle_part_count, parts_received, wrapped_dk_sealed, \
    wrapped_dk_nonce, manifest_hash, ready_mac, failed_step, failure_reason, failure_detail, \
    claimed_at, committed_at FROM relocation.receive";

impl ReceiveRow {
    pub(crate) fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, RelocationError> {
        let state: String = row.try_get("state")?;
        let state = ReceiveState::parse(&state)
            .ok_or_else(|| RelocationError::Invalid("a receive has an unknown state".into()))?;
        let wrapped_sealed: Option<Vec<u8>> = row.try_get("wrapped_dk_sealed")?;
        let wrapped_nonce: Option<Vec<u8>> = row.try_get("wrapped_dk_nonce")?;
        let seq: i64 = row.try_get("last_write_seq")?;
        let status: Option<i32> = row.try_get("last_write_status")?;
        let part_count: Option<i32> = row.try_get("bundle_part_count")?;
        let parts: i32 = row.try_get("parts_received")?;
        let bundle: Option<Uuid> = row.try_get("bundle_id")?;
        let step: Option<String> = row.try_get("failed_step")?;
        Ok(Self {
            id: row.try_get("id")?,
            state,
            source_origin: row.try_get("source_origin")?,
            source_release: row.try_get("source_release")?,
            session_keys: crate::crypto::Sealed {
                ciphertext: row.try_get("session_keys_sealed")?,
                nonce: row.try_get("session_keys_nonce")?,
            },
            transcript_hash: row.try_get("transcript_hash")?,
            last_write_seq: u64::try_from(seq).unwrap_or(0),
            last_write_hash: row.try_get("last_write_hash")?,
            last_write_status: status.and_then(|s| u16::try_from(s).ok()),
            last_write_response: row.try_get("last_write_response")?,
            bundle_id: bundle.map(|b| b.to_string()),
            bundle_part_count: part_count.and_then(|c| u32::try_from(c).ok()),
            parts_received: u32::try_from(parts).unwrap_or(0),
            wrapped_dk: match (wrapped_sealed, wrapped_nonce) {
                (Some(ciphertext), Some(nonce)) => {
                    Some(crate::crypto::Sealed { nonce, ciphertext })
                }
                _ => None,
            },
            manifest_hash: row.try_get("manifest_hash")?,
            ready_mac: row.try_get("ready_mac")?,
            failed_step: step.as_deref().and_then(Step::parse),
            failure_reason: row.try_get("failure_reason")?,
            failure_detail: row.try_get("failure_detail")?,
            claimed_at: row.try_get("claimed_at")?,
            committed_at: row.try_get("committed_at")?,
        })
    }
}

fn system_cx(clock: &Arc<dyn Clock>) -> Ctx {
    Ctx::system("relocation.target", Arc::clone(clock))
}

/// The receive `id`, or `None`.
///
/// # Errors
/// A database failure.
pub async fn load_receive(
    db: &Db,
    clock: &Arc<dyn Clock>,
    id: Uuid,
) -> Result<Option<ReceiveRow>, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, &system_cx(clock)).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!("{SELECT} WHERE id = $1")))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    tx.rollback().await?;
    row.as_ref().map(ReceiveRow::from_row).transpose()
}

/// The receive that is not over (`claimed` to `failed`), if any.
///
/// # Errors
/// A database failure.
pub async fn open_receive(
    db: &Db,
    clock: &Arc<dyn Clock>,
) -> Result<Option<ReceiveRow>, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, &system_cx(clock)).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{SELECT} WHERE state NOT IN ('committed', 'released', 'aborted')"
    )))
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    row.as_ref().map(ReceiveRow::from_row).transpose()
}

/// The most recent receive of any state, if any (for the public status and `move accept`).
///
/// # Errors
/// A database failure.
pub async fn latest_receive(
    db: &Db,
    clock: &Arc<dyn Clock>,
) -> Result<Option<ReceiveRow>, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, &system_cx(clock)).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{SELECT} ORDER BY claimed_at DESC LIMIT 1"
    )))
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    row.as_ref().map(ReceiveRow::from_row).transpose()
}

pub(crate) async fn lock_receive(
    tx: &mut Tx,
    id: Uuid,
) -> Result<Option<ReceiveRow>, RelocationError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{SELECT} WHERE id = $1 FOR UPDATE"
    )))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    row.as_ref().map(ReceiveRow::from_row).transpose()
}

pub(crate) async fn notify_mode(tx: &mut Tx, mode: &str) -> Result<(), RelocationError> {
    sqlx::query("SELECT pg_notify($1, $2)")
        .bind(MODE_CHANNEL)
        .bind(mode)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Applies `event` to the receive (the transition table of plan D1).
///
/// # Errors
/// [`RelocationError::Refused`] when the event is not allowed in the current state.
pub async fn advance(
    db: &Db,
    clock: &Arc<dyn Clock>,
    id: Uuid,
    event: ReceiveEvent,
) -> Result<ReceiveState, RelocationError> {
    advance_for(db, clock, id, None, event).await
}

/// The receive `id` locked, and refused when it no longer holds `bundle`: a run that was
/// superseded (discarded, then given a new bundle) must not touch what a newer attempt owns.
async fn lock_current(
    tx: &mut Tx,
    id: Uuid,
    bundle: Option<&str>,
) -> Result<ReceiveRow, RelocationError> {
    let row = lock_receive(tx, id)
        .await?
        .ok_or_else(|| RelocationError::Invalid("no such receive".into()))?;
    if let Some(bundle) = bundle
        && row.bundle_id.as_deref() != Some(bundle)
    {
        return Err(RelocationError::Invalid(
            "the restore was superseded by a discard".into(),
        ));
    }
    Ok(row)
}

async fn advance_for(
    db: &Db,
    clock: &Arc<dyn Clock>,
    id: Uuid,
    bundle: Option<&str>,
    event: ReceiveEvent,
) -> Result<ReceiveState, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, &system_cx(clock)).await?;
    let row = lock_current(&mut tx, id, bundle).await?;
    let next = receive_next(row.state, event)?;
    sqlx::query(
        "UPDATE relocation.receive SET state = $2, updated_at = now(), version = version + 1 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(next.as_str())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(next)
}

/// Records a failure of `step` with a reason code and redacted detail (at most 2 KiB).
///
/// # Errors
/// A refused transition or a database failure.
pub async fn fail(
    db: &Db,
    clock: &Arc<dyn Clock>,
    id: Uuid,
    step: Step,
    reason: &str,
    detail: &str,
) -> Result<(), RelocationError> {
    fail_for(db, clock, id, None, step, reason, detail).await
}

async fn fail_for(
    db: &Db,
    clock: &Arc<dyn Clock>,
    id: Uuid,
    bundle: Option<&str>,
    step: Step,
    reason: &str,
    detail: &str,
) -> Result<(), RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, &system_cx(clock)).await?;
    let row = lock_current(&mut tx, id, bundle).await?;
    let next = receive_next(row.state, ReceiveEvent::Fail)?;
    let detail: String = detail.chars().take(2048).collect();
    sqlx::query(
        "UPDATE relocation.receive SET state = $2, failed_step = $3, failure_reason = $4, \
         failure_detail = $5, updated_at = now(), version = version + 1 WHERE id = $1",
    )
    .bind(id)
    .bind(next.as_str())
    .bind(step.as_str())
    .bind(reason)
    .bind(detail)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Records the failure `reason` (a [`FailureReason`] code) at `step`.
///
/// # Errors
/// As [`fail`].
pub async fn fail_with(
    db: &Db,
    clock: &Arc<dyn Clock>,
    id: Uuid,
    step: Step,
    reason: &FailureReason,
    detail: &str,
) -> Result<(), RelocationError> {
    fail(db, clock, id, step, reason.as_str(), detail).await
}

/// `verifying → ready`, with the manifest hash and the ready MAC the source will check.
///
/// # Errors
/// A refused transition or a database failure.
pub async fn mark_ready(
    db: &Db,
    clock: &Arc<dyn Clock>,
    id: Uuid,
    manifest_hash: &[u8; 32],
    ready_mac: &[u8; 32],
) -> Result<(), RelocationError> {
    mark_ready_for(db, clock, id, None, manifest_hash, ready_mac).await
}

async fn mark_ready_for(
    db: &Db,
    clock: &Arc<dyn Clock>,
    id: Uuid,
    bundle: Option<&str>,
    manifest_hash: &[u8; 32],
    ready_mac: &[u8; 32],
) -> Result<(), RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, &system_cx(clock)).await?;
    let row = lock_current(&mut tx, id, bundle).await?;
    let next = receive_next(row.state, ReceiveEvent::Verified)?;
    sqlx::query(
        "UPDATE relocation.receive SET state = $2, manifest_hash = $3, ready_mac = $4, \
         updated_at = now(), version = version + 1 WHERE id = $1",
    )
    .bind(id)
    .bind(next.as_str())
    .bind(manifest_hash.to_vec())
    .bind(ready_mac.to_vec())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The session keys of a receive, opened with `sealer`.
///
/// # Errors
/// [`RelocationError::Invalid`] when the seal key changed or the keys are unreadable.
pub fn open_session_keys(
    sealer: &crate::crypto::Sealer,
    row: &ReceiveRow,
) -> Result<SessionKeys, RelocationError> {
    let plain = sealer
        .open(
            "session-keys",
            "relocation.receive",
            &row.id.to_string(),
            &row.session_keys,
        )
        .map_err(|_| RelocationError::Invalid("the move's seal key changed".into()))?;
    SessionKeys::from_bytes(&plain).map_err(|e| RelocationError::Invalid(e.to_string()))
}

/// The data key of the receive's bundle, unwrapped with `k_wrap`.
///
/// # Errors
/// [`RelocationError::Invalid`] when there is no bundle or the key does not open.
pub fn open_data_key(
    sealer: &crate::crypto::Sealer,
    row: &ReceiveRow,
    keys: &SessionKeys,
) -> Result<Key32, RelocationError> {
    let bundle = row
        .bundle_id
        .as_deref()
        .ok_or_else(|| RelocationError::Invalid("no bundle was announced".into()))?;
    let sealed = row
        .wrapped_dk
        .as_ref()
        .ok_or_else(|| RelocationError::Invalid("no bundle key was stored".into()))?;
    let wrapped = sealer
        .open(
            "wrapped-dk",
            "relocation.receive",
            &row.id.to_string(),
            sealed,
        )
        .map_err(|_| RelocationError::Invalid("the move's seal key changed".into()))?;
    crate::crypto::unwrap_dk(&keys.k_wrap, bundle, &wrapped)
        .map_err(|e| RelocationError::Invalid(e.to_string()))
}

/// Stores the manifest of the bundle a receive restored (D6): the finish step reads it back.
///
/// # Errors
/// A database failure.
pub async fn store_manifest(
    db: &Db,
    clock: &Arc<dyn Clock>,
    id: Uuid,
    manifest: &serde_json::Value,
) -> Result<(), RelocationError> {
    store_manifest_for(db, clock, id, None, manifest).await
}

async fn store_manifest_for(
    db: &Db,
    clock: &Arc<dyn Clock>,
    id: Uuid,
    bundle: Option<&str>,
    manifest: &serde_json::Value,
) -> Result<(), RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, &system_cx(clock)).await?;
    lock_current(&mut tx, id, bundle).await?;
    sqlx::query("UPDATE relocation.receive SET manifest = $2, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(manifest)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// The manifest a receive stored, if it got that far.
///
/// # Errors
/// A database failure or a manifest that does not parse.
pub async fn load_manifest(
    db: &Db,
    clock: &Arc<dyn Clock>,
    id: Uuid,
) -> Result<Option<wrapt_relocation_api::Manifest>, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, &system_cx(clock)).await?;
    let stored: Option<Option<serde_json::Value>> =
        sqlx::query_scalar("SELECT manifest FROM relocation.receive WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    tx.rollback().await?;
    stored
        .flatten()
        .map(|v| {
            serde_json::from_value(v)
                .map_err(|_| RelocationError::Invalid("the stored manifest is unreadable".into()))
        })
        .transpose()
}

/// Marks a receive whose restore was cut short by a restart: `restoring` or `verifying` becomes
/// `failed{<step>, interrupted}` (plan D6, the failure matrix). Returns the receive it marked.
///
/// # Errors
/// A database failure.
pub async fn mark_interrupted(
    db: &Db,
    clock: &Arc<dyn Clock>,
) -> Result<Option<Uuid>, RelocationError> {
    let Some(row) = open_receive(db, clock).await? else {
        return Ok(None);
    };
    let step = match row.state {
        ReceiveState::Restoring => Step::Restoring,
        ReceiveState::Verifying => Step::Verifying,
        _ => return Ok(None),
    };
    fail(
        db,
        clock,
        row.id,
        step,
        FailureReason::INTERRUPTED,
        "the server restarted while this step was running",
    )
    .await?;
    Ok(Some(row.id))
}

/// Seals the imported keys of a restore into `relocation.key` (under `purpose` and `table`, the
/// constants the startup overlay unseals with) and marks them active: from the next start the
/// moved instance's keys replace the configured ones (plan D9). A key that is already there is
/// replaced.
///
/// # Errors
/// A sealing or database failure.
pub async fn seal_imported_keys(
    db: &Db,
    clock: &Arc<dyn Clock>,
    sealer: &crate::crypto::Sealer,
    purpose: &str,
    table: &str,
    receive_id: Uuid,
    keys: &[(&str, &str)],
) -> Result<(), RelocationError> {
    seal_imported_keys_for(db, clock, sealer, purpose, table, receive_id, None, keys).await
}

#[allow(clippy::too_many_arguments)]
async fn seal_imported_keys_for(
    db: &Db,
    clock: &Arc<dyn Clock>,
    sealer: &crate::crypto::Sealer,
    purpose: &str,
    table: &str,
    receive_id: Uuid,
    bundle: Option<&str>,
    keys: &[(&str, &str)],
) -> Result<(), RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, &system_cx(clock)).await?;
    lock_current(&mut tx, receive_id, bundle).await?;
    for (name, value) in keys {
        let sealed = sealer
            .seal(purpose, table, name, value.as_bytes())
            .map_err(|e| RelocationError::Invalid(e.to_string()))?;
        sqlx::query(
            "INSERT INTO relocation.key (name, value_sealed, value_nonce, receive_id, created_at) \
             VALUES ($1, $2, $3, $4, now()) \
             ON CONFLICT (name) DO UPDATE SET value_sealed = EXCLUDED.value_sealed, \
               value_nonce = EXCLUDED.value_nonce, receive_id = EXCLUDED.receive_id, \
               created_at = now()",
        )
        .bind(name)
        .bind(&sealed.ciphertext)
        .bind(&sealed.nonce)
        .bind(receive_id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "UPDATE relocation.instance SET imported_keys_active = true, updated_at = now() \
         WHERE singleton",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}
