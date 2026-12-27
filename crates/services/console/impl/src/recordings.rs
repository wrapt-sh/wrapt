//! Immutable registration and publication. The chunk row lock serializes every completion
//! and retention operation; final keys never receive presigned write URLs.
use crate::{ConsoleError, ConsoleService, GatewayCtx, SCHEMA, audit, service::component};
use serde_json::json;
use sqlx::FromRow;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;
use wrapt_console_api::dto::{RecordingRegister, RecordingRegisterResponse, RecordingState};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_db::lease::Renewal;

#[derive(FromRow)]
struct Binding {
    thread_id: Uuid,
    thread_key: String,
    sandbox_id: String,
    machine_id: String,
    window: String,
    pane: String,
}
impl Binding {
    fn matches(&self, r: &RecordingRegister) -> bool {
        self.thread_key == r.thread_key
            && self.sandbox_id == r.sandbox_id
            && self.machine_id == r.machine_id
            && self.window == r.window
            && self.pane == r.pane
    }
}
#[derive(FromRow)]
struct Chunk {
    bytes: i64,
    sha256: String,
    state: String,
    object_key: String,
}

/// Timing of the recording claims (plan D3, D7). The defaults are the production values; tests
/// shorten them through [`ConsoleService::with_recording_timing`].
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct RecordingTiming {
    /// How long a completion waits for another caller's live claim.
    pub wait: Duration,
    /// Poll interval while waiting.
    pub poll: Duration,
    /// Claim lease.
    pub lease: Duration,
    /// Renewal interval.
    pub renew_every: Duration,
    /// Holder deadline margin.
    pub grace: Duration,
    /// How long after its lease a publish claim stays untouchable by the purge.
    pub quarantine: Duration,
}
impl Default for RecordingTiming {
    fn default() -> Self {
        Self {
            wait: Duration::from_secs(30),
            poll: Duration::from_millis(250),
            lease: Duration::from_secs(120),
            renew_every: Duration::from_secs(20),
            grace: Duration::from_secs(30),
            quarantine: Duration::from_secs(15 * 60),
        }
    }
}

