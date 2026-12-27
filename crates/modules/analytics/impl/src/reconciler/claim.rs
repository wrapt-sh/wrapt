//! The durable claim of one archive part load (plan `db-external-calls-analytics` D2).
//!
//! The reconciler commits one `analytics.reconcile_claim` row (a holder, a lease) in a short
//! fenced transaction, inserts into ClickHouse with no transaction open, renews the lease while it
//! works, and deletes the row afterwards. The ownership rule is #482's:
//!
//! * every ClickHouse statement of a load carries the query-id prefix of its holder
//!   ([`query_prefix`]); the holder renews its lease with [`Renewal`], checks [`Session::ensure`]
//!   before every statement and races its work against the loss of the lease;
//! * an expired row is taken over by one conditional `UPDATE … WHERE holder = $old AND lease_until
//!   <= clock_timestamp()`; the new holder settles the old holder's prefix and deletes the row;
//! * a row is deleted `WHERE holder = $me` only after the holder's statements ended: after the
//!   insert answered, or after [`Session::release_failed`] found no query of the prefix left. A
//!   holder that cannot prove that leaves the row to expire.
//!
//! A part whose load was recovered is still recorded missing without `loaded_at`, so the next run
//! loads it again; the deduplication token is best effort (ADR-0060), and the derived reads
//! deduplicate events by `uuid` (ADR-0061).

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;
use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::settle::settled;
use wrapt_core::Ctx;
use wrapt_db::lease::Renewal;
use wrapt_db::{Db, Tx};

use crate::SCHEMA;
use crate::service::unavailable;
use crate::sessions::lock::LeaseTiming;

/// How often a takeover looks at the old holder's queries before it leaves the row to expire.
const SETTLE_TRIES: usize = 8;
const SETTLE_PAUSE: Duration = Duration::from_millis(250);

/// The prefix of every ClickHouse query id of a holder.
pub(crate) fn query_prefix(holder: Uuid) -> String {
    format!("analytics-reconcile-{}-", holder.hyphenated())
}

/// The answer of the purge's wait: a load is in flight.
pub(crate) const IN_FLIGHT: &str = "an archive load is in flight";

fn lost() -> AnalyticsError {
    tracing::error!("the archive load lost its claim; the work was dropped");
    AnalyticsError::Internal
}

/// One holder's execution: its renewed lease and its tagged ClickHouse handle.
pub(super) struct Session {
    db: Db,
    cx: Ctx,
    /// The untagged handle: the settling `KILL` and the lookups.
    plain: ClickHouse,
    /// Every statement of the holder goes through this one.
    pub(super) ch: ClickHouse,
    pub(super) holder: Uuid,
    id: Uuid,
    timing: LeaseTiming,
    renewal: Renewal,
}

impl Session {
    /// Commits the claim of one part load in a short fenced transaction and starts its renewal.
    ///
    /// # Errors
    /// `Disabled` while the purge fence is set, a store failure.
    pub(super) async fn claim(
        db: &Db,
        cx: &Ctx,
        plain: &ClickHouse,
        batch: Uuid,
        part: &str,
        timing: LeaseTiming,
    ) -> Result<Self, AnalyticsError> {
        let (id, holder) = (Uuid::now_v7(), Uuid::now_v7());
        let claimed_at = Instant::now();
        let mut tx = crate::fence::begin_write(db, cx).await?;
        let inserted = sqlx::query(
            "INSERT INTO analytics.reconcile_claim (id, holder, batch_id, part, claimed_at, lease_until)
             VALUES ($1, $2, $3, $4, clock_timestamp(),
                     clock_timestamp() + $5::float8 * interval '1 second')",
        )
        .bind(id)
        .bind(holder)
        .bind(batch)
        .bind(part)
        .bind(timing.lease.as_secs_f64())
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            let _ = tx.rollback().await;
            return Err(unavailable(e));
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(Self::start(db, cx, plain, id, holder, claimed_at, timing))
    }

    fn start(
        db: &Db,
        cx: &Ctx,
        plain: &ClickHouse,
        id: Uuid,
        holder: Uuid,
        claimed_at: Instant,
        timing: LeaseTiming,
    ) -> Self {
        let renewal = {
            let (db, cx) = (db.clone(), cx.clone());
            Renewal::start(
                claimed_at,
                timing.lease,
                timing.grace,
                timing.renew_every,
                move || {
                    let (db, cx) = (db.clone(), cx.clone());
                    Box::pin(async move { renew(&db, &cx, id, holder, timing.lease).await })
                },
            )
        };
        Self {
            db: db.clone(),
            cx: cx.clone(),
            plain: plain.clone(),
            ch: plain.tagged(&query_prefix(holder)),
            holder,
            id,
            timing,
            renewal,
        }
    }

    /// Fails when the lease is lost: the holder sends nothing more.
    pub(super) fn ensure(&self) -> Result<(), AnalyticsError> {
        if self.renewal.is_lost() {
            return Err(lost());
        }
        Ok(())
    }

