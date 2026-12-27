//! The archive reconciler (plan DT3 D14, ADR-0060): compares what the edge archived with what
//! ClickHouse holds, loads what is missing, and keeps a ledger of confirmed hours.
//!
//! Each run, oldest hour first:
//!
//! 1. loads the parts recorded as missing earlier whose load failed;
//! 2. reads the manifests of every unconfirmed hour (and the hour after each, which shows whether
//!    a pod was seen later) and updates `archive_pod`;
//! 3. repairs crashed pods (no `closed` marker, no manifest for 15 minutes) by listing their
//!    object prefixes for the hour of their last manifest and the hours on either side, and pods
//!    whose manifest sequence has a gap likewise;
//! 4. for every hour compares each listed batch part with its ClickHouse receipt
//!    (`ingest_batches` for events, `ingest_side_batches` for consent records and traits), records
//!    each missing part in `archive_missing` and loads only that part;
//! 5. confirms an hour when it ended at least 10 minutes ago, nothing in it is missing and every
//!    pod seen up to its end is closed, seen later or repaired.
//!
//! `reconcile_state` advances only after a run without errors, and with more than 72 waiting hours
//! only to the first hour left unchecked. Counters are `tracing` fields of
//! the `analytics reconcile run` event (`wrapt-telemetry` has no meter API).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_analytics_api::AnalyticsError;
use wrapt_core::Ctx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::ENABLED;
use crate::service::AnalyticsDeps;

/// The kind of the reconcile job.
pub const RECONCILE_KIND: &str = "analytics.reconcile";

use clickhouse::{Row, RowWrite};
use jiff::SignedDuration;
use sqlx::Row as _;
use uuid::Uuid;
use wrapt_analytics_ingest::archive::{self, Record, Stream};
use wrapt_analytics_ingest::insert::{INSERT_SETTINGS, TOKEN_SETTING, token};
use wrapt_analytics_ingest::manifest::{Manifest, ManifestBatch};
use wrapt_analytics_ingest::rows::{ConsentRecordRow, EventRow, IdentifyPiiRow};
use wrapt_clickhouse::ClickHouse;
use wrapt_core::Timestamp;
use wrapt_db::Tx;

pub(crate) mod claim;

use crate::SCHEMA;
use crate::archive::{
    ArchiveBucket, ArchiveReadError, ArchiveReader, ManifestObject, batch_of_key, pod_of_key,
    read_manifests, read_records,
};
use crate::service::unavailable;
use crate::sessions::lock::LeaseTiming;

/// Hours looked back when the ledger is empty.
const INITIAL_LOOKBACK_HOURS: i64 = 24;
/// At most this many hours are worked per run, oldest first.
const MAX_HOURS_PER_RUN: usize = 72;
/// A batch can be archived up to 10 minutes after it sealed (D5): an hour is confirmed this long
/// after it ended.
const CONFIRM_AFTER_MINUTES: i64 = 10;
/// A pod whose latest manifest is older than this, without `closed`, is treated as crashed.
const POD_STALE_AFTER_MINUTES: i64 = 15;
/// Ids per receipt query.
const RECEIPT_CHUNK: usize = 500;

type Outcome<T> = Result<T, AnalyticsError>;

/// What one reconcile run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Hours compared with ClickHouse.
    pub hours_checked: u64,
    /// Hours confirmed by this run.
    pub hours_confirmed: u64,
    /// Hours still unconfirmed after the run (the ledger backlog).
    pub backlog_hours: u64,
    /// Parts found missing from ClickHouse.
    pub missing_found: u64,
    /// Parts loaded from the archive.
    pub parts_loaded: u64,
    /// Rows ClickHouse holds beyond what the manifests list.
    pub duplicate_rows: u64,
    /// Crashed pods repaired by prefix listing.
    pub pods_repaired: u64,
}

/// The three parts of a batch, each with its own receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Events,
    Consent,
    Pii,
}

impl Part {
    fn name(self) -> &'static str {
        match self {
            Part::Events => "events",
            Part::Consent => "consent",
            Part::Pii => "pii",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "events" => Some(Part::Events),
            "consent" => Some(Part::Consent),
            "pii" => Some(Part::Pii),
            _ => None,
        }
    }

    fn bucket(self) -> ArchiveBucket {
        match self {
            Part::Pii => ArchiveBucket::Pii,
            Part::Events | Part::Consent => ArchiveBucket::Events,
        }
    }
}

fn floor_hour(at: jiff::Timestamp) -> jiff::Timestamp {
    jiff::Timestamp::from_second(at.as_second().div_euclid(3600) * 3600)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
}

fn plus(at: jiff::Timestamp, by: SignedDuration) -> jiff::Timestamp {
    at.checked_add(by).unwrap_or(at)
}

fn hours(n: i64) -> SignedDuration {
    SignedDuration::from_hours(n)
}

fn sql_ts(at: jiff::Timestamp) -> Timestamp {
    Timestamp::from_jiff(at)
}

fn read_failed(error: ArchiveReadError) -> AnalyticsError {
    unavailable(error)
}

/// One pod's manifests read in this run.
#[derive(Default)]
struct PodSeen {
    manifests: Vec<Manifest>,
    closed_at: Option<Option<jiff::Timestamp>>,
}

