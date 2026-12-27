//! The archive flush on a durable claim (plan `revenue-archive-dict-claim`, ADR-0074 section 7,
//! database audit P4).
//!
//! A flush run commits a claim row in a short, fenced transaction: it takes the queued lines of
//! `revenue.archive_outbox`, groups them by source, kind and UTC hour, gives each group a fresh
//! object key (`{kind}-{group id}`, never a row id) and stamps the lines with the claim id and
//! their key (`flush_id`, `flush_key`). The objects are then put with no Postgres transaction
//! open. The claim's groups are uploaded by one task that renews the lease while a put is
//! pending and acknowledges each group in a second short transaction (the group's lines and,
//! with the last group, the claim are deleted).
//!
//! A put that fails is an uncertain outcome: the store may have kept the object and lost its
//! answer. The task therefore keeps renewing the lease and retries the same put (same key, same
//! bytes) with a growing wait until one succeeds, the purge fence is set (it then deletes the
//! key and expires the claim) or the claim is gone (taken over). The lease stays live until the
//! object's final content is established, so the purge keeps failing meanwhile. The
//! acknowledgement and the clean-up retry database errors for at most one lease.
//!
//! The run is bounded, the task is not: the run waits for the task only until its deadline and
//! then returns an error while the task goes on in the background. Only one claim is live at a
//! time: new lines are claimed only when no claim has a live lease. A claim whose lease has
//! expired is taken over: its lines are re-stamped and its objects are written again under the
//! same keys with the same bytes.
//!
//! A line whose `flush_id` names no claim row counts as queued (an older release's purge deletes
//! claims without knowing them). The plugin purge fails while a claim's lease is live.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, Tx};
use wrapt_revenue_api::RevenueError;

use crate::SCHEMA;
use crate::archive::{FLUSH_BATCH, FlushTiming, RawArchive, ZSTD_LEVEL, object_key};
use crate::fence;
use crate::service::{Service, unavailable};

/// Why a flush run ended without finishing.
#[derive(Debug)]
pub(crate) enum FlushError {
    /// The purge fence is set: the plugin is being purged, the job ends and does not retry.
    Disabled,
    /// A store or the archive failed; the claim stays and the run is retried.
    Failed(String),
}

impl FlushError {
    fn failed(e: impl std::fmt::Display) -> Self {
        Self::Failed(e.to_string())
    }
}

impl From<RevenueError> for FlushError {
    fn from(e: RevenueError) -> Self {
        match e {
            RevenueError::Disabled => Self::Disabled,
            other => Self::Failed(other.reason().to_owned()),
        }
    }
}

