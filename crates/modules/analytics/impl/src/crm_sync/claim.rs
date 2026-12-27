//! The durable claim of a CRM sync writer (plan `db-external-calls-analytics` D1).
//!
//! A run of `analytics.crm_sync` or the CRM plugin purge's cleanup commits one
//! `analytics.crm_sync_claim` row (a holder, a lease) in a short transaction, writes to ClickHouse
//! with no transaction open, renews the lease while it works, and deletes the row in a second
//! short transaction. The ownership rule is #482's:
//!
//! * every ClickHouse statement of an execution carries the query-id prefix of its holder
//!   ([`query_prefix`]); the holder renews its lease with [`Renewal`], checks [`Session::ensure`]
//!   before every statement and races its work against the loss of the lease;
//! * an expired row is taken over by one conditional `UPDATE … WHERE holder = $old AND lease_until
//!   <= clock_timestamp()`; the new holder settles the old holder's prefix, repairs, and then
//!   continues (a run) or deletes the row;
//! * a row is deleted `WHERE holder = $me` only after the holder's statements ended: after
//!   success, or after [`Session::release_failed`] found no query of the prefix left. A holder
//!   that cannot prove that leaves the row to expire.
//!
//! The release repair ([`Session::repair`]) makes two writers of an older release harmless: an
//! erasure that ignored claims (its keys are tombstoned again after the holder's writes landed)
//! and a cleanup that reset the cursor meanwhile (the tables are truncated again).

use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;
use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::settle::settled;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::lease::Renewal;
use wrapt_db::{Db, Tx, TxOptions};

use super::directory::{DIRECTORY_SYNC_CURSOR, rematerialise_all};
use super::{CRM_SYNC_CURSOR, LOCK_TIMEOUT, Table, erased_keys, lock_cursor, taken_over};
use crate::SCHEMA;
use crate::service::unavailable;
use crate::sessions::lock::LeaseTiming;

/// How often a claim looks again at a live row.
pub(super) const CLAIM_RETRY: Duration = Duration::from_secs(1);
/// How often an erasure looks again at a live claim while it keeps the cursor lock.
pub(crate) const ERASURE_POLL: Duration = Duration::from_millis(250);
/// How long an erasure waits for a live claim (today's statement timeout on the lock).
pub(crate) const ERASURE_BUDGET: Duration = Duration::from_secs(120);
/// How many times an erasure starts over after it recovered an expired claim.
pub(crate) const ERASURE_TAKEOVERS: usize = 3;
/// How often a takeover looks at the old holder's queries before it leaves the row to expire.
const SETTLE_TRIES: usize = 8;
const SETTLE_PAUSE: Duration = Duration::from_millis(250);

/// The prefix of every ClickHouse query id of a holder.
pub(crate) fn query_prefix(holder: Uuid) -> String {
    format!("analytics-crm-sync-{}-", holder.hyphenated())
}

/// The answer of a claim that must wait: another holder is live.
pub(crate) fn busy() -> AnalyticsError {
    AnalyticsError::Conflict("a CRM sync is in flight".to_owned())
}

fn lost() -> AnalyticsError {
    tracing::error!("the CRM sync lost its claim; the work was dropped");
    AnalyticsError::Internal
}

/// What takes the claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// A sync run: the claim is fenced (never starts while the Analytics purge fence is set).
    Run,
    /// The CRM plugin purge's cleanup: unfenced, and it resets the cursor in the claim
    /// transaction.
    Cleanup,
    /// The Directory purge's cleanup of the base dimensions: unfenced; it undoes the takeover in
    /// the claim transaction (the Directory cursor goes, the CRM cursor resets so the CRM sync
    /// writes the base dimensions again with a full export).
    DirectoryCleanup,
}

/// An expired holder this claim took over.
#[derive(Debug, Clone, Copy)]
pub(super) struct Taken {
    pub(super) old: Uuid,
    pub(super) cursor_seen: Option<Timestamp>,
}

/// A committed claim.
pub(super) struct Claimed {
    pub(super) holder: Uuid,
    pub(super) claimed_at: Instant,
    pub(super) taken: Option<Taken>,
}

enum Attempt {
    Claimed(Option<Taken>),
    /// Another holder is live.
    Live,
    /// The row changed under the attempt: look again.
    Again,
}