    /// Runs `work`, stopping at once when the lease is lost.
    pub(super) async fn guard<T>(
        &self,
        work: impl Future<Output = Result<T, AnalyticsError>>,
    ) -> Result<T, AnalyticsError> {
        self.ensure()?;
        tokio::select! {
            biased;
            () = self.renewal.lost() => Err(lost()),
            result = work => result,
        }
    }

    /// Settles the queries of every holder the row still has to settle: the old holder and any
    /// earlier one that a cancelled or crashed recovery left unsettled (`unsettled`, persisted by
    /// the takeover itself). When that is not proven (`false`, an error, a lost lease) the row
    /// goes back to the old holder, expired, with the list intact, so the next recoverer settles
    /// the original prefixes again.
    async fn settle_old(&self, old: Uuid) -> Result<bool, AnalyticsError> {
        let settled = self.settle_unsettled(old).await;
        if !matches!(settled, Ok(true)) {
            self.hand_back(old).await;
        }
        settled
    }

    async fn settle_unsettled(&self, old: Uuid) -> Result<bool, AnalyticsError> {
        // fence-ok: a read of the holder's own row.
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx)
            .await
            .map_err(unavailable)?;
        let read: Result<Vec<Uuid>, _> = sqlx::query_scalar(
            "SELECT unnest(unsettled) FROM analytics.reconcile_claim WHERE id = $1 AND holder = $2",
        )
        .bind(self.id)
        .bind(self.holder)
        .fetch_all(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        let mut ids = read.map_err(unavailable)?;
        if !ids.contains(&old) {
            ids.push(old);
        }
        for id in ids {
            if !self.settle_old_prefix(id).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Gives the row back to `old` with an ended lease, only while it is still this holder's (a
    /// renewal or a release of this holder never touches it afterwards: both are `WHERE holder =
    /// $me`). A failure leaves the row to expire under this holder.
    async fn hand_back(&self, old: Uuid) {
        // fence-ok: the holder hands back its own row.
        let done = async {
            let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx)
                .await
                .map_err(unavailable)?;
            sqlx::query(
                "UPDATE analytics.reconcile_claim SET holder = $1, lease_until = clock_timestamp()
                  WHERE id = $2 AND holder = $3",
            )
            .bind(old)
            .bind(self.id)
            .bind(self.holder)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)
        }
        .await;
        if let Err(e) = done {
            tracing::warn!(holder = %old, error = %e, "an expired archive load claim could not be handed back; it expires");
        }
    }

    /// The settle itself, looking again a few times (a kill is asynchronous). `false` means a
    /// query of the old holder still runs.
    async fn settle_old_prefix(&self, old: Uuid) -> Result<bool, AnalyticsError> {
        for round in 0..SETTLE_TRIES {
            if round > 0 {
                tokio::time::sleep(SETTLE_PAUSE).await;
            }
            if crate::settle_hold::is_held(old) {
                // A test holds the old holder's settle at `false`.
                continue;
            }
            let answer = self
                .guard(async {
                    settled(&self.plain, &query_prefix(old)).await.map_err(|e| {
                        tracing::warn!(holder = %old, error = %e, "an expired archive load claim could not be settled");
                        AnalyticsError::Internal
                    })
                })
                .await?;
            if answer {
                return Ok(true);
            }
        }
        tracing::info!(holder = %old, "an expired archive load claim still has a query running; kept");
        Ok(false)
    }

    /// Deletes the holder's own row. Returns whether it was still the holder's.
    pub(super) async fn delete_row(&self) -> Result<bool, AnalyticsError> {
        // fence-ok: releasing the holder's own claim must work while a purge runs.
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx)
            .await
            .map_err(unavailable)?;
        let deleted =
            sqlx::query("DELETE FROM analytics.reconcile_claim WHERE id = $1 AND holder = $2")
                .bind(self.id)
                .bind(self.holder)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        Ok(deleted == 1)
    }

    /// After a failure, a lost lease or a drop: settles the holder's own queries (looking again
    /// every `settle_every` up to `settle_bound`) and deletes the row. A holder that cannot prove
    /// its statements ended, or lost its lease, leaves the row to expire: the next recoverer takes
    /// it over and settles.
    pub(super) async fn release_failed(&self) {
        let deadline = Instant::now() + self.timing.settle_bound;
        loop {
            match settled(&self.plain, &query_prefix(self.holder)).await {
                Ok(true) => break,
                Ok(false) => {
                    tracing::warn!(holder = %self.holder, "an archive load ended while a query of it still runs");
                }
                Err(e) => {
                    tracing::warn!(holder = %self.holder, error = %e, "an archive load could not be settled");
                }
            }
            if Instant::now() + self.timing.settle_every >= deadline {
                tracing::error!(holder = %self.holder, "an archive load's queries could not be settled in time; the claim stays and expires");
                return;
            }
            tokio::time::sleep(self.timing.settle_every).await;
        }
        if self.renewal.is_lost() {
            return;
        }
        if let Err(e) = self.delete_row().await {
            tracing::warn!(holder = %self.holder, error = %e, "the archive load claim could not be deleted; it expires");
        }
    }
}

