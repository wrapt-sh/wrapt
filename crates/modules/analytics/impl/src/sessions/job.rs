//! `analytics.sessions` (plan DT3 D16, D21, ADR-0061 §Session job): every five minutes on the
//! `maintenance` queue, skipping a missed or overlapping run, gated by `analytics.enabled`; and
//! `analytics.sessions_nightly`, which rebuilds D-1 of every property.
//!
//! **One run.** The window is `_inserted_at` from the cursor (`analytics.job_cursor`, job
//! `analytics.sessions`) less a two-minute overlap up to the newest row. For each property and
//! each UTC day of the events in the window, the sessions touched by those events are rebuilt
//! from all their deduplicated (`LIMIT 1 BY uuid`) events within 24 hours of the touched day and
//! inserted with a new `version`:
//!
//! * a **cookie** session is the edge's `session_id`;
//! * a **cookieless** session comes from `lagInFrame` over `(property_id, visitor_hash)` and
//!   ends after 30 minutes idle, at midnight in the property's time zone and on a campaign change
//!   (a non-empty UTM source/campaign or click ID that differs from the last one the visitor
//!   carried, WEB-FR-22); its key is a hash of the visitor hash and the first event time;
//! * events without a session ID and without a cookieless hash (server and import events) have no
//!   session.
//!
//! When a late earlier event changes a cookieless session's key, the old key is written again
//! with `is_deleted = 1` (same `key_date`, so the rows meet in one partition). The old keys are
//! the cookieless sessions of the touched visitors computed from the events that were already
//! there before the window (`_inserted_at` up to the previous cursor). The nightly run is exact:
//! every live cookieless session of D-1 that the rebuild does not reproduce is deleted, which
//! also repairs a stale key the incremental run could not see (an insert that became visible
//! after the cursor passed it).
//!
//! **Rollups** (`pageviews_daily`, `sessions_hourly`) are no longer written (ADR-0065): the web
//! overview reads raw events. The tables stay until a later contract step drops them.
//!
//! `version` is the ClickHouse clock in milliseconds at the run; the jobs never overlap.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde_json::json;
use sqlx::Row;
use wrapt_analytics_api::{AnalyticsError, SessionRules, SessionRulesSource};
use wrapt_clickhouse::ClickHouse;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use super::lock::with_property_lock;
use super::{channels, goals, rollups};
use crate::company::{CompanyInputs, company_sql, free_mail_domains};
use crate::compile::Dbs;
use crate::compile::units::resolved_person;
use crate::identity::job::{read_cursor, write_cursor};
use crate::identity::touch;
use crate::service::{AnalyticsDeps, unavailable};
use crate::{ENABLED, SCHEMA};

/// The kind of the five-minute job.
pub const SESSIONS_KIND: &str = "analytics.sessions";
/// The kind of the nightly D-1 rebuild.
pub const NIGHTLY_KIND: &str = "analytics.sessions_nightly";
pub(crate) const CURSOR_JOB: &str = "analytics.sessions";
const OVERLAP_MS: i64 = 2 * 60 * 1000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// A property and its reporting time zone.
#[derive(Debug, Clone)]
pub(crate) struct Property {
    pub id: u16,
    /// The IANA name, safe to write into a statement.
    pub tz_name: String,
    pub tz: TimeZone,
}

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionsReport {
    /// (property, day) chunks of sessions rebuilt.
    pub chunks: u64,
    /// Always 0 since D6 (2026-12-01): the rollups are no longer written. The field stays so the
    /// `-api` contract does not break; it goes with the tables.
    pub rollup_days: u64,
}

/// A time zone name is written into statements only when it is made of IANA name characters.
fn safe_zone(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '+' | '-'))
}