impl std::fmt::Display for FlushError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled => f.write_str("the revenue plugin is being purged"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

fn store(e: impl std::fmt::Display) -> FlushError {
    FlushError::from(unavailable(e))
}

/// What a run and its upload tasks need, owned so that a task can outlive the run.
#[derive(Clone)]
struct Env {
    db: Db,
    archive: Arc<dyn RawArchive>,
    cx: Ctx,
    timing: FlushTiming,
}

/// One queued line as the claim transaction reads it (no body).
type Queued = (Uuid, Uuid, String, String, Timestamp);

impl Service {
    /// One flush run: expired raw batch claims are reconciled, expired flush claims are recovered,
    /// then one new claim is taken and uploaded. Returns the lines acknowledged.
    pub(crate) async fn flush_run(
        &self,
        cx: &Ctx,
        timing: FlushTiming,
    ) -> Result<usize, FlushError> {
        let started = Instant::now();
        let deadline = started + timing.budget;
        // Claims whose lease ran out are settled first, so the lines of an abandoned batch are
        // released below. A failure only leaves those lines held until the next run.
        if let Some(ch) = &self.deps.clickhouse {
            let settled = crate::raw::claim::reconcile_expired(
                &self.deps.db,
                ch,
                &self.deps.clock,
                crate::raw::claim::Filter::All,
            )
            .await;
            if settled > 0 {
                tracing::info!(
                    settled,
                    "revenue archive flush: expired raw batch claims released"
                );
            }
        }
        let env = Env {
            db: self.deps.db.clone(),
            archive: self.deps.archive.clone(),
            cx: cx.clone(),
            timing,
        };
        let mut total = 0;
        for old in expired_claims(&env).await? {
            if Instant::now() >= deadline {
                return Err(FlushError::failed("the flush budget is spent"));
            }
            if let Some(claim) = take_over(&env, old).await? {
                total += upload(&env, claim, deadline).await?;
            }
        }
        if Instant::now() >= deadline {
            return Err(FlushError::failed("the flush budget is spent"));
        }
        if let Some(claim) = claim_new(&env).await? {
            total += upload(&env, claim, deadline).await?;
        }
        Ok(total)
    }
}

async fn begin_fenced(env: &Env) -> Result<Tx, FlushError> {
    let mut tx = Tx::begin(&env.db, SCHEMA, &env.cx).await.map_err(store)?;
    fence::ensure_open(&mut tx).await?;
    Ok(tx)
}

/// The ids of the claims whose lease has ended, oldest first (a short read transaction).
async fn expired_claims(env: &Env) -> Result<Vec<Uuid>, FlushError> {
    let mut tx = Tx::begin(&env.db, SCHEMA, &env.cx).await.map_err(store)?;
    let ids = sqlx::query_scalar(
        "SELECT id FROM revenue.archive_flush WHERE lease_until <= clock_timestamp() \
         ORDER BY lease_until, id",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    Ok(ids)
}

fn lease_seconds(env: &Env) -> f64 {
    env.timing.lease.as_secs_f64()
}

async fn insert_claim(tx: &mut Tx, env: &Env, claim: Uuid) -> Result<(), FlushError> {
    sqlx::query(
        "INSERT INTO revenue.archive_flush (id, claimed_at, lease_until) \
         VALUES ($1, clock_timestamp(), clock_timestamp() + $2::float8 * interval '1 second')",
    )
    .bind(claim)
    .bind(lease_seconds(env))
    .execute(&mut **tx)
    .await
    .map_err(store)?;
    Ok(())
}

/// Claims up to [`FLUSH_BATCH`] queued lines (D2.2): fenced and short, no line body read. Takes
/// nothing while any claim has a live lease.
async fn claim_new(env: &Env) -> Result<Option<Uuid>, FlushError> {
    let mut tx = begin_fenced(env).await?;
    // One live claim at a time (no pile-up of stuck tasks); the lock orders two claimers.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('revenue.archive_flush'))")
        .execute(&mut *tx)
        .await
        .map_err(store)?;
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM revenue.archive_flush WHERE lease_until > clock_timestamp())",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(store)?;
    if live {
        tx.rollback().await.map_err(store)?;
        return Ok(None);
    }
    let rows: Vec<Queued> = sqlx::query_as(
        "SELECT o.id, o.source_id, s.warehouse_id, o.kind, o.created_at
         FROM revenue.archive_outbox o JOIN revenue.source s ON s.id = o.source_id
         WHERE (o.flush_id IS NULL OR NOT EXISTS (SELECT 1 FROM revenue.archive_flush f WHERE f.id = o.flush_id))
           AND NOT EXISTS (SELECT 1 FROM revenue.raw_batch b WHERE b.id = o.batch_id)
         ORDER BY o.source_id, o.kind, o.created_at, o.id
         LIMIT $1 FOR UPDATE OF o SKIP LOCKED",
    )
    .bind(FLUSH_BATCH)
    .fetch_all(&mut *tx)
    .await
    .map_err(store)?;
    if rows.is_empty() {
        tx.rollback().await.map_err(store)?;
        return Ok(None);
    }
    // One object per source, kind and hour; the rows are in that order. Each group gets a fresh
    // id, so no key equals one an older release derives from a row id.
    let mut group_of: HashMap<(Uuid, String, String), String> = HashMap::new();
    let mut ids: Vec<Uuid> = Vec::with_capacity(rows.len());
    let mut keys: Vec<String> = Vec::with_capacity(rows.len());
    for (id, source, warehouse_id, kind, created) in &rows {
        let z = created.as_jiff().to_zoned(jiff::tz::TimeZone::UTC);
        let hour = format!("{}-{}-{}T{}", z.year(), z.month(), z.day(), z.hour());
        let key = group_of
            .entry((*source, kind.clone(), hour))
            .or_insert_with(|| object_key(warehouse_id, *created, kind, Uuid::now_v7()))
            .clone();
        ids.push(*id);
        keys.push(key);
    }
    let claim = Uuid::now_v7();
    insert_claim(&mut tx, env, claim).await?;
    sqlx::query(
        "UPDATE revenue.archive_outbox o SET flush_id = $1, flush_key = t.key \
         FROM unnest($2::uuid[], $3::text[]) AS t(id, key) WHERE o.id = t.id",
    )
    .bind(claim)
    .bind(&ids)
    .bind(&keys)
    .execute(&mut *tx)
    .await
    .map_err(store)?;
    tx.commit().await.map_err(store)?;
    Ok(Some(claim))
}

/// Takes over an expired claim (D2.4): a conditional delete, so one flusher wins. The lines move
/// to a new claim with their keys unchanged; a claim without lines is just gone.
async fn take_over(env: &Env, old: Uuid) -> Result<Option<Uuid>, FlushError> {
    let mut tx = begin_fenced(env).await?;
    let gone: Option<Uuid> = sqlx::query_scalar(
        "DELETE FROM revenue.archive_flush WHERE id = $1 AND lease_until <= clock_timestamp() \
         RETURNING id",
    )
    .bind(old)
    .fetch_optional(&mut *tx)
    .await
    .map_err(store)?;
    if gone.is_none() {
        tx.rollback().await.map_err(store)?;
        return Ok(None);
    }
    let claim = Uuid::now_v7();
    let moved = sqlx::query("UPDATE revenue.archive_outbox SET flush_id = $1 WHERE flush_id = $2")
        .bind(claim)
        .bind(old)
        .execute(&mut *tx)
        .await
        .map_err(store)?
        .rows_affected();
    if moved == 0 {
        tx.commit().await.map_err(store)?;
        return Ok(None);
    }
    insert_claim(&mut tx, env, claim).await?;
    tx.commit().await.map_err(store)?;
    Ok(Some(claim))
}

/// The wait before try `attempt + 1`: `retry_min`, doubling up to `retry_max`.
fn backoff(env: &Env, attempt: u32) -> Duration {
    let factor = 2u32.saturating_pow(attempt.min(16));
    env.timing
        .retry_min
        .saturating_mul(factor)
        .min(env.timing.retry_max)
}

/// Uploads every group of a claim, one at a time; returns the lines acknowledged. The work runs
/// in a task that outlives the run (`detach`), and the run waits for it only until `deadline`.
async fn upload(env: &Env, claim: Uuid, deadline: Instant) -> Result<usize, FlushError> {
    let work = Box::pin(upload_groups(env.clone(), claim));
    let spent = || FlushError::failed("the flush budget is spent");
    if env.timing.detach {
        // The task goes on (renewing, retrying) when the run is cancelled or its budget is spent.
        let task = tokio::spawn(work);
        match tokio::time::timeout_at(deadline.into(), task).await {
            Ok(joined) => {
                joined.map_err(|e| FlushError::failed(format!("the upload task ended: {e}")))?
            }
            Err(_) => Err(spent()),
        }
    } else {
        // Inline: dropping the run is the crash the recovery tests use.
        match tokio::time::timeout_at(deadline.into(), work).await {
            Ok(done) => done,
            Err(_) => Err(spent()),
        }
    }
}

async fn upload_groups(env: Env, claim: Uuid) -> Result<usize, FlushError> {
    let keys: Vec<String> = {
        let mut tx = Tx::begin(&env.db, SCHEMA, &env.cx).await.map_err(store)?;
        let keys = sqlx::query_scalar(
            "SELECT flush_key FROM revenue.archive_outbox WHERE flush_id = $1 \
             GROUP BY flush_key ORDER BY min(created_at), flush_key",
        )
        .bind(claim)
        .fetch_all(&mut *tx)
        .await
        .map_err(store)?;
        tx.rollback().await.map_err(store)?;
        keys
    };
    let mut renewer = Renewer::new(&env, claim);
    let mut total = 0;
    for key in keys {
        let (object, lines) = read_group(&env, claim, &key).await?;
        total += put_and_acknowledge(&mut renewer, &key, object, lines).await?;
    }
    Ok(total)
}

/// The compressed NDJSON object of a group and its number of lines (a short read transaction).
async fn read_group(env: &Env, claim: Uuid, key: &str) -> Result<(Vec<u8>, usize), FlushError> {
    let mut tx = Tx::begin(&env.db, SCHEMA, &env.cx).await.map_err(store)?;
    let lines: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT line FROM revenue.archive_outbox WHERE flush_id = $1 AND flush_key = $2 \
         ORDER BY created_at, id",
    )
    .bind(claim)
    .bind(key)
    .fetch_all(&mut *tx)
    .await
    .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    if lines.is_empty() {
        return Err(FlushError::failed("the claim was taken over"));
    }
    let mut body = Vec::new();
    for line in &lines {
        body.extend(serde_json::to_vec(line).map_err(FlushError::failed)?);
        body.push(b'\n');
    }
    let object =
        zstd::stream::encode_all(body.as_slice(), ZSTD_LEVEL).map_err(FlushError::failed)?;
    Ok((object, lines.len()))
}

