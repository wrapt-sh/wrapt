//! `analytics.compaction` (plan DT3 D22 as refined by review M7, ADR-0062 "Compaction"): once a
//! week the person overrides of old anonymous ids are folded into the history and dropped.
//!
//! An override `A → U` (the link of anonymous id `A` to person `U`, `A` being the UUIDv5 person of
//! the anonymous id) is compacted only when **all** of these hold:
//!
//! * its link (`identity_link`) is older than 30 days and not compacted yet;
//! * no `events` row with `person_id = A` has a `timestamp` or `_inserted_at` in the last 30 days
//!   (the archive and late-event window: no replay or late event can still bring `A`);
//! * no `sessions` row of `A` ends or starts in the last 30 days;
//! * `A` has no row in `experiment_exposures` (exposure persons keep their overrides, so package
//!   G's downstream tables never see a rewrite).
//!
//! Then, for a batch of such links:
//!
//! 1. every `events` partition holding any `A` of the batch is rewritten **once**: the partition is
//!    copied (`INSERT … SELECT`) into a staging table `events_compact_<week>` with `person_id`
//!    resolved to `U`, and `REPLACE PARTITION` swaps it in. A partition is rewritten only when it
//!    is sealed (its week ended more than 30 days ago, so nothing but a replay can still reach it);
//!    a link with an unsealed partition waits for a later week. The copy is verified against the
//!    source (row count and newest `_inserted_at` unchanged, copy complete) before the swap, and
//!    the staging table is dropped afterwards, also after a failure, so an error leaves the
//!    original partition and the override in place;
//! 2. the `sessions` rows of every `A` are re-inserted with `person_id = U` and a higher `version`;
//! 3. in one Postgres transaction under the namespace advisory locks of the identity job: the
//!    links are marked `compacted_at` (only when unchanged since they were read), a version is
//!    drawn from `identity_seq`, and the override tombstone (`is_deleted = 1`) is written to
//!    `person_overrides` before the commit. A tombstone that fails rolls the marks back;
//! 4. after the commit the retired keys' rows (versions up to the tombstone) are deleted from
//!    `person_overrides` and the override dictionary is reloaded in full, so the keys leave it
//!    (the dictionary source maps a deleted key to itself, which would keep it a key forever).
//!
//! A re-run finds nothing left to rewrite and writes the same tombstone again: idempotent. When an
//! anonymous id returns after compaction the identity job writes its override again with a newer
//! `seq` (rules, `identity::rules`), which wins over the tombstone.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use jiff::tz::TimeZone;
use serde::Deserialize;
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_analytics_ingest::ids::person_id_for_anonymous;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{JobHandler, JobSpec, StaticSchedule};

use crate::SCHEMA;
use crate::dedupe::{database, job, schedule};
use crate::identity::lock_namespaces;
use crate::identity::push::OverrideRow;
use crate::service::{AnalyticsDeps, unavailable};

/// The kind of the weekly job.
pub const COMPACTION_KIND: &str = "analytics.compaction";
/// The quiet period of a link, of its events and of its sessions.
pub const QUIET_DAYS: i64 = 30;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const PAGE: i64 = 2000;

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactionReport {
    /// Links old enough to be looked at.
    pub candidates: u64,
    /// Links kept because of recent events or sessions, or an exposure.
    pub kept: u64,
    /// Links waiting for a partition to be sealed, or whose partition changed during the copy.
    pub deferred: u64,
    /// Links compacted.
    pub compacted: u64,
    /// `events` partitions rewritten.
    pub partitions: u64,
}