pub(crate) async fn properties(
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<Vec<Property>, AnalyticsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let rows = sqlx::query("SELECT id, timezone FROM analytics.property ORDER BY id")
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
    let mut out = Vec::new();
    for row in rows {
        let id: i16 = row.try_get("id").map_err(unavailable)?;
        let zone: String = row.try_get("timezone").map_err(unavailable)?;
        let (name, tz) = match TimeZone::get(&zone) {
            Ok(tz) if safe_zone(&zone) => (zone, tz),
            _ => {
                tracing::warn!(
                    property_id = id,
                    "a property has an unknown time zone; sessions use UTC"
                );
                ("UTC".to_owned(), TimeZone::UTC)
            }
        };
        if let Ok(id) = u16::try_from(id) {
            out.push(Property {
                id,
                tz_name: name,
                tz,
            });
        }
    }
    Ok(out)
}

// -- SQL ----------------------------------------------------------------------------------------

fn at(ms: i64) -> String {
    format!("fromUnixTimestamp64Milli({ms}, 'UTC')")
}

/// The event columns the sessions need, plus the engaged time of a `$pageleave` and the goals
/// the event hits (`goal_hits`, from the property's goals).
fn columns(rules: &SessionRules) -> String {
    format!(
        "uuid, property_id, namespace, event, timestamp, anonymous_id, user_id, person_id,
    account_id, session_id, visitor_hash, id_mode, consent_analytics, host, path, referrer_domain,
    referrer_class, utm_source, utm_medium, utm_campaign, click_id_type, click_id, country,
    device_type, browser, os, is_bot, is_internal,
    if(event = '$pageleave',
       toUInt64(least(round(toFloat64OrZero(toString(properties.engaged_ms))), 4000000000)),
       0) AS engaged,
    {} AS goal_hits",
        goals::goal_hits_expression(&rules.goals)
    )
}

/// One (property, time range) unit of work.
struct Chunk<'a> {
    database: &'a str,
    property: &'a Property,
    /// SQL condition over `events` that selects the touching events, time range included.
    touch: String,
    /// The touched events lie in `[from_ms, to_ms)`; inputs are read 24 hours either side.
    from_ms: i64,
    to_ms: i64,
    /// The event scan's column list (it depends on the property's goals).
    columns: String,
    /// `projects.isolation` is on: companies resolve through the project-keyed dictionary.
    project_keyed: bool,
}

