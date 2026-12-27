//! The Loops `RegistrySource`: every loop's title, chip state, ACL and state, for the nightly
//! consistency job (ADR-0008). Runs are graph children; their rows join with the run engine.

use std::str::FromStr;
use std::sync::Arc;

use futures_core::stream::BoxStream;
use futures_util::{StreamExt, TryStreamExt, stream};
use wrapt_authz::Visibility;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::HumanKey;
use wrapt_core::time::{SystemClock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_graph::{Acl, EntityKey, EntityMeta, EntityState, GraphError, RegistrySource};
use wrapt_loops_api::{MODULE, PREFIX};

use crate::SCHEMA;
use crate::repo::{LOOP_COLS, LoopRow, loop_row_of};

/// Rows read per statement.
const BATCH: i64 = 500;

pub(crate) struct LoopsSource {
    db: Db,
}

impl LoopsSource {
    pub(crate) fn new(db: Db) -> Self {
        Self { db }
    }
}

fn invalid(what: &str) -> GraphError {
    GraphError::Invalid(format!("a loop row has {what}"))
}

fn meta_of(row: &LoopRow) -> Result<EntityMeta, GraphError> {
    let number = u64::try_from(row.number).map_err(|_| invalid("a bad number"))?;
    let key = HumanKey::new(PREFIX, number).map_err(|_| invalid("a bad number"))?;
    let visibility =
        Visibility::parse(&row.visibility).ok_or_else(|| invalid("a bad visibility"))?;
    let data_class = row
        .data_class
        .as_deref()
        .map(DataClass::from_str)
        .transpose()
        .map_err(|_| invalid("a bad data class"))?;
    let state = if row.deleted_at.is_some() {
        EntityState::Deleted
    } else if row.archived_at.is_some() {
        EntityState::Archived
    } else {
        EntityState::Active
    };
    Ok(EntityMeta {
        id: row.id,
        key: EntityKey::Key(key),
        title: row.name.clone(),
        chip_state: Some(row.status.clone()),
        acl: Acl {
            visibility,
            principals: row.acl_principals.clone(),
            data_class,
        },
        state,
        updated_at: row.updated_at,
    })
}

/// One page of rows after `after` (by number), changed since `since`.
async fn page(
    db: &Db,
    after: i64,
    since: Option<Timestamp>,
) -> Result<Vec<EntityMeta>, GraphError> {
    let ctx = Ctx::system("loops.registry_source", Arc::new(SystemClock));
    let mut tx = Tx::begin(db, SCHEMA, &ctx).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {LOOP_COLS} FROM loops.loop l
         WHERE l.number > $1 AND ($2::timestamptz IS NULL OR l.updated_at >= $2)
         ORDER BY l.number LIMIT $3"
    )))
    .bind(after)
    .bind(since)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    rows.iter()
        .map(|r| {
            loop_row_of(r)
                .map_err(GraphError::from)
                .and_then(|row| meta_of(&row))
        })
        .collect()
}

impl RegistrySource for LoopsSource {
    fn module(&self) -> &str {
        MODULE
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
                rows.last().and_then(|m| match &m.key {
                    EntityKey::Key(k) => i64::try_from(k.number()).ok(),
                    _ => None,
                })
            } else {
                None
            };
            Ok::<_, GraphError>(Some((stream::iter(rows.into_iter().map(Ok)), next)))
        })
        .try_flatten()
        .boxed()
    }
}