#[derive(Debug, Clone)]
struct Link {
    namespace: String,
    anonymous_id: String,
    target: Uuid,
    seq: i64,
    old: Uuid,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct PartitionOf {
    person: String,
    week: String,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct Snapshot {
    rows: u64,
    newest: i64,
}

fn literal_list<'a>(ids: impl IntoIterator<Item = &'a Uuid>) -> String {
    ids.into_iter()
        .map(|id| format!("'{id}'"))
        .collect::<Vec<_>>()
        .join(",")
}

/// `person_id` with each `A` of the batch replaced by its `U`. `transform` has no UUID form, so
/// it works on the text of the id (a constant array of strings is looked up through a hash).
fn resolve_expr(links: &[&Link]) -> String {
    let olds = literal_list(links.iter().map(|l| &l.old));
    let news = literal_list(links.iter().map(|l| &l.target));
    format!("toUUID(transform(toString(person_id), [{olds}], [{news}], toString(person_id)))")
}

fn staging_name(week: &str) -> String {
    format!("events_compact_{}", week.replace('-', ""))
}

/// The statements that rewrite one `events` partition (exposed for the tests).
#[must_use]
pub fn rewrite_statements(database: &str, week: &str, resolve: &str) -> [String; 4] {
    let staging = staging_name(week);
    [
        format!("DROP TABLE IF EXISTS `{database}`.`{staging}`"),
        format!("CREATE TABLE `{database}`.`{staging}` AS `{database}`.events"),
        format!(
            "INSERT INTO `{database}`.`{staging}`
             SELECT * REPLACE ({resolve} AS person_id) FROM `{database}`.events
              WHERE toMonday(timestamp) = toDate('{week}')"
        ),
        format!(
            "ALTER TABLE `{database}`.events REPLACE PARTITION '{week}' FROM `{database}`.`{staging}`"
        ),
    ]
}

async fn fetch<T>(ch: &ClickHouse, sql: &str) -> Result<Vec<T>, AnalyticsError>
where
    T: for<'a> clickhouse::Row<Value<'a> = T> + serde::de::DeserializeOwned + 'static,
{
    ch.client()
        .query_raw(sql)
        .fetch_all::<T>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))
}

async fn exec(ch: &ClickHouse, sql: &str) -> Result<(), AnalyticsError> {
    ch.execute(sql).await.map_err(unavailable)
}

/// The links of the page that must stay: recent events, recent sessions or an exposure.
async fn blocked(
    ch: &ClickHouse,
    db: &str,
    cutoff_ms: i64,
    links: &[Link],
) -> Result<BTreeSet<Uuid>, AnalyticsError> {
    let ids = literal_list(links.iter().map(|l| &l.old));
    let cutoff = format!("fromUnixTimestamp64Milli({cutoff_ms}, 'UTC')");
    let sql = format!(
        "SELECT DISTINCT toString(person_id) FROM (
             SELECT person_id FROM `{db}`.events
              WHERE person_id IN ({ids}) AND (timestamp >= {cutoff} OR _inserted_at >= {cutoff})
             UNION ALL
             SELECT person_id FROM `{db}`.sessions
              WHERE person_id IN ({ids}) AND (`end` >= {cutoff} OR key_date >= toDate({cutoff}))
             UNION ALL
             SELECT person_id FROM `{db}`.experiment_exposures WHERE person_id IN ({ids}))"
    );
    Ok(fetch::<String>(ch, &sql)
        .await?
        .iter()
        .filter_map(|s| s.parse().ok())
        .collect())
}

async fn snapshot(ch: &ClickHouse, db: &str, week: &str) -> Result<Snapshot, AnalyticsError> {
    let sql = format!(
        "SELECT count() AS rows, max(toInt64(toUnixTimestamp64Milli(_inserted_at))) AS newest
           FROM `{db}`.events WHERE toMonday(timestamp) = toDate('{week}')"
    );
    fetch::<Snapshot>(ch, &sql)
        .await?
        .into_iter()
        .next()
        .ok_or(AnalyticsError::Internal)
}