impl Chunk<'_> {
    fn lo(&self) -> i64 {
        self.from_ms - DAY_MS
    }

    fn hi(&self) -> i64 {
        self.to_ms + DAY_MS
    }

    /// Deduplicated inputs of the cookie sessions touched, optionally restricted by `extra`.
    fn cookie_inputs(&self, extra: &str) -> String {
        let (db, id) = (self.database, self.property.id);
        let columns = &self.columns;
        format!(
            "SELECT {columns} FROM `{db}`.events
              WHERE property_id = {id} AND session_id != ''
                AND timestamp >= {lo} AND timestamp < {hi} {extra}
                AND session_id IN (SELECT session_id FROM `{db}`.events
                                    WHERE property_id = {id} AND session_id != '' AND ({touch}))
              LIMIT 1 BY uuid",
            lo = at(self.lo()),
            hi = at(self.hi()),
            touch = self.touch,
        )
    }

    /// Deduplicated inputs of the cookieless visitors touched.
    fn cookieless_inputs(&self, extra: &str) -> String {
        let (db, id) = (self.database, self.property.id);
        let columns = &self.columns;
        format!(
            "SELECT {columns} FROM `{db}`.events
              WHERE property_id = {id} AND session_id = '' AND id_mode = 'cookieless'
                AND visitor_hash != 0
                AND timestamp >= {lo} AND timestamp < {hi} {extra}
                AND visitor_hash IN (SELECT visitor_hash FROM `{db}`.events
                                      WHERE property_id = {id} AND session_id = ''
                                        AND id_mode = 'cookieless' AND visitor_hash != 0
                                        AND ({touch}))
              LIMIT 1 BY uuid",
            lo = at(self.lo()),
            hi = at(self.hi()),
            touch = self.touch,
        )
    }

    /// The cookieless events with their session number and key.
    fn cookieless_relation(&self, extra: &str) -> String {
        let tz = &self.property.tz_name;
        let inputs = self.cookieless_inputs(extra);
        format!(
            "SELECT *, toString(cityHash64(visitor_hash, toUnixTimestamp64Milli(first_ts))) AS session_key
               FROM (SELECT *, min(timestamp) OVER (PARTITION BY visitor_hash, seq) AS first_ts
                       FROM (SELECT *, sum(is_new) OVER (PARTITION BY visitor_hash
                                                          ORDER BY timestamp, uuid
                                                          ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS seq
                               FROM (SELECT *,
                                            toUInt8(rn = 1
                                                    OR dateDiff('millisecond', prev_ts, timestamp) > 1800000
                                                    OR toDate(timestamp, '{tz}') != toDate(prev_ts, '{tz}')
                                                    OR (sig != '' AND sig != prev_sig)) AS is_new
                                       FROM (SELECT *,
                                                    lagInFrame(timestamp) OVER (PARTITION BY visitor_hash
                                                        ORDER BY timestamp, uuid
                                                        ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS prev_ts,
                                                    argMaxIf(sig, rn, sig != '') OVER (PARTITION BY visitor_hash
                                                        ORDER BY timestamp, uuid
                                                        ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS prev_sig
                                               FROM (SELECT *,
                                                            row_number() OVER (PARTITION BY visitor_hash
                                                                               ORDER BY timestamp, uuid) AS rn,
                                                            if(utm_source = '' AND utm_campaign = '' AND click_id_type = '' AND click_id = '',
                                                               '',
                                                               concat(utm_source, '|', utm_campaign, '|', click_id_type, '|', click_id)) AS sig
                                                       FROM ({inputs}))))))"
        )
    }

    /// One row per session from `relation` (events with a `session_key`): the `r_*` columns.
    fn aggregate(relation: &str, key_date: &str) -> String {
        format!(
            "SELECT property_id AS r_property_id, session_key,
                    any(namespace) AS r_namespace,
                    {key_date} AS r_key_date,
                    argMax(person_id, ord) AS r_person_id,
                    argMaxIf(anonymous_id, ord, anonymous_id != '') AS r_anonymous_id,
                    argMaxIf(user_id, ord, user_id != '') AS r_user_id,
                    argMaxIf(account_id, ord, account_id != '') AS r_account_id,
                    argMin(id_mode, ord) AS r_id_mode,
                    min(timestamp) AS r_start, max(timestamp) AS r_end,
                    sum(engaged) AS r_engaged,
                    arraySort(groupUniqArrayArray(goal_hits)) AS r_goals,
                    countIf(event = '$pageview') AS r_pv, count() AS r_events,
                    argMinIf(path, ord, path != '') AS r_entry_path,
                    argMaxIf(path, ord, path != '') AS r_exit_path,
                    argMinIf(host, ord, host != '') AS r_entry_host,
                    argMin(referrer_domain, ord) AS r_referrer_domain,
                    argMin(referrer_class, ord) AS r_referrer_class,
                    argMin(utm_source, ord) AS r_utm_source,
                    argMin(utm_medium, ord) AS r_utm_medium,
                    argMin(utm_campaign, ord) AS r_utm_campaign,
                    argMin(click_id_type, ord) AS r_click_id_type,
                    argMin(click_id, ord) AS r_click_id,
                    argMin(country, ord) AS r_country,
                    argMin(device_type, ord) AS r_device_type,
                    argMin(browser, ord) AS r_browser,
                    argMin(os, ord) AS r_os,
                    argMin(consent_analytics, ord) AS r_consent,
                    max(is_bot) AS r_is_bot, max(is_internal) AS r_is_internal
               FROM (SELECT *, (timestamp, uuid) AS ord FROM ({relation}))
              GROUP BY r_property_id, session_key"
        )
    }

    /// Cookie sessions: the key is the edge's `session_id`; `key_date` is the UUIDv7 time, or the
    /// first event's UTC date when the ID is not a UUIDv7.
    fn cookie_aggregate(&self) -> String {
        let relation = format!(
            "SELECT *, session_id AS session_key FROM ({})",
            self.cookie_inputs("")
        );
        Self::aggregate(
            &relation,
            "if(toUUIDOrNull(session_key) IS NOT NULL AND substring(session_key, 15, 1) = '7',
                toDate(UUIDv7ToDateTime(assumeNotNull(toUUIDOrNull(session_key)), 'UTC')),
                toDate(min(timestamp), 'UTC'))",
        )
    }

    /// Cookieless sessions of the visitors touched; `extra` restricts the events read.
    fn cookieless_aggregate(&self, extra: &str) -> String {
        Self::aggregate(
            &self.cookieless_relation(extra),
            "toDate(min(timestamp), 'UTC')",
        )
    }
}

const SESSION_COLUMNS: &str = "property_id, namespace, session_key, key_date, person_id, anonymous_id,
    user_id, account_id, id_mode, start, `end`, engaged_ms, pageviews, events, is_bounce, is_engaged,
    entry_path, exit_path, entry_host, referrer_domain, utm_source, utm_medium, utm_campaign,
    click_id_type, click_id, channel, channel_rules_version, goals, country, device_type, browser, os,
    company_id, company_source, consent_analytics, is_bot, is_internal, version, is_deleted";

async fn fetch_strings(ch: &ClickHouse, sql: &str) -> Result<Vec<String>, AnalyticsError> {
    ch.client()
        .query_raw(sql)
        .fetch_all::<String>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))
}

