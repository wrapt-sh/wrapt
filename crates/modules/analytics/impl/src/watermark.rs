//! The watermark (plan DT3 D15, ADR-0060): how far a property's data is complete.
//!
//! `data_through` is the minimum of `now - 2 min`; the start of the last error-free reconcile run
//! less 2 minutes (a stopped worker or a failed comparison holds it where completeness was last
//! established; before the first run, the property's creation); for every pod without a `closed`
//! or `repaired` mark, its latest manifest's `pending_since` for the property and the minute of
//! that manifest (a pod silent for more than 2 minutes is of unknown state); and the earliest
//! `min_received_at` of the property's unloaded missing parts.

use sqlx::Row;
use sqlx::postgres::PgConnection;
use wrapt_analytics_api::{AnalyticsError, DataThrough};
use wrapt_core::principal::{ModuleName, PrincipalKind, Role, ScopeLevel};
use wrapt_core::{Ctx, Timestamp};

use crate::project::{ANALYTICS, Term};
use crate::service::{Service, unavailable};

/// A property as the query layer reads it.
#[derive(Debug, Clone)]
pub(crate) struct PropertyInfo {
    pub id: u16,
    pub slug: String,
    pub namespace: String,
    pub timezone: String,
    pub created_at: Timestamp,
}

/// Every property (a small table), by id.
pub(crate) async fn all_properties(
    conn: &mut PgConnection,
) -> Result<Vec<PropertyInfo>, AnalyticsError> {
    all_properties_in(conn, &Term::Legacy).await
}

/// The properties a caller reaches (ADR-0112): [`Term::Legacy`] is every property, the legacy
/// query. A property of another project is as unknown to the query layer as a missing one.
pub(crate) async fn all_properties_in(
    conn: &mut PgConnection,
    term: &Term,
) -> Result<Vec<PropertyInfo>, AnalyticsError> {
    let base = "SELECT id, slug, namespace, timezone, created_at FROM analytics.property";
    let rows = match term.clause("project_id", 1) {
        None => {
            sqlx::query(sqlx::AssertSqlSafe(format!("{base} ORDER BY id")))
                .fetch_all(conn)
                .await
        }
        Some(clause) => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "{base} WHERE {clause} ORDER BY id"
            )))
            .bind(term.ids())
            .fetch_all(conn)
            .await
        }
    }
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            let id: i16 = r.try_get("id").map_err(unavailable)?;
            Ok(PropertyInfo {
                id: u16::try_from(id).map_err(unavailable)?,
                slug: r.try_get("slug").map_err(unavailable)?,
                namespace: r.try_get("namespace").map_err(unavailable)?,
                timezone: r.try_get("timezone").map_err(unavailable)?,
                created_at: r.try_get("created_at").map_err(unavailable)?,
            })
        })
        .collect()
}

/// The watermark of one property (module docs): the minimum of the listed bounds.
pub(crate) async fn watermark_of(
    conn: &mut PgConnection,
    id: u16,
    created: Timestamp,
    now: Timestamp,
) -> Result<Timestamp, AnalyticsError> {
    let id = i16::try_from(id).map_err(unavailable)?;
    sqlx::query_scalar(
        "SELECT LEAST(
             $1::timestamptz - interval '2 minutes',
             COALESCE(
                 (SELECT last_success_started_at - interval '2 minutes'
                    FROM analytics.reconcile_state),
                 $2::timestamptz),
             (SELECT min(LEAST(COALESCE(last_manifest_at, first_seen),
                               (pending_since ->> $3)::timestamptz))
                FROM analytics.archive_pod
               WHERE closed_at IS NULL AND repaired_at IS NULL),
             (SELECT min(min_received_at) FROM analytics.archive_missing
               WHERE loaded_at IS NULL AND $4::smallint = ANY(property_ids)))",
    )
    .bind(now)
    .bind(created)
    .bind(id.to_string())
    .bind(id)
    .fetch_one(conn)
    .await
    .map_err(unavailable)
}

/// The watermarks of `properties`, in order.
pub(crate) async fn watermarks(
    conn: &mut PgConnection,
    properties: &[&PropertyInfo],
    now: Timestamp,
) -> Result<Vec<(u16, Timestamp)>, AnalyticsError> {
    let mut out = Vec::with_capacity(properties.len());
    for p in properties {
        out.push((p.id, watermark_of(conn, p.id, p.created_at, now).await?));
    }
    Ok(out)
}

impl Service {
    /// Any signed-in member, or a token with `web:read` or `product:read` (D15).
    fn may_read_watermark(&self, cx: &Ctx) -> Result<(), AnalyticsError> {
        let p = cx.principal();
        if p.kind == PrincipalKind::System {
            return Ok(());
        }
        if p.role == Role::Guest {
            return Err(AnalyticsError::NotFound);
        }
        let Some(scopes) = &p.scopes else {
            return Ok(());
        };
        let readable = ["web", "product"].iter().any(|m| {
            m.parse::<ModuleName>()
                .is_ok_and(|m| scopes.grants_module(m, ScopeLevel::Read))
        });
        if readable {
            Ok(())
        } else {
            Err(AnalyticsError::Forbidden)
        }
    }

    /// The property's watermark (module docs).
    pub(crate) async fn property_data_through(
        &self,
        cx: &Ctx,
        property: &str,
    ) -> Result<DataThrough, AnalyticsError> {
        self.enabled(cx)?;
        self.may_read_watermark(cx)?;
        let mut tx = self.begin(cx).await?;
        let found = sqlx::query(
            "SELECT id, created_at, project_id FROM analytics.property WHERE slug = $1",
        )
        .bind(property)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?
        .filter(|row| {
            Self::read_term(cx, ANALYTICS).allows(row.try_get("project_id").ok().flatten())
        })
        .ok_or(AnalyticsError::NotFound)?;
        let id: i16 = found.try_get("id").map_err(unavailable)?;
        let created: Timestamp = found.try_get("created_at").map_err(unavailable)?;
        let through = watermark_of(
            &mut tx,
            u16::try_from(id).map_err(unavailable)?,
            created,
            cx.now(),
        )
        .await?;
        Ok(DataThrough {
            property: property.to_owned(),
            data_through: through,
        })
    }
}