type Renewal<'a> = Pin<Box<dyn Future<Output = Result<bool, FlushError>> + Send + 'a>>;

/// Drives futures while it renews the claim's lease on a ticker. A renewal that finds no claim
/// row (taken over) sets `lost`; a renewal that fails is only logged.
struct Renewer<'a> {
    env: &'a Env,
    claim: Uuid,
    ticker: tokio::time::Interval,
    lost: bool,
}

impl<'a> Renewer<'a> {
    fn new(env: &'a Env, claim: Uuid) -> Self {
        let mut ticker = tokio::time::interval_at(
            tokio::time::Instant::now() + env.timing.renew_every,
            env.timing.renew_every,
        );
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Self {
            env,
            claim,
            ticker,
            lost: false,
        }
    }

    /// Awaits `fut` and renews the lease meanwhile.
    async fn drive<F: Future>(&mut self, fut: F) -> F::Output {
        let Self {
            env,
            claim,
            ticker,
            lost,
        } = self;
        let (env, claim): (&Env, Uuid) = (env, *claim);
        tokio::pin!(fut);
        let mut renewing: Option<Renewal<'_>> = None;
        loop {
            tokio::select! {
                out = &mut fut => return out,
                _ = ticker.tick(), if renewing.is_none() && !*lost => {
                    renewing = Some(Box::pin(renew(env, claim)));
                }
                renewed = async {
                    match renewing.as_mut() {
                        Some(pending) => pending.await,
                        None => std::future::pending().await,
                    }
                }, if renewing.is_some() => {
                    renewing = None;
                    match renewed {
                        Ok(true) => {}
                        // Taken over: the new holder renews and writes the same key and bytes.
                        Ok(false) => *lost = true,
                        Err(e) => tracing::warn!(
                            error = %e,
                            "revenue archive flush: the lease was not renewed"
                        ),
                    }
                }
            }
        }
    }