async fn fetch_i64(ch: &ClickHouse, sql: &str) -> Result<i64, AnalyticsError> {
    ch.client()
        .query_raw(sql)
        .fetch_one::<i64>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))
}

/// Rebuilds the sessions one chunk touches. `before` restricts the events read to compute the
/// superseded cookieless keys of an incremental run; `None` (the nightly run) compares with the
/// live rows instead. Returns the reporting days of the sessions written.
async fn rebuild_chunk(
    ch: &ClickHouse,
    chunk: &Chunk<'_>,
    rules: &SessionRules,
    version: i64,
    before: Option<&str>,
    exact_range: Option<(i64, i64)>,
) -> Result<BTreeSet<Date>, AnalyticsError> {
    let (db, id) = (chunk.database, chunk.property.id);
    let channel = channels::sql_expression_for(&rules.channels, |field| format!("r_{field}"));
    let aggregate = format!(
        "{} UNION ALL {}",
        chunk.cookie_aggregate(),
        chunk.cookieless_aggregate("")
    );
    let channel_version = rules.channels.version;
    // ADR-0066: the company of the session's resolved person, as of this write (plan DT5c D1).
    let dbs = Dbs::from_handle(ch).map_err(|_| AnalyticsError::Internal)?;
    let resolved = resolved_person(&dbs, "r_person_id");
    let free_mail = free_mail_domains();
    let company = company_sql(&CompanyInputs {
        dbs: &dbs,
        namespace: "r_namespace",
        property_id: "r_property_id",
        person: &resolved,
        account_id: "r_account_id",
        consent: "r_consent",
        free_mail: &free_mail,
        project_keyed: chunk.project_keyed,
    });
    let (company_id, company_source) = (&company.company_id, &company.company_source);
    let insert = format!(
        "INSERT INTO `{db}`.sessions ({SESSION_COLUMNS})
         SELECT r_property_id, r_namespace, session_key, r_key_date, r_person_id, r_anonymous_id,
                r_user_id, r_account_id, r_id_mode, r_start, r_end,
                toUInt32(least(r_engaged, 4294967295)), toUInt16(least(r_pv, 65535)),
                toUInt32(least(r_events, 4294967295)),
                toUInt8(r_pv = 1 AND r_engaged < 10000),
                toUInt8(r_engaged >= 10000 OR r_pv >= 2 OR length(r_goals) > 0),
                r_entry_path, r_exit_path, r_entry_host, r_referrer_domain, r_utm_source,
                r_utm_medium, r_utm_campaign, r_click_id_type, r_click_id,
                {channel}, {channel_version}, r_goals, r_country, r_device_type, r_browser, r_os,
                {company_id}, {company_source}, r_consent, r_is_bot, r_is_internal, {version}, 0
           FROM ({aggregate})"
    );
    ch.execute(&insert).await.map_err(unavailable)?;
    // The sessions just written may hold a person's earliest session (WEB-FR-33).
    touch::refresh_for_sessions(ch, db, id, version).await?;

    let delete_columns =
        "property_id, namespace, session_key, key_date, id_mode, start, `end`, version, is_deleted";
    let delete = if let Some(extra) = before {
        // The cookieless keys that existed before the window and are not computed any more.
        Some(format!(
            "INSERT INTO `{db}`.sessions ({delete_columns})
             SELECT r_property_id, r_namespace, session_key, r_key_date, 'cookieless', r_start, r_end,
                    {version}, 1
               FROM ({old})
              WHERE session_key NOT IN (SELECT session_key FROM ({new}))",
            old = chunk.cookieless_aggregate(extra),
            new = chunk.cookieless_aggregate(""),
        ))
    } else {
        exact_range.map(|(from, to)| {
            format!(
                "INSERT INTO `{db}`.sessions ({delete_columns})
                 SELECT property_id, namespace, session_key, key_date, 'cookieless', start, `end`,
                        {version}, 1
                   FROM `{db}`.sessions FINAL
                  WHERE property_id = {id} AND is_deleted = 0 AND id_mode = 'cookieless'
                    AND start >= {from} AND start < {to}
                    AND key_date >= toDate({from}, 'UTC') - 2 AND key_date <= toDate({to}, 'UTC') + 1
                    AND session_key NOT IN (SELECT session_key FROM ({new}))",
                from = at(from),
                to = at(to),
                new = chunk.cookieless_aggregate(""),
            )
        })
    };
    if let Some(delete) = delete {
        ch.execute(&delete).await.map_err(unavailable)?;
    }

    // The reporting days of every row written (superseded keys included).
    let tz = &chunk.property.tz_name;
    let sql = format!(
        "SELECT DISTINCT toString(toDate(start, '{tz}')) FROM `{db}`.sessions
          WHERE property_id = {id} AND version = {version}
            AND key_date >= toDate({lo}, 'UTC') - 2 AND key_date <= toDate({hi}, 'UTC') + 1",
        lo = at(chunk.lo()),
        hi = at(chunk.hi()),
    );
    let mut days = BTreeSet::new();
    for day in fetch_strings(ch, &sql).await? {
        if let Ok(day) = day.parse::<Date>() {
            days.insert(day);
        }
    }
    Ok(days)
}

