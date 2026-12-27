//! The durable obligation of one retention expiry page (plan `db-external-calls-analytics` D3).
//!
//! A page deletes the expired identity rows in Postgres and commits one
//! `analytics.expiry_obligation` row in the same transaction ([`record`]); the ClickHouse
//! `is_deleted` rows are written afterwards with no transaction open ([`Pending::execute`]) and
//! the row is deleted when they answered. The ownership rule is #482's:
//!
//! * every ClickHouse statement of an execution carries the query-id prefix of its holder
//!   ([`query_prefix`]); the holder renews its lease with [`Renewal`], checks [`Session::ensure`]
//!   before every statement and races each statement against the loss of the lease;
//! * a row whose lease ended is taken over by one conditional `UPDATE … WHERE holder = $old AND
//!   lease_until <= clock_timestamp()` ([`drain`]); the new holder settles the old holder's
//!   prefix, runs the statements under its own prefix and deletes the row `WHERE id AND holder =
//!   $me`, so an old holder that resumes changes nothing;
//! * the statements are idempotent: they write `is_deleted` rows only for keys still live, at the
//!   row's fixed version;
//! * while the purge fence is set the row is written **parked** (its lease already ended) and
//!   nothing is sent or taken over ([`crate::fence::is_set_for_external`]); the Analytics plugin
//!   purge settles the expired rows and leaves them parked ([`recover_for_purge`]).
//!
//! Also the test seam of retention expiry (plan D4).

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use sqlx::Row;
use tokio::time::Instant;
use uuid::Uuid;
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::settle::settled;
use wrapt_core::Ctx;
use wrapt_db::lease::Renewal;
use wrapt_db::{Db, Tx};
use wrapt_privacy_api::PrivacyError;

use super::next_version;
use crate::SCHEMA;
use crate::erasure::{identity_tombstones, literal};
use crate::privacy::{store_error, unavailable};
use crate::sessions::lock::LeaseTiming;

/// How often a takeover looks at the old holder's queries before it leaves the row to expire.
const SETTLE_TRIES: usize = 8;
const SETTLE_PAUSE: Duration = Duration::from_millis(250);
/// Person ids per `identity_tombstones` statement set.
const CHUNK: usize = 500;

/// The answer of the purge's wait: an expiry is in flight.
pub(crate) const IN_FLIGHT: &str = "a retention expiry is in flight";

/// The prefix of every ClickHouse query id of a holder.
pub(crate) fn query_prefix(holder: Uuid) -> String {
    format!("analytics-expiry-{}-", holder.hyphenated())
}

/// A test gate: called with the holder's id, awaited in place.
#[doc(hidden)]
pub type ExpireGate = Arc<dyn Fn(Uuid) -> BoxFuture<'static, ()> + Send + Sync>;

/// The test seam of `AnalyticsPrivacy::expire_with`.
#[doc(hidden)]
#[derive(Clone)]
pub struct ExpireProbe {
    /// Awaited once an obligation's transaction is committed (or taken over), before the first
    /// ClickHouse statement of its holder.
    pub before_tombstones: Option<ExpireGate>,
    /// Fails the tombstone statements with an error instead of sending them.
    pub fail_tombstones: bool,
    /// Lease timing; the default is production's.
    pub timing: LeaseTiming,
    /// A run that is dropped or fails settles and releases its obligation (false: a dead process).
    pub release_on_drop: bool,
}

impl Default for ExpireProbe {
    fn default() -> Self {
        Self {
            before_tombstones: None,
            fail_tombstones: false,
            timing: LeaseTiming::default(),
            release_on_drop: true,
        }
    }
}

impl std::fmt::Debug for ExpireProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExpireProbe").finish_non_exhaustive()
    }
}

fn lost() -> PrivacyError {
    tracing::error!("the retention expiry lost its obligation lease; the work was dropped");
    PrivacyError::Unavailable("the retention expiry lost its lease".to_owned())
}

