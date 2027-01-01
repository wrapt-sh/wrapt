//! The source's side of the move in the database (plan D1, D2, D10, D11): the attempt row and its
//! step log, the sealed session keys, the data key, the one-time links, the write sequence the
//! protocol client persists, the cutover transaction and the marker that remains after it.
//!
//! The app drives the steps (it owns the services the export and the freeze need) and reaches
//! the `relocation` schema only through [`Attempts`]: no other crate touches these tables
//! (ADR-0002). Nothing secret is ever stored in clear: session keys, the data key and the links
//! are sealed under the seal key (plan D9).

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_relocation_api::protocol::{LinkV1, TargetFactsV1};
use wrapt_relocation_api::{AttemptState, Step, Via};

use crate::client::{ClientError, ProtocolClient, Reply, Retry, SeqState, SeqStore, Transport};
use crate::crypto::{Key32, Sealed, Sealer, SessionKeys};
use crate::mode::MODE_CHANNEL;
use crate::state::{AttemptEvent, attempt_next};
use crate::{RelocationError, SCHEMA};

/// How long a copy is kept after the cutover: 30 days (plan D12).
pub const FALLBACK_DAYS: i64 = 30;
const MICROS_PER_DAY: i64 = 86_400_000_000;

/// `at` plus `days`.
#[must_use]
pub fn plus_days(at: Timestamp, days: i64) -> Timestamp {
    Timestamp::from_microsecond(at.as_microsecond() + days * MICROS_PER_DAY).unwrap_or(at)
}

/// `at` plus `hours`.
#[must_use]
pub fn plus_hours(at: Timestamp, hours: i64) -> Timestamp {
    Timestamp::from_microsecond(at.as_microsecond() + hours * 3_600_000_000).unwrap_or(at)
}

/// One attempt as the pages and the driver read it.
#[derive(Debug, Clone)]
pub struct AttemptRow {
    /// The attempt.
    pub id: Uuid,
    /// Its state.
    pub state: AttemptState,
    /// The step that failed, when `failed`.
    pub failed_step: Option<Step>,
    /// The reason code of the failure.
    pub failure_reason: Option<String>,
    /// The redacted detail.
    pub failure_detail: Option<String>,
    /// A cancel was asked for.
    pub cancel_requested: bool,
    /// The administrator who started it.
    pub started_by: Option<Uuid>,
    /// What the administrator connected to (an origin, without the code).
    pub target_address: Option<String>,
    /// The target's public origin, pinned from its authenticated hello.
    pub target_origin: Option<String>,
    /// The target's release.
    pub target_release: Option<String>,
    /// The receive on the target.
    pub target_receive_id: Option<Uuid>,
    /// The bundle, once exported.
    pub bundle_id: Option<String>,
    /// How many parts it has.
    pub bundle_part_count: Option<u32>,
    /// `SHA-256` of its manifest.
    pub bundle_manifest_hash: Option<[u8; 32]>,
    /// Whether the data key is kept.
    pub has_dk: bool,
    /// Keep a copy on this computer for 30 days after the cutover.
    pub keep_fallback: bool,
    /// The target could not be told to release; it still holds a fenced copy.
    pub target_release_pending: bool,
    /// The target's ready MAC, once verified.
    pub ready_mac: Option<Vec<u8>>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When the freeze began.
    pub started_at: Option<Timestamp>,
    /// When it became ready.
    pub ready_at: Option<Timestamp>,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
    /// How the move reaches the target (OV4g); `None` reads as HTTPS.
    pub via: Option<Via>,
    /// The server row the target came from (OV4g), when Wrapt created it.
    pub server_id: Option<Uuid>,
}

impl AttemptRow {
    /// How the move reaches the target: HTTPS unless the row says otherwise.
    #[must_use]
    pub fn via_or_https(&self) -> Via {
        self.via.unwrap_or(Via::Https)
    }
}

const COLS: &str = "id, state, failed_step, failure_reason, failure_detail, cancel_requested, \
    started_by, target_address, target_origin, target_release, target_receive_id, bundle_id::text AS bundle_id, \
    bundle_part_count, bundle_manifest_hash, dk_sealed IS NOT NULL AS has_dk, keep_fallback, \
    target_release_pending, ready_mac, created_at, started_at, ready_at, finished_at, via, server_id";

impl AttemptRow {
    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, RelocationError> {
        let state: String = row.try_get("state")?;
        let hash: Option<Vec<u8>> = row.try_get("bundle_manifest_hash")?;
        Ok(Self {
            id: row.try_get("id")?,
            state: AttemptState::parse(&state).ok_or_else(|| {
                RelocationError::Invalid("an attempt has an unknown state".into())
            })?,
            failed_step: row
                .try_get::<Option<String>, _>("failed_step")?
                .and_then(|s| Step::parse(&s)),
            failure_reason: row.try_get("failure_reason")?,
            failure_detail: row.try_get("failure_detail")?,
            cancel_requested: row.try_get("cancel_requested")?,
            started_by: row.try_get("started_by")?,
            target_address: row.try_get("target_address")?,
            target_origin: row.try_get("target_origin")?,
            target_release: row.try_get("target_release")?,
            target_receive_id: row.try_get("target_receive_id")?,
            bundle_id: row.try_get("bundle_id")?,
            bundle_part_count: row
                .try_get::<Option<i32>, _>("bundle_part_count")?
                .and_then(|n| u32::try_from(n).ok()),
            bundle_manifest_hash: hash.and_then(|h| <[u8; 32]>::try_from(h.as_slice()).ok()),
            has_dk: row.try_get("has_dk")?,
            keep_fallback: row.try_get("keep_fallback")?,
            target_release_pending: row.try_get("target_release_pending")?,
            ready_mac: row.try_get("ready_mac")?,
            created_at: row.try_get("created_at")?,
            started_at: row.try_get("started_at")?,
            ready_at: row.try_get("ready_at")?,
            finished_at: row.try_get("finished_at")?,
            via: row
                .try_get::<Option<String>, _>("via")?
                .and_then(|v| Via::parse(&v)),
            server_id: row.try_get("server_id")?,
        })
    }
}