async fn clock_version(ch: &ClickHouse) -> Result<i64, AnalyticsError> {
    fetch_i64(ch, "SELECT toInt64(toUnixTimestamp64Milli(now64(3)))").await
}

/// The rules every session job used before DT5: the default channel set and no goals.
struct DefaultRules;

#[async_trait]
impl SessionRulesSource for DefaultRules {
    async fn session_rules(&self, _property_id: u16) -> Result<SessionRules, AnalyticsError> {
        Ok(SessionRules::default())
    }
}

pub(crate) fn database(ch: &ClickHouse) -> Option<String> {
    let name = ch.databases().get("analytics").map(str::to_owned);
    if name.is_none() {
        tracing::warn!("no analytics database is registered; no sessions run");
    }
    name
}

/// One five-minute run (see the module documentation).
///
/// # Errors
/// A store or ClickHouse failure. The cursor moves only after the whole run succeeded.
pub async fn run_sessions(
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<SessionsReport, AnalyticsError> {
    run_sessions_with(deps, &DefaultRules, cx).await
}

/// [`run_sessions`] with the property's channel rules and goals read from `rules` (plan DT5 D5).
/// Per property: take the writer lock, read the rules, then the version clock, rebuild the
/// chunks, release.
///
/// # Errors
/// A store or ClickHouse failure, or a writer lock that stayed busy. The cursor moves only after
/// the whole run succeeded.
pub async fn run_sessions_with(
    deps: &AnalyticsDeps,
    rules: &dyn SessionRulesSource,
    cx: &Ctx,
) -> Result<SessionsReport, AnalyticsError> {
    crate::fence::check(&deps.db, cx).await?;
    let mut report = SessionsReport::default();
    let Some(ch) = &deps.clickhouse else {
        return Ok(report);
    };
    let Some(db) = database(ch) else {
        return Ok(report);
    };
    let project_keyed = crate::project::isolation_on(&deps.settings);
    let cursor = {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
        read_cursor(&mut tx, CURSOR_JOB).await?
    };
    let cursor_ms = cursor.map(|c| c.as_jiff().as_millisecond());
    let from_ms = if let Some(cursor_ms) = cursor_ms {
        cursor_ms - OVERLAP_MS
    } else {
        let first = fetch_i64(
            ch,
            &format!(
                "SELECT toInt64(toUnixTimestamp64Milli(min(_inserted_at))) FROM `{db}`.events
                  WHERE _inserted_at > toDateTime64(1, 3, 'UTC')"
            ),
        )
        .await?;
        if first <= 0 {
            return Ok(report);
        }
        first
    };
    let to_ms = fetch_i64(
        ch,
        &format!(
            "SELECT toInt64(toUnixTimestamp64Milli(max(_inserted_at))) FROM `{db}`.events
              WHERE _inserted_at >= {}",
            at(from_ms)
        ),
    )
    .await?;
    if to_ms <= 0 {
        return Ok(report);
    }
    let window = format!(
        "_inserted_at >= {} AND _inserted_at <= {}",
        at(from_ms),
        at(to_ms)
    );
    let before = cursor_ms.map(|c| format!("AND _inserted_at <= {}", at(c)));

    for property in properties(deps, cx).await? {
        let id = property.id;
        let tz = property.tz_name.clone();
        let mut set = BTreeSet::new();
        // Reporting days with touched events (pageviews of any mode).
        let sql = format!(
            "SELECT DISTINCT toString(toDate(timestamp, '{tz}')) FROM `{db}`.events
              WHERE property_id = {id} AND {window}"
        );
        for day in fetch_strings(ch, &sql).await? {
            if let Ok(day) = day.parse::<Date>() {
                set.insert(day);
            }
        }
        if set.is_empty() {
            continue;
        }
        // UTC days of the events that belong to a session.
        let sql = format!(
            "SELECT DISTINCT toString(intDiv(toUnixTimestamp64Milli(timestamp), {DAY_MS}))
               FROM `{db}`.events
              WHERE property_id = {id} AND {window}
                AND (session_id != '' OR (id_mode = 'cookieless' AND visitor_hash != 0))"
        );
        let utc_days: Vec<i64> = fetch_strings(ch, &sql)
            .await?
            .iter()
            .filter_map(|d| d.parse().ok())
            .collect();
        let (chunks, rollup_days) = {
            let (db, property, window, before, set) = (&db, &property, &window, &before, &mut set);
            with_property_lock(&deps.db, ch, id, |writer| async move {
                let ch = &writer;
                let session_rules = rules.session_rules(id).await?;
                let mut chunks = 0;
                for utc_day in utc_days {
                    let (from, to) = (utc_day * DAY_MS, (utc_day + 1) * DAY_MS);
                    let chunk = Chunk {
                        database: db,
                        property,
                        touch: format!(
                            "{window} AND timestamp >= {} AND timestamp < {}",
                            at(from),
                            at(to)
                        ),
                        from_ms: from,
                        to_ms: to,
                        columns: columns(&session_rules),
                        project_keyed,
                    };
                    let version = clock_version(ch).await?;
                    set.extend(
                        rebuild_chunk(ch, &chunk, &session_rules, version, before.as_deref(), None)
                            .await?,
                    );
                    chunks += 1;
                }
                Ok((chunks, 0))
            })
            .await?
        };
        report.chunks += chunks;
        report.rollup_days += rollup_days;
    }

    let mut tx = crate::fence::begin_write(&deps.db, cx).await?;
    let next = cursor.map_or(ts(to_ms), |c| {
        if c.as_jiff().as_millisecond() > to_ms {
            c
        } else {
            ts(to_ms)
        }
    });
    write_cursor(&mut tx, CURSOR_JOB, next, cx.now()).await?;
    tx.commit().await.map_err(unavailable)?;
    Ok(report)
}

fn ts(ms: i64) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_millisecond(ms).unwrap_or_default())
}