/// What one page still has to write to ClickHouse.
#[derive(Debug, Clone)]
pub(super) enum Work {
    /// Person ids (the persons and the anonymous ids' own persons) for `identity_tombstones`.
    Persons(Vec<Uuid>),
    /// `(namespace, account_id, person_id)` memberships.
    Members(Vec<(String, String, Uuid)>),
    /// `(namespace, account_id)` accounts.
    Accounts(Vec<(String, String)>),
}

impl Work {
    fn kind(&self) -> &'static str {
        match self {
            Self::Persons(_) => "persons",
            Self::Members(_) => "members",
            Self::Accounts(_) => "accounts",
        }
    }

    /// The statements, the same as a page ran before the obligation existed.
    fn statements(&self, db: &str, version: i64) -> Vec<String> {
        match self {
            Self::Persons(ids) => ids
                .chunks(CHUNK)
                .flat_map(|chunk| identity_tombstones(db, chunk, version))
                .collect(),
            Self::Members(keys) => {
                let tuples: Vec<String> = keys
                    .iter()
                    .map(|(ns, account, person)| {
                        format!("({}, {}, '{person}')", literal(ns), literal(account))
                    })
                    .collect();
                vec![format!(
                    "INSERT INTO `{db}`.account_members
                     SELECT * REPLACE (toUInt64({version}) AS version, toUInt8(1) AS is_deleted)
                       FROM (SELECT * FROM `{db}`.account_members FINAL
                      WHERE (namespace, account_id, person_id) IN ({}) AND is_deleted = 0)",
                    tuples.join(",")
                )]
            }
            Self::Accounts(keys) => {
                let tuples: Vec<String> = keys
                    .iter()
                    .map(|(ns, account)| format!("({}, {})", literal(ns), literal(account)))
                    .collect();
                vec![format!(
                    "INSERT INTO `{db}`.accounts
                     SELECT * REPLACE (toUInt64({version}) AS version, toUInt8(1) AS is_deleted)
                       FROM (SELECT * FROM `{db}`.accounts FINAL
                      WHERE (namespace, account_id) IN ({}) AND is_deleted = 0)",
                    tuples.join(",")
                )]
            }
        }
    }

    /// The columns of the obligation row.
    fn columns(&self) -> (Vec<Uuid>, Vec<String>, Vec<String>) {
        match self {
            Self::Persons(ids) => (ids.clone(), Vec::new(), Vec::new()),
            Self::Members(keys) => (
                keys.iter().map(|k| k.2).collect(),
                keys.iter().map(|k| k.0.clone()).collect(),
                keys.iter().map(|k| k.1.clone()).collect(),
            ),
            Self::Accounts(keys) => (
                Vec::new(),
                keys.iter().map(|k| k.0.clone()).collect(),
                keys.iter().map(|k| k.1.clone()).collect(),
            ),
        }
    }

    fn from_columns(
        kind: &str,
        persons: Vec<Uuid>,
        namespaces: Vec<String>,
        accounts: Vec<String>,
    ) -> Option<Self> {
        match kind {
            "persons" => Some(Self::Persons(persons)),
            "members" => Some(Self::Members(
                namespaces
                    .into_iter()
                    .zip(accounts)
                    .zip(persons)
                    .map(|((ns, account), person)| (ns, account, person))
                    .collect(),
            )),
            "accounts" => Some(Self::Accounts(
                namespaces.into_iter().zip(accounts).collect(),
            )),
            _ => None,
        }
    }
}

/// An obligation a page committed: written parked while the purge fence was set.
pub(super) struct Pending {
    id: Uuid,
    holder: Uuid,
    claimed_at: Instant,
    version: i64,
    work: Work,
    parked: bool,
}