/// One line of an attempt's step log.
#[derive(Debug, Clone)]
pub struct EventRow {
    /// The step or area (`freezing`, `exporting`, ..., `attempt`).
    pub step: String,
    /// `started`, `retried`, `finished`, `failed`, `progress`, `cancelled`, ...
    pub kind: String,
    /// When.
    pub at: Timestamp,
    /// Ids, counts and reason codes only.
    pub detail: serde_json::Value,
}

/// What `connect` keeps of the target.
pub struct NewDraft<'a> {
    /// The administrator.
    pub started_by: Uuid,
    /// The address as pasted, without the code.
    pub target_address: &'a str,
    /// The target's origin from its authenticated hello.
    pub target_origin: &'a str,
    /// The target's release.
    pub target_release: &'a str,
    /// The receive on the target.
    pub receive_id: Uuid,
    /// The session keys, sealed here.
    pub keys: &'a SessionKeys,
    /// What the target said about its sign-in configuration.
    pub facts: serde_json::Value,
    /// How the move reaches the target; `None` is HTTPS.
    pub via: Option<Via>,
    /// The server row the target came from, when Wrapt created it. The row moves from
    /// `answering` to `connected` in the draft's own transaction.
    pub server_id: Option<Uuid>,
    /// The fingerprint the source checked (a server on the home network), kept on the row.
    pub fingerprint: Option<&'a str>,
}

/// Why a draft could not be created.
#[derive(Debug)]
pub enum CreateError {
    /// Another attempt is open, or the instance is not in `normal`.
    Exists,
    /// The server row is no longer `answering` (released, failed or expired meanwhile): nothing
    /// was written.
    ServerChanged,
    /// Anything else.
    Other(RelocationError),
}

impl From<RelocationError> for CreateError {
    fn from(error: RelocationError) -> Self {
        Self::Other(error)
    }
}

impl From<sqlx::Error> for CreateError {
    fn from(error: sqlx::Error) -> Self {
        if error
            .as_database_error()
            .is_some_and(|e| e.code().as_deref() == Some("23505"))
        {
            Self::Exists
        } else {
            Self::Other(error.into())
        }
    }
}

/// The marker that remains after the cutover.
#[derive(Debug, Clone)]
pub struct MovedMarker {
    /// The attempt that moved.
    pub attempt: Uuid,
    /// Where it moved.
    pub moved_to: String,
    /// When the switch committed.
    pub cutover_at: Timestamp,
    /// When the copy is deleted.
    pub fallback_delete_at: Option<Timestamp>,
    /// When the new server confirmed.
    pub commit_acked_at: Option<Timestamp>,
    /// When the copy was deleted.
    pub fallback_deleted_at: Option<Timestamp>,
    /// Keep a copy for 30 days.
    pub keep_fallback: bool,
}

/// The attempt repository of this process.
#[derive(Clone)]
pub struct Attempts {
    db: Db,
    clock: Arc<dyn Clock>,
    sealer: Result<Sealer, String>,
}

impl std::fmt::Debug for Attempts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attempts").finish_non_exhaustive()
    }
}

fn redact(detail: &str) -> String {
    detail.chars().take(2048).collect()
}

impl Attempts {
    /// A repository over `db`; `sealer` is the seal key's, or why there is none.
    #[must_use]
    pub fn new(db: Db, clock: Arc<dyn Clock>, sealer: Result<Sealer, String>) -> Self {
        Self { db, clock, sealer }
    }

    /// The database.
    #[must_use]
    pub fn db(&self) -> &Db {
        &self.db
    }