/// The exact rebuild of one reporting day of a property (the nightly run and the DT5 rebuild):
/// reads the version clock, rewrites the day's sessions from the deduplicated events with
/// `rules`, deletes superseded cookieless keys. The caller holds the property's writer lock and
/// read `rules` inside it. Returns the chunks written and the rollup days rebuilt (always 0
/// since D6).
pub(crate) async fn rebuild_exact_day(
    ch: &ClickHouse,
    database: &str,
    property: &Property,
    rules: &SessionRules,
    day: Date,
    project_keyed: bool,
) -> Result<(u64, u64), AnalyticsError> {
    let Some((from, to)) = rollups::day_range(&property.tz, day) else {
        return Ok((0, 0));
    };
    let chunk = Chunk {
        database,
        property,
        touch: format!("timestamp >= {} AND timestamp < {}", at(from), at(to)),
        from_ms: from,
        to_ms: to,
        columns: columns(rules),
        project_keyed,
    };
    let version = clock_version(ch).await?;
    rebuild_chunk(ch, &chunk, rules, version, None, Some((from, to))).await?;
    Ok((1, 0))
}

/// The nightly run: D-1 (yesterday in each property's reporting time zone, relative to the
/// clock) is rebuilt from the deduplicated events, superseded cookieless keys are deleted. Running it again changes no visible row.
///
/// # Errors
/// A store or ClickHouse failure.
pub async fn run_sessions_nightly(
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<SessionsReport, AnalyticsError> {
    run_sessions_nightly_with(deps, &DefaultRules, cx).await
}

/// [`run_sessions_nightly`] with the property's channel rules and goals read from `rules`: the
/// rewritten sessions of D-1 carry the active rules and their version (plan DT5 D4).
/// Per property: lock, rules, version clock, rebuild, release.
///
/// # Errors
/// A store or ClickHouse failure, or a writer lock that stayed busy.
pub async fn run_sessions_nightly_with(
    deps: &AnalyticsDeps,
    rules: &dyn SessionRulesSource,
    cx: &Ctx,
) -> Result<SessionsReport, AnalyticsError> {
    crate::fence::check(&deps.db, cx).await?;
    let mut report = SessionsReport::default();
    let Some(ch) = &deps.clickhouse else {
        return Ok(report);
    };
    let Some(db) = database(ch) else {
        return Ok(report);
    };
    let project_keyed = crate::project::isolation_on(&deps.settings);
    let now = cx.now().as_jiff();
    for property in properties(deps, cx).await? {
        let today = now.to_zoned(property.tz.clone()).date();
        let Ok(day) = today.yesterday() else {
            continue;
        };
        let (db, property) = (&db, &property);
        let (chunks, rollup_days) =
            with_property_lock(&deps.db, ch, property.id, |writer| async move {
                let session_rules = rules.session_rules(property.id).await?;
                rebuild_exact_day(&writer, db, property, &session_rules, day, project_keyed).await
            })
            .await?;
        report.chunks += chunks;
        report.rollup_days += rollup_days;
    }
    Ok(report)
}

// -- the jobs -----------------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Mode {
    Incremental,
    Nightly,
}

