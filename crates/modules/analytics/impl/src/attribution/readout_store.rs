//! Statements of `analytics.impact_readout` (plan DT6 D5): one row per annotation, metric and
//! metric version. Computed rows are upserted; pending rows are inserted once and left alone.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sqlx::Row;
use sqlx::postgres::{PgConnection, PgRow};
use sqlx::types::Json;
use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, ImpactReadout, ImpactStatus};
use wrapt_core::Timestamp;

use super::estimate::is_frozen;
use crate::service::unavailable;

/// What `result` holds: the readout, and the source entity of each confounder so a reader
/// without access to a restricted source gets a placeholder instead of its label.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct StoredResult {
    pub readout: ImpactReadout,
    #[serde(default)]
    pub confounder_sources: BTreeMap<Uuid, Uuid>,
}

/// A row of `analytics.impact_readout`.
#[derive(Debug, Clone)]
pub(crate) struct ReadoutRow {
    pub annotation_id: Uuid,
    pub metric_key: String,
    pub metric_version: u32,
    pub inputs_hash: Option<String>,
    pub result: Option<StoredResult>,
    pub status: ImpactStatus,
    pub requested_at: Option<Timestamp>,
    pub computed_at: Option<Timestamp>,
    pub final_at: Option<Timestamp>,
}

impl ReadoutRow {
    /// Whether the row will never change again: computed after `final_at` with data through the
    /// last post bucket's closure (see [`is_frozen`]).
    pub(crate) fn frozen(&self) -> bool {
        self.status != ImpactStatus::Pending
            && is_frozen(
                self.computed_at,
                self.result.as_ref().and_then(|r| r.readout.data_through),
                self.final_at,
            )
    }
}

pub(crate) const fn status_text(status: ImpactStatus) -> &'static str {
    match status {
        ImpactStatus::Pending => "pending",
        ImpactStatus::Provisional => "provisional",
        ImpactStatus::Final => "final",
        ImpactStatus::InsufficientData => "insufficient_data",
        ImpactStatus::Confounded => "confounded",
    }
}

fn parse_status(text: &str) -> Result<ImpactStatus, AnalyticsError> {
    Ok(match text {
        "pending" => ImpactStatus::Pending,
        "provisional" => ImpactStatus::Provisional,
        "final" => ImpactStatus::Final,
        "insufficient_data" => ImpactStatus::InsufficientData,
        "confounded" => ImpactStatus::Confounded,
        other => return Err(unavailable(format!("unknown readout status `{other}`"))),
    })
}

const COLUMNS: &str = "annotation_id, metric_key, metric_version, inputs_hash, result, status, \
                       requested_at, computed_at, final_at";

fn row(r: &PgRow) -> Result<ReadoutRow, AnalyticsError> {
    let read = || -> Result<ReadoutRow, sqlx::Error> {
        let result: Option<Json<StoredResult>> = r.try_get("result")?;
        let version: i64 = r.try_get("metric_version")?;
        Ok(ReadoutRow {
            annotation_id: r.try_get("annotation_id")?,
            metric_key: r.try_get("metric_key")?,
            metric_version: u32::try_from(version).unwrap_or(1),
            inputs_hash: r.try_get("inputs_hash")?,
            result: result.map(|j| j.0),
            status: ImpactStatus::Pending,
            requested_at: r.try_get("requested_at")?,
            computed_at: r.try_get("computed_at")?,
            final_at: r.try_get("final_at")?,
        })
    };
    let mut out = read().map_err(unavailable)?;
    let status: String = r.try_get("status").map_err(unavailable)?;
    out.status = parse_status(&status)?;
    Ok(out)
}

/// The row of a metric for an annotation: the lowest version, which is the one pinned at the
/// first computation.
pub(crate) async fn find(
    conn: &mut PgConnection,
    annotation_id: Uuid,
    metric_key: &str,
) -> Result<Option<ReadoutRow>, AnalyticsError> {
    let sql = format!(
        "SELECT {COLUMNS} FROM analytics.impact_readout
         WHERE annotation_id = $1 AND metric_key = $2 ORDER BY metric_version LIMIT 1"
    );
    let found = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(annotation_id)
        .bind(metric_key)
        .fetch_optional(conn)
        .await
        .map_err(unavailable)?;
    found.as_ref().map(row).transpose()
}