/// Rewrites one partition. `Ok(false)` when the partition changed while it was copied (the swap
/// did not happen). The staging table is dropped in every case.
async fn rewrite_partition(
    ch: &ClickHouse,
    db: &str,
    week: &str,
    resolve: &str,
) -> Result<bool, AnalyticsError> {
    let [drop, create, insert, replace] = rewrite_statements(db, week, resolve);
    let staging = staging_name(week);
    let result = async {
        exec(ch, &drop).await?;
        let before = snapshot(ch, db, week).await?;
        exec(ch, &create).await?;
        exec(ch, &insert).await?;
        let copied = fetch::<u64>(ch, &format!("SELECT count() FROM `{db}`.`{staging}`"))
            .await?
            .first()
            .copied()
            .unwrap_or(0);
        let after = snapshot(ch, db, week).await?;
        if after.rows != before.rows || after.newest != before.newest || copied != before.rows {
            tracing::warn!(
                week,
                "an events partition changed while it was compacted; kept"
            );
            return Ok(false);
        }
        exec(ch, &replace).await?;
        Ok(true)
    }
    .await;
    if let Err(e) = exec(ch, &format!("DROP TABLE IF EXISTS `{db}`.`{staging}`")).await {
        tracing::warn!(error = %e, week, "a compaction staging table could not be dropped");
    }
    result
}

async fn insert_overrides(
    ch: &ClickHouse,
    db: &str,
    rows: &[OverrideRow],
) -> Result<(), AnalyticsError> {
    if rows.is_empty() {
        return Ok(());
    }
    let client = ch.insert_client().with_database(db);
    let work = async {
        let mut insert = client.insert::<OverrideRow>("person_overrides").await?;
        for row in rows {
            insert.write(row).await?;
        }
        insert.end().await
    };
    work.await.map_err(|e| unavailable(ch.map_error(&e)))
}

/// Marks the links compacted and writes the tombstones, in one Postgres transaction.
async fn finalise(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    ch: &ClickHouse,
    db: &str,
    links: &[&Link],
) -> Result<u64, AnalyticsError> {
    if links.is_empty() {
        return Ok(0);
    }
    let mut tx = crate::fence::begin_write(&deps.db, cx).await?;
    lock_namespaces(&mut tx, links.iter().map(|l| l.namespace.as_str()))
        .await
        .map_err(unavailable)?;
    let version: i64 = sqlx::query_scalar("SELECT nextval('analytics.identity_seq')")
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
    let namespaces: Vec<String> = links.iter().map(|l| l.namespace.clone()).collect();
    let anonymous: Vec<String> = links.iter().map(|l| l.anonymous_id.clone()).collect();
    let seqs: Vec<i64> = links.iter().map(|l| l.seq).collect();
    let done = sqlx::query(
        "UPDATE analytics.identity_link l SET compacted_at = $1
           FROM unnest($2::text[], $3::text[], $4::bigint[]) AS t(ns, anon, seq)
          WHERE l.namespace = t.ns AND l.anonymous_id = t.anon AND l.seq = t.seq
            AND l.compacted_at IS NULL
        RETURNING l.namespace, l.anonymous_id, l.person_id",
    )
    .bind(cx.now())
    .bind(&namespaces)
    .bind(&anonymous)
    .bind(&seqs)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let mut tombstones = Vec::with_capacity(done.len());
    for row in &done {
        let namespace: String = row.try_get("namespace").map_err(unavailable)?;
        let anonymous_id: String = row.try_get("anonymous_id").map_err(unavailable)?;
        let person_id: Uuid = row.try_get("person_id").map_err(unavailable)?;
        tombstones.push(OverrideRow {
            old_person_id: person_id_for_anonymous(&namespace, &anonymous_id),
            person_id,
            version: u64::try_from(version).map_err(unavailable)?,
            is_deleted: 1,
        });
    }
    // The tombstones go in before the commit: a failure rolls the marks back.
    insert_overrides(ch, db, &tombstones).await?;
    tx.commit().await.map_err(unavailable)?;
    // The tombstones have done their job (the dictionary refresh sees them before the keys go);
    // now the retired keys leave the table. A revival has a higher version and is kept.
    if let Some(first) = tombstones.first() {
        let keys: Vec<Uuid> = tombstones.iter().map(|t| t.old_person_id).collect();
        exec(
            ch,
            &format!(
                "ALTER TABLE `{db}`.person_overrides DELETE
                  WHERE old_person_id IN ({}) AND version <= {} SETTINGS mutations_sync = 2",
                literal_list(&keys),
                first.version
            ),
        )
        .await?;
    }
    Ok(tombstones.len() as u64)
}