/// The claim transaction: `lock_cursor` (it also waits for an older release's run), then insert
/// the row, or take over an expired one. A live row makes it wait [`CLAIM_RETRY`] and look again,
/// up to `wait`.
///
/// # Errors
/// `Conflict` after `wait` (a CRM sync is in flight), `Disabled` while the purge fence is set (a
/// run), a store failure.
pub(super) async fn claim(
    db: &Db,
    cx: &Ctx,
    kind: Kind,
    timing: LeaseTiming,
    wait: Duration,
) -> Result<Claimed, AnalyticsError> {
    let holder = Uuid::now_v7();
    let deadline = Instant::now() + wait;
    loop {
        let claimed_at = Instant::now();
        let mut tx = Tx::begin_with(
            db,
            SCHEMA,
            cx,
            TxOptions {
                statement_timeout: Some(LOCK_TIMEOUT),
            },
        )
        .await
        .map_err(unavailable)?;
        match attempt(&mut tx, cx, kind, holder, timing).await {
            Ok(Attempt::Claimed(taken)) => {
                tx.commit().await.map_err(unavailable)?;
                return Ok(Claimed {
                    holder,
                    claimed_at,
                    taken,
                });
            }
            Ok(Attempt::Live) => {
                let _ = tx.rollback().await;
                if Instant::now() >= deadline {
                    return Err(busy());
                }
                tokio::time::sleep(CLAIM_RETRY).await;
            }
            Ok(Attempt::Again) => {
                let _ = tx.rollback().await;
                if Instant::now() >= deadline {
                    return Err(busy());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => {
                let _ = tx.rollback().await;
                return Err(e);
            }
        }
    }
}

async fn attempt(
    tx: &mut Tx,
    cx: &Ctx,
    kind: Kind,
    holder: Uuid,
    timing: LeaseTiming,
) -> Result<Attempt, AnalyticsError> {
    if kind == Kind::Run {
        crate::fence::ensure_open(tx).await?;
    }
    lock_cursor(tx, cx.now()).await?;
    if kind == Kind::DirectoryCleanup {
        sqlx::query("DELETE FROM analytics.job_cursor WHERE job = $1")
            .bind(DIRECTORY_SYNC_CURSOR)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
    }
    if matches!(kind, Kind::Cleanup | Kind::DirectoryCleanup) {
        // The reset moves here so that the holder never needs the cursor lock again.
        // A busy attempt rolls it back.
        sqlx::query(
            "UPDATE analytics.job_cursor SET cursor = NULL, updated_at = $2 WHERE job = $1",
        )
        .bind(CRM_SYNC_CURSOR)
        .bind(cx.now())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    let lease = timing.lease.as_secs_f64();
    let inserted = sqlx::query(
        "INSERT INTO analytics.crm_sync_claim (holder, cursor_seen, claimed_at, lease_until)
         SELECT $1::uuid, (SELECT updated_at FROM analytics.job_cursor WHERE job = $2),
                clock_timestamp(), clock_timestamp() + $3::float8 * interval '1 second'
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(holder)
    .bind(CRM_SYNC_CURSOR)
    .bind(lease)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?
    .rows_affected();
    if inserted == 1 {
        return Ok(Attempt::Claimed(None));
    }
    let Some((old, cursor_seen, expired)) = read_row(tx).await? else {
        return Ok(Attempt::Again);
    };
    if !expired {
        return Ok(Attempt::Live);
    }
    if take_over(tx, holder, old, lease).await? {
        Ok(Attempt::Claimed(Some(Taken { old, cursor_seen })))
    } else {
        Ok(Attempt::Again)
    }
}

/// The claim row: `(holder, cursor_seen, expired)` on the database clock.
async fn read_row(tx: &mut Tx) -> Result<Option<(Uuid, Option<Timestamp>, bool)>, AnalyticsError> {
    sqlx::query_as(
        "SELECT holder, cursor_seen, lease_until <= clock_timestamp()
           FROM analytics.crm_sync_claim",
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)
}

/// The conditional takeover: exactly one recoverer of an expired row wins.
async fn take_over(
    tx: &mut Tx,
    holder: Uuid,
    old: Uuid,
    lease_seconds: f64,
) -> Result<bool, AnalyticsError> {
    let taken = sqlx::query(
        "UPDATE analytics.crm_sync_claim
            SET holder = $1, unsettled = array_append(array_remove(unsettled, $2), $2),
                claimed_at = clock_timestamp(),
                lease_until = clock_timestamp() + $3::float8 * interval '1 second'
          WHERE holder = $2 AND lease_until <= clock_timestamp()",
    )
    .bind(holder)
    .bind(old)
    .bind(lease_seconds)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?
    .rows_affected();
    Ok(taken == 1)
}

/// Whether a claim exists and, if so, whether its lease has ended (the erasure's look, in its own
/// transaction).
pub(crate) async fn peek(
    conn: &mut sqlx::postgres::PgConnection,
) -> Result<Option<bool>, AnalyticsError> {
    sqlx::query_scalar("SELECT lease_until <= clock_timestamp() FROM analytics.crm_sync_claim")
        .fetch_optional(conn)
        .await
        .map_err(unavailable)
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
        "SELECT count(*) FROM analytics.crm_sync_claim
          WHERE $1 OR lease_until > clock_timestamp()",
    )
    .bind(can_settle)
    .fetch_one(&mut *tx)
    .await;
    let _ = tx.rollback().await;
    count.map_err(unavailable)
}

/// What [`recover_expired`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Recovered {
    /// No claim is left.
    Cleared,
    /// A live claim, or one that could not be settled yet.
    Busy,
}

/// Takes over an expired claim with no transaction open (an erasure, the plugin purge), settles
/// the old holder, repairs and deletes the row.
///
/// # Errors
/// A store or ClickHouse failure; the row stays.
pub(crate) async fn recover_expired(
    db: &Db,
    ch: &ClickHouse,
    cx: &Ctx,
    timing: LeaseTiming,
) -> Result<Recovered, AnalyticsError> {
    let Some(dim) = ch.databases().get("dim").map(str::to_owned) else {
        return Ok(Recovered::Busy);
    };
    let holder = Uuid::now_v7();
    let claimed_at = Instant::now();
    // fence-ok: recovery deletes a dead writer's row; the purge itself calls it.
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    let row = match read_row(&mut tx).await {
        Ok(row) => row,
        Err(e) => {
            let _ = tx.rollback().await;
            return Err(e);
        }
    };
    let (old, cursor_seen) = match row {
        None => {
            let _ = tx.rollback().await;
            return Ok(Recovered::Cleared);
        }
        Some((_, _, false)) => {
            let _ = tx.rollback().await;
            return Ok(Recovered::Busy);
        }
        Some((old, seen, true)) => (old, seen),
    };
    match take_over(&mut tx, holder, old, timing.lease.as_secs_f64()).await {
        Ok(true) => tx.commit().await.map_err(unavailable)?,
        Ok(false) => {
            let _ = tx.rollback().await;
            return Ok(Recovered::Busy);
        }
        Err(e) => {
            let _ = tx.rollback().await;
            return Err(e);
        }
    }
    let claimed = Claimed {
        holder,
        claimed_at,
        taken: Some(Taken { old, cursor_seen }),
    };
    let mut held = Held::new(
        Session::start(db, cx, ch, dim, &claimed, timing),
        true,
        true,
    );
    let session = held.session();
    if !session.settle_old(old).await? {
        // Left to expire: the next recoverer takes over again.
        return Ok(Recovered::Busy);
    }
    held.old_settled();
    let session = held.session();
    session.repair(cursor_seen).await?;
    session.delete_row().await?;
    held.done();
    Ok(Recovered::Cleared)
}

/// One holder's execution: its renewed lease and its tagged ClickHouse handle.
pub(super) struct Session {
    db: Db,
    cx: Ctx,
    /// The untagged handle: the settling `KILL` and the lookups.
    plain: ClickHouse,
    /// Every statement of the holder goes through this one.
    pub(super) ch: ClickHouse,
    pub(super) dim: String,
    pub(super) holder: Uuid,
    timing: LeaseTiming,
    renewal: Renewal,
    /// The `job_cursor` row's `updated_at` when the holder started (the repair's reference).
    seen: Mutex<Option<Timestamp>>,
}

impl Session {
    /// Starts the renewal of a committed claim.
    pub(super) fn start(
        db: &Db,
        cx: &Ctx,
        plain: &ClickHouse,
        dim: String,
        claimed: &Claimed,
        timing: LeaseTiming,
    ) -> Self {
        let holder = claimed.holder;
        let renewal = {
            let (db, cx) = (db.clone(), cx.clone());
            Renewal::start(
                claimed.claimed_at,
                timing.lease,
                timing.grace,
                timing.renew_every,
                move || {
                    let (db, cx) = (db.clone(), cx.clone());
                    Box::pin(async move { renew(&db, &cx, holder, timing.lease).await })
                },
            )
        };
        Self {
            db: db.clone(),
            cx: cx.clone(),
            plain: plain.clone(),
            ch: plain.tagged(&query_prefix(holder)),
            dim,
            holder,
            timing,
            renewal,
            seen: Mutex::new(claimed.taken.and_then(|t| t.cursor_seen)),
        }
    }

    /// Records the cursor row's `updated_at` the holder started from.
    pub(super) fn set_seen(&self, seen: Option<Timestamp>) {
        if let Ok(mut guard) = self.seen.lock() {
            *guard = seen;
        }
    }

    fn seen(&self) -> Option<Timestamp> {
        self.seen.lock().ok().and_then(|g| *g)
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
    pub(super) async fn settle_old(&self, old: Uuid) -> Result<bool, AnalyticsError> {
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
            "SELECT unnest(unsettled) FROM analytics.crm_sync_claim WHERE holder = $1",
        )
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
        // fence-ok: the holder clears the list of its own row.
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx)
            .await
            .map_err(unavailable)?;
        sqlx::query("UPDATE analytics.crm_sync_claim SET unsettled = '{}' WHERE holder = $1")
            .bind(self.holder)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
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
                "UPDATE analytics.crm_sync_claim SET holder = $1, lease_until = clock_timestamp()
                  WHERE holder = $2",
            )
            .bind(old)
            .bind(self.holder)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)
        }
        .await;
        if let Err(e) = done {
            tracing::warn!(holder = %old, error = %e, "an expired CRM sync claim could not be handed back; it expires");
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
                        tracing::warn!(holder = %old, error = %e, "an expired CRM sync claim could not be settled");
                        AnalyticsError::Internal
                    })
                })
                .await?;
            if answer {
                return Ok(true);
            }
        }
        tracing::info!(holder = %old, "an expired CRM sync claim still has a query running; kept");
        Ok(false)
    }

    /// The release repair (plan D1.6), before any row is deleted: the erased keys are tombstoned
    /// again (an older release's erasure that ignored claims), and the `dim` tables are truncated
    /// again when a cleanup reset the cursor since `seen`. Returns whether it truncated.
    pub(super) async fn repair(&self, seen: Option<Timestamp>) -> Result<bool, AnalyticsError> {
        self.ensure()?;
        // fence-ok: the repair reads the ledger and the cursor row; it writes only to ClickHouse.
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx)
            .await
            .map_err(unavailable)?;
        let read = async {
            let keys = erased_keys(&mut tx).await?;
            let reset = cursor_reset(&mut tx, seen).await?;
            Ok::<_, AnalyticsError>((keys, reset))
        }
        .await;
        let _ = tx.rollback().await;
        let (keys, reset) = read?;
        if reset {
            self.guard(self.truncate_crm_side()).await?;
        }
        if !keys.hmacs.is_empty() || !keys.persons.is_empty() {
            self.guard(async {
                crate::erasure::tombstone_person_email(
                    &self.ch,
                    &self.dim,
                    &keys.hmacs,
                    &keys.persons,
                    self.cx.now(),
                )
                .await
                .map_err(|e| {
                    tracing::warn!(error = %e, "the CRM sync repair could not tombstone the erased keys");
                    AnalyticsError::Internal
                })
            })
            .await?;
        }
        Ok(reset)
    }

    /// `TRUNCATE`s what the CRM side owns (it removes the rows physically; a tombstone would keep
    /// the key). Before the takeover that is every dimension the CRM sync writes (the seven of
    /// today, and the two new tables, which are empty unless a first Directory run failed half
    /// way). After it, only the facets: the base dimensions are the Directory sync's, and
    /// `crm_companies` is written again as the base with empty facets.
    pub(super) async fn truncate_crm_side(&self) -> Result<bool, AnalyticsError> {
        // fence-ok: a read of the takeover marker under the holder's claim.
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx)
            .await
            .map_err(unavailable)?;
        let taken = taken_over(&mut tx).await;
        let _ = tx.rollback().await;
        let taken = taken?;
        if taken {
            for table in ["crm_company_facets", "crm_company_firmographics"] {
                self.truncate(table).await?;
            }
            self.ensure()?;
            rematerialise_all(&self.ch, &self.dim, super::micros(self.cx.now())).await?;
        } else {
            for table in Table::ALL.map(Table::name) {
                self.truncate(table).await?;
            }
            for table in ["crm_company_facets", "directory_companies"] {
                self.truncate(table).await?;
            }
        }
        Ok(taken)
    }

    /// `TRUNCATE`s the base dimensions the Directory sync writes, `crm_companies` included.
    pub(super) async fn truncate_directory_base(&self) -> Result<(), AnalyticsError> {
        for table in [
            "company_domains",
            "company_domains_by_project",
            "account_company",
            "company_redirects",
            "person_email",
            "directory_companies",
            "crm_companies",
        ] {
            self.truncate(table).await?;
        }
        Ok(())
    }

    async fn truncate(&self, table: &str) -> Result<(), AnalyticsError> {
        self.ensure()?;
        self.ch
            .execute(&format!("TRUNCATE TABLE IF EXISTS `{}`.{table}", self.dim))
            .await
            .map_err(unavailable)
    }

    /// Deletes the holder's own row. Returns whether it was still the holder's.
    pub(super) async fn delete_row(&self) -> Result<bool, AnalyticsError> {
        // fence-ok: releasing the holder's own claim must work while a purge runs.
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx)
            .await
            .map_err(unavailable)?;
        let deleted = sqlx::query("DELETE FROM analytics.crm_sync_claim WHERE holder = $1")
            .bind(self.holder)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        Ok(deleted == 1)
    }

    /// After a failure, a lost lease or a drop: settles the holder's own queries (looking again
    /// every `settle_every` up to `settle_bound`), repairs and deletes the row. A holder that
    /// cannot prove its statements ended, or lost its lease, leaves the row to expire: the next
    /// claimer takes it over, settles and repairs.
    pub(super) async fn release_failed(&self) {
        let deadline = Instant::now() + self.timing.settle_bound;
        loop {
            match settled(&self.plain, &query_prefix(self.holder)).await {
                Ok(true) => break,
                Ok(false) => {
                    tracing::warn!(holder = %self.holder, "a CRM sync ended while a query of it still runs");
                }
                Err(e) => {
                    tracing::warn!(holder = %self.holder, error = %e, "a CRM sync could not be settled");
                }
            }
            if Instant::now() + self.timing.settle_every >= deadline {
                tracing::error!(holder = %self.holder, "a CRM sync's queries could not be settled in time; the claim stays and expires");
                return;
            }
            tokio::time::sleep(self.timing.settle_every).await;
        }
        if self.renewal.is_lost() {
            return;
        }
        if let Err(e) = self.repair(self.seen()).await {
            tracing::warn!(holder = %self.holder, error = %e, "the repair of a failed CRM sync did not finish; the claim stays and expires");
            return;
        }
        if let Err(e) = self.delete_row().await {
            tracing::warn!(holder = %self.holder, error = %e, "the CRM sync claim could not be deleted; it expires");
        }
    }
}