    /// The clock.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    fn cx(&self) -> Ctx {
        Ctx::system("relocation.source", Arc::clone(&self.clock))
    }

    /// The seal key's sealer.
    ///
    /// # Errors
    /// [`RelocationError::Invalid`] with the refusal text when there is no seal key.
    pub fn sealer(&self) -> Result<&Sealer, RelocationError> {
        self.sealer
            .as_ref()
            .map_err(|e| RelocationError::Invalid(e.clone()))
    }

    async fn tx(&self) -> Result<Tx, RelocationError> {
        Ok(Tx::begin(&self.db, SCHEMA, &self.cx()).await?)
    }

    /// The attempt the page shows: the one that is not over, else the one that moved.
    ///
    /// # Errors
    /// A database failure.
    pub async fn current(&self) -> Result<Option<AttemptRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM relocation.attempt WHERE state NOT IN ('moved', 'cancelled') \
             UNION ALL \
             SELECT {COLS} FROM relocation.attempt WHERE state = 'moved' \
             ORDER BY created_at DESC LIMIT 1"
        )))
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        row.as_ref().map(AttemptRow::from_row).transpose()
    }

    /// One attempt by id, in any state.
    ///
    /// # Errors
    /// A database failure.
    pub async fn get(&self, id: Uuid) -> Result<Option<AttemptRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM relocation.attempt WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        row.as_ref().map(AttemptRow::from_row).transpose()
    }

    /// The step log of `id`, oldest first.
    ///
    /// # Errors
    /// A database failure.
    pub async fn events(&self, id: Uuid) -> Result<Vec<EventRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let rows = sqlx::query(
            "SELECT step, kind, at, detail FROM relocation.attempt_event \
             WHERE attempt_id = $1 ORDER BY id",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.iter()
            .map(|r| {
                Ok(EventRow {
                    step: r.try_get("step")?,
                    kind: r.try_get("kind")?,
                    at: r.try_get("at")?,
                    detail: r.try_get("detail")?,
                })
            })
            .collect()
    }

    async fn log_in(
        &self,
        tx: &mut Tx,
        id: Uuid,
        step: &str,
        kind: &str,
        detail: serde_json::Value,
    ) -> Result<(), RelocationError> {
        sqlx::query(
            "INSERT INTO relocation.attempt_event (id, attempt_id, at, step, kind, detail) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(self.clock.now())
        .bind(step)
        .bind(kind)
        .bind(detail)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Adds a line to the step log of `id` (ids, counts and reason codes only).
    ///
    /// # Errors
    /// A database failure.
    pub async fn log(
        &self,
        id: Uuid,
        step: &str,
        kind: &str,
        detail: serde_json::Value,
    ) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        self.log_in(&mut tx, id, step, kind, detail).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn notify(tx: &mut Tx) -> Result<(), RelocationError> {
        sqlx::query("SELECT pg_notify($1, '')")
            .bind(MODE_CHANNEL)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Creates the `draft` attempt `connect` ends with.
    ///
    /// # Errors
    /// [`CreateError::Exists`] when an attempt is open or the instance is not `normal`.
    pub async fn create_draft(&self, new: NewDraft<'_>) -> Result<Uuid, CreateError> {
        let sealer = self.sealer()?;
        let id = Uuid::now_v7();
        let sealed = sealer
            .seal(
                "session-keys",
                "relocation.attempt",
                &id.to_string(),
                &new.keys.to_bytes(),
            )
            .map_err(|e| RelocationError::Invalid(e.to_string()))?;
        let mut tx = self.tx().await?;
        let mode: String = sqlx::query_scalar("SELECT mode FROM relocation.instance FOR UPDATE")
            .fetch_one(&mut *tx)
            .await
            .map_err(RelocationError::from)?;
        if mode != "normal" {
            return Err(CreateError::Exists);
        }
        let now = self.clock.now();
        sqlx::query(
            "INSERT INTO relocation.attempt \
               (id, state, started_by, target_address, target_origin, target_release, \
                target_receive_id, session_keys_sealed, session_keys_nonce, target_facts, \
                created_at, updated_at, via, server_id) \
             VALUES ($1, 'draft', $2, $3, $4, $5, $6, $7, $8, $9, $10, $10, $11, $12)",
        )
        .bind(id)
        .bind(new.started_by)
        .bind(new.target_address)
        .bind(new.target_origin)
        .bind(new.target_release)
        .bind(new.receive_id)
        .bind(&sealed.ciphertext)
        .bind(&sealed.nonce)
        .bind(new.facts)
        .bind(now)
        .bind(new.via.map(Via::as_str))
        .bind(new.server_id)
        .execute(&mut *tx)
        .await?;
        // The draft and its server row together: a
        // draft never exists without its row connected, nor a connected row without its draft.
        if let Some(server) = new.server_id {
            let connected = sqlx::query(
                "UPDATE relocation.server SET state = 'connected', error = NULL, \
                   token_sealed = NULL, token_nonce = NULL, attempt_id = $2, \
                   fingerprint = COALESCE($3, fingerprint), connect_until = NULL, updated_at = $4 \
                 WHERE id = $1 AND state = 'answering'",
            )
            .bind(server)
            .bind(id)
            .bind(new.fingerprint)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            if connected.rows_affected() != 1 {
                return Err(CreateError::ServerChanged);
            }
        }
        self.log_in(
            &mut tx,
            id,
            "attempt",
            "connected",
            serde_json::json!({"target_origin": new.target_origin}),
        )
        .await?;
        tx.commit().await.map_err(RelocationError::from)?;
        Ok(id)
    }

    /// The session keys of `id`, opened.
    ///
    /// # Errors
    /// [`RelocationError::Invalid`] when they are gone (the copy was deleted) or do not open.
    pub async fn session_keys(&self, id: Uuid) -> Result<SessionKeys, RelocationError> {
        let sealer = self.sealer()?;
        let mut tx = self.tx().await?;
        let row = sqlx::query(
            "SELECT session_keys_sealed, session_keys_nonce FROM relocation.attempt WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let row = row.ok_or_else(|| RelocationError::Invalid("no such attempt".into()))?;
        let (Some(ciphertext), Some(nonce)) = (
            row.try_get::<Option<Vec<u8>>, _>("session_keys_sealed")?,
            row.try_get::<Option<Vec<u8>>, _>("session_keys_nonce")?,
        ) else {
            return Err(RelocationError::Invalid(
                "the session with the new server is gone".into(),
            ));
        };
        let plain = sealer
            .open(
                "session-keys",
                "relocation.attempt",
                &id.to_string(),
                &Sealed { nonce, ciphertext },
            )
            .map_err(|_| RelocationError::Invalid("the seal key changed".into()))?;
        SessionKeys::from_bytes(&plain)
            .map_err(|_| RelocationError::Invalid("the session keys are unreadable".into()))
    }

    /// What the target said about its sign-in configuration at connect.
    ///
    /// # Errors
    /// A database failure.
    pub async fn facts(&self, id: Uuid) -> Result<Option<TargetFactsV1>, RelocationError> {
        let mut tx = self.tx().await?;
        let facts: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT target_facts FROM relocation.attempt WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .flatten();
        tx.rollback().await?;
        facts
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| RelocationError::Invalid("the target's facts are unreadable".into()))
    }

    /// The step the failed attempt resumes from, or the refusal of the transition.
    async fn transition(
        &self,
        id: Uuid,
        event: AttemptEvent,
        extra: &str,
        step: &str,
        kind: &str,
        detail: serde_json::Value,
    ) -> Result<AttemptState, RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query(
            "SELECT state, failed_step FROM relocation.attempt WHERE id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| RelocationError::Invalid("no such attempt".into()))?;
        let state = AttemptState::parse(&row.try_get::<String, _>("state")?)
            .ok_or_else(|| RelocationError::Invalid("an attempt has an unknown state".into()))?;
        let failed = row
            .try_get::<Option<String>, _>("failed_step")?
            .and_then(|s| Step::parse(&s));
        let next = attempt_next(state, event, failed)?;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE relocation.attempt SET state = $2, updated_at = $3, version = version + 1 \
             {extra} WHERE id = $1"
        )))
        .bind(id)
        .bind(next.as_str())
        .bind(self.clock.now())
        .execute(&mut *tx)
        .await?;
        self.log_in(&mut tx, id, step, kind, detail).await?;
        Self::notify(&mut tx).await?;
        tx.commit().await?;
        Ok(next)
    }

    /// `draft` to `freezing`: the freeze itself runs in the driver.
    ///
    /// # Errors
    /// A refusal when the attempt is not a `draft`.
    pub async fn begin_start(&self, id: Uuid, admin: Uuid) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query("SELECT state FROM relocation.attempt WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| RelocationError::Invalid("no such attempt".into()))?;
        let state = AttemptState::parse(&row.try_get::<String, _>("state")?)
            .ok_or_else(|| RelocationError::Invalid("an attempt has an unknown state".into()))?;
        let next = attempt_next(state, AttemptEvent::Start, None)?;
        // The mode is `moving` from here, durably (plan D2 step 1): the gate closes now.
        let mode: String = sqlx::query_scalar("SELECT mode FROM relocation.instance FOR UPDATE")
            .fetch_one(&mut *tx)
            .await?;
        if mode != "normal" {
            return Err(RelocationError::Invalid(format!(
                "the instance cannot freeze in mode {mode}"
            )));
        }
        sqlx::query(
            "UPDATE relocation.instance SET mode = 'moving', updated_at = now() WHERE singleton",
        )
        .execute(&mut *tx)
        .await?;
        let now = self.clock.now();
        sqlx::query(
            "UPDATE relocation.attempt SET state = $2, started_by = $3, \
             started_at = COALESCE(started_at, $4), updated_at = $4, version = version + 1 \
             WHERE id = $1",
        )
        .bind(id)
        .bind(next.as_str())
        .bind(admin)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        self.log_in(&mut tx, id, "freezing", "started", serde_json::json!({}))
            .await?;
        Self::notify(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The exported bundle is recorded and the attempt enters `uploading`.
    ///
    /// # Errors
    /// A refusal when the attempt is not `exporting`.
    pub async fn exported(
        &self,
        id: Uuid,
        bundle_id: &str,
        part_count: u32,
        manifest_hash: &[u8; 32],
        dk: &Key32,
        plaintext_bytes: u64,
    ) -> Result<(), RelocationError> {
        let sealed = self
            .sealer()?
            .seal(
                "data-key",
                "relocation.attempt",
                &id.to_string(),
                dk.expose(),
            )
            .map_err(|e| RelocationError::Invalid(e.to_string()))?;
        let bundle_uuid = Uuid::parse_str(bundle_id)
            .map_err(|_| RelocationError::Invalid("the bundle id is not valid".into()))?;
        let mut tx = self.tx().await?;
        let row = sqlx::query("SELECT state FROM relocation.attempt WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| RelocationError::Invalid("no such attempt".into()))?;
        let state = AttemptState::parse(&row.try_get::<String, _>("state")?)
            .ok_or_else(|| RelocationError::Invalid("an attempt has an unknown state".into()))?;
        let next = attempt_next(state, AttemptEvent::Exported, None)?;
        sqlx::query(
            "UPDATE relocation.attempt SET state = $2, bundle_id = $3, bundle_part_count = $4, \
               bundle_manifest_hash = $5, dk_sealed = $6, dk_nonce = $7, updated_at = $8, \
               version = version + 1 WHERE id = $1",
        )
        .bind(id)
        .bind(next.as_str())
        .bind(bundle_uuid)
        .bind(i32::try_from(part_count).unwrap_or(i32::MAX))
        .bind(manifest_hash.to_vec())
        .bind(&sealed.ciphertext)
        .bind(&sealed.nonce)
        .bind(self.clock.now())
        .execute(&mut *tx)
        .await?;
        self.log_in(
            &mut tx,
            id,
            "exporting",
            "finished",
            serde_json::json!({"bytes": plaintext_bytes, "parts": part_count}),
        )
        .await?;
        Self::notify(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The bundle and its data key, once exported.
    ///
    /// # Errors
    /// [`RelocationError::Invalid`] when there is none or the key does not open.
    pub async fn bundle(&self, id: Uuid) -> Result<StoredBundle, RelocationError> {
        let sealer = self.sealer()?;
        let mut tx = self.tx().await?;
        let row = sqlx::query(
            "SELECT bundle_id::text AS bundle_id, bundle_part_count, bundle_manifest_hash, dk_sealed, dk_nonce \
             FROM relocation.attempt WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let gone = || RelocationError::Invalid("the bundle is gone".into());
        let row = row.ok_or_else(gone)?;
        let (Some(bundle_id), Some(parts), Some(hash), Some(ciphertext), Some(nonce)) = (
            row.try_get::<Option<String>, _>("bundle_id")?,
            row.try_get::<Option<i32>, _>("bundle_part_count")?,
            row.try_get::<Option<Vec<u8>>, _>("bundle_manifest_hash")?,
            row.try_get::<Option<Vec<u8>>, _>("dk_sealed")?,
            row.try_get::<Option<Vec<u8>>, _>("dk_nonce")?,
        ) else {
            return Err(gone());
        };
        let plain = sealer
            .open(
                "data-key",
                "relocation.attempt",
                &id.to_string(),
                &Sealed { nonce, ciphertext },
            )
            .map_err(|_| RelocationError::Invalid("the seal key changed".into()))?;
        Ok(StoredBundle {
            bundle_id,
            part_count: u32::try_from(parts).unwrap_or(0),
            manifest_hash: <[u8; 32]>::try_from(hash.as_slice()).map_err(|_| gone())?,
            dk: Key32::from_slice(&plain).map_err(|_| gone())?,
        })
    }

    /// `uploading` to `restoring`.
    ///
    /// # Errors
    /// A refusal when the attempt is not `uploading`.
    pub async fn uploaded(&self, id: Uuid, bytes: u64) -> Result<(), RelocationError> {
        self.transition(
            id,
            AttemptEvent::Uploaded,
            "",
            "uploading",
            "finished",
            serde_json::json!({"bytes": bytes}),
        )
        .await?;
        Ok(())
    }

    /// `restoring` to `ready` with the verified MAC.
    ///
    /// # Errors
    /// A refusal when the attempt is not `restoring`.
    pub async fn ready(&self, id: Uuid, ready_mac: &[u8]) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query("SELECT state FROM relocation.attempt WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| RelocationError::Invalid("no such attempt".into()))?;
        let state = AttemptState::parse(&row.try_get::<String, _>("state")?)
            .ok_or_else(|| RelocationError::Invalid("an attempt has an unknown state".into()))?;
        let next = attempt_next(state, AttemptEvent::Restored, None)?;
        let now = self.clock.now();
        sqlx::query(
            "UPDATE relocation.attempt SET state = $2, ready_mac = $3, ready_at = $4, \
             updated_at = $4, version = version + 1 WHERE id = $1",
        )
        .bind(id)
        .bind(next.as_str())
        .bind(ready_mac)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        self.log_in(&mut tx, id, "ready", "finished", serde_json::json!({}))
            .await?;
        Self::notify(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records a failure of `step` (the attempt must be in the step's running state).
    ///
    /// # Errors
    /// A refusal when the attempt is not running that step (for instance, it was cancelled).
    pub async fn fail(
        &self,
        id: Uuid,
        step: Step,
        reason: &str,
        detail: &str,
    ) -> Result<(), RelocationError> {
        let detail = redact(detail);
        let mut tx = self.tx().await?;
        let row = sqlx::query("SELECT state FROM relocation.attempt WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| RelocationError::Invalid("no such attempt".into()))?;
        let state = AttemptState::parse(&row.try_get::<String, _>("state")?)
            .ok_or_else(|| RelocationError::Invalid("an attempt has an unknown state".into()))?;
        let next = attempt_next(state, AttemptEvent::Fail(step), None)?;
        sqlx::query(
            "UPDATE relocation.attempt SET state = $2, failed_step = $3, failure_reason = $4, \
             failure_detail = $5, updated_at = $6, version = version + 1 WHERE id = $1",
        )
        .bind(id)
        .bind(next.as_str())
        .bind(step.as_str())
        .bind(reason)
        .bind(&detail)
        .bind(self.clock.now())
        .execute(&mut *tx)
        .await?;
        self.log_in(
            &mut tx,
            id,
            step.as_str(),
            "failed",
            serde_json::json!({"reason": reason}),
        )
        .await?;
        Self::notify(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Moves a `failed` attempt back to the step it resumes from and clears the failure and the
    /// bundle (a retry makes a new bundle and a new data key). The write sequence stays.
    ///
    /// # Errors
    /// A refusal when the attempt is not `failed`.
    pub async fn retry(&self, id: Uuid) -> Result<AttemptState, RelocationError> {
        let next = self
            .transition(
                id,
                AttemptEvent::Retry,
                ", failed_step = NULL, failure_reason = NULL, failure_detail = NULL, \
                 bundle_id = NULL, bundle_part_count = NULL, bundle_manifest_hash = NULL, \
                 dk_sealed = NULL, dk_nonce = NULL, ready_mac = NULL, cancel_requested = false",
                "attempt",
                "retry",
                serde_json::json!({}),
            )
            .await?;
        let mut tx = self.tx().await?;
        sqlx::query("DELETE FROM relocation.link WHERE attempt_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(next)
    }

    /// The failed attempt's failed step, for the retry.
    ///
    /// # Errors
    /// A database failure.
    pub async fn failed_step(&self, id: Uuid) -> Result<Option<Step>, RelocationError> {
        Ok(self.get(id).await?.and_then(|a| a.failed_step))
    }

    /// Reserves the attempt for a cancel: records that a cancel is wanted, so a step
    /// that finishes in the meantime does not go on and the cutover refuses. The row lock orders
    /// this against the cutover: it succeeds only while the attempt can still be cancelled, so a
    /// cancel that lost to the switch (`moved`) has no side effects. Returns whether it won.
    ///
    /// # Errors
    /// A database failure.
    pub async fn set_cancel_requested(&self, id: Uuid, on: bool) -> Result<bool, RelocationError> {
        let mut tx = self.tx().await?;
        let done = sqlx::query(
            "UPDATE relocation.attempt SET cancel_requested = $2 WHERE id = $1 \
             AND state IN ('freezing', 'exporting', 'uploading', 'restoring', 'ready', 'failed')",
        )
        .bind(id)
        .bind(on)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(done == 1)
    }

    /// The cancelled attempts whose server has to be asked to release, because it has not confirmed
    /// it yet. Not those with a newer attempt to the same address (only an empty server takes one),
    /// nor those to a server that was destroyed, whose address may be somebody else's by now. A
    /// computer that dials (the way back) is not asked: it is told when it dials.
    ///
    /// # Errors
    /// A database failure.
    pub async fn releases_pending(&self) -> Result<Vec<AttemptRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM relocation.attempt a \
             WHERE state = 'cancelled' AND target_release_pending \
             AND via IS DISTINCT FROM 'reverse' \
             AND NOT EXISTS (SELECT 1 FROM relocation.attempt n \
                             WHERE (n.created_at, n.id) > (a.created_at, a.id) \
                             AND n.target_address = a.target_address) \
             AND NOT EXISTS (SELECT 1 FROM relocation.server s \
                             WHERE s.id = a.server_id AND s.state IN ('destroyed', 'gone'))"
        )))
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.iter().map(AttemptRow::from_row).collect()
    }

    /// Whether the target still has to confirm the release. A cancel sets it, in the transaction
    /// that ends the attempt; the target's answer clears it.
    ///
    /// # Errors
    /// A database failure.
    pub async fn set_target_release_pending(
        &self,
        id: Uuid,
        pending: bool,
    ) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        sqlx::query("UPDATE relocation.attempt SET target_release_pending = $2 WHERE id = $1")
            .bind(id)
            .bind(pending)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Deletes the bundle's record and its data key and links (the parts are the caller's).
    ///
    /// # Errors
    /// A database failure.
    pub async fn forget_bundle(&self, id: Uuid) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        sqlx::query(
            "UPDATE relocation.attempt SET bundle_id = NULL, bundle_part_count = NULL, \
             bundle_manifest_hash = NULL, dk_sealed = NULL, dk_nonce = NULL, ready_mac = NULL \
             WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM relocation.link WHERE attempt_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Cancel's database half: the attempt becomes `cancelled` and the mode returns to `normal`
    /// (the freeze's undo calls the same in `Freezer::unfreeze`; this is for a `draft`, which
    /// froze nothing).
    ///
    /// # Errors
    /// A refusal when the attempt is over.
    pub async fn cancelled(&self, id: Uuid) -> Result<(), RelocationError> {
        self.transition(
            id,
            AttemptEvent::Cancel,
            ", finished_at = now(), cancel_requested = false, \
             target_release_pending = target_receive_id IS NOT NULL",
            "attempt",
            "cancelled",
            serde_json::json!({}),
        )
        .await?;
        Ok(())
    }

    /// Replaces the attempt's links with `links` (sealed), valid until their own expiry.
    ///
    /// # Errors
    /// A database failure.
    pub async fn store_links(&self, id: Uuid, links: &[LinkV1]) -> Result<(), RelocationError> {
        let sealer = self.sealer()?;
        let now = self.clock.now();
        let mut tx = self.tx().await?;
        sqlx::query("DELETE FROM relocation.link WHERE attempt_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        for link in links {
            let row_id = Uuid::now_v7();
            let user = Uuid::parse_str(&link.user_id)
                .map_err(|_| RelocationError::Invalid("a link names no person".into()))?;
            let expires: Timestamp = link
                .expires_at
                .parse()
                .map_err(|_| RelocationError::Invalid("a link has no expiry".into()))?;
            let sealed = sealer
                .seal(
                    "link",
                    "relocation.link",
                    &row_id.to_string(),
                    link.url.as_bytes(),
                )
                .map_err(|e| RelocationError::Invalid(e.to_string()))?;
            sqlx::query(
                "INSERT INTO relocation.link \
                   (id, attempt_id, user_id, link_sealed, link_nonce, issued_at, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(row_id)
            .bind(id)
            .bind(user)
            .bind(&sealed.ciphertext)
            .bind(&sealed.nonce)
            .bind(now)
            .bind(expires)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The links of the attempt, opened (never logged).
    ///
    /// # Errors
    /// A database failure, or a link that does not open.
    pub async fn links(&self, id: Uuid) -> Result<Vec<LinkV1>, RelocationError> {
        let sealer = self.sealer()?;
        let mut tx = self.tx().await?;
        let rows = sqlx::query(
            "SELECT id, user_id, link_sealed, link_nonce, expires_at FROM relocation.link \
             WHERE attempt_id = $1 AND revoked_at IS NULL ORDER BY issued_at, id",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let mut out = Vec::new();
        for row in rows {
            let row_id: Uuid = row.try_get("id")?;
            let plain = sealer
                .open(
                    "link",
                    "relocation.link",
                    &row_id.to_string(),
                    &Sealed {
                        ciphertext: row.try_get("link_sealed")?,
                        nonce: row.try_get("link_nonce")?,
                    },
                )
                .map_err(|_| RelocationError::Invalid("the seal key changed".into()))?;
            let expires: Timestamp = row.try_get("expires_at")?;
            out.push(LinkV1 {
                user_id: row.try_get::<Uuid, _>("user_id")?.to_string(),
                url: String::from_utf8(plain)
                    .map_err(|_| RelocationError::Invalid("a link is unreadable".into()))?,
                expires_at: expires.to_string(),
            });
        }
        Ok(out)
    }

    /// The latest expiry of each person's link (people without one are absent): what the switch
    /// compares with the clock plus 12 hours.
    ///
    /// # Errors
    /// A database failure.
    pub async fn link_expiries(&self, id: Uuid) -> Result<Vec<(Uuid, Timestamp)>, RelocationError> {
        let mut tx = self.tx().await?;
        let rows = sqlx::query(
            "SELECT user_id, max(expires_at) AS expires_at FROM relocation.link \
             WHERE attempt_id = $1 AND revoked_at IS NULL GROUP BY user_id",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.iter()
            .map(|r| Ok((r.try_get("user_id")?, r.try_get("expires_at")?)))
            .collect()
    }

    /// Attempts found in a running step when the server starts: each becomes
    /// `failed{<step>, interrupted}` (plan failure matrix). Returns their ids.
    ///
    /// # Errors
    /// A database failure.
    pub async fn mark_interrupted(&self) -> Result<Vec<Uuid>, RelocationError> {
        let mut tx = self.tx().await?;
        let rows = sqlx::query(
            "SELECT id, state FROM relocation.attempt \
             WHERE state IN ('freezing', 'exporting', 'uploading', 'restoring') FOR UPDATE",
        )
        .fetch_all(&mut *tx)
        .await?;
        let mut ids = Vec::new();
        for row in rows {
            let id: Uuid = row.try_get("id")?;
            let state = AttemptState::parse(&row.try_get::<String, _>("state")?);
            let step = match state {
                Some(AttemptState::Freezing) => Step::Freezing,
                Some(AttemptState::Exporting) => Step::Exporting,
                Some(AttemptState::Uploading) => Step::Uploading,
                _ => Step::Restoring,
            };
            sqlx::query(
                "UPDATE relocation.attempt SET state = 'failed', failed_step = $2, \
                 failure_reason = 'interrupted', failure_detail = 'The server restarted while \
                 this step was running.', cancel_requested = false, updated_at = $3, \
                 version = version + 1 WHERE id = $1",
            )
            .bind(id)
            .bind(step.as_str())
            .bind(self.clock.now())
            .execute(&mut *tx)
            .await?;
            self.log_in(
                &mut tx,
                id,
                step.as_str(),
                "failed",
                serde_json::json!({"reason": "interrupted"}),
            )
            .await?;
            ids.push(id);
        }
        if !ids.is_empty() {
            Self::notify(&mut tx).await?;
        }
        tx.commit().await?;
        Ok(ids)
    }

    /// The cutover (plan D10), in the caller's transaction so the audit row commits with it:
    /// the attempt becomes `moved`; the instance becomes `moved` with `moved_to`, the cutover
    /// time and the day its copy is deleted; the commit acknowledgement is cleared.
    ///
    /// # Errors
    /// A refusal when the attempt is not `ready`.
    pub async fn cutover_in(
        &self,
        tx: &mut Tx,
        id: Uuid,
        keep_fallback: bool,
        moved_to: &str,
    ) -> Result<MovedMarker, RelocationError> {
        let row = sqlx::query(
            "SELECT state, cancel_requested FROM relocation.attempt WHERE id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| RelocationError::Invalid("no such attempt".into()))?;
        let state = AttemptState::parse(&row.try_get::<String, _>("state")?)
            .ok_or_else(|| RelocationError::Invalid("an attempt has an unknown state".into()))?;
        // A cancel that reserved the attempt first releases the target: never switch to it.
        if row.try_get::<bool, _>("cancel_requested")? {
            return Err(RelocationError::Refused(crate::state::Refusal {
                what: "switch",
                from: "cancelling",
            }));
        }
        let next = attempt_next(state, AttemptEvent::Switch, None)?;
        let now = self.clock.now();
        let delete_at = if keep_fallback {
            plus_days(now, FALLBACK_DAYS)
        } else {
            now
        };
        sqlx::query(
            "UPDATE relocation.attempt SET state = $2, keep_fallback = $3, finished_at = $4, \
             updated_at = $4, version = version + 1 WHERE id = $1",
        )
        .bind(id)
        .bind(next.as_str())
        .bind(keep_fallback)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE relocation.instance SET mode = 'moved', moved_to = $1, cutover_at = $2, \
             fallback_delete_at = $3, commit_acked_at = NULL, fallback_deleted_at = NULL, \
             updated_at = $2 WHERE singleton",
        )
        .bind(moved_to)
        .bind(now)
        .bind(delete_at)
        .execute(&mut **tx)
        .await?;
        self.log_in(
            tx,
            id,
            "switch",
            "switched",
            serde_json::json!({"moved_to": moved_to, "keep_fallback": keep_fallback}),
        )
        .await?;
        Self::notify(tx).await?;
        Ok(MovedMarker {
            attempt: id,
            moved_to: moved_to.to_owned(),
            cutover_at: now,
            fallback_delete_at: Some(delete_at),
            commit_acked_at: None,
            fallback_deleted_at: None,
            keep_fallback,
        })
    }

    /// A transaction on this schema as `cx` (the administrator), for the cutover: the caller adds
    /// its audit row before it commits.
    ///
    /// # Errors
    /// A database failure.
    pub async fn begin_tx(&self, cx: &Ctx) -> Result<Tx, RelocationError> {
        Ok(Tx::begin(&self.db, SCHEMA, cx).await?)
    }

    /// The marker of the move that happened, if one did.
    ///
    /// # Errors
    /// A database failure.
    pub async fn marker(&self) -> Result<Option<MovedMarker>, RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query(
            "SELECT a.id, i.moved_to, i.cutover_at, i.fallback_delete_at, i.commit_acked_at, \
                    i.fallback_deleted_at, a.keep_fallback \
             FROM relocation.instance i \
             JOIN relocation.attempt a ON a.state = 'moved' \
             WHERE i.mode = 'moved' AND i.singleton \
             ORDER BY a.created_at DESC LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        row.map(|r| {
            Ok(MovedMarker {
                attempt: r.try_get("id")?,
                moved_to: r.try_get("moved_to")?,
                cutover_at: r.try_get("cutover_at")?,
                fallback_delete_at: r.try_get("fallback_delete_at")?,
                commit_acked_at: r.try_get("commit_acked_at")?,
                fallback_deleted_at: r.try_get("fallback_deleted_at")?,
                keep_fallback: r.try_get("keep_fallback")?,
            })
        })
        .transpose()
    }

    /// The new server confirmed the commit.
    ///
    /// # Errors
    /// A database failure.
    pub async fn commit_acknowledged(&self, id: Uuid) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        sqlx::query(
            "UPDATE relocation.instance SET commit_acked_at = COALESCE(commit_acked_at, $1), \
             updated_at = $1 WHERE singleton AND mode = 'moved'",
        )
        .bind(self.clock.now())
        .execute(&mut *tx)
        .await?;
        self.log_in(&mut tx, id, "switch", "acknowledged", serde_json::json!({}))
            .await?;
        Self::notify(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The target of the way back confirmed that it recorded the commit's acknowledgement
    /// (`:settled`): nothing more is sent to the computer and its rendezvous is no longer matched.
    ///
    /// # Errors
    /// A database failure.
    pub async fn mark_settled(&self, id: Uuid) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        if !Self::event_exists(&mut tx, id, "settled").await? {
            self.log_in(&mut tx, id, "switch", "settled", serde_json::json!({}))
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Whether the way back's settlement was recorded for `id`.
    ///
    /// # Errors
    /// A database failure.
    pub async fn is_settled(&self, id: Uuid) -> Result<bool, RelocationError> {
        let mut tx = self.tx().await?;
        let found = Self::event_exists(&mut tx, id, "settled").await?;
        tx.rollback().await?;
        Ok(found)
    }

    async fn event_exists(tx: &mut Tx, id: Uuid, kind: &str) -> Result<bool, RelocationError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM relocation.attempt_event \
             WHERE attempt_id = $1 AND kind = $2)",
        )
        .bind(id)
        .bind(kind)
        .fetch_one(&mut **tx)
        .await?)
    }

    /// The plugin store directory recorded at the cutover (a path, not a secret): the moved
    /// server has no settings to read once the copy is emptied.
    ///
    /// # Errors
    /// A database failure.
    pub async fn recorded_plugins_dir(&self, id: Uuid) -> Result<Option<String>, RelocationError> {
        let mut tx = self.tx().await?;
        let path: Option<String> = sqlx::query_scalar(
            "SELECT detail ->> 'path' FROM relocation.attempt_event \
             WHERE attempt_id = $1 AND kind = 'plugins_dir' ORDER BY id DESC LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
        tx.rollback().await?;
        Ok(path)
    }

    /// A step of the fallback deletion finished (ids and codes only).
    ///
    /// # Errors
    /// A database failure.
    pub async fn delete_data_key(&self, id: Uuid) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        sqlx::query(
            "UPDATE relocation.attempt SET dk_sealed = NULL, dk_nonce = NULL WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Deletes the sealed session keys (no commit can be sent after this) and the links.
    ///
    /// # Errors
    /// A database failure.
    pub async fn delete_session_keys(&self, id: Uuid) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        sqlx::query(
            "UPDATE relocation.attempt SET session_keys_sealed = NULL, session_keys_nonce = NULL \
             WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM relocation.link WHERE attempt_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The deletion finished: only the marker remains.
    ///
    /// # Errors
    /// A database failure.
    pub async fn fallback_deleted(&self, id: Uuid) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        sqlx::query(
            "UPDATE relocation.instance SET fallback_deleted_at = COALESCE(fallback_deleted_at, $1), \
             updated_at = $1 WHERE singleton",
        )
        .bind(self.clock.now())
        .execute(&mut *tx)
        .await?;
        self.log_in(&mut tx, id, "fallback", "deleted", serde_json::json!({}))
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `move reopen`'s database half (plan D11): the moved attempt and the instance return to
    /// `normal` and the freeze is undone by the caller. The attempt becomes `cancelled`.
    ///
    /// # Errors
    /// A database failure.
    pub async fn reopened_in(&self, tx: &mut Tx, id: Uuid) -> Result<(), RelocationError> {
        sqlx::query(
            "UPDATE relocation.attempt SET state = 'ready', updated_at = $2, version = version + 1 \
             WHERE id = $1 AND state = 'moved'",
        )
        .bind(id)
        .bind(self.clock.now())
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE relocation.instance SET mode = 'moving', moved_to = NULL, cutover_at = NULL, \
             fallback_delete_at = NULL, commit_acked_at = NULL, updated_at = $1 \
             WHERE singleton AND mode = 'moved'",
        )
        .bind(self.clock.now())
        .execute(&mut **tx)
        .await?;
        self.log_in(tx, id, "switch", "reopened", serde_json::json!({}))
            .await?;
        Self::notify(tx).await?;
        Ok(())
    }

    /// The client of `id`'s session over `transport`.
    ///
    /// # Errors
    /// [`RelocationError::Invalid`] when the session or the receive is gone.
    pub async fn client(
        &self,
        id: Uuid,
        transport: Arc<dyn Transport>,
        retry: Retry,
    ) -> Result<(ProtocolClient, AttemptSeqStore), RelocationError> {
        let attempt = self
            .get(id)
            .await?
            .ok_or_else(|| RelocationError::Invalid("no such attempt".into()))?;
        let receive = attempt
            .target_receive_id
            .ok_or_else(|| RelocationError::Invalid("no target is connected".into()))?;
        let keys = self.session_keys(id).await?;
        let store = AttemptSeqStore {
            attempts: self.clone(),
            attempt: id,
        };
        Ok((
            ProtocolClient::new(transport, receive, keys, Arc::new(store.clone()))
                .with_retry(retry),
            store,
        ))
    }
}

/// The bundle and its data key.
pub struct StoredBundle {
    /// The bundle.
    pub bundle_id: String,
    /// Its parts.
    pub part_count: u32,
    /// `SHA-256` of its manifest.
    pub manifest_hash: [u8; 32],
    /// The data key.
    pub dk: Key32,
}

impl std::fmt::Debug for StoredBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredBundle")
            .field("bundle_id", &self.bundle_id)
            .finish_non_exhaustive()
    }
}

/// The write sequence of the protocol client, kept on the attempt row (plan D3 step 4, review
/// M2): it survives Retry and a restart of this server.
#[derive(Clone)]
pub struct AttemptSeqStore {
    attempts: Attempts,
    attempt: Uuid,
}

impl std::fmt::Debug for AttemptSeqStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttemptSeqStore")
            .field("attempt", &self.attempt)
            .finish()
    }
}

impl AttemptSeqStore {
    /// Forgets a pending write that is no longer wanted (the caller reconciles with the target's
    /// conflict answer, see [`write_any`]).
    ///
    /// # Errors
    /// A message without personal data.
    pub async fn clear_pending(&self) -> Result<(), String> {
        let mut tx = self.attempts.tx().await.map_err(|e| e.to_string())?;
        sqlx::query(
            "UPDATE relocation.attempt SET pending_write_seq = NULL, pending_write_hash = NULL \
             WHERE id = $1",
        )
        .bind(self.attempt)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())
    }
}

fn seq_error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[async_trait]
impl SeqStore for AttemptSeqStore {
    async fn load(&self) -> Result<SeqState, String> {
        let mut tx = self.attempts.tx().await.map_err(seq_error)?;
        let row = sqlx::query(
            "SELECT write_seq, pending_write_seq, pending_write_hash \
             FROM relocation.attempt WHERE id = $1",
        )
        .bind(self.attempt)
        .fetch_one(&mut *tx)
        .await
        .map_err(seq_error)?;
        tx.rollback().await.map_err(seq_error)?;
        let acked: i64 = row.try_get("write_seq").map_err(seq_error)?;
        let pending: Option<i64> = row.try_get("pending_write_seq").map_err(seq_error)?;
        let hash: Option<Vec<u8>> = row.try_get("pending_write_hash").map_err(seq_error)?;
        Ok(SeqState {
            acked: u64::try_from(acked).unwrap_or(0),
            pending: match (pending, hash) {
                (Some(n), Some(hash)) => Some((
                    u64::try_from(n).unwrap_or(0),
                    <[u8; 32]>::try_from(hash.as_slice()).map_err(seq_error)?,
                )),
                _ => None,
            },
        })
    }

    async fn set_pending(&self, n: u64, hash: [u8; 32]) -> Result<(), String> {
        let mut tx = self.attempts.tx().await.map_err(seq_error)?;
        sqlx::query(
            "UPDATE relocation.attempt SET pending_write_seq = $2, pending_write_hash = $3 \
             WHERE id = $1",
        )
        .bind(self.attempt)
        .bind(i64::try_from(n).unwrap_or(i64::MAX))
        .bind(hash.to_vec())
        .execute(&mut *tx)
        .await
        .map_err(seq_error)?;
        tx.commit().await.map_err(seq_error)
    }

    async fn ack(&self, n: u64) -> Result<(), String> {
        let mut tx = self.attempts.tx().await.map_err(seq_error)?;
        sqlx::query(
            "UPDATE relocation.attempt SET write_seq = $2, pending_write_seq = NULL, \
             pending_write_hash = NULL WHERE id = $1",
        )
        .bind(self.attempt)
        .bind(i64::try_from(n).unwrap_or(i64::MAX))
        .execute(&mut *tx)
        .await
        .map_err(seq_error)?;
        tx.commit().await.map_err(seq_error)
    }
}

/// A sequenced write that reconciles by itself: a pending write that is another request is
/// forgotten (the target tells whether it took effect, through its conflict answer), and a
/// `sequence_conflict` that proves an earlier write took effect moves the sequence on. Used for
/// the one-off writes (discard, commit, abort, links); the upload's own writes use
/// [`ProtocolClient::write`] directly so a resume sends the identical request.
///
/// # Errors
/// The errors of [`ProtocolClient::write`] once reconciled twice.
pub async fn write_any(
    client: &ProtocolClient,
    store: &AttemptSeqStore,
    method: &str,
    path: &str,
    body: bytes::Bytes,
) -> Result<Reply, ClientError> {
    let mut cleared = false;
    for _ in 0..4 {
        match client.write(method, path, body.clone(), &[]).await {
            Err(ClientError::PendingMismatch { .. }) if !cleared => {
                store.clear_pending().await.map_err(ClientError::Store)?;
                cleared = true;
            }
            Err(ClientError::Conflict { last, .. }) => {
                client.adopt_last(last).await?;
            }
            other => return other,
        }
    }
    client.write(method, path, body, &[]).await
}