/// What storing a computed readout did.
#[derive(Debug, Clone)]
pub(crate) enum Stored {
    /// The row was written. The flags come from the LOCKED row, so exactly one writer sees each
    /// transition.
    Written {
        /// The locked row was still pending (or new): the first computation.
        first_stored: bool,
        /// The written row is frozen and the locked one was not.
        became_final: bool,
    },
    /// The row was frozen already: nothing was written; this is the stored row.
    Frozen(Box<ReadoutRow>),
}

/// Stores a computed readout atomically (call inside the transaction that emits the event):
/// ensures the row exists, locks it, and decides the transitions from the locked row. A frozen
/// row is never replaced, whatever computed after it was read.
pub(crate) async fn store_computed(
    conn: &mut PgConnection,
    row: &ReadoutRow,
) -> Result<Stored, AnalyticsError> {
    let Some(result) = &row.result else {
        return Err(unavailable("a computed readout has a result"));
    };
    let version = i64::from(row.metric_version);
    sqlx::query(
        "INSERT INTO analytics.impact_readout
             (id, annotation_id, metric_key, metric_version, status, requested_at)
         VALUES ($1, $2, $3, $4, 'pending', $5)
         ON CONFLICT (annotation_id, metric_key, metric_version) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(row.annotation_id)
    .bind(&row.metric_key)
    .bind(version)
    .bind(row.requested_at.or(row.computed_at))
    .execute(&mut *conn)
    .await
    .map_err(unavailable)?;
    let sql = format!(
        "SELECT {COLUMNS} FROM analytics.impact_readout
         WHERE annotation_id = $1 AND metric_key = $2 AND metric_version = $3 FOR UPDATE"
    );
    let locked = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(row.annotation_id)
        .bind(&row.metric_key)
        .bind(version)
        .fetch_one(&mut *conn)
        .await
        .map_err(unavailable)?;
    let locked = self::row(&locked)?;
    if locked.frozen() {
        return Ok(Stored::Frozen(Box::new(locked)));
    }
    sqlx::query(
        "UPDATE analytics.impact_readout
            SET inputs_hash = $4, result = $5, status = $6, computed_at = $7, final_at = $8,
                frozen = $9
          WHERE annotation_id = $1 AND metric_key = $2 AND metric_version = $3 AND NOT frozen",
    )
    .bind(row.annotation_id)
    .bind(&row.metric_key)
    .bind(version)
    .bind(&row.inputs_hash)
    .bind(Json(result))
    .bind(status_text(row.status))
    .bind(row.computed_at)
    .bind(row.final_at)
    .bind(row.frozen())
    .execute(conn)
    .await
    .map_err(unavailable)?;
    Ok(Stored::Written {
        first_stored: locked.status == ImpactStatus::Pending,
        became_final: row.frozen(),
    })
}

/// Records that a readout was asked for; an existing row (pending or computed) is left alone.
pub(crate) async fn insert_pending(
    conn: &mut PgConnection,
    annotation_id: Uuid,
    metric_key: &str,
    metric_version: u32,
    requested_at: Timestamp,
) -> Result<(), AnalyticsError> {
    sqlx::query(
        "INSERT INTO analytics.impact_readout
             (id, annotation_id, metric_key, metric_version, status, requested_at)
         VALUES ($1, $2, $3, $4, 'pending', $5)
         ON CONFLICT (annotation_id, metric_key, metric_version) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(annotation_id)
    .bind(metric_key)
    .bind(i64::from(metric_version))
    .bind(requested_at)
    .execute(conn)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// Which rows the refresh job walks.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Walk {
    /// Asked for and not computed.
    Pending,
    /// Computed and not frozen yet.
    Open,
}

/// Up to `limit` `(annotation id, metric key)` pairs of the rows to refresh, oldest first.
pub(crate) async fn refreshable(
    conn: &mut PgConnection,
    walk: Walk,
    limit: i64,
) -> Result<Vec<(Uuid, String)>, AnalyticsError> {
    let sql = match walk {
        Walk::Pending => {
            "SELECT annotation_id, metric_key FROM analytics.impact_readout
              WHERE status = 'pending' ORDER BY requested_at, id LIMIT $1"
        }
        Walk::Open => {
            "SELECT annotation_id, metric_key FROM analytics.impact_readout
              WHERE status <> 'pending' AND NOT frozen
              ORDER BY computed_at, id LIMIT $1"
        }
    };
    let rows = sqlx::query(sql)
        .bind(limit)
        .fetch_all(conn)
        .await
        .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            Ok((
                r.try_get("annotation_id").map_err(unavailable)?,
                r.try_get("metric_key").map_err(unavailable)?,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_analytics_api::{ImpactReadout, ImpactStatus};

    fn t(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn row(computed: &str, through: &str) -> ReadoutRow {
        let readout = ImpactReadout {
            annotation_id: Uuid::nil(),
            metric_key: "m".into(),
            metric_version: 1,
            method: "m".into(),
            status: ImpactStatus::Provisional,
            estimate: None,
            ci_low: None,
            ci_high: None,
            trend_estimate: None,
            trend_disagrees: false,
            no_clear_change: false,
            n_pre: None,
            n_post: None,
            pre: None,
            post: None,
            confounders: Vec::new(),
            flags: Vec::new(),
            checked_dimensions: Vec::new(),
            data_through: Some(t(through)),
            computed_at: Some(t(computed)),
            final_at: Some(t("2026-07-16T00:00:00Z")),
        };
        ReadoutRow {
            annotation_id: Uuid::nil(),
            metric_key: "m".into(),
            metric_version: 1,
            inputs_hash: Some("h".into()),
            status: ImpactStatus::Provisional,
            requested_at: None,
            computed_at: Some(t(computed)),
            final_at: Some(t("2026-07-16T00:00:00Z")),
            result: Some(StoredResult {
                readout,
                confounder_sources: BTreeMap::new(),
            }),
        }
    }

    async fn annotation(test: &wrapt_testkit::TestDb) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO analytics.annotation
                 (id, kind, at, scope, label, source, origin, dedupe_key, created_at, project_id)
             VALUES ($1, 'release', now(), '{}', 'Change', 'auto', 'task', $2, now(),
                     '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(id)
        .bind(format!("task:{id}"))
        .execute(test.admin())
        .await
        .unwrap();
        id
    }

    #[tokio::test]
    async fn a_frozen_row_is_never_replaced_and_each_transition_is_seen_once() {
        let test = wrapt_testkit::TestDb::new().await.unwrap();
        let id = annotation(&test).await;
        let mut conn = test.admin().acquire().await.unwrap();
        // The first computation is partial: data stops before the closure.
        let mut partial = row("2026-07-20T00:00:00Z", "2026-07-05T00:00:00Z");
        partial.annotation_id = id;
        assert!(!partial.frozen());
        let first = store_computed(&mut conn, &partial).await.unwrap();
        assert!(matches!(
            first,
            Stored::Written {
                first_stored: true,
                became_final: false
            }
        ));
        // A second partial computation is not "first" again.
        let again = store_computed(&mut conn, &partial).await.unwrap();
        assert!(matches!(
            again,
            Stored::Written {
                first_stored: false,
                became_final: false
            }
        ));
        // The complete computation freezes the row: it is the one `became_final` transition.
        let mut done = row("2026-07-20T00:00:00Z", "2026-07-10T00:00:00Z");
        done.annotation_id = id;
        done.status = ImpactStatus::Final;
        assert!(done.frozen());
        let frozen = store_computed(&mut conn, &done).await.unwrap();
        assert!(matches!(
            frozen,
            Stored::Written {
                first_stored: false,
                became_final: true
            }
        ));
        // A later (older-input) non-frozen computation changes nothing and reports the row.
        let late = store_computed(&mut conn, &partial).await.unwrap();
        let Stored::Frozen(stored) = late else {
            panic!("a frozen row must not be written: {late:?}");
        };
        assert!(stored.frozen());
        let (status, frozen_flag): (String, bool) = sqlx::query_as(
            "SELECT status, frozen FROM analytics.impact_readout WHERE annotation_id = $1",
        )
        .bind(id)
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert_eq!((status.as_str(), frozen_flag), ("final", true));
        // A second final computation is not a transition either.
        let twice = store_computed(&mut conn, &done).await.unwrap();
        assert!(matches!(twice, Stored::Frozen(_)));
    }

    #[test]
    fn frozen_needs_the_data_to_reach_the_post_closure() {
        // final_at is Jul 16, so the last post bucket closes on Jul 9.
        assert!(!row("2026-07-20T00:00:00Z", "2026-07-05T00:00:00Z").frozen());
        assert!(!row("2026-07-10T00:00:00Z", "2026-07-10T00:00:00Z").frozen());
        assert!(row("2026-07-16T00:00:00Z", "2026-07-09T00:00:00Z").frozen());
    }
}