struct Run<'a> {
    deps: &'a AnalyticsDeps,
    cx: &'a Ctx,
    reader: &'a Arc<dyn ArchiveReader>,
    ch: &'a ClickHouse,
    database: String,
    now: jiff::Timestamp,
    stats: ReconcileReport,
    /// The oldest hour this run left unchecked (more than [`MAX_HOURS_PER_RUN`] hours waited).
    unchecked_from: Option<jiff::Timestamp>,
    probe: &'a ReconcileProbe,
}

/// One reconcile pass. Without ClickHouse, an analytics database or an archive store it does
/// nothing.
///
/// # Errors
/// A Postgres, ClickHouse or object-store failure. The work done before it stays done; the
/// state that holds the watermark is not advanced.
pub async fn reconcile(deps: &AnalyticsDeps, cx: &Ctx) -> Result<ReconcileReport, AnalyticsError> {
    reconcile_with(deps, cx, &ReconcileProbe::default()).await
}

/// A test gate: called with the holder's id, awaited in place.
#[doc(hidden)]
pub type ReconcileGate = Arc<dyn Fn(Uuid) -> BoxFuture<'static, ()> + Send + Sync>;

/// The test seam of [`reconcile_with`].
#[doc(hidden)]
#[derive(Clone)]
pub struct ReconcileProbe {
    /// Awaited once the load's claim is committed and its reads are done, before the insert.
    pub before_insert: Option<ReconcileGate>,
    /// Fails the insert with an error instead of sending it.
    pub fail_insert: bool,
    /// Lease timing; the default is production's.
    pub timing: LeaseTiming,
    /// A load that is dropped or fails settles and releases its claim (false: a dead process).
    pub release_on_drop: bool,
}

impl Default for ReconcileProbe {
    fn default() -> Self {
        Self {
            before_insert: None,
            fail_insert: false,
            timing: LeaseTiming::default(),
            release_on_drop: true,
        }
    }
}

impl std::fmt::Debug for ReconcileProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReconcileProbe").finish_non_exhaustive()
    }
}

/// [`reconcile`] with the test seam.
///
/// # Errors
/// As [`reconcile`].
#[doc(hidden)]
pub async fn reconcile_with(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    probe: &ReconcileProbe,
) -> Result<ReconcileReport, AnalyticsError> {
    let (Some(ch), Some(reader)) = (&deps.clickhouse, &deps.archive) else {
        tracing::debug!("no ClickHouse or archive store is configured; nothing to reconcile");
        return Ok(ReconcileReport::default());
    };
    let Some(database) = ch.databases().get("analytics") else {
        tracing::warn!("no analytics database is registered; nothing to reconcile");
        return Ok(ReconcileReport::default());
    };
    // A load whose holder died leaves its row: settle and delete the expired ones first. A
    // failure here does not stop the run; the row stays and the next run tries again.
    if let Err(e) = claim::recover_expired(&deps.db, ch, cx, probe.timing).await {
        tracing::warn!(error = %e, "expired archive load claims could not be recovered");
    }
    let started = cx.now();
    let mut run = Run {
        deps,
        cx,
        reader,
        ch,
        database: database.to_owned(),
        now: started.as_jiff(),
        stats: ReconcileReport::default(),
        unchecked_from: None,
        probe,
    };
    let outcome = run.execute().await;
    run.stats.backlog_hours = run.backlog().await.unwrap_or(0);
    let stats = run.stats;
    tracing::info!(
        ok = outcome.is_ok(),
        backlog_hours = stats.backlog_hours,
        hours_checked = stats.hours_checked,
        hours_confirmed = stats.hours_confirmed,
        missing_found = stats.missing_found,
        parts_loaded = stats.parts_loaded,
        duplicate_rows = stats.duplicate_rows,
        pods_repaired = stats.pods_repaired,
        "analytics reconcile run"
    );
    outcome?;
    // Completeness is established up to the run's start only when every waiting hour was
    // checked; with a backlog it reaches only the first hour left unchecked.
    let covered = run.unchecked_from.map_or(started, |hour| {
        Timestamp::from_jiff(hour.min(started.as_jiff()))
    });
    run.advance_state(covered).await?;
    Ok(stats)
}