/// A renewal: extends the lease only while it has not expired and the row is still the holder's.
async fn renew(db: &Db, cx: &Ctx, id: Uuid, holder: Uuid, lease: Duration) -> Result<bool, String> {
    // fence-ok: a renewal only extends the holder's own lease.
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
    let done = sqlx::query(
        "UPDATE analytics.reconcile_claim
            SET lease_until = clock_timestamp() + $3::float8 * interval '1 second'
          WHERE id = $1 AND holder = $2 AND lease_until > clock_timestamp()",
    )
    .bind(id)
    .bind(holder)
    .bind(lease.as_secs_f64())
    .execute(&mut *tx)
    .await;
    match done {
        Ok(done) => {
            tx.commit().await.map_err(|e| e.to_string())?;
            Ok(done.rows_affected() == 1)
        }
        Err(e) => {
            let _ = tx.rollback().await;
            Err(e.to_string())
        }
    }
}

/// What a holder keeps while it works. Dropped before [`Held::done`] (a cancelled load, a panic),
/// it settles and releases in a spawned task that keeps the renewal.
pub(super) struct Held {
    session: Option<Session>,
    release: bool,
}

impl Held {
    /// `release` false simulates a dead process (the test seam): nothing is released on a drop.
    pub(super) fn new(session: Session, release: bool) -> Self {
        Self {
            session: Some(session),
            release,
        }
    }

    pub(super) fn session(&self) -> &Session {
        // The session is only taken by `done` and the drop.
        self.session
            .as_ref()
            .unwrap_or_else(|| unreachable!("the session of a live holder"))
    }

    /// The work is over and released: nothing is left to do on a drop.
    pub(super) fn done(&mut self) {
        self.session = None;
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        if !self.release {
            return;
        }
        // A runtime is needed for the cleanup; without one the row expires.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            session.release_failed().await;
        });
    }
}

/// How many claim rows block a purge: without ClickHouse an expired row cannot be settled here and
/// does not count (the purge deletes it with the other rows).
///
/// # Errors
/// A store failure.
pub(crate) async fn remaining(db: &Db, cx: &Ctx, can_settle: bool) -> Result<i64, AnalyticsError> {
    // fence-ok: the purge itself reads it, after it set the fence.
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    let count = sqlx::query_scalar(
        "SELECT count(*) FROM analytics.reconcile_claim
          WHERE $1 OR lease_until > clock_timestamp()",
    )
    .bind(can_settle)
    .fetch_one(&mut *tx)
    .await;
    let _ = tx.rollback().await;
    count.map_err(unavailable)
}

/// Takes over each expired claim with no transaction open (the start of a reconcile run, the
/// plugin purge), settles the old holder's prefix and deletes the row. A row whose old holder
/// still has a query running, or that another recoverer won, stays.
///
/// # Errors
/// A store or ClickHouse failure; the row stays.
pub(crate) async fn recover_expired(
    db: &Db,
    ch: &ClickHouse,
    cx: &Ctx,
    timing: LeaseTiming,
) -> Result<(), AnalyticsError> {
    // fence-ok: recovery deletes a dead writer's row; the purge itself calls it.
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    let expired: Result<Vec<(Uuid, Uuid)>, _> = sqlx::query_as(
        "SELECT id, holder FROM analytics.reconcile_claim
          WHERE lease_until <= clock_timestamp() ORDER BY claimed_at, id",
    )
    .fetch_all(&mut *tx)
    .await;
    let _ = tx.rollback().await;
    for (id, old) in expired.map_err(unavailable)? {
        let holder = Uuid::now_v7();
        let claimed_at = Instant::now();
        // fence-ok: recovery deletes a dead writer's row; the purge itself calls it.
        let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
        let taken = sqlx::query(
            "UPDATE analytics.reconcile_claim
                SET holder = $3, unsettled = array_append(array_remove(unsettled, $2), $2),
                    claimed_at = clock_timestamp(),
                    lease_until = clock_timestamp() + $4::float8 * interval '1 second'
              WHERE id = $1 AND holder = $2 AND lease_until <= clock_timestamp()",
        )
        .bind(id)
        .bind(old)
        .bind(holder)
        .bind(timing.lease.as_secs_f64())
        .execute(&mut *tx)
        .await;
        let taken = match taken {
            Ok(done) => done.rows_affected() == 1,
            Err(e) => {
                let _ = tx.rollback().await;
                return Err(unavailable(e));
            }
        };
        tx.commit().await.map_err(unavailable)?;
        if !taken {
            continue;
        }
        let session = Session::start(db, cx, ch, id, holder, claimed_at, timing);
        if session.settle_old(old).await? {
            session.delete_row().await?;
        }
    }
    Ok(())
}