/// Inserts the obligation of a page in the page's transaction: draws the version and reads the
/// purge fence `FOR SHARE` ignoring the page's exemption (so `fence::set` waits for the page and a
/// page that sees the fence set writes the row parked). The caller commits, then runs
/// [`Pending::execute`].
///
/// # Errors
/// A store failure.
pub(super) async fn record(
    tx: &mut Tx,
    work: Work,
    timing: LeaseTiming,
) -> Result<Pending, PrivacyError> {
    let version = next_version(tx).await?;
    let parked = crate::fence::is_set_for_external(tx)
        .await
        .map_err(store_error)?;
    let (id, holder) = (Uuid::now_v7(), Uuid::now_v7());
    let claimed_at = Instant::now();
    let (persons, namespaces, accounts) = work.columns();
    sqlx::query(
        "INSERT INTO analytics.expiry_obligation
            (id, holder, kind, version, person_ids, namespaces, account_ids, created_at, lease_until)
         VALUES ($1, $2, $3, $4, $5, $6, $7, clock_timestamp(),
                 CASE WHEN $8 THEN clock_timestamp()
                      ELSE clock_timestamp() + $9::float8 * interval '1 second' END)",
    )
    .bind(id)
    .bind(holder)
    .bind(work.kind())
    .bind(version)
    .bind(&persons)
    .bind(&namespaces)
    .bind(&accounts)
    .bind(parked)
    .bind(timing.lease.as_secs_f64())
    .execute(&mut **tx)
    .await
    .map_err(store_error)?;
    Ok(Pending {
        id,
        holder,
        claimed_at,
        version,
        work,
        parked,
    })
}

impl Pending {
    /// Writes the ClickHouse rows with no transaction open and deletes the obligation. Nothing is
    /// sent for a parked obligation (the purge fence was set).
    ///
    /// # Errors
    /// A ClickHouse or store failure, or a lost lease: the obligation stays and the next drain
    /// runs it.
    pub(super) async fn execute(
        self,
        db: &Db,
        cx: &Ctx,
        ch: &ClickHouse,
        database: &str,
        probe: &ExpireProbe,
    ) -> Result<(), PrivacyError> {
        if self.parked {
            return Ok(());
        }
        let session = Session::start(
            db,
            cx,
            ch,
            self.id,
            self.holder,
            self.claimed_at,
            probe.timing,
        );
        let mut held = Held::new(session, probe.release_on_drop);
        run_and_release(&mut held, probe, database, self.version, &self.work).await
    }
}

/// Runs the statements of an execution that holds the row, then deletes the row; on a failure
/// settles the holder's own queries and leaves the row for the next drain.
async fn run_and_release(
    held: &mut Held,
    probe: &ExpireProbe,
    database: &str,
    version: i64,
    work: &Work,
) -> Result<(), PrivacyError> {
    let session = held.session();
    match session.run(probe, database, version, work).await {
        Ok(()) => {
            session.delete_row().await?;
            held.done();
            Ok(())
        }
        Err(e) => {
            session.release_failed().await;
            held.done();
            Err(e)
        }
    }
}

/// One holder's execution: its renewed lease and its tagged ClickHouse handle.
struct Session {
    db: Db,
    cx: Ctx,
    /// The untagged handle: the settling `KILL` and the lookups.
    plain: ClickHouse,
    /// Every statement of the holder goes through this one.
    ch: ClickHouse,
    holder: Uuid,
    id: Uuid,
    timing: LeaseTiming,
    renewal: Renewal,
}

impl Session {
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
    fn ensure(&self) -> Result<(), PrivacyError> {
        if self.renewal.is_lost() {
            return Err(lost());
        }
        Ok(())
    }

    /// Runs `work`, stopping at once when the lease is lost.
    async fn guard<T>(
        &self,
        work: impl Future<Output = Result<T, PrivacyError>>,
    ) -> Result<T, PrivacyError> {
        self.ensure()?;
        tokio::select! {
            biased;
            () = self.renewal.lost() => Err(lost()),
            result = work => result,
        }
    }

    /// The statements of the obligation, each after an `ensure` and raced against the lease.
    async fn run(
        &self,
        probe: &ExpireProbe,
        database: &str,
        version: i64,
        work: &Work,
    ) -> Result<(), PrivacyError> {
        if let Some(gate) = &probe.before_tombstones {
            gate(self.holder).await;
        }
        self.ensure()?;
        if probe.fail_tombstones {
            return Err(unavailable("the tombstone write failed (injected)"));
        }
        for statement in work.statements(database, version) {
            self.guard(async { self.ch.execute(&statement).await.map_err(unavailable) })
                .await?;
        }
        Ok(())
    }