impl Run<'_> {
    async fn execute(&mut self) -> Outcome<()> {
        self.load_pending().await?;
        let mut work = self.window().await?;
        if work.len() > MAX_HOURS_PER_RUN {
            self.unchecked_from = work.get(MAX_HOURS_PER_RUN).copied();
            work.truncate(MAX_HOURS_PER_RUN);
        }
        let seen = self.read_all_manifests(&work).await?;
        // Gaps are repaired before `archive_pod.last_seq` moves past them, so a failed repair
        // finds the same gap again on the next run.
        let gaps = self.find_gaps(&seen).await?;
        for (pod, minute) in gaps {
            self.repair_around(&pod, minute).await?;
        }
        self.update_pods(&seen).await?;
        self.repair_stale_pods().await?;
        for hour in work.iter().copied() {
            let manifests: Vec<&Manifest> = seen
                .values()
                .flat_map(|p| &p.manifests)
                .filter(|m| floor_hour(m.minute) == hour)
                .collect();
            self.check_hour(hour, &manifests).await?;
        }
        Ok(())
    }

    // ---- ClickHouse -----------------------------------------------------------------------

    async fn ch<T>(
        &self,
        fut: impl Future<Output = Result<T, clickhouse::error::Error>>,
    ) -> Outcome<T> {
        match tokio::time::timeout(self.ch.timeout(), fut).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(e)) => Err(unavailable(self.ch.map_error(&e))),
            Err(_) => Err(unavailable("ClickHouse timed out")),
        }
    }

    /// `(batch_id, rows)` receipts of the events part.
    async fn event_receipts(
        &self,
        ids: &[Uuid],
        from: jiff::Timestamp,
        to: jiff::Timestamp,
    ) -> Outcome<HashMap<Uuid, u64>> {
        let mut out = HashMap::new();
        for chunk in ids.chunks(RECEIPT_CHUNK) {
            // Numbers and hyphenated UUIDs only.
            let sql = format!(
                "SELECT toString(batch_id), sum(rows) FROM `{db}`.ingest_batches
                 WHERE received_hour >= toDateTime({lo}, 'UTC') AND received_hour <= toDateTime({hi}, 'UTC')
                   AND batch_id IN ({ids}) GROUP BY batch_id",
                db = self.database,
                lo = from.as_second(),
                hi = to.as_second(),
                ids = id_list(chunk),
            );
            let rows: Vec<(String, u64)> = self
                .ch(self
                    .ch
                    .client()
                    .query_raw(&sql)
                    .fetch_all::<(String, u64)>())
                .await?;
            for (id, n) in rows {
                if let Ok(id) = Uuid::parse_str(&id) {
                    out.insert(id, n);
                }
            }
        }
        Ok(out)
    }

    /// `(batch_id, part)` receipts of the consent and trait parts.
    async fn side_receipts(&self, ids: &[Uuid]) -> Outcome<HashMap<(Uuid, Part), u64>> {
        let mut out = HashMap::new();
        for chunk in ids.chunks(RECEIPT_CHUNK) {
            let sql = format!(
                "SELECT toString(batch_id), kind, sum(rows) FROM `{db}`.ingest_side_batches
                 WHERE batch_id IN ({ids}) GROUP BY batch_id, kind",
                db = self.database,
                ids = id_list(chunk),
            );
            let rows: Vec<(String, String, u64)> = self
                .ch(self
                    .ch
                    .client()
                    .query_raw(&sql)
                    .fetch_all::<(String, String, u64)>())
                .await?;
            for (id, kind, n) in rows {
                if let (Ok(id), Some(part)) = (Uuid::parse_str(&id), Part::parse(&kind)) {
                    out.insert((id, part), n);
                }
            }
        }
        Ok(out)
    }

    /// The persons of `persons` erased since: read under the load's own prefix.
    async fn erased(
        &self,
        claim: &claim::Session,
        persons: &HashSet<Uuid>,
    ) -> Outcome<HashSet<Uuid>> {
        let ids: Vec<Uuid> = persons.iter().copied().collect();
        let mut out = HashSet::new();
        for chunk in ids.chunks(RECEIPT_CHUNK * 4) {
            let sql = format!(
                "SELECT DISTINCT toString(person_id) FROM `{}`.erased_subjects WHERE person_id IN ({})",
                self.database,
                id_list(chunk),
            );
            let rows: Vec<String> = claim
                .guard(self.ch(claim.ch.client().query_raw(&sql).fetch_all::<String>()))
                .await?;
            out.extend(rows.iter().filter_map(|r| Uuid::parse_str(r).ok()));
        }
        Ok(out)
    }

    /// One `INSERT` with the edge's pinned settings and the part's deduplication token, with no
    /// transaction open, under the load's own prefix and guarded by its claim.
    async fn insert_rows<T>(
        &self,
        claim: &claim::Session,
        table: &str,
        batch: Uuid,
        part: Part,
        rows: &[T],
    ) -> Outcome<()>
    where
        T: for<'a> Row<Value<'a> = T> + RowWrite,
    {
        if rows.is_empty() {
            return Ok(());
        }
        if let Some(gate) = &self.probe.before_insert {
            gate(claim.holder).await;
        }
        claim.ensure()?;
        if self.probe.fail_insert {
            return Err(AnalyticsError::Internal);
        }
        let mut client = claim.ch.insert_client().with_database(&self.database);
        for (name, value) in INSERT_SETTINGS {
            client = client.with_setting(*name, *value);
        }
        client = client.with_setting(TOKEN_SETTING, token(batch, Some(part.name())));
        let work = async {
            let mut insert = client.insert::<T>(table).await?;
            for row in rows {
                insert.write(row).await?;
            }
            insert.end().await
        };
        claim.guard(self.ch(work)).await
    }

    // ---- Postgres -------------------------------------------------------------------------

    async fn backlog(&self) -> Outcome<u64> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, self.cx)
            .await
            .map_err(unavailable)?;
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM analytics.archive_ledger WHERE status <> 'confirmed'",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    async fn advance_state(&self, started: Timestamp) -> Outcome<()> {
        let mut tx = crate::fence::begin_write(&self.deps.db, self.cx).await?;
        sqlx::query(
            "INSERT INTO analytics.reconcile_state (id, last_success_started_at) VALUES (true, $1)
             ON CONFLICT (id) DO UPDATE SET last_success_started_at = EXCLUDED.last_success_started_at",
        )
        .bind(started)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)
    }

    /// The hours to work, oldest first: unconfirmed ledger hours, then every hour from the one
    /// after the newest ledger hour up to the current one.
    async fn window(&self) -> Outcome<Vec<jiff::Timestamp>> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, self.cx)
            .await
            .map_err(unavailable)?;
        let open: Vec<Timestamp> = sqlx::query_scalar(
            "SELECT hour FROM analytics.archive_ledger WHERE status <> 'confirmed' ORDER BY hour",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let newest: Option<Timestamp> =
            sqlx::query_scalar("SELECT max(hour) FROM analytics.archive_ledger")
                .fetch_one(&mut *tx)
                .await
                .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        let current = floor_hour(self.now);
        let mut set: BTreeSet<jiff::Timestamp> = open.iter().map(|h| h.as_jiff()).collect();
        let mut next = match newest {
            Some(newest) => plus(newest.as_jiff(), hours(1)),
            None => plus(current, hours(-INITIAL_LOOKBACK_HOURS)),
        };
        while next <= current {
            set.insert(next);
            next = plus(next, hours(1));
        }
        Ok(set.into_iter().collect())
    }

    async fn load_pending(&mut self) -> Outcome<()> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, self.cx)
            .await
            .map_err(unavailable)?;
        let rows = sqlx::query(
            "SELECT batch_id, part, key FROM analytics.archive_missing
             WHERE loaded_at IS NULL ORDER BY min_received_at, batch_id, part",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        for row in rows {
            let batch: Uuid = row.try_get("batch_id").map_err(unavailable)?;
            let part: String = row.try_get("part").map_err(unavailable)?;
            let key: String = row.try_get("key").map_err(unavailable)?;
            let Some(part) = Part::parse(&part) else {
                continue;
            };
            let records = match read_records(self.reader, part.bucket(), &key).await {
                Ok(records) => records,
                Err(ArchiveReadError::NotFound) => {
                    tracing::warn!(%batch, part = part.name(), "an archive object to load has expired");
                    continue;
                }
                Err(e) => return Err(read_failed(e)),
            };
            self.load(batch, part, records).await?;
        }
        Ok(())
    }

    // ---- Manifests and pods ---------------------------------------------------------------

    async fn read_all_manifests(
        &self,
        work: &[jiff::Timestamp],
    ) -> Outcome<HashMap<String, PodSeen>> {
        let current = floor_hour(self.now);
        let mut hours_to_read: BTreeSet<jiff::Timestamp> = work.iter().copied().collect();
        for hour in work {
            let next = plus(*hour, hours(1));
            if next <= current {
                hours_to_read.insert(next);
            }
        }
        let mut seen: HashMap<String, PodSeen> = HashMap::new();
        for hour in hours_to_read {
            let objects = read_manifests(self.reader, &archive::manifest_hour_prefix(hour))
                .await
                .map_err(read_failed)?;
            for object in objects {
                match object {
                    ManifestObject::Manifest(m) => {
                        seen.entry(m.pod.clone()).or_default().manifests.push(m);
                    }
                    ManifestObject::Closed { pod, closed_at } => {
                        seen.entry(pod).or_default().closed_at = Some(closed_at);
                    }
                }
            }
        }
        for pod in seen.values_mut() {
            // Objects sharing a seq under different keys are all kept: their batch
            // lists are unioned by the hour checks, which dedupe by batch id.
            pod.manifests.sort_by_key(|m| (m.seq, m.minute));
        }
        Ok(seen)
    }

    /// The pods whose manifest sequence has a gap beyond what `archive_pod` knows, with the
    /// minute of the manifest after the gap. Reads only.
    async fn find_gaps(
        &self,
        seen: &HashMap<String, PodSeen>,
    ) -> Outcome<Vec<(String, jiff::Timestamp)>> {
        let mut gaps = Vec::new();
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, self.cx)
            .await
            .map_err(unavailable)?;
        for (pod, info) in seen {
            let known: Option<i64> =
                sqlx::query_scalar("SELECT last_seq FROM analytics.archive_pod WHERE pod = $1")
                    .bind(pod)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(unavailable)?;
            let mut expected = known.map_or(0, |s| s + 1);
            for m in &info.manifests {
                let seq = i64::try_from(m.seq).unwrap_or(i64::MAX);
                if seq < expected {
                    continue;
                }
                if seq > expected {
                    gaps.push((pod.clone(), m.minute));
                }
                expected = seq + 1;
            }
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(gaps)
    }

    /// Upserts `archive_pod` from the manifests read.
    async fn update_pods(&self, seen: &HashMap<String, PodSeen>) -> Outcome<()> {
        let mut tx = crate::fence::begin_write(&self.deps.db, self.cx).await?;
        for (pod, info) in seen {
            let closed_at = info.closed_at.map(|c| c.unwrap_or(self.now));
            let Some(first) = info.manifests.first() else {
                // Only a `closed` marker was read: the pod is known from earlier runs.
                if let Some(closed) = closed_at {
                    sqlx::query(
                        "UPDATE analytics.archive_pod SET closed_at = COALESCE(closed_at, $2) WHERE pod = $1",
                    )
                    .bind(pod)
                    .bind(sql_ts(closed))
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?;
                }
                continue;
            };
            let Some(last) = info.manifests.last() else {
                continue;
            };
            // Variants of the last seq: the oldest `pending_since` per property is the safe one.
            let mut oldest: BTreeMap<String, jiff::Timestamp> = BTreeMap::new();
            for m in info.manifests.iter().filter(|m| m.seq == last.seq) {
                for (p, at) in &m.pending_since {
                    let slot = oldest.entry(p.to_string()).or_insert(*at);
                    *slot = (*slot).min(*at);
                }
            }
            let pending: BTreeMap<String, String> = oldest
                .into_iter()
                .map(|(p, at)| (p, at.to_string()))
                .collect();
            sqlx::query(
                "INSERT INTO analytics.archive_pod
                     (pod, first_seen, last_manifest_at, last_seq, pending_since, closed_at)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (pod) DO UPDATE SET
                     first_seen = LEAST(archive_pod.first_seen, EXCLUDED.first_seen),
                     last_manifest_at = CASE WHEN EXCLUDED.last_seq >= archive_pod.last_seq
                         THEN EXCLUDED.last_manifest_at ELSE archive_pod.last_manifest_at END,
                     pending_since = CASE WHEN EXCLUDED.last_seq >= archive_pod.last_seq
                         THEN EXCLUDED.pending_since ELSE archive_pod.pending_since END,
                     repaired_at = CASE WHEN EXCLUDED.last_seq > archive_pod.last_seq
                         THEN NULL ELSE archive_pod.repaired_at END,
                     last_seq = GREATEST(archive_pod.last_seq, EXCLUDED.last_seq),
                     closed_at = COALESCE(archive_pod.closed_at, EXCLUDED.closed_at)",
            )
            .bind(pod)
            .bind(sql_ts(first.minute))
            .bind(sql_ts(last.minute))
            .bind(i64::try_from(last.seq).unwrap_or(i64::MAX))
            .bind(sqlx::types::Json(&pending))
            .bind(closed_at.map(sql_ts))
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)
    }

    async fn repair_stale_pods(&mut self) -> Outcome<()> {
        let cutoff = plus(
            self.now,
            SignedDuration::from_mins(-POD_STALE_AFTER_MINUTES),
        );
        let mut tx = crate::fence::begin_write(&self.deps.db, self.cx).await?;
        let stale: Vec<(String, Timestamp)> = sqlx::query_as(
            "SELECT pod, last_manifest_at FROM analytics.archive_pod
             WHERE closed_at IS NULL AND repaired_at IS NULL AND last_manifest_at < $1
             ORDER BY last_manifest_at, pod",
        )
        .bind(sql_ts(cutoff))
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        for (pod, last) in stale {
            self.repair_around(&pod, last.as_jiff()).await?;
            let mut tx = crate::fence::begin_write(&self.deps.db, self.cx).await?;
            sqlx::query("UPDATE analytics.archive_pod SET repaired_at = $2 WHERE pod = $1")
                .bind(&pod)
                .bind(sql_ts(self.now))
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)?;
            self.stats.pods_repaired += 1;
        }
        Ok(())
    }

    /// Lists the pod's object prefixes for the hour of `around` and the hours on either side
    /// (D4 bounds a batch's key hour to those) and treats the batches its manifests do not list
    /// as found: a batch counts as archived only when its event object exists (its PII object
    /// is written first).
    async fn repair_around(&mut self, pod: &str, around: jiff::Timestamp) -> Outcome<()> {
        let centre = floor_hour(around);
        for offset in [-1, 0, 1] {
            let hour = plus(centre, hours(offset));
            let mut known: HashSet<Uuid> = HashSet::new();
            let listed = read_manifests(
                self.reader,
                &format!("{}pod={pod}/", archive::manifest_hour_prefix(hour)),
            )
            .await
            .map_err(read_failed)?;
            for object in listed {
                if let ManifestObject::Manifest(m) = object {
                    known.extend(m.batches.iter().map(|b| b.batch_id));
                }
            }
            let event_keys = self
                .reader
                .list(
                    ArchiveBucket::Events,
                    &archive::pod_prefix(Stream::Events, hour, pod),
                )
                .await
                .map_err(read_failed)?;
            let pii_keys: HashMap<Uuid, String> = self
                .reader
                .list(
                    ArchiveBucket::Pii,
                    &archive::pod_prefix(Stream::Pii, hour, pod),
                )
                .await
                .map_err(read_failed)?
                .into_iter()
                .filter_map(|k| batch_of_key(&k).map(|id| (id, k)))
                .collect();
            let mut found = Vec::new();
            for key in event_keys {
                let Some(id) = batch_of_key(&key) else {
                    continue;
                };
                if known.contains(&id) || pod_of_key(&key) != Some(pod) {
                    continue;
                }
                match self.describe(id, key, pii_keys.get(&id).cloned()).await {
                    Ok(batch) => found.push(batch),
                    Err(ArchiveReadError::NotFound) => {}
                    Err(e) => return Err(read_failed(e)),
                }
            }
            self.compare_and_load(&found, hour).await?;
        }
        Ok(())
    }

    /// A manifest entry for an object found by listing, from its decoded records.
    async fn describe(
        &self,
        batch_id: Uuid,
        key: String,
        pii_key: Option<String>,
    ) -> Result<ManifestBatch, ArchiveReadError> {
        let records = read_records(self.reader, ArchiveBucket::Events, &key).await?;
        let mut rows = 0u64;
        let mut consent_rows = 0u64;
        let mut by_property: BTreeMap<u16, u64> = BTreeMap::new();
        let mut times: Vec<i64> = Vec::new();
        for record in &records {
            match record {
                Record::Event(e) => {
                    rows += 1;
                    *by_property.entry(e.property_id).or_default() += 1;
                    times.push(e.received_at);
                }
                Record::Consent(c) => {
                    consent_rows += 1;
                    times.push(c.timestamp);
                }
                Record::Pii(_) => {}
            }
        }
        let mut pii_rows = 0u64;
        if let Some(pii_key) = &pii_key {
            for record in read_records(self.reader, ArchiveBucket::Pii, pii_key).await? {
                if let Record::Pii(p) = record {
                    pii_rows += 1;
                    times.push(p.received_at);
                }
            }
        }
        let at = |ms: i64| jiff::Timestamp::from_millisecond(ms).unwrap_or(self.now);
        Ok(ManifestBatch {
            batch_id,
            key,
            pii_key,
            rows,
            rows_by_property: by_property,
            consent_rows,
            pii_rows,
            min_received_at: times.iter().min().map_or(self.now, |ms| at(*ms)),
            max_received_at: times.iter().max().map_or(self.now, |ms| at(*ms)),
        })
    }

    // ---- Comparison and load --------------------------------------------------------------

    /// Compares each listed batch's parts with their receipts, records and loads the missing
    /// ones, and returns the duplicate rows found.
    async fn compare_and_load(
        &mut self,
        batches: &[ManifestBatch],
        hour: jiff::Timestamp,
    ) -> Outcome<u64> {
        let mut unique: BTreeMap<Uuid, &ManifestBatch> = BTreeMap::new();
        for batch in batches {
            unique.entry(batch.batch_id).or_insert(batch);
        }
        if unique.is_empty() {
            return Ok(0);
        }
        let ids: Vec<Uuid> = unique.keys().copied().collect();
        // Parts already recorded (loaded, or waiting for a retry) are not compared again: a part
        // that skipped erased rows has fewer rows than its manifest says.
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, self.cx)
            .await
            .map_err(unavailable)?;
        let recorded: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT batch_id, part FROM analytics.archive_missing WHERE batch_id = ANY($1)",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        let recorded: HashSet<(Uuid, Part)> = recorded
            .into_iter()
            .filter_map(|(id, part)| Part::parse(&part).map(|p| (id, p)))
            .collect();

        let event_batches: Vec<&ManifestBatch> = unique
            .values()
            .copied()
            .filter(|b| b.rows > 0 && !recorded.contains(&(b.batch_id, Part::Events)))
            .collect();
        let mut event_receipts = HashMap::new();
        if !event_batches.is_empty() {
            let lo = event_batches
                .iter()
                .map(|b| b.min_received_at)
                .min()
                .map_or(hour, floor_hour);
            let hi = event_batches
                .iter()
                .map(|b| b.max_received_at)
                .max()
                .map_or(hour, floor_hour);
            let event_ids: Vec<Uuid> = event_batches.iter().map(|b| b.batch_id).collect();
            event_receipts = self.event_receipts(&event_ids, lo, hi).await?;
        }
        let side_receipts = if unique
            .values()
            .any(|b| b.consent_rows > 0 || b.pii_rows > 0)
        {
            self.side_receipts(&ids).await?
        } else {
            HashMap::new()
        };

        let mut duplicates = 0u64;
        let mut missing: Vec<(&ManifestBatch, Part)> = Vec::new();
        for batch in unique.values().copied() {
            let wanted = [
                (Part::Events, batch.rows, None),
                (Part::Consent, batch.consent_rows, None),
                (
                    Part::Pii,
                    if batch.pii_key.is_some() {
                        batch.pii_rows
                    } else {
                        0
                    },
                    None::<()>,
                ),
            ];
            for (part, expected, _) in wanted {
                if expected == 0 || recorded.contains(&(batch.batch_id, part)) {
                    continue;
                }
                let have = match part {
                    Part::Events => event_receipts.get(&batch.batch_id).copied().unwrap_or(0),
                    Part::Consent | Part::Pii => side_receipts
                        .get(&(batch.batch_id, part))
                        .copied()
                        .unwrap_or(0),
                };
                if have < expected {
                    missing.push((batch, part));
                } else {
                    duplicates += have - expected;
                }
            }
        }
        for (batch, part) in missing {
            self.restore(batch, part, hour).await?;
        }
        Ok(duplicates)
    }

    /// Records a missing part and loads it from its archive object.
    async fn restore(
        &mut self,
        batch: &ManifestBatch,
        part: Part,
        hour: jiff::Timestamp,
    ) -> Outcome<()> {
        let key = match part {
            Part::Events | Part::Consent => Some(batch.key.clone()),
            Part::Pii => batch.pii_key.clone(),
        };
        let Some(key) = key else {
            return Ok(());
        };
        let records = match read_records(self.reader, part.bucket(), &key).await {
            Ok(records) => records,
            Err(ArchiveReadError::NotFound) => {
                tracing::warn!(batch = %batch.batch_id, part = part.name(), "an archive object listed in a manifest is gone");
                return Ok(());
            }
            Err(e) => return Err(read_failed(e)),
        };
        let mut properties: BTreeSet<i16> = BTreeSet::new();
        let mut rows = 0i64;
        for record in &records {
            match (part, record) {
                (Part::Events, Record::Event(e)) => {
                    rows += 1;
                    properties.extend(i16::try_from(e.property_id));
                }
                (Part::Consent, Record::Consent(c)) => {
                    rows += 1;
                    properties.extend(i16::try_from(c.property_id));
                }
                (Part::Pii, Record::Pii(_)) => {
                    rows += 1;
                    properties.extend(
                        batch
                            .rows_by_property
                            .keys()
                            .filter_map(|p| i16::try_from(*p).ok()),
                    );
                }
                _ => {}
            }
        }
        let properties: Vec<i16> = properties.into_iter().collect();
        let mut tx = crate::fence::begin_write(&self.deps.db, self.cx).await?;
        let inserted = sqlx::query(
            "INSERT INTO analytics.archive_missing
                 (batch_id, part, hour, key, property_ids, min_received_at, rows, found_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (batch_id, part) DO NOTHING",
        )
        .bind(batch.batch_id)
        .bind(part.name())
        .bind(sql_ts(hour))
        .bind(&key)
        .bind(&properties)
        .bind(sql_ts(batch.min_received_at))
        .bind(rows)
        .bind(sql_ts(self.now))
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        self.stats.missing_found += inserted.rows_affected();
        self.load(batch.batch_id, part, records).await
    }

    /// Inserts a part's rows, leaving out erased subjects' event and trait rows (consent records
    /// are always loaded, ADR-0068), and marks the part loaded.
    ///
    /// The load holds a claim (plan D2) from before its first ClickHouse statement to the end of
    /// the insert, with no Postgres transaction open in between.
    async fn load(&mut self, batch: Uuid, part: Part, records: Vec<Record>) -> Outcome<()> {
        // Before the `erased` read, so a later erasure barrier can rely on the claim.
        let session = claim::Session::claim(
            &self.deps.db,
            self.cx,
            self.ch,
            batch,
            part.name(),
            self.probe.timing,
        )
        .await?;
        let mut held = claim::Held::new(session, self.probe.release_on_drop);
        let landed = self.insert_part(held.session(), batch, part, records).await;
        if let Err(e) = landed {
            held.session().release_failed().await;
            held.done();
            return Err(e);
        }
        // The insert answered: release the claim (unfenced), then mark the part loaded.
        let released = held.session().delete_row().await;
        if released.is_ok() {
            held.done();
        }
        released?;
        let mut tx = crate::fence::begin_write(&self.deps.db, self.cx).await?;
        sqlx::query(
            "UPDATE analytics.archive_missing SET loaded_at = $3 WHERE batch_id = $1 AND part = $2",
        )
        .bind(batch)
        .bind(part.name())
        .bind(sql_ts(self.now))
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        self.stats.parts_loaded += 1;
        Ok(())
    }

    /// The erased read and the insert of one part.
    async fn insert_part(
        &self,
        claim: &claim::Session,
        batch: Uuid,
        part: Part,
        records: Vec<Record>,
    ) -> Outcome<()> {
        match part {
            Part::Events => {
                let rows: Vec<EventRow> = records
                    .into_iter()
                    .filter_map(|r| match r {
                        Record::Event(e) => Some(*e),
                        _ => None,
                    })
                    .collect();
                let erased = self
                    .erased(claim, &rows.iter().map(|r| r.person_id).collect())
                    .await?;
                let rows: Vec<EventRow> = rows
                    .into_iter()
                    .filter(|r| !erased.contains(&r.person_id))
                    .collect();
                self.insert_rows(claim, "events", batch, part, &rows).await
            }
            Part::Consent => {
                let rows: Vec<ConsentRecordRow> = records
                    .into_iter()
                    .filter_map(|r| match r {
                        Record::Consent(c) => Some(c),
                        _ => None,
                    })
                    .collect();
                self.insert_rows(claim, "consent_records", batch, part, &rows)
                    .await
            }
            Part::Pii => {
                let rows: Vec<IdentifyPiiRow> = records
                    .into_iter()
                    .filter_map(|r| match r {
                        Record::Pii(p) => Some(p),
                        _ => None,
                    })
                    .collect();
                let erased = self
                    .erased(claim, &rows.iter().map(|r| r.person_id).collect())
                    .await?;
                let rows: Vec<IdentifyPiiRow> = rows
                    .into_iter()
                    .filter(|r| !erased.contains(&r.person_id))
                    .collect();
                self.insert_rows(claim, "identify_pii_queue", batch, part, &rows)
                    .await
            }
        }
    }

    // ---- The ledger -----------------------------------------------------------------------

    async fn check_hour(&mut self, hour: jiff::Timestamp, manifests: &[&Manifest]) -> Outcome<()> {
        let batches: Vec<ManifestBatch> = manifests
            .iter()
            .flat_map(|m| m.batches.iter().cloned())
            .collect();
        let pods: BTreeSet<&str> = manifests.iter().map(|m| m.pod.as_str()).collect();
        let duplicates = self.compare_and_load(&batches, hour).await?;
        self.stats.hours_checked += 1;
        self.stats.duplicate_rows += duplicates;
        let unique: BTreeMap<Uuid, &ManifestBatch> =
            batches.iter().map(|b| (b.batch_id, b)).collect();
        let rows: u64 = unique.values().map(|b| b.rows).sum();
        let end = plus(hour, hours(1));

        let mut tx = crate::fence::begin_write(&self.deps.db, self.cx).await?;
        let missing: i64 =
            sqlx::query_scalar("SELECT count(*) FROM analytics.archive_missing WHERE hour = $1")
                .bind(sql_ts(hour))
                .fetch_one(&mut *tx)
                .await
                .map_err(unavailable)?;
        let unloaded: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM analytics.archive_missing WHERE hour = $1 AND loaded_at IS NULL",
        )
        .bind(sql_ts(hour))
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        // A pod that registered before the hour ended must be closed, seen after the hour's end
        // or repaired: until then it may hold batches no manifest lists.
        let unaccounted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM analytics.archive_pod
             WHERE first_seen < $1 AND closed_at IS NULL AND repaired_at IS NULL
               AND (last_manifest_at IS NULL OR last_manifest_at < $1)",
        )
        .bind(sql_ts(end))
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let confirmed = unloaded == 0
            && unaccounted == 0
            && self.now >= plus(end, SignedDuration::from_mins(CONFIRM_AFTER_MINUTES));
        let status = if confirmed {
            "confirmed"
        } else if unloaded > 0 {
            "repairing"
        } else {
            "open"
        };
        sqlx::query(
            "INSERT INTO analytics.archive_ledger
                 (hour, status, pods_seen, batches, rows, missing, duplicate_rows, checked_at, confirmed_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, CASE WHEN $2 = 'confirmed' THEN $8 END)
             ON CONFLICT (hour) DO UPDATE SET
                 status = EXCLUDED.status, pods_seen = EXCLUDED.pods_seen,
                 batches = EXCLUDED.batches, rows = EXCLUDED.rows, missing = EXCLUDED.missing,
                 duplicate_rows = EXCLUDED.duplicate_rows, checked_at = EXCLUDED.checked_at,
                 confirmed_at = COALESCE(archive_ledger.confirmed_at, EXCLUDED.confirmed_at)",
        )
        .bind(sql_ts(hour))
        .bind(status)
        .bind(i32::try_from(pods.len()).unwrap_or(i32::MAX))
        .bind(i64::try_from(unique.len()).unwrap_or(i64::MAX))
        .bind(i64::try_from(rows).unwrap_or(i64::MAX))
        .bind(missing)
        .bind(i64::try_from(duplicates).unwrap_or(i64::MAX))
        .bind(sql_ts(self.now))
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        if confirmed {
            self.stats.hours_confirmed += 1;
        }
        Ok(())
    }
}