struct Sessions {
    deps: AnalyticsDeps,
    mode: Mode,
    rules: Arc<dyn SessionRulesSource>,
}

impl JobHandler for Sessions {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("analytics", self.deps.clock.clone());
            if !self.deps.settings.is_on(&ENABLED, cx.principal()) {
                return Ok(());
            }
            let work = async {
                match self.mode {
                    Mode::Incremental => {
                        run_sessions_with(&self.deps, self.rules.as_ref(), &cx).await
                    }
                    Mode::Nightly => {
                        run_sessions_nightly_with(&self.deps, self.rules.as_ref(), &cx).await
                    }
                }
            };
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = work => result.map(|report| {
                    tracing::debug!(?report, "analytics sessions run");
                }).map_err(|e| {
                    tracing::error!(error = %e, "analytics sessions run failed");
                    JobError::retryable("the sessions run failed")
                }),
            }
        })
    }
}

/// `analytics.sessions`.
#[must_use]
pub fn sessions_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    sessions_job_with(deps, Arc::new(DefaultRules))
}

/// `analytics.sessions` with the rules read from `rules`.
#[must_use]
pub fn sessions_job_with(
    deps: AnalyticsDeps,
    rules: Arc<dyn SessionRulesSource>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: SESSIONS_KIND,
            queue: "maintenance",
            max_attempts: 1,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Sessions {
            deps,
            mode: Mode::Incremental,
            rules,
        }),
    )
}