    /// Settles the queries of every holder the row still has to settle: the old holder and any
    /// earlier one that a cancelled or crashed recovery left unsettled (`unsettled`, persisted by
    /// the takeover itself). When that is not proven (`false`, an error, a lost lease) the row
    /// goes back to the old holder, expired, with the list intact, so the next recoverer settles
    /// the original prefixes again.
    async fn settle_old(&self, old: Uuid) -> Result<bool, PrivacyError> {
        let settled = self.settle_unsettled(old).await;
        if !matches!(settled, Ok(true)) {
            self.hand_back(old).await;
        }
        settled
    }

    async fn settle_unsettled(&self, old: Uuid) -> Result<bool, PrivacyError> {
        // fence-ok: a read of the holder's own row.
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx)
            .await
            .map_err(unavailable)?;
        let read: Result<Vec<Uuid>, _> = sqlx::query_scalar(
            "SELECT unnest(unsettled) FROM analytics.expiry_obligation WHERE id = $1 AND holder = $2",
        )
        .bind(self.id).bind(self.holder)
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
        sqlx::query(
            "UPDATE analytics.expiry_obligation SET unsettled = '{}' WHERE id = $1 AND holder = $2",
        )
        .bind(self.id)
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
                "UPDATE analytics.expiry_obligation SET holder = $1, lease_until = clock_timestamp()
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
            tracing::warn!(holder = %old, error = %e, "an expired expiry obligation claim could not be handed back; it expires");
        }
    }

    /// The settle itself, looking again a few times (a kill is asynchronous). `false` means a
    /// query of the old holder still runs.
    async fn settle_old_prefix(&self, old: Uuid) -> Result<bool, PrivacyError> {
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
                    settled(&self.plain, &query_prefix(old))
                        .await
                        .map_err(unavailable)
                })
                .await?;
            if answer {
                return Ok(true);
            }
        }
        tracing::info!(holder = %old, "an expired expiry obligation still has a query running; kept");
        Ok(false)
    }

    /// Deletes the holder's own row; a row that another holder took over stays.
    async fn delete_row(&self) -> Result<(), PrivacyError> {
        // fence-ok: releasing the holder's own obligation must work while a purge runs.
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx)
            .await
            .map_err(unavailable)?;
        sqlx::query("DELETE FROM analytics.expiry_obligation WHERE id = $1 AND holder = $2")
            .bind(self.id)
            .bind(self.holder)
            .execute(&mut *tx)
            .await
            .map_err(store_error)?;
        tx.commit().await.map_err(unavailable)
    }

    /// Ends the holder's lease now, so the next drain takes the row over without waiting; only
    /// while the row is still the holder's.
    async fn park(&self) -> Result<(), PrivacyError> {
        // fence-ok: the holder ends its own lease.
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx)
            .await
            .map_err(unavailable)?;
        sqlx::query(
            "UPDATE analytics.expiry_obligation SET lease_until = clock_timestamp()
              WHERE id = $1 AND holder = $2",
        )
        .bind(self.id)
        .bind(self.holder)
        .execute(&mut *tx)
        .await
        .map_err(store_error)?;
        tx.commit().await.map_err(unavailable)
    }

    /// After a failure, a lost lease or a drop: settles the holder's own queries (looking again
    /// every `settle_every` up to `settle_bound`) and ends its lease, leaving the row for the
    /// next drain (the statements are idempotent). A holder that cannot prove its statements
    /// ended, or lost its lease, leaves the row to expire.
    async fn release_failed(&self) {
        let deadline = Instant::now() + self.timing.settle_bound;
        loop {
            match settled(&self.plain, &query_prefix(self.holder)).await {
                Ok(true) => break,
                Ok(false) => {
                    tracing::warn!(holder = %self.holder, "an expiry ended while a query of it still runs");
                }
                Err(e) => {
                    tracing::warn!(holder = %self.holder, error = %e, "an expiry could not be settled");
                }
            }
            if Instant::now() + self.timing.settle_every >= deadline {
                tracing::error!(holder = %self.holder, "an expiry's queries could not be settled in time; the obligation expires");
                return;
            }
            tokio::time::sleep(self.timing.settle_every).await;
        }
        if self.renewal.is_lost() {
            return;
        }
        if let Err(e) = self.park().await {
            tracing::warn!(holder = %self.holder, error = %e, "the expiry obligation could not be released; it expires");
        }
    }
}

