//! The analytics `RegistrySource`: every metric's title, chip state, ACL and state, for the
//! nightly consistency job (ADR-0008). Metrics are visible to the whole organisation; the data
//! behind them is gated at query time (plan DT4 D15).

use std::sync::Arc;

use futures_core::stream::BoxStream;
use futures_util::{StreamExt, TryStreamExt, stream};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::Ctx;
use wrapt_core::refs::HumanKey;
use wrapt_core::time::{SystemClock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_graph::{Acl, EntityKey, EntityMeta, EntityState, GraphError, RegistrySource};

use crate::SCHEMA;

/// Rows read per statement.
const BATCH: i64 = 500;

pub(crate) struct AnalyticsSource {
    db: Db,
}

impl AnalyticsSource {
    pub(crate) fn new(db: Db) -> Self {
        Self { db }
    }
}

fn invalid(what: &str) -> GraphError {
    GraphError::Invalid(format!("a metric row has {what}"))
}

/// One page of rows after `after` (by number), changed since `since`.
async fn page(
    db: &Db,
    after: i64,
    since: Option<Timestamp>,
) -> Result<Vec<(i64, EntityMeta)>, GraphError> {
    let ctx = Ctx::system("analytics.registry_source", Arc::new(SystemClock));
    let mut tx = Tx::begin(db, SCHEMA, &ctx).await?;
    let rows = sqlx::query(
        "SELECT id, substr(key, 5)::bigint AS number, name, status, updated_at
           FROM analytics.metric
          WHERE substr(key, 5)::bigint > $1 AND ($2::timestamptz IS NULL OR updated_at >= $2)
          ORDER BY number LIMIT $3",
    )
    .bind(after)
    .bind(since)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    rows.iter()
        .map(|row| {
            let number: i64 = row.try_get("number")?;
            let key = HumanKey::new(
                wrapt_analytics_api::METRIC,
                u64::try_from(number).map_err(|_| invalid("a bad number"))?,
            )
            .map_err(|_| invalid("a bad number"))?;
            let id: Uuid = row.try_get("id")?;
            Ok((
                number,
                EntityMeta {
                    id,
                    key: EntityKey::Key(key),
                    title: row.try_get("name")?,
                    chip_state: Some(row.try_get("status")?),
                    acl: Acl {
                        visibility: Visibility::Org,
                        principals: Vec::new(),
                        data_class: None,
                    },
                    state: EntityState::Active,
                    updated_at: row.try_get("updated_at")?,
                },
            ))
        })
        .collect::<Result<Vec<_>, GraphError>>()
}

impl RegistrySource for AnalyticsSource {
    fn module(&self) -> &str {
        crate::GRAPH_MODULE
    }

    fn registry_rows(
        &self,
        since: Option<Timestamp>,
    ) -> BoxStream<'_, Result<EntityMeta, GraphError>> {
        // Keyset pages by number: a page is read and released before the next one starts.
        stream::try_unfold(Some(0_i64), move |after| async move {
            let Some(after) = after else {
                return Ok(None);
            };
            let rows = page(&self.db, after, since).await?;
            let next = if i64::try_from(rows.len()).is_ok_and(|n| n == BATCH) {
                rows.last().map(|(number, _)| *number)
            } else {
                None
            };
            Ok::<_, GraphError>(Some((
                stream::iter(rows.into_iter().map(|(_, meta)| Ok(meta))),
                next,
            )))
        })
        .try_flatten()
        .boxed()
    }
}