/// A cleanup reset the cursor since `seen`: the row is gone, or its cursor is `NULL` with another
/// `updated_at` (a run never writes `NULL`). Without a `seen` there is nothing to compare.
async fn cursor_reset(tx: &mut Tx, seen: Option<Timestamp>) -> Result<bool, AnalyticsError> {
    let row: Option<bool> = sqlx::query_scalar(
        "SELECT cursor IS NULL AND $2::timestamptz IS NOT NULL
                AND updated_at IS DISTINCT FROM $2::timestamptz
           FROM analytics.job_cursor WHERE job = $1",
    )
    .bind(CRM_SYNC_CURSOR)
    .bind(seen)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(row.unwrap_or(true))
}

/// A renewal: extends the lease only while it has not expired and the row is still the holder's.
async fn renew(db: &Db, cx: &Ctx, holder: Uuid, lease: Duration) -> Result<bool, String> {
    // fence-ok: a renewal only extends the holder's own lease.
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
    let done = sqlx::query(
        "UPDATE analytics.crm_sync_claim
            SET lease_until = clock_timestamp() + $2::float8 * interval '1 second'
          WHERE holder = $1 AND lease_until > clock_timestamp()",
    )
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

/// What a holder keeps while it works. Dropped before [`Held::done`] (a failed or cancelled run, a
/// panic), it settles, repairs and releases in a spawned task that keeps the renewal. A holder
/// that took over an old row and did not settle the old holder leaves the row to expire.
pub(super) struct Held {
    session: Option<Session>,
    release: bool,
    pending_old: bool,
}

impl Held {
    /// `release` false simulates a dead process (the test seam): nothing is released on a drop.
    pub(super) fn new(session: Session, release: bool, pending_old: bool) -> Self {
        Self {
            session: Some(session),
            release,
            pending_old,
        }
    }

    pub(super) fn session(&self) -> &Session {
        // The session is only taken by `done` and the drop.
        self.session
            .as_ref()
            .unwrap_or_else(|| unreachable!("the session of a live holder"))
    }

    /// The old holder's queries are settled: a later failure may release the row.
    pub(super) fn old_settled(&mut self) {
        self.pending_old = false;
    }

    /// The work is over and the row deleted: nothing is left to release.
    pub(super) fn done(&mut self) {
        self.session = None;
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        if !self.release || self.pending_old {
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
