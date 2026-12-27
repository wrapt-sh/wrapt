//! The meetings `RegistrySource`: every row's title, chip state, ACL and state, for the nightly
//! consistency job (ADR-0008).

use std::str::FromStr;
use std::sync::Arc;

use futures_core::stream::BoxStream;
use futures_util::{StreamExt, TryStreamExt, stream};
use sqlx::Row;
use sqlx::postgres::PgRow;
use wrapt_authz::Visibility;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::HumanKey;
use wrapt_core::time::{SystemClock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_graph::{Acl, EntityKey, EntityMeta, EntityState, GraphError, RegistrySource};
use wrapt_meetings_api::{MODULE, PREFIX};

use crate::SCHEMA;

/// Rows read per statement.
const BATCH: i64 = 500;

pub(crate) struct MeetingsSource {
    db: Db,
}

impl MeetingsSource {
    pub(crate) fn new(db: Db) -> Self {
        Self { db }
    }
}

fn invalid(what: &str) -> GraphError {
    GraphError::Invalid(format!("a meeting row has {what}"))
}

fn meta_of(row: &PgRow) -> Result<EntityMeta, GraphError> {
    let number: i64 = row.try_get("number")?;
    let number = u64::try_from(number).map_err(|_| invalid("a bad number"))?;
    let key = HumanKey::new(PREFIX, number).map_err(|_| invalid("a bad number"))?;
    let visibility = Visibility::parse(&row.try_get::<String, _>("visibility")?)
        .ok_or_else(|| invalid("a bad visibility"))?;
    let data_class = row
        .try_get::<Option<String>, _>("data_class")?
        .as_deref()
        .map(DataClass::from_str)
        .transpose()
        .map_err(|_| invalid("a bad data class"))?;
    let merged = row
        .try_get::<Option<uuid::Uuid>, _>("merged_into")?
        .is_some();
    let state = if row.try_get::<Option<Timestamp>, _>("deleted_at")?.is_some() {
        EntityState::Deleted
    } else if merged
        || row
            .try_get::<Option<Timestamp>, _>("archived_at")?
            .is_some()
    {
        EntityState::Archived
    } else {
        EntityState::Active
    };
    let chip = if merged {
        "merged".to_owned()
    } else {
        row.try_get::<String, _>("status")?
    };
    Ok(EntityMeta {
        id: row.try_get("id")?,
        key: EntityKey::Key(key),
        title: row.try_get("title")?,
        chip_state: Some(chip),
        acl: Acl {
            visibility,
            principals: row.try_get("acl_principals")?,
            data_class,
        },
        state,
        updated_at: row.try_get("updated_at")?,
    })
}

/// One page of rows after `after` (by number), changed since `since`.
async fn page(
    db: &Db,
    after: i64,
    since: Option<Timestamp>,
) -> Result<Vec<EntityMeta>, GraphError> {
    let ctx = Ctx::system("meetings.registry_source", Arc::new(SystemClock));
    let mut tx = Tx::begin(db, SCHEMA, &ctx).await?;
    let rows = sqlx::query(
        "SELECT id, number, visibility, acl_principals, data_class, title, status, merged_into,
                archived_at, deleted_at, updated_at
         FROM meetings.meeting
         WHERE number > $1 AND ($2::timestamptz IS NULL OR updated_at >= $2)
         ORDER BY number LIMIT $3",
    )
    .bind(after)
    .bind(since)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    rows.iter().map(meta_of).collect()
}

impl RegistrySource for MeetingsSource {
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