fn reply(state: RecordingState) -> RecordingRegisterResponse {
    RecordingRegisterResponse {
        state,
        upload_url: None,
        staging_key: None,
    }
}
fn seq(value: u64) -> Result<i32, ConsoleError> {
    i32::try_from(value).map_err(|_| ConsoleError::invalid("Recording sequence is out of range."))
}
fn hex(bytes: [u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl ConsoleService {
    /// Overrides the claim timing (tests only).
    #[doc(hidden)]
    #[must_use]
    pub fn with_recording_timing(mut self, timing: RecordingTiming) -> Self {
        self.timing = timing;
        self
    }
    async fn conflict(
        &self,
        tx: &mut Tx,
        gate: &GatewayCtx,
        id: Uuid,
        sequence: i32,
    ) -> Result<(), ConsoleError> {
        audit::record(
            tx,
            &gate.cx,
            None,
            "console.recording.conflict",
            json!({"recording_id":id,"seq":sequence}),
            true,
        )
        .await
    }
    /// Binds the recording and chunk metadata once; pending retries receive fresh staging URLs.
    /// # Errors
    /// Unauthorized gateway, old/unknown machine, conflicting metadata or unavailable storage.
    #[tracing::instrument(skip_all)]
    pub async fn register_chunk(
        &self,
        gate: &GatewayCtx,
        r: RecordingRegister,
    ) -> Result<RecordingRegisterResponse, ConsoleError> {
        self.require_gateway(gate)?;
        let store = self.deps.store.as_ref().ok_or_else(ConsoleError::storage)?;
        component(&r.window)?;
        component(&r.pane)?;
        let sequence = seq(r.seq)?;
        let bytes = i64::try_from(r.bytes)
            .map_err(|_| ConsoleError::invalid("Recording size is out of range."))?;
        if r.ended_at < r.started_at
            || r.sha256.len() != 64
            || !r
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(ConsoleError::invalid(
                "Invalid recording timestamps or SHA-256.",
            ));
        }
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &gate.cx).await?;
        let existing: Option<Binding> = sqlx::query_as("SELECT thread_id, thread_key, sandbox_id, machine_id, \"window\", pane FROM console.recording_binding WHERE recording_id=$1 FOR UPDATE").bind(r.recording_id).fetch_optional(&mut *tx).await?;
        if existing.as_ref().is_some_and(|b| !b.matches(&r)) {
            self.conflict(&mut tx, gate, r.recording_id, sequence)
                .await?;
            tx.commit().await?;
            return Err(ConsoleError::conflict());
        }
        let thread_id = self
            .recent_machine(&mut tx, gate, &r.sandbox_id, &r.machine_id, &r.thread_key)
            .await?;
        sqlx::query("INSERT INTO console.recording_binding (recording_id, thread_id, thread_key, sandbox_id, machine_id, \"window\", pane, created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT (recording_id) DO NOTHING").bind(r.recording_id).bind(thread_id).bind(&r.thread_key).bind(&r.sandbox_id).bind(&r.machine_id).bind(&r.window).bind(&r.pane).bind(gate.cx.now()).execute(&mut *tx).await?;
        let binding: Binding = sqlx::query_as("SELECT thread_id, thread_key, sandbox_id, machine_id, \"window\", pane FROM console.recording_binding WHERE recording_id=$1 FOR UPDATE").bind(r.recording_id).fetch_one(&mut *tx).await?;
        if !binding.matches(&r) || binding.thread_id != thread_id {
            self.conflict(&mut tx, gate, r.recording_id, sequence)
                .await?;
            tx.commit().await?;
            return Err(ConsoleError::conflict());
        }
        let key = format!(
            "recordings/{}/{}/{}-{}/{}.cast.gz",
            r.thread_key, r.window, r.pane, r.recording_id, sequence
        );
        sqlx::query("INSERT INTO console.recording (recording_id, seq, thread_id, thread_key, sandbox_id, machine_id, \"window\", pane, started_at, ended_at, bytes, sha256, state, object_key, created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,'pending',$13,$14) ON CONFLICT (recording_id, seq) DO NOTHING").bind(r.recording_id).bind(sequence).bind(thread_id).bind(&r.thread_key).bind(&r.sandbox_id).bind(&r.machine_id).bind(&r.window).bind(&r.pane).bind(Timestamp::from_jiff(r.started_at)).bind(Timestamp::from_jiff(r.ended_at)).bind(bytes).bind(&r.sha256).bind(key).bind(gate.cx.now()).execute(&mut *tx).await?;
        let chunk: Chunk = sqlx::query_as("SELECT bytes, sha256, state, object_key FROM console.recording WHERE recording_id=$1 AND seq=$2 FOR UPDATE").bind(r.recording_id).bind(sequence).fetch_one(&mut *tx).await?;
        let purging: bool = sqlx::query_scalar(
            "SELECT COALESCE(claim_kind = 'purge', false) FROM console.recording WHERE recording_id=$1 AND seq=$2",
        )
        .bind(r.recording_id)
        .bind(sequence)
        .fetch_one(&mut *tx)
        .await?;
        if chunk.bytes != bytes || chunk.sha256 != r.sha256 {
            self.conflict(&mut tx, gate, r.recording_id, sequence)
                .await?;
            tx.commit().await?;
            return Err(ConsoleError::conflict());
        }
        if purging {
            // The chunk is being purged: the gateway retries and meets the cleaned state.
            return Err(ConsoleError::storage());
        }
        if chunk.state == "ready" {
            tx.commit().await?;
            return Ok(reply(RecordingState::Ready));
        }
        let staging_key = format!("incoming/recordings/{}", Uuid::now_v7());
        sqlx::query("INSERT INTO console.recording_upload (staging_key, recording_id, seq, created_at) VALUES ($1,$2,$3,$4)").bind(&staging_key).bind(r.recording_id).bind(sequence).bind(gate.cx.now()).execute(&mut *tx).await?;
        tx.commit().await?;
        let upload_url = store
            .presign_put(&staging_key, Duration::from_secs(3600))
            .await?;
        Ok(RecordingRegisterResponse {
            state: RecordingState::Pending,
            upload_url: Some(upload_url),
            staging_key: Some(staging_key),
        })
    }

    /// Verifies and publishes a staging chunk, once only. A short transaction commits a claim
    /// with a lease; the object work runs with no transaction open; a second short transaction
    /// completes the chunk (plan D3).
    /// # Errors
    /// Unauthorized gateway, unissued staging key, integrity mismatch, missing registration
    /// or unavailable storage. A ready chunk or matching final object is an idempotent success.
    #[tracing::instrument(skip_all)]
    pub async fn complete_chunk(
        &self,
        gate: &GatewayCtx,
        id: Uuid,
        sequence: u64,
        staging: &str,
    ) -> Result<RecordingRegisterResponse, ConsoleError> {
        self.require_gateway(gate)?;
        if self.deps.store.is_none() {
            return Err(ConsoleError::storage());
        }
        let sequence = seq(sequence)?;
        let give_up = Instant::now() + self.timing.wait;
        let (chunk, claim, claimed_at) = loop {
            match self.claim_publish(gate, id, sequence, staging).await? {
                Publish::Answer(reply) => return Ok(reply),
                Publish::Mine(chunk, claim, at) => break (chunk, claim, at),
                Publish::Busy => {
                    if Instant::now() >= give_up {
                        return Err(ConsoleError::storage());
                    }
                    tokio::time::sleep(self.timing.poll).await;
                }
            }
        };
        // The work finishes even when this request future is dropped: the task is detached and
        // only awaited here.
        let (svc, gate, staging) = (self.clone(), gate.clone(), staging.to_owned());
        tokio::spawn(async move {
            svc.publish_work(&gate, id, sequence, &staging, chunk, claim, claimed_at)
                .await
        })
        .await
        .map_err(|_| ConsoleError::storage())?
    }

    /// The claim transaction of a completion.
    async fn claim_publish(
        &self,
        gate: &GatewayCtx,
        id: Uuid,
        sequence: i32,
        staging: &str,
    ) -> Result<Publish, ConsoleError> {
        let claimed_at = Instant::now();
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &gate.cx).await?;
        let row: ClaimRow = sqlx::query_as("SELECT bytes, sha256, state, object_key, claim_kind, claim_until, COALESCE(claim_until > clock_timestamp(), false) AS live FROM console.recording WHERE recording_id=$1 AND seq=$2 FOR UPDATE").bind(id).bind(sequence).fetch_optional(&mut *tx).await?.ok_or_else(ConsoleError::not_found)?;
        if row.state == "ready" {
            tx.commit().await?;
            return Ok(Publish::Answer(reply(RecordingState::Ready)));
        }
        let issued: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM console.recording_upload WHERE staging_key=$1 AND recording_id=$2 AND seq=$3)").bind(staging).bind(id).bind(sequence).fetch_one(&mut *tx).await?;
        if !issued || !staging.starts_with("incoming/recordings/") {
            return Err(ConsoleError::conflict());
        }
        if row.claim_kind.as_deref() == Some("purge") {
            // Being purged, live or expired: the chunk is going away.
            return Err(ConsoleError::not_found());
        }
        if row.claim_kind.is_some() && row.live {
            tx.commit().await?;
            return Ok(Publish::Busy);
        }
        let claim = Uuid::now_v7();
        // Taking over an expired publish claim: the first holder's copy may still land, so the
        // purge must not take the row before that claim's quarantine ends, whatever happens to
        // this claim (nothing ever lowers `purge_not_before`).
        sqlx::query("UPDATE console.recording SET claim=$3, claim_kind='publish', claim_until = clock_timestamp() + make_interval(secs => $4), \
            purge_not_before = CASE WHEN claim_kind = 'publish' AND claim_until IS NOT NULL \
                THEN GREATEST(COALESCE(purge_not_before, '-infinity'::timestamptz), claim_until + make_interval(secs => $5)) \
                ELSE purge_not_before END \
            WHERE recording_id=$1 AND seq=$2").bind(id).bind(sequence).bind(claim).bind(self.timing.lease.as_secs_f64()).bind(self.timing.quarantine.as_secs_f64()).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(Publish::Mine(
            Chunk {
                bytes: row.bytes,
                sha256: row.sha256,
                state: row.state,
                object_key: row.object_key,
            },
            claim,
            claimed_at,
        ))
    }

    /// Object work and completion of a claimed completion. No transaction is open during store
    /// calls; the claim is renewed while it runs, and the work stops before its next store call
    /// once the lease is lost (the claim is then left for the purge or a retry).
    #[allow(clippy::too_many_arguments)]
    async fn publish_work(
        &self,
        gate: &GatewayCtx,
        id: Uuid,
        sequence: i32,
        staging: &str,
        chunk: Chunk,
        claim: Uuid,
        claimed_at: Instant,
    ) -> Result<RecordingRegisterResponse, ConsoleError> {
        let store = self.deps.store.as_ref().ok_or_else(ConsoleError::storage)?;
        let t = self.timing;
        let renewal = {
            let (db, cx) = (self.deps.db.clone(), gate.cx.clone());
            Renewal::start(claimed_at, t.lease, t.grace, t.renew_every, move || {
                let (db, cx) = (db.clone(), cx.clone());
                Box::pin(async move { renew(&db, &cx, id, sequence, claim, t.lease).await })
            })
        };
        let size = u64::try_from(chunk.bytes).ok();
        // `Err(Stop::Lost)`: leave the claim. `Err(Stop::Failed(e, how))`: end it.
        let work = async {
            let live = || {
                if renewal.is_lost() {
                    Err(Stop::Lost)
                } else {
                    Ok(())
                }
            };
            let fail = |e: ConsoleError| Stop::Failed(e, Release::Clear);
            // A store call after the copy was sent: its outcome may still land.
            let uncertain = |e: ConsoleError| Stop::Failed(e, Release::Expire);
            live()?;
            let staged = store.head(staging).await.map_err(|e| fail(e.into()))?;
            live()?;
            if staged != size
                || hex(store.sha256(staging).await.map_err(|e| fail(e.into()))?) != chunk.sha256
            {
                return Err(Stop::Failed(
                    ConsoleError::new(
                        409,
                        "recording_conflict",
                        "Staging object size or SHA-256 does not match registration.",
                    ),
                    Release::Clear,
                ));
            }
            live()?;
            if let Some(bytes) = store
                .head(&chunk.object_key)
                .await
                .map_err(|e| fail(e.into()))?
            {
                // A previous copy may have succeeded before its ready update committed.
                live()?;
                if Some(bytes) != size
                    || hex(store
                        .sha256(&chunk.object_key)
                        .await
                        .map_err(|e| fail(e.into()))?)
                        != chunk.sha256
                {
                    return Err(Stop::Failed(ConsoleError::conflict(), Release::ClearAudit));
                }
            } else {
                store
                    .copy(staging, &chunk.object_key)
                    .await
                    .map_err(|e| uncertain(e.into()))?;
                // Verify the copy as well: staging may change between separate HEAD/hash calls.
                live()?;
                let copied = store
                    .head(&chunk.object_key)
                    .await
                    .map_err(|e| uncertain(e.into()))?;
                live()?;
                if copied != size
                    || hex(store
                        .sha256(&chunk.object_key)
                        .await
                        .map_err(|e| uncertain(e.into()))?)
                        != chunk.sha256
                {
                    // The claim is still held (checked just above): a copy of other bytes is ours
                    // to remove, so a retry does not meet it as a conflicting final object.
                    live()?;
                    store
                        .delete(&chunk.object_key)
                        .await
                        .map_err(|e| uncertain(e.into()))?;
                    return Err(Stop::Failed(ConsoleError::conflict(), Release::Clear));
                }
            }
            live()
        };
        let outcome = work.await;
        let lost = renewal.is_lost();
        drop(renewal);
        match outcome {
            Ok(()) if !lost => {
                let mut tx = Tx::begin(&self.deps.db, SCHEMA, &gate.cx).await?;
                let done = sqlx::query("UPDATE console.recording SET state='ready', completed_at=$4, claim=NULL, claim_kind=NULL, claim_until=NULL WHERE recording_id=$1 AND seq=$2 AND claim=$3").bind(id).bind(sequence).bind(claim).bind(gate.cx.now()).execute(&mut *tx).await?.rows_affected();
                tx.commit().await?;
                if done == 1 {
                    Ok(reply(RecordingState::Ready))
                } else {
                    self.settled_answer(&gate.cx, id, sequence).await
                }
            }
            Ok(()) | Err(Stop::Lost) => Err(ConsoleError::storage()),
            Err(Stop::Failed(error, how)) => {
                if let Err(release_error) = self.release_claim(gate, id, sequence, claim, how).await
                {
                    tracing::warn!(error = %release_error, "releasing a recording claim failed");
                }
                Err(error)
            }
        }
    }

    /// Ends a failed completion's claim in one short transaction: clears it (optionally with the
    /// audit conflict), or expires it now, keeping it a publish claim, when a store write of ours
    /// may still land (the purge then waits out the quarantine; a retry takes it over at once).
    async fn release_claim(
        &self,
        gate: &GatewayCtx,
        id: Uuid,
        sequence: i32,
        claim: Uuid,
        how: Release,
    ) -> Result<(), ConsoleError> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &gate.cx).await?;
        let sql = if how == Release::Expire {
            "UPDATE console.recording SET claim_until=clock_timestamp() WHERE recording_id=$1 AND seq=$2 AND claim=$3"
        } else {
            "UPDATE console.recording SET claim=NULL, claim_kind=NULL, claim_until=NULL WHERE recording_id=$1 AND seq=$2 AND claim=$3"
        };
        sqlx::query(sql)
            .bind(id)
            .bind(sequence)
            .bind(claim)
            .execute(&mut *tx)
            .await?;
        if how == Release::ClearAudit {
            self.conflict(&mut tx, gate, id, sequence).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The answer when a completion's own claim no longer matched: ready, gone or being purged,
    /// else unavailable.
    async fn settled_answer(
        &self,
        cx: &Ctx,
        id: Uuid,
        sequence: i32,
    ) -> Result<RecordingRegisterResponse, ConsoleError> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let row: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT state, claim_kind FROM console.recording WHERE recording_id=$1 AND seq=$2",
        )
        .bind(id)
        .bind(sequence)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        match row {
            Some((state, _)) if state == "ready" => Ok(reply(RecordingState::Ready)),
            None => Err(ConsoleError::not_found()),
            Some((_, Some(kind))) if kind == "purge" => Err(ConsoleError::not_found()),
            Some(_) => Err(ConsoleError::storage()),
        }
    }

    /// Deletes chunks that ended before `cutoff`, and their objects, except those of the
    /// `held` threads (legal holds, ADR-0019). Failed deletions retain the rows for retry.
    /// Recording bindings remain as tombstones so a purged recording id cannot be rebound.
    /// # Errors
    /// Non-system caller, unavailable storage or database failure.
    pub async fn purge_recordings(
        &self,
        cx: &Ctx,
        cutoff: Timestamp,
        held: &[Uuid],
    ) -> Result<u64, ConsoleError> {
        self.purge_chunks(cx, Some(cutoff), None, held).await
    }

    /// Deletes every chunk of the given threads and its objects, whatever its age (the Threads
    /// erasure of a transcript, ADR-0019). Same retention rules for failures and bindings as
    /// [`purge_recordings`](Self::purge_recordings).
    /// # Errors
    /// Non-system caller, unavailable storage or database failure.
    pub async fn purge_recordings_of(
        &self,
        cx: &Ctx,
        thread_ids: &[Uuid],
    ) -> Result<u64, ConsoleError> {
        if thread_ids.is_empty() {
            if !cx.principal().is_system() {
                return Err(ConsoleError::forbidden());
            }
            return Ok(0);
        }
        self.purge_chunks(cx, None, Some(thread_ids), &[]).await
    }

    async fn purge_chunks(
        &self,
        cx: &Ctx,
        before: Option<Timestamp>,
        threads: Option<&[Uuid]>,
        held: &[Uuid],
    ) -> Result<u64, ConsoleError> {
        if !cx.principal().is_system() {
            return Err(ConsoleError::forbidden());
        }
        let Some(store) = &self.deps.store else {
            return Ok(0);
        };
        let mut purged = 0;
        loop {
            // Claim (short transaction): a row with no claim, an expired purge claim, or a publish
            // claim that expired more than QUARANTINE ago. A live publish claim is skipped.
            let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
            let row: Option<(Uuid, i32, String)> = sqlx::query_as(
                "SELECT recording_id, seq, object_key FROM console.recording \
                 WHERE ($1::timestamptz IS NULL OR ended_at < $1) \
                   AND ($2::uuid[] IS NULL OR thread_id = ANY($2)) \
                   AND NOT (thread_id = ANY($3)) \
                   AND (purge_not_before IS NULL OR purge_not_before <= clock_timestamp()) \
                   AND (claim IS NULL \
                        OR (claim_kind = 'purge' AND claim_until <= clock_timestamp()) \
                        OR (claim_kind = 'publish' \
                            AND claim_until <= clock_timestamp() - make_interval(secs => $4))) \
                 ORDER BY recording_id, seq LIMIT 1 FOR UPDATE SKIP LOCKED",
            )
            .bind(before)
            .bind(threads)
            .bind(held)
            .bind(self.timing.quarantine.as_secs_f64())
            .fetch_optional(&mut *tx)
            .await?;
            let Some((id, seq, key)) = row else {
                tx.commit().await?;
                break;
            };
            let claim = Uuid::now_v7();
            sqlx::query("UPDATE console.recording SET claim=$3, claim_kind='purge', claim_until = clock_timestamp() + make_interval(secs => $4) WHERE recording_id=$1 AND seq=$2").bind(id).bind(seq).bind(claim).bind(self.timing.lease.as_secs_f64()).execute(&mut *tx).await?;
            let keys: Vec<String> = sqlx::query_scalar(
                "SELECT staging_key FROM console.recording_upload WHERE recording_id=$1 AND seq=$2",
            )
            .bind(id)
            .bind(seq)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            // Object deletes with no transaction open. A failure keeps the row and its claim; the
            // claim expires and the next purge tries again.
            store.delete(&key).await?;
            for key in keys {
                store.delete(&key).await?;
            }
            // Completion (short transaction).
            let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
            let mine: Option<i32> = sqlx::query_scalar("SELECT seq FROM console.recording WHERE recording_id=$1 AND seq=$2 AND claim=$3 FOR UPDATE").bind(id).bind(seq).bind(claim).fetch_optional(&mut *tx).await?;
            if mine.is_some() {
                sqlx::query(
                    "DELETE FROM console.recording_upload WHERE recording_id=$1 AND seq=$2",
                )
                .bind(id)
                .bind(seq)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "DELETE FROM console.recording WHERE recording_id=$1 AND seq=$2 AND claim=$3",
                )
                .bind(id)
                .bind(seq)
                .bind(claim)
                .execute(&mut *tx)
                .await?;
                purged += 1;
            }
            tx.commit().await?;
        }
        if let Some(threads) = threads {
            // The erasure is never reported done while a chunk of the threads remains: claimed,
            // quarantined, locked by an older release, or registered meanwhile.
            let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
            let left: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM console.recording WHERE thread_id = ANY($1))",
            )
            .bind(threads)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            if left {
                return Err(ConsoleError::storage());
            }
        }
        Ok(purged)
    }
}

