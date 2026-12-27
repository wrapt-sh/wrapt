//! The daily activity step (review M9, plan DT3 D20): the latest event time per known user id and
//! linked anonymous id of D-1, and of any day missed since, lands in `person.last_seen_at` and
//! `identity_link.last_seen_at`. ADR-0068's retention for Postgres persons and links is "until
//! erasure or 25 months after last activity"; `AnalyticsPrivacy::expire` (run 3) reads these.
//!
//! The step only updates rows that exist; it never creates a person. Days are UTC. The last
//! recorded day is kept in `analytics.job_cursor` (`analytics.identity.activity`, the start of
//! the next day to record); a first run records D-1 only, a long outage at most the last 30 days.

use std::collections::BTreeMap;

use serde::Deserialize;
use wrapt_analytics_api::AnalyticsError;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;

use super::job::{IdentityDeps, read_cursor, write_cursor};
use crate::SCHEMA;
use crate::service::unavailable;

const CURSOR_JOB: &str = "analytics.identity.activity";
const MAX_CATCH_UP_DAYS: i64 = 30;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, clickhouse::Row, Deserialize)]
struct Seen {
    namespace: String,
    user_id: String,
    anonymous_id: String,
    last_ms: i64,
}

fn ts(ms: i64) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_millisecond(ms).unwrap_or_default())
}

/// Records every finished day not yet recorded. Returns how many days it recorded.
///
/// # Errors
/// A store or ClickHouse failure; the cursor moves after each recorded day.
pub async fn run_daily(
    deps: &IdentityDeps,
    cx: &Ctx,
    database: &str,
) -> Result<u64, AnalyticsError> {
    let Some(ch) = &deps.base.clickhouse else {
        return Ok(0);
    };
    let now_ms = cx.now().as_jiff().as_millisecond();
    let today = now_ms.div_euclid(DAY_MS) * DAY_MS;
    let last_finished = today - DAY_MS;
    let cursor = {
        let mut tx = Tx::begin(&deps.base.db, SCHEMA, cx)
            .await
            .map_err(unavailable)?;
        read_cursor(&mut tx, CURSOR_JOB).await?
    };
    let first = cursor
        .map_or(last_finished, |c| c.as_jiff().as_millisecond())
        .max(today - MAX_CATCH_UP_DAYS * DAY_MS);
    let mut done = 0;
    let mut day = first;
    while day <= last_finished {
        // Numbers only are formatted into the statement; duplicates do not change a maximum.
        let sql = format!(
            "SELECT namespace, user_id, anonymous_id,
                    toInt64(toUnixTimestamp64Milli(max(timestamp))) AS last_ms
               FROM `{database}`.events
              WHERE timestamp >= fromUnixTimestamp64Milli({day}, 'UTC')
                AND timestamp < fromUnixTimestamp64Milli({end}, 'UTC')
                AND is_bot = 0 AND consent_analytics NOT IN ('exempt', 'denied')
                AND (user_id != '' OR anonymous_id != '')
              GROUP BY namespace, user_id, anonymous_id",
            end = day + DAY_MS,
        );
        let seen: Vec<Seen> = ch
            .client()
            .query_raw(&sql)
            .fetch_all()
            .await
            .map_err(|e| unavailable(ch.map_error(&e)))?;
        let mut users: BTreeMap<(String, String), i64> = BTreeMap::new();
        let mut anons: BTreeMap<(String, String), i64> = BTreeMap::new();
        for s in seen {
            if !s.user_id.is_empty() {
                let e = users.entry((s.namespace.clone(), s.user_id)).or_insert(0);
                *e = (*e).max(s.last_ms);
            }
            if !s.anonymous_id.is_empty() {
                let e = anons.entry((s.namespace, s.anonymous_id)).or_insert(0);
                *e = (*e).max(s.last_ms);
            }
        }
        let mut tx = Tx::begin(&deps.base.db, SCHEMA, cx)
            .await
            .map_err(unavailable)?;
        record(&mut tx, &users, &anons).await?;
        write_cursor(&mut tx, CURSOR_JOB, ts(day + DAY_MS), cx.now()).await?;
        tx.commit().await.map_err(unavailable)?;
        done += 1;
        day += DAY_MS;
    }
    Ok(done)
}

async fn record(
    tx: &mut Tx,
    users: &BTreeMap<(String, String), i64>,
    anons: &BTreeMap<(String, String), i64>,
) -> Result<(), AnalyticsError> {
    if !users.is_empty() {
        let namespaces: Vec<&str> = users.keys().map(|k| k.0.as_str()).collect();
        let ids: Vec<&str> = users.keys().map(|k| k.1.as_str()).collect();
        let times: Vec<Timestamp> = users.values().map(|ms| ts(*ms)).collect();
        sqlx::query(
            "UPDATE analytics.person p SET last_seen_at = a.at
               FROM unnest($1::text[], $2::text[], $3::timestamptz[]) AS a(ns, uid, at)
              WHERE p.namespace = a.ns AND p.user_id = a.uid
                AND (p.last_seen_at IS NULL OR p.last_seen_at < a.at)",
        )
        .bind(&namespaces)
        .bind(&ids)
        .bind(&times)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    if !anons.is_empty() {
        let namespaces: Vec<&str> = anons.keys().map(|k| k.0.as_str()).collect();
        let ids: Vec<&str> = anons.keys().map(|k| k.1.as_str()).collect();
        let times: Vec<Timestamp> = anons.values().map(|ms| ts(*ms)).collect();
        sqlx::query(
            "UPDATE analytics.identity_link l SET last_seen_at = a.at
               FROM unnest($1::text[], $2::text[], $3::timestamptz[]) AS a(ns, aid, at)
              WHERE l.namespace = a.ns AND l.anonymous_id = a.aid
                AND (l.last_seen_at IS NULL OR l.last_seen_at < a.at)",
        )
        .bind(&namespaces)
        .bind(&ids)
        .bind(&times)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        // A linked anonymous id's activity is its person's activity.
        sqlx::query(
            "UPDATE analytics.person p SET last_seen_at = l.last_seen_at
               FROM analytics.identity_link l
              WHERE l.person_id = p.person_id
                AND (l.namespace, l.anonymous_id) IN (SELECT * FROM unnest($1::text[], $2::text[]))
                AND (p.last_seen_at IS NULL OR p.last_seen_at < l.last_seen_at)",
        )
        .bind(&namespaces)
        .bind(&ids)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}