    async fn pause(&mut self, wait: Duration) {
        self.drive(tokio::time::sleep(wait)).await;
    }

    fn taken_over() -> FlushError {
        FlushError::failed("the claim was taken over")
    }
}

/// Puts one group with no transaction open and no local timeout, then acknowledges. An error of
/// the put is an uncertain outcome (the store may have kept the object): the same put is tried
/// again, with the lease renewed, until it succeeds, the purge fence is set or the claim is gone.
async fn put_and_acknowledge(
    r: &mut Renewer<'_>,
    key: &str,
    object: Vec<u8>,
    lines: usize,
) -> Result<usize, FlushError> {
    let env = r.env;
    let mut attempt = 0u32;
    loop {
        match r.drive(env.archive.put(key, object.clone())).await {
            Ok(()) => break,
            Err(e) => tracing::warn!(
                error = %e,
                "revenue archive flush: a put failed, its outcome is uncertain; trying again"
            ),
        }
        if r.lost {
            return Err(Renewer::taken_over());
        }
        r.pause(backoff(env, attempt)).await;
        attempt = attempt.saturating_add(1);
        if r.lost {
            return Err(Renewer::taken_over());
        }
        if fence_set(env).await == Some(true) {
            return Err(fenced_cleanup(r, key).await);
        }
    }
    let claim = r.claim;
    match with_db_retry(r, || acknowledge_once(env, claim, key, lines)).await? {
        Ack::Done(n) => Ok(n),
        Ack::TakenOver => Err(Renewer::taken_over()),
        Ack::Fenced => Err(fenced_cleanup(r, key).await),
    }
}

/// Whether the purge fence is set (`None` when it could not be read).
async fn fence_set(env: &Env) -> Option<bool> {
    let mut tx = Tx::begin(&env.db, SCHEMA, &env.cx).await.ok()?;
    let set = fence::is_set(&mut tx).await.ok()?;
    tx.rollback().await.ok()?;
    Some(set)
}