/// A renewal: extends the lease only while it has not expired and the row is still the holder's.
async fn renew(db: &Db, cx: &Ctx, id: Uuid, holder: Uuid, lease: Duration) -> Result<bool, String> {
    // fence-ok: a renewal only extends the holder's own lease.
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
    let done = sqlx::query(
        "UPDATE analytics.expiry_obligation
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

/// What a holder keeps while it works. Dropped before [`Held::done`] (a cancelled expiry, a
/// panic), it settles and releases in a spawned task that keeps the renewal.
struct Held {
    session: Option<Session>,
    release: bool,
}

impl Held {
    /// `release` false simulates a dead process (the test seam): nothing is released on a drop.
    fn new(session: Session, release: bool) -> Self {
        Self {
            session: Some(session),
            release,
        }
    }

    fn session(&self) -> &Session {
        // The session is only taken by `done` and the drop.
        self.session
            .as_ref()
            .unwrap_or_else(|| unreachable!("the session of a live holder"))
    }

    /// The work is over and released: nothing is left to do on a drop.
    fn done(&mut self) {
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

/// A row taken over.
struct Taken {
    holder: Uuid,
    claimed_at: Instant,
    version: i64,
    work: Work,
}

enum Take {
    Taken(Taken),
    /// Another recoverer won, or the row is live again.
    Busy,
    /// The purge fence is set: nothing is taken over.
    Fenced,
}

/// One conditional takeover of an expired row in a short transaction. With `read_fence` the same
/// transaction reads the purge fence `FOR SHARE` (a drain takes nothing over while it is set).
async fn take_over(
    db: &Db,
    cx: &Ctx,
    id: Uuid,
    old: Uuid,
    timing: LeaseTiming,
    read_fence: bool,
) -> Result<Take, PrivacyError> {
    let holder = Uuid::now_v7();
    let claimed_at = Instant::now();
    // fence-ok: a takeover only moves a dead holder's row; a drain reads the fence itself below,
    // the purge calls this after it set it.
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    if read_fence {
        match crate::fence::is_set_for_external(&mut tx).await {
            Ok(false) => {}
            Ok(true) => {
                let _ = tx.rollback().await;
                return Ok(Take::Fenced);
            }
            Err(e) => {
                let _ = tx.rollback().await;
                return Err(store_error(e));
            }
        }
    }
    let row = sqlx::query(
        "UPDATE analytics.expiry_obligation
            SET holder = $3, unsettled = array_append(array_remove(unsettled, $2), $2),
                lease_until = clock_timestamp() + $4::float8 * interval '1 second'
          WHERE id = $1 AND holder = $2 AND lease_until <= clock_timestamp()
      RETURNING kind, version, person_ids, namespaces, account_ids",
    )
    .bind(id)
    .bind(old)
    .bind(holder)
    .bind(timing.lease.as_secs_f64())
    .fetch_optional(&mut *tx)
    .await;
    let row = match row {
        Ok(row) => row,
        Err(e) => {
            let _ = tx.rollback().await;
            return Err(store_error(e));
        }
    };
    tx.commit().await.map_err(unavailable)?;
    let Some(row) = row else {
        return Ok(Take::Busy);
    };
    let kind: String = row.try_get("kind").map_err(store_error)?;
    let work = Work::from_columns(
        &kind,
        row.try_get("person_ids").map_err(store_error)?,
        row.try_get("namespaces").map_err(store_error)?,
        row.try_get("account_ids").map_err(store_error)?,
    )
    .ok_or_else(|| unavailable(format!("an expiry obligation of unknown kind {kind}")))?;
    Ok(Take::Taken(Taken {
        holder,
        claimed_at,
        version: row.try_get("version").map_err(store_error)?,
        work,
    }))
}

/// The expired rows, oldest first.
async fn expired(db: &Db, cx: &Ctx) -> Result<Vec<(Uuid, Uuid)>, PrivacyError> {
    // fence-ok: a read.
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    let rows: Result<Vec<(Uuid, Uuid)>, _> = sqlx::query_as(
        "SELECT id, holder FROM analytics.expiry_obligation
          WHERE lease_until <= clock_timestamp() ORDER BY created_at, id",
    )
    .fetch_all(&mut *tx)
    .await;
    let _ = tx.rollback().await;
    rows.map_err(store_error)
}

/// The start of every `expire` with ClickHouse: takes over each obligation whose lease ended
/// (nothing while the purge fence is set), settles the old holder's prefix, runs its statements
/// under its own holder and deletes the row.
///
/// # Errors
/// A ClickHouse or store failure; the row stays for the next drain.
pub(super) async fn drain(
    db: &Db,
    cx: &Ctx,
    ch: &ClickHouse,
    database: &str,
    probe: &ExpireProbe,
) -> Result<(), PrivacyError> {
    for (id, old) in expired(db, cx).await? {
        let taken = match take_over(db, cx, id, old, probe.timing, true).await? {
            Take::Taken(taken) => taken,
            Take::Busy => continue,
            Take::Fenced => return Ok(()),
        };
        let session = Session::start(db, cx, ch, id, taken.holder, taken.claimed_at, probe.timing);
        let mut held = Held::new(session, probe.release_on_drop);
        let settled = held.session().settle_old(old).await;
        match settled {
            Ok(true) => {}
            Ok(false) => {
                // Left to expire: the next drain settles and runs it.
                held.done();
                continue;
            }
            Err(e) => {
                held.session().release_failed().await;
                held.done();
                return Err(e);
            }
        }
        run_and_release(&mut held, probe, database, taken.version, &taken.work).await?;
    }
    Ok(())
}

/// Step 0 of the Analytics plugin purge, after the fence is set: takes over each expired
/// obligation, settles its old holder's prefix and leaves it parked (the purge deletes it with the
/// rows). A row whose old holder still has a query running stays under that holder (handed back)
/// and is counted in the answer; so is a row that another recoverer won, which is live and counted
/// by [`remaining`].
///
/// Returns the ids of the rows it settled and parked: only those are proven settled. [`remaining`]
/// counts every other row, so one whose lease ended after the enumeration is not overlooked.
///
/// # Errors
/// A ClickHouse or store failure.
pub(crate) async fn recover_for_purge(
    db: &Db,
    ch: &ClickHouse,
    cx: &Ctx,
    timing: LeaseTiming,
) -> Result<Vec<Uuid>, PrivacyError> {
    let mut parked = Vec::new();
    for (id, old) in expired(db, cx).await? {
        let Take::Taken(taken) = take_over(db, cx, id, old, timing, false).await? else {
            continue;
        };
        let session = Session::start(db, cx, ch, id, taken.holder, taken.claimed_at, timing);
        if session.settle_old(old).await? {
            session.park().await?;
            parked.push(id);
        }
    }
    Ok(parked)
}

/// How many obligations block a purge. With ClickHouse (`parked` is the answer of
/// [`recover_for_purge`]) every row but a parked one: a live one, one whose old holder still has a
/// query running, and one whose lease ended after the recovery enumerated (its settlement is
/// unproven). Without it (`None`) nothing can be settled here, so an expired row does not block
/// and the purge deletes it with the others.
///
/// # Errors
/// A store failure.
pub(crate) async fn remaining(
    db: &Db,
    cx: &Ctx,
    parked: Option<&[Uuid]>,
) -> Result<i64, PrivacyError> {
    // fence-ok: the purge itself reads it, after it set the fence.
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    let count = sqlx::query_scalar(
        "SELECT count(*) FROM analytics.expiry_obligation
          WHERE CASE WHEN $1 THEN id <> ALL($2) ELSE lease_until > clock_timestamp() END",
    )
    .bind(parked.is_some())
    .bind(parked.unwrap_or_default())
    .fetch_one(&mut *tx)
    .await;
    let _ = tx.rollback().await;
    count.map_err(store_error)
}