enum Publish {
    Answer(RecordingRegisterResponse),
    Mine(Chunk, Uuid, Instant),
    Busy,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Release {
    Clear,
    ClearAudit,
    Expire,
}
enum Stop {
    /// The lease was lost: leave the claim.
    Lost,
    /// End the claim as `Release` says and answer with the error.
    Failed(ConsoleError, Release),
}
#[derive(FromRow)]
struct ClaimRow {
    bytes: i64,
    sha256: String,
    state: String,
    object_key: String,
    claim_kind: Option<String>,
    live: bool,
}

/// Extends the claim only while it has not expired (an expired claim is final).
async fn renew(
    db: &wrapt_db::Db,
    cx: &Ctx,
    id: Uuid,
    sequence: i32,
    claim: Uuid,
    lease: Duration,
) -> Result<bool, String> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
    let n = sqlx::query("UPDATE console.recording SET claim_until = clock_timestamp() + make_interval(secs => $4) WHERE recording_id=$1 AND seq=$2 AND claim=$3 AND claim_until > clock_timestamp()").bind(id).bind(sequence).bind(claim).bind(lease.as_secs_f64()).execute(&mut *tx).await.map_err(|e| e.to_string())?.rows_affected();
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(n == 1)
}

#[async_trait::async_trait]
impl wrapt_console_api::ConsoleService for ConsoleService {
    async fn purge_thread_recordings(
        &self,
        cx: &Ctx,
        thread_ids: &[Uuid],
    ) -> Result<u64, wrapt_console_api::ConsoleError> {
        self.purge_recordings_of(cx, thread_ids).await.map_err(|e| {
            if e.status() == 403 {
                wrapt_console_api::ConsoleError::Forbidden
            } else {
                wrapt_console_api::ConsoleError::Unavailable(e.code().to_owned())
            }
        })
    }
}