/// A purge started while the put was pending. One of an older release does not know claims and
/// may already have emptied the bucket: the object is ours to remove, however long the store
/// takes, and then the claim is expired. The answer is `Disabled`, or the failure.
async fn fenced_cleanup(r: &mut Renewer<'_>, key: &str) -> FlushError {
    let env = r.env;
    let mut attempt = 0u32;
    loop {
        match r.drive(env.archive.delete(key)).await {
            Ok(()) => break,
            Err(e) => tracing::warn!(
                error = %e,
                "revenue archive flush: the object was not deleted; trying again"
            ),
        }
        if r.lost {
            return Renewer::taken_over();
        }
        r.pause(backoff(env, attempt)).await;
        attempt = attempt.saturating_add(1);
        if r.lost {
            return Renewer::taken_over();
        }
    }
    let claim = r.claim;
    match with_db_retry(r, || expire_once(env, claim)).await {
        Ok(()) => FlushError::Disabled,
        Err(e) => e,
    }
}

/// A database error of a step that is tried again.
struct Retry(String);

fn db(e: impl std::fmt::Display) -> Retry {
    Retry(e.to_string())
}

/// Runs a short database step, again after a growing wait while it fails and renewing meanwhile,
/// for at most one lease; then it gives up (the lease expires and a recovery writes the same key).
async fn with_db_retry<T, F, Fut>(r: &mut Renewer<'_>, mut step: F) -> Result<T, FlushError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, Retry>>,
{
    let env = r.env;
    let started = Instant::now();
    let mut attempt = 0u32;
    loop {
        match r.drive(step()).await {
            Ok(done) => return Ok(done),
            Err(Retry(why)) => {
                if started.elapsed() >= env.timing.lease {
                    return Err(FlushError::failed(why));
                }
                tracing::warn!(
                    error = %why,
                    "revenue archive flush: a database step failed; trying again"
                );
            }
        }
        r.pause(backoff(env, attempt)).await;
        attempt = attempt.saturating_add(1);
    }
}

/// Extends the lease; `false` when no claim row is left (taken over). Renewal does not stop at the
/// purge fence: a live holder keeps the purge failing until its put has answered.
async fn renew(env: &Env, claim: Uuid) -> Result<bool, FlushError> {
    let mut tx = Tx::begin(&env.db, SCHEMA, &env.cx).await.map_err(store)?;
    if fence::is_set(&mut tx).await.map_err(store)? {
        tracing::info!("revenue archive flush: renewing a lease while the purge fence is set");
    }
    let renewed = sqlx::query(
        "UPDATE revenue.archive_flush \
         SET lease_until = clock_timestamp() + $2::float8 * interval '1 second' WHERE id = $1",
    )
    .bind(claim)
    .bind(lease_seconds(env))
    .execute(&mut *tx)
    .await
    .map_err(store)?
    .rows_affected();
    tx.commit().await.map_err(store)?;
    Ok(renewed == 1)
}

/// Ends the claim's lease now (after the object of a fenced flush is deleted).
async fn expire_once(env: &Env, claim: Uuid) -> Result<(), Retry> {
    // Not behind `fence::ensure_open`: the fence is set here, and ending a lease is the clean-up.
    let mut tx = Tx::begin(&env.db, SCHEMA, &env.cx).await.map_err(db)?;
    sqlx::query("UPDATE revenue.archive_flush SET lease_until = clock_timestamp() WHERE id = $1")
        .bind(claim)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(())
}

enum Ack {
    Done(usize),
    /// The purge fence is set: the object is to be deleted instead.
    Fenced,
    TakenOver,
}

/// The acknowledgement (D2.5): deletes the group's lines and, with the last group, the claim.
async fn acknowledge_once(env: &Env, claim: Uuid, key: &str, lines: usize) -> Result<Ack, Retry> {
    let mut tx = Tx::begin(&env.db, SCHEMA, &env.cx).await.map_err(db)?;
    if fence::is_set(&mut tx).await.map_err(db)? {
        tx.rollback().await.map_err(db)?;
        return Ok(Ack::Fenced);
    }
    let deleted =
        sqlx::query("DELETE FROM revenue.archive_outbox WHERE flush_id = $1 AND flush_key = $2")
            .bind(claim)
            .bind(key)
            .execute(&mut *tx)
            .await
            .map_err(db)?
            .rows_affected();
    if deleted == 0 {
        tx.rollback().await.map_err(db)?;
        return Ok(Ack::TakenOver);
    }
    let more: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM revenue.archive_outbox WHERE flush_id = $1)",
    )
    .bind(claim)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if !more {
        sqlx::query("DELETE FROM revenue.archive_flush WHERE id = $1")
            .bind(claim)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    tx.commit().await.map_err(db)?;
    Ok(Ack::Done(usize::try_from(deleted).unwrap_or(lines)))
}