/// `'id', 'id', …` of hyphenated UUIDs (no quoting needed).
fn id_list(ids: &[Uuid]) -> String {
    ids.iter()
        .map(|id| format!("'{}'", id.hyphenated()))
        .collect::<Vec<_>>()
        .join(", ")
}

struct Reconcile {
    deps: AnalyticsDeps,
}

impl JobHandler for Reconcile {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("analytics", self.deps.clock.clone());
            if !self.deps.settings.is_on(&ENABLED, cx.principal()) {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = reconcile(&self.deps, &cx) => result.map(|_| ()).map_err(|e| {
                    tracing::error!(error = %e, "analytics reconcile failed");
                    JobError::retryable("the reconcile pass failed")
                }),
            }
        })
    }
}

/// `analytics.reconcile` on the `default` queue. One attempt: the next schedule tick is the retry.
#[must_use]
pub fn reconcile_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: RECONCILE_KIND,
            queue: "default",
            max_attempts: 1,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Reconcile { deps }),
    )
}

/// Every two minutes; a missed or overlapping run is skipped (the next one catches up).
#[must_use]
pub fn reconcile_schedule() -> StaticSchedule {
    StaticSchedule {
        name: RECONCILE_KIND,
        cron: "*/2 * * * *",
        timezone: "UTC",
        kind: RECONCILE_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_runs_every_two_minutes_on_the_default_queue_without_overlap() {
        let schedule = reconcile_schedule();
        assert_eq!(schedule.cron, "*/2 * * * *");
        assert!(matches!(schedule.overlap, Overlap::Skip));
        assert!(matches!(schedule.misfire, Misfire::Skip));
        assert_eq!(schedule.kind, RECONCILE_KIND);
    }

    #[test]
    fn hours_floor_to_the_utc_hour() {
        let at: jiff::Timestamp = "2026-10-27T10:59:59.999Z".parse().unwrap();
        assert_eq!(floor_hour(at).to_string(), "2026-10-27T10:00:00Z");
    }

    #[test]
    fn receipt_id_lists_are_quoted_hyphenated_uuids() {
        let id = Uuid::from_u128(1);
        assert_eq!(id_list(&[id, id]), format!("'{id}', '{id}'"));
    }
}