/// `analytics.sessions_nightly`.
#[must_use]
pub fn sessions_nightly_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    sessions_nightly_job_with(deps, Arc::new(DefaultRules))
}

/// `analytics.sessions_nightly` with the rules read from `rules`.
#[must_use]
pub fn sessions_nightly_job_with(
    deps: AnalyticsDeps,
    rules: Arc<dyn SessionRulesSource>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: NIGHTLY_KIND,
            queue: "maintenance",
            max_attempts: 1,
            timeout: Duration::from_secs(60 * 60),
            critical: false,
        },
        Arc::new(Sessions {
            deps,
            mode: Mode::Nightly,
            rules,
        }),
    )
}

/// Every five minutes.
#[must_use]
pub fn sessions_schedule() -> StaticSchedule {
    StaticSchedule {
        name: SESSIONS_KIND,
        cron: "*/5 * * * *",
        timezone: "UTC",
        kind: SESSIONS_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// Nightly at 03:40 UTC. D-1 of a property is its last finished reporting day at that moment
/// (one schedule serves every time zone).
#[must_use]
pub fn sessions_nightly_schedule() -> StaticSchedule {
    StaticSchedule {
        name: NIGHTLY_KIND,
        cron: "40 3 * * *",
        timezone: "UTC",
        kind: NIGHTLY_KIND,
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
    fn schedules_run_on_the_maintenance_queue_without_overlap() {
        let five = sessions_schedule();
        assert_eq!(five.cron, "*/5 * * * *");
        assert!(matches!(five.misfire, Misfire::Skip));
        assert!(matches!(five.overlap, Overlap::Skip));
        let night = sessions_nightly_schedule();
        assert_eq!(night.cron, "40 3 * * *");
        assert!(matches!(night.overlap, Overlap::Skip));
    }

    #[test]
    fn only_iana_names_reach_a_statement() {
        assert!(safe_zone("Europe/Berlin"));
        assert!(safe_zone("America/Argentina/Buenos_Aires"));
        assert!(safe_zone("Etc/GMT+5"));
        assert!(!safe_zone("UTC'; DROP"));
        assert!(!safe_zone(""));
    }

    #[test]
    fn the_cookieless_sql_splits_on_idle_midnight_and_campaign() {
        let property = Property {
            id: 1,
            tz_name: "Europe/Berlin".into(),
            tz: TimeZone::UTC,
        };
        let chunk = Chunk {
            database: "analytics",
            property: &property,
            touch: "1 = 1".into(),
            from_ms: 0,
            to_ms: DAY_MS,
            columns: columns(&SessionRules::default()),
            project_keyed: false,
        };
        let sql = chunk.cookieless_relation("");
        assert!(sql.contains("> 1800000"));
        assert!(sql.contains("toDate(timestamp, 'Europe/Berlin')"));
        assert!(sql.contains("sig != prev_sig"));
        assert!(sql.contains("LIMIT 1 BY uuid"));
    }
}
