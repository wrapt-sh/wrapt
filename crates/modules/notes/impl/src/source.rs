//! The Notes `RegistrySource`: every page's title, ACL and state, for the nightly consistency
//! job (ADR-0008).

use std::str::FromStr;
use std::sync::Arc;

use futures_core::stream::BoxStream;
use futures_util::{StreamExt, TryStreamExt, stream};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::{ExternalRef, HumanKey};
use wrapt_core::time::{SystemClock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_graph::{Acl, EntityKey, EntityMeta, EntityState, GraphError, RegistrySource};
use wrapt_notes_api::{MODULE, PREFIX};

use crate::SCHEMA;

/// Rows read per statement.
const BATCH: i64 = 500;

pub(crate) struct NotesSource {
    db: Db,
}

impl NotesSource {
    pub(crate) fn new(db: Db) -> Self {
        Self { db }
    }
}

fn invalid(what: &str) -> GraphError {
    GraphError::Invalid(format!("a note row has {what}"))
}

fn meta_of(row: &sqlx::postgres::PgRow) -> Result<EntityMeta, GraphError> {
    let number: i64 = row.try_get("number")?;
    let number = u64::try_from(number).map_err(|_| invalid("a bad number"))?;
    let key = HumanKey::new(PREFIX, number).map_err(|_| invalid("a bad number"))?;
    let visibility: String = row.try_get("visibility")?;
    let visibility = Visibility::parse(&visibility).ok_or_else(|| invalid("a bad visibility"))?;
    let data_class: Option<String> = row.try_get("data_class")?;
    let data_class = data_class
        .as_deref()
        .map(DataClass::from_str)
        .transpose()
        .map_err(|_| invalid("a bad data class"))?;
    let deleted_at: Option<Timestamp> = row.try_get("deleted_at")?;
    let archived_at: Option<Timestamp> = row.try_get("archived_at")?;
    let state = if deleted_at.is_some() {
        EntityState::Deleted
    } else if archived_at.is_some() {
        EntityState::Archived
    } else {
        EntityState::Active
    };
    let acl_principals: Vec<Uuid> = row.try_get("acl_principals")?;
    Ok(EntityMeta {
        id: row.try_get("id")?,
        key: EntityKey::Key(key),
        title: row.try_get("title")?,
        chip_state: None,
        acl: Acl {
            visibility,
            principals: acl_principals,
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
    let ctx = Ctx::system("notes.registry_source", Arc::new(SystemClock));
    let mut tx = Tx::begin(db, SCHEMA, &ctx).await?;
    let rows = sqlx::query(
        "SELECT n.id, n.number, n.title, n.visibility, n.acl_principals, n.data_class,
                n.archived_at, n.deleted_at, n.updated_at
         FROM notes.note n
         WHERE n.number > $1 AND ($2::timestamptz IS NULL OR n.updated_at >= $2)
         ORDER BY n.number LIMIT $3",
    )
    .bind(after)
    .bind(since)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    rows.iter().map(meta_of).collect()
}

/// The spaces changed since `since`, as external entities `notes_space:<id>` (their ACL is the
/// plan D3 mapping, which never changes).
async fn spaces(db: &Db, since: Option<Timestamp>) -> Result<Vec<EntityMeta>, GraphError> {
    let ctx = Ctx::system("notes.registry_source", Arc::new(SystemClock));
    let mut tx = Tx::begin(db, SCHEMA, &ctx).await?;
    let rows = sqlx::query(
        "SELECT s.id, s.name, s.kind, s.owner_id, s.archived_at, s.updated_at
         FROM notes.space s WHERE ($1::timestamptz IS NULL OR s.updated_at >= $1) ORDER BY s.id",
    )
    .bind(since)
    .fetch_all(&mut *tx)
    .await?;
    rows.iter()
        .map(|row| {
            let id: Uuid = row.try_get("id")?;
            let kind: String = row.try_get("kind")?;
            let owner: Option<Uuid> = row.try_get("owner_id")?;
            let archived_at: Option<Timestamp> = row.try_get("archived_at")?;
            let (visibility, principals) = match kind.as_str() {
                "workspace" => (Visibility::Org, Vec::new()),
                "restricted" => (Visibility::Restricted, vec![id]),
                _ => (Visibility::Restricted, owner.into_iter().collect()),
            };
            let external = ExternalRef::new(wrapt_notes_api::SPACE_NAMESPACE, &id.to_string())
                .map_err(|_| invalid("a bad space id"))?;
            Ok(EntityMeta {
                id,
                key: EntityKey::External(external),
                title: row.try_get("name")?,
                chip_state: None,
                acl: Acl {
                    visibility,
                    principals,
                    data_class: None,
                },
                state: if archived_at.is_some() {
                    EntityState::Archived
                } else {
                    EntityState::Active
                },
                updated_at: row.try_get("updated_at")?,
            })
        })
        .collect()
}

impl RegistrySource for NotesSource {
    fn module(&self) -> &str {
        MODULE
    }

    fn registry_rows(
        &self,
        since: Option<Timestamp>,
    ) -> BoxStream<'_, Result<EntityMeta, GraphError>> {
        // Keyset pages by number: a page is read and released before the next one starts. The
        // spaces follow (a handful of rows).
        let pages = stream::try_unfold(Some(0_i64), move |after| async move {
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
        .try_flatten();
        let spaces = stream::once(async move { spaces(&self.db, since).await })
            .map_ok(|rows| stream::iter(rows.into_iter().map(Ok)))
            .try_flatten();
        pages.chain(spaces).boxed()
    }
}
