//! The registry part of the collect snapshot (DT6b I2): every namespace that has definitions,
//! with its strict flag and plan version.

use sqlx::postgres::PgConnection;
use wrapt_analytics_api::{AnalyticsError, SnapshotRegistry};

use super::store;
use crate::service::unavailable;

/// The registry of every namespace that has at least one definition, by namespace.
pub(crate) async fn registries(
    conn: &mut PgConnection,
) -> Result<Vec<SnapshotRegistry>, AnalyticsError> {
    let namespaces: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT namespace FROM analytics.event_definition ORDER BY namespace",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(unavailable)?;
    let mut out = Vec::with_capacity(namespaces.len());
    for namespace in namespaces {
        let (version, strict) = store::latest(conn, &namespace).await?;
        let events = store::plan_events(conn, &namespace).await?;
        out.push(SnapshotRegistry {
            version: u32::try_from(version).map_err(unavailable)?,
            namespace,
            strict,
            events,
        });
    }
    Ok(out)
}