/// Rebuilds `person_overrides_dict` from the table so that keys whose rows were removed leave
/// the dictionary: the periodic refresh is incremental (`UPDATE_FIELD`) and never forgets a key,
/// but an explicit `SYSTEM RELOAD DICTIONARY` is a full load (checked on ClickHouse 26.8), so no
/// DDL change is needed. The job needs the `SYSTEM RELOAD DICTIONARY` privilege on the
/// dictionary.
pub(crate) async fn reload_override_dictionary(
    ch: &ClickHouse,
    db: &str,
) -> Result<(), AnalyticsError> {
    exec(
        ch,
        &format!("SYSTEM RELOAD DICTIONARY `{db}`.person_overrides_dict"),
    )
    .await
}

async fn page(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    after: &(String, String),
    quiet_before: jiff::Timestamp,
) -> Result<Vec<Link>, AnalyticsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let rows = sqlx::query(
        "SELECT namespace, anonymous_id, person_id, seq FROM analytics.identity_link
          WHERE compacted_at IS NULL AND first_seen < $1
            AND COALESCE(last_seen_at, first_seen) < $1
            AND (namespace, anonymous_id) > ($2, $3)
          ORDER BY namespace, anonymous_id LIMIT $4",
    )
    .bind(wrapt_core::Timestamp::from_jiff(quiet_before))
    .bind(&after.0)
    .bind(&after.1)
    .bind(PAGE)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let namespace: String = row.try_get("namespace").map_err(unavailable)?;
        let anonymous_id: String = row.try_get("anonymous_id").map_err(unavailable)?;
        out.push(Link {
            old: person_id_for_anonymous(&namespace, &anonymous_id),
            target: row.try_get("person_id").map_err(unavailable)?,
            seq: row.try_get("seq").map_err(unavailable)?,
            namespace,
            anonymous_id,
        });
    }
    Ok(out)
}

