//! The threads `RegistrySource`: every row's title, chip state, ACL and state, for the nightly
//! consistency job (ADR-0008).

use std::str::FromStr;
use std::sync::Arc;

use futures_core::stream::BoxStream;
use futures_util::{StreamExt, TryStreamExt, stream};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::HumanKey;
use wrapt_core::time::{SystemClock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_graph::{Acl, EntityKey, EntityMeta, EntityState, GraphError, RegistrySource};
use wrapt_threads_api::{MODULE, PREFIX};

use crate::SCHEMA;

/// Rows read per statement.
const BATCH: i64 = 500;

pub(crate) struct ThreadsSource {
    db: Db,
}

impl ThreadsSource {
    pub(crate) fn new(db: Db) -> Self {
        Self { db }
    }
}

fn invalid(what: &str) -> GraphError {
    GraphError::Invalid(format!("a thread row has {what}"))
}

fn meta_of(r: &sqlx::postgres::PgRow) -> Result<EntityMeta, GraphError> {
    let number: i64 = r.try_get("number").map_err(GraphError::from)?;
    let number = u64::try_from(number).map_err(|_| invalid("a bad number"))?;
    let key = HumanKey::new(PREFIX, number).map_err(|_| invalid("a bad number"))?;
    let visibility: String = r.try_get("visibility").map_err(GraphError::from)?;
    let visibility = Visibility::parse(&visibility).ok_or_else(|| invalid("a bad visibility"))?;
    let data_class: Option<String> = r.try_get("data_class").map_err(GraphError::from)?;
    let data_class = data_class
        .as_deref()
        .map(DataClass::from_str)
        .transpose()
        .map_err(|_| invalid("a bad data class"))?;
    let archived: Option<Timestamp> = r.try_get("archived_at").map_err(GraphError::from)?;
    let deleted: Option<Timestamp> = r.try_get("deleted_at").map_err(GraphError::from)?;
    let state = if deleted.is_some() {
        EntityState::Deleted
    } else if archived.is_some() {
        EntityState::Archived
    } else {
        EntityState::Active
    };
    let principals: Vec<Uuid> = r.try_get("acl_principals").map_err(GraphError::from)?;
    Ok(EntityMeta {
        id: r.try_get("id").map_err(GraphError::from)?,
        key: EntityKey::Key(key),
        title: r.try_get("title").map_err(GraphError::from)?,
        chip_state: Some(r.try_get("status").map_err(GraphError::from)?),
        acl: Acl {
            visibility,
            principals,
            data_class,
        },
        state,
        updated_at: r.try_get("updated_at").map_err(GraphError::from)?,
    })
}

async fn page(
    db: &Db,
    after: i64,
    since: Option<Timestamp>,
) -> Result<Vec<EntityMeta>, GraphError> {
    let ctx = Ctx::system("threads.registry_source", Arc::new(SystemClock));
    let mut tx = Tx::begin(db, SCHEMA, &ctx).await?;
    let rows = sqlx::query(
        "SELECT id, number, title, status, visibility, acl_principals, data_class,
                archived_at, deleted_at, updated_at
         FROM threads.thread t
         WHERE t.number > $1 AND ($2::timestamptz IS NULL OR t.updated_at >= $2)
         ORDER BY t.number LIMIT $3",
    )
    .bind(after)
    .bind(since)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    rows.iter().map(meta_of).collect()
}

impl RegistrySource for ThreadsSource {
    fn module(&self) -> &str {
        MODULE
    }

    fn registry_rows(
        &self,
        since: Option<Timestamp>,
    ) -> BoxStream<'_, Result<EntityMeta, GraphError>> {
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
