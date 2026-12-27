//! Touches of a person (WEB-FR-33, PRD-06; plan DT5c D2): the **first touch** (channel, source,
//! medium, campaign, landing page, click-id type and time of the person's earliest session) and
//! the **last non-direct touch** (the same fields of the latest session whose channel is not
//! `Direct`; when every session is direct: `Direct` with empty fields and the latest session's
//! time), over every anonymous id that resolves to the person.
//!
//! `persons.first_touch_*` and `persons.last_touch_*` are derived, not pushed from Postgres. Two
//! writers keep them right, and whichever runs last re-derives the value:
//!
//! * the identity push ([`super::push`]) after it inserted persons, links and overrides, for the
//!   persons it touched and the targets of its links and overrides (a merge moves the first touch
//!   to the earlier anonymous session);
//! * the session job after it wrote sessions ([`refresh_for_sessions`]), for the persons those
//!   sessions resolve to.
//!
//! A refresh re-inserts the person's current row at the same `version` with the touch columns
//! replaced (`ReplacingMergeTree` keeps the last row of a version), and only when a value
//! changed, so a replay writes nothing. A person without a counted session keeps empty values.
//! Only sessions that are not deleted, bot or internal **and** whose consent is `not_required` or
//! `granted` count (ADR-0068 "Attribution on persons": exempt and denied traffic is aggregate
//! only). An anonymous session resolves to its person through `person_overrides` (one level, as
//! the override dictionary does).

use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_clickhouse::ClickHouse;

use crate::service::unavailable;

const BATCH: usize = 2_000;

/// `(namespace, canonical person id)` of every counted session: the session's person, or what
/// `person_overrides` maps it to. `filter` is added to the sessions' `WHERE`.
fn canonical_sessions(db: &str, filter: &str) -> String {
    format!(
        "SELECT s.namespace AS ns, s.start AS st, s.session_key AS sk, s.channel AS ch,
                s.utm_source AS src, s.utm_campaign AS camp, s.utm_medium AS med,
                s.entry_path AS land, s.click_id_type AS cit,
                if(o.target = toUUID('00000000-0000-0000-0000-000000000000'), s.person_id, o.target) AS canonical
           FROM `{db}`.sessions AS s FINAL
           LEFT JOIN (SELECT old_person_id AS old_id, argMax(person_id, version) AS target,
                             argMax(is_deleted, version) AS gone
                        FROM `{db}`.person_overrides GROUP BY old_person_id HAVING gone = 0) AS o
             ON o.old_id = s.person_id
          WHERE s.is_deleted = 0 AND s.is_bot = 0 AND s.is_internal = 0
            AND s.consent_analytics IN ('not_required', 'granted') {filter}"
    )
}

fn uuid_list(ids: &[Uuid]) -> String {
    ids.iter()
        .map(|id| format!("toUUID('{id}')"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Re-derives the touches of `ids` (in any namespace) and writes the rows that changed.
///
/// # Errors
/// A ClickHouse failure.
pub async fn refresh_persons(
    ch: &ClickHouse,
    db: &str,
    ids: &[Uuid],
) -> Result<(), AnalyticsError> {
    for batch in ids.chunks(BATCH) {
        let list = uuid_list(batch);
        let sessions = canonical_sessions(db, "");
        let sql = format!(
            "INSERT INTO `{db}`.persons
                 (namespace, person_id, user_id, properties, email_domain, email_sha256, email_hmac,
                  first_seen, first_touch_channel, first_touch_source, first_touch_campaign,
                  first_touch_medium, first_touch_landing, first_touch_click_id_type, first_touch_at,
                  last_touch_channel, last_touch_source, last_touch_medium, last_touch_campaign,
                  last_touch_landing, last_touch_click_id_type, last_touch_at, version, is_deleted)
             SELECT p.namespace, p.person_id, p.user_id, p.properties, p.email_domain, p.email_sha256,
                    p.email_hmac, p.first_seen, f.fch, f.fsrc, f.fcamp, f.fmed, f.fland, f.fcit, f.fat,
                    f.lch, f.lsrc, f.lmed, f.lcamp, f.lland, f.lcit, f.lat, p.version, 0
               FROM `{db}`.persons AS p FINAL
              INNER JOIN (SELECT ns, canonical,
                                 argMin(ch, (st, sk)) AS fch,
                                 argMin(src, (st, sk)) AS fsrc,
                                 argMin(camp, (st, sk)) AS fcamp,
                                 argMin(med, (st, sk)) AS fmed,
                                 argMin(land, (st, sk)) AS fland,
                                 argMin(cit, (st, sk)) AS fcit,
                                 min(st) AS fat,
                                 countIf(ch != 'Direct') AS indirect,
                                 if(indirect = 0, 'Direct', argMaxIf(ch, (st, sk), ch != 'Direct')) AS lch,
                                 argMaxIf(src, (st, sk), ch != 'Direct') AS lsrc,
                                 argMaxIf(med, (st, sk), ch != 'Direct') AS lmed,
                                 argMaxIf(camp, (st, sk), ch != 'Direct') AS lcamp,
                                 argMaxIf(land, (st, sk), ch != 'Direct') AS lland,
                                 argMaxIf(cit, (st, sk), ch != 'Direct') AS lcit,
                                 if(indirect = 0, max(st), maxIf(st, ch != 'Direct')) AS lat
                            FROM ({sessions})
                           WHERE canonical IN ({list})
                           GROUP BY ns, canonical) AS f
                 ON f.ns = p.namespace AND f.canonical = p.person_id
              WHERE p.is_deleted = 0 AND p.person_id IN ({list})
                AND NOT (p.first_touch_channel = f.fch AND p.first_touch_source = f.fsrc
                         AND p.first_touch_campaign = f.fcamp AND p.first_touch_medium = f.fmed
                         AND p.first_touch_landing = f.fland AND p.first_touch_click_id_type = f.fcit
                         AND ifNull(p.first_touch_at, toDateTime64(0, 3, 'UTC')) = f.fat
                         AND p.last_touch_channel = f.lch AND p.last_touch_source = f.lsrc
                         AND p.last_touch_medium = f.lmed AND p.last_touch_campaign = f.lcamp
                         AND p.last_touch_landing = f.lland AND p.last_touch_click_id_type = f.lcit
                         AND ifNull(p.last_touch_at, toDateTime64(0, 3, 'UTC')) = f.lat)"
        );
        ch.execute(&sql).await.map_err(unavailable)?;
    }
    Ok(())
}

/// Re-derives the touches of every person the sessions written at `version` resolve to.
///
/// # Errors
/// A ClickHouse failure.
pub async fn refresh_for_sessions(
    ch: &ClickHouse,
    db: &str,
    property_id: u16,
    version: i64,
) -> Result<(), AnalyticsError> {
    let sessions = canonical_sessions(
        db,
        &format!("AND s.property_id = {property_id} AND s.version = {version}"),
    );
    let sql = format!("SELECT DISTINCT toString(canonical) FROM ({sessions})");
    let found: Vec<String> = ch
        .client()
        .query_raw(&sql)
        .fetch_all::<String>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))?;
    let ids: Vec<Uuid> = found.iter().filter_map(|s| s.parse().ok()).collect();
    refresh_persons(ch, db, &ids).await
}