/// One run (see the module documentation).
///
/// # Errors
/// A store or ClickHouse failure; the originals and the overrides stay in place.
pub async fn run_compaction(
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<CompactionReport, AnalyticsError> {
    crate::fence::check(&deps.db, cx).await?;
    let mut report = CompactionReport::default();
    let Some(ch) = &deps.clickhouse else {
        return Ok(report);
    };
    let Some(db) = database(ch, "compaction") else {
        return Ok(report);
    };
    let now = cx.now().as_jiff();
    let cutoff_ms = now.as_millisecond() - QUIET_DAYS * DAY_MS;
    let quiet_before = jiff::Timestamp::from_millisecond(cutoff_ms).map_err(unavailable)?;
    let mut after = (String::new(), String::new());
    loop {
        let links = page(deps, cx, &after, quiet_before).await?;
        let Some(last) = links.last() else {
            break;
        };
        after = (last.namespace.clone(), last.anonymous_id.clone());
        report.candidates += links.len() as u64;

        let stay = blocked(ch, &db, cutoff_ms, &links).await?;
        let (kept, free): (Vec<&Link>, Vec<&Link>) =
            links.iter().partition(|l| stay.contains(&l.old));
        report.kept += kept.len() as u64;
        if free.is_empty() {
            continue;
        }

        // The partitions holding each free anonymous person.
        let ids = literal_list(free.iter().map(|l| &l.old));
        let held = fetch::<PartitionOf>(
            ch,
            &format!(
                "SELECT toString(person_id) AS person, toString(toMonday(timestamp)) AS week
                   FROM `{db}`.events WHERE person_id IN ({ids})
                  GROUP BY person_id, toMonday(timestamp)"
            ),
        )
        .await?;
        let mut weeks_of: BTreeMap<Uuid, BTreeSet<String>> = BTreeMap::new();
        for h in held {
            if let Ok(person) = h.person.parse() {
                weeks_of.entry(person).or_default().insert(h.week);
            }
        }
        // A partition is rewritten when its week ended before the quiet period began.
        let sealed = |week: &str| {
            week.parse::<jiff::civil::Date>()
                .ok()
                .and_then(|d| d.checked_add(jiff::ToSpan::days(7)).ok())
                .and_then(|end| end.to_zoned(TimeZone::UTC).ok())
                .is_some_and(|end| end.timestamp().as_millisecond() <= cutoff_ms)
        };
        let (ready, waiting): (Vec<&Link>, Vec<&Link>) = free.into_iter().partition(|l| {
            weeks_of
                .get(&l.old)
                .is_none_or(|weeks| weeks.iter().all(|w| sealed(w)))
        });
        report.deferred += waiting.len() as u64;
        if ready.is_empty() {
            continue;
        }

        let resolve = resolve_expr(&ready);
        let weeks: BTreeSet<&String> = ready
            .iter()
            .filter_map(|l| weeks_of.get(&l.old))
            .flatten()
            .collect();
        let mut unchanged: BTreeSet<&str> = BTreeSet::new();
        let mut moved: BTreeSet<&str> = BTreeSet::new();
        for week in weeks {
            if rewrite_partition(ch, &db, week, &resolve).await? {
                report.partitions += 1;
                unchanged.insert(week);
            } else {
                moved.insert(week);
            }
        }
        let (done, retry): (Vec<&Link>, Vec<&Link>) = ready.into_iter().partition(|l| {
            weeks_of
                .get(&l.old)
                .is_none_or(|weeks| weeks.iter().all(|w| !moved.contains(w.as_str())))
        });
        report.deferred += retry.len() as u64;
        if done.is_empty() {
            continue;
        }

        let resolve = resolve_expr(&done);
        let ids = literal_list(done.iter().map(|l| &l.old));
        exec(
            ch,
            &format!(
                "INSERT INTO `{db}`.sessions
                 SELECT * REPLACE ({resolve} AS person_id,
                        greatest(version + 1, toUInt64(toUnixTimestamp64Milli(now64(3)))) AS version)
                   FROM (SELECT * FROM `{db}`.sessions FINAL
                          WHERE person_id IN ({ids}) AND is_deleted = 0)"
            ),
        )
        .await?;
        report.compacted += finalise(deps, cx, ch, &db, &done).await?;
    }
    if report.compacted > 0 {
        reload_override_dictionary(ch, &db).await?;
    }
    tracing::info!(
        counter = "analytics.compaction",
        candidates = report.candidates,
        kept = report.kept,
        deferred = report.deferred,
        compacted = report.compacted,
        partitions = report.partitions,
        "analytics override compaction"
    );
    Ok(report)
}

/// `analytics.compaction`.
#[must_use]
pub fn compaction_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(
        deps,
        COMPACTION_KIND,
        Duration::from_secs(60 * 60),
        |d, cx| {
            Box::pin(async move {
                run_compaction(d, cx).await?;
                Ok(())
            })
        },
    )
}

/// Sundays at 05:00 UTC.
#[must_use]
pub fn compaction_schedule() -> StaticSchedule {
    schedule(COMPACTION_KIND, "0 5 * * 0")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(n: u128) -> Link {
        Link {
            namespace: "acme.example".into(),
            anonymous_id: format!("anon-{n}"),
            target: Uuid::from_u128(n + 1000),
            seq: 1,
            old: Uuid::from_u128(n),
        }
    }

    #[test]
    fn the_rewrite_copies_a_partition_into_a_staging_table_and_swaps_it_in() {
        let a = link(1);
        let [drop, create, insert, replace] =
            rewrite_statements("analytics", "2026-08-31", &resolve_expr(&[&a]));
        assert_eq!(
            drop,
            "DROP TABLE IF EXISTS `analytics`.`events_compact_20260831`"
        );
        assert!(create.starts_with("CREATE TABLE `analytics`.`events_compact_20260831` AS"));
        assert!(insert.contains("toMonday(timestamp) = toDate('2026-08-31')"));
        assert!(insert.contains("transform(toString(person_id)"));
        assert!(insert.contains(&a.target.to_string()));
        assert_eq!(
            replace,
            "ALTER TABLE `analytics`.events REPLACE PARTITION '2026-08-31' FROM `analytics`.`events_compact_20260831`"
        );
    }

    #[test]
    fn the_schedule_is_weekly_on_sundays_without_overlap() {
        assert_eq!(compaction_schedule().cron, "0 5 * * 0");
    }
}
