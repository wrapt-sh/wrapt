//! The Directory's `RegistrySource`: the title, chip state, ACL and state of every person and
//! organization row, for the nightly graph consistency job (ADR-0008). The Directory owns the `P`
//! and `C` prefixes since release R2 (DR5b), so the job compares `graph.entity` with these rows.
//! The values are the ones the CRM wrote to the graph before (a person's name or the placeholder of
//! an erased one, an organization's name, the status as the chip), which the mirror copied.

use std::str::FromStr;
use std::sync::Arc;

use futures_core::stream::BoxStream;
use futures_util::{StreamExt, TryStreamExt, stream};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::{HumanKey, Prefix};
use wrapt_core::time::{SystemClock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_directory_api::MODULE;
use wrapt_graph::{Acl, EntityKey, EntityMeta, EntityState, GraphError, RegistrySource};

use crate::SCHEMA;
use crate::registration::{ORGANIZATION_PREFIX, PERSON_PREFIX};

/// Rows read per statement.
const BATCH: i64 = 500;

#[derive(Clone, Copy)]
enum Kind {
    Organization,
    Person,
}

impl Kind {
    const ALL: [Self; 2] = [Self::Organization, Self::Person];

    const fn prefix(self) -> Prefix {
        match self {
            Self::Organization => ORGANIZATION_PREFIX,
            Self::Person => PERSON_PREFIX,
        }
    }

    /// Fixed statements: `$1` is the last number read, `$2` the optional lower bound on
    /// `updated_at`, `$3` the page size. A trashed row's chip is the one the graph holds: the
    /// mirror keeps `trashed` for a row with `deleted_at` and loses the status it had before
    /// (hidden, say), which only the graph row still says.
    const fn sql(self) -> &'static str {
        match self {
            Self::Organization => {
                "SELECT e.id, e.number, e.name AS title,
                        CASE WHEN e.status = 'trashed' THEN COALESCE(g.chip_state, 'active') ELSE e.status END AS chip,
                        e.visibility, e.acl_principals, e.data_class, e.deleted_at, e.archived_at,
                        e.updated_at, e.status AS row_status
                 FROM directory.organization e LEFT JOIN graph.entity g ON g.id = e.id
                 WHERE e.number > $1 AND ($2::timestamptz IS NULL OR e.updated_at >= $2)
                 ORDER BY e.number LIMIT $3"
            }
            Self::Person => {
                "SELECT e.id, e.number, COALESCE(e.display_name, 'Erased person') AS title,
                        CASE WHEN e.status = 'trashed' THEN COALESCE(g.chip_state, 'active') ELSE e.status END AS chip,
                        e.visibility, e.acl_principals, e.data_class, e.deleted_at, e.archived_at,
                        e.updated_at, e.status AS row_status
                 FROM directory.person e LEFT JOIN graph.entity g ON g.id = e.id
                 WHERE e.number > $1 AND ($2::timestamptz IS NULL OR e.updated_at >= $2)
                 ORDER BY e.number LIMIT $3"
            }
        }
    }
}

pub(crate) struct DirectorySource {
    db: Db,
}

impl DirectorySource {
    pub(crate) fn new(db: Db) -> Self {
        Self { db }
    }
}

fn invalid(what: &str) -> GraphError {
    GraphError::Invalid(format!("a Directory row has {what}"))
}

fn meta_of(kind: Kind, row: &sqlx::postgres::PgRow) -> Result<EntityMeta, GraphError> {
    let number: i64 = row.try_get("number")?;
    let number = u64::try_from(number).map_err(|_| invalid("a bad number"))?;
    let key = HumanKey::new(kind.prefix(), number).map_err(|_| invalid("a bad number"))?;
    let visibility = Visibility::parse(&row.try_get::<String, _>("visibility")?)
        .ok_or_else(|| invalid("a bad visibility"))?;
    let data_class = row
        .try_get::<Option<String>, _>("data_class")?
        .as_deref()
        .map(DataClass::from_str)
        .transpose()
        .map_err(|_| invalid("a bad data class"))?;
    // A merged or erased row is a tombstone in the graph: no title and no chip state (ADR-0008).
    let status = row.try_get::<String, _>("row_status")?;
    let merged = status == "merged";
    let erased = status == "erased";
    let tombstone = merged || erased;
    let state = if merged {
        EntityState::Merged
    } else if erased {
        EntityState::Erased
    } else if row.try_get::<Option<Timestamp>, _>("deleted_at")?.is_some() {
        EntityState::Deleted
    } else if row
        .try_get::<Option<Timestamp>, _>("archived_at")?
        .is_some()
    {
        EntityState::Archived
    } else {
        EntityState::Active
    };
    Ok(EntityMeta {
        id: row.try_get::<Uuid, _>("id")?,
        key: EntityKey::Key(key),
        title: if tombstone {
            String::new()
        } else {
            row.try_get("title")?
        },
        chip_state: if tombstone {
            None
        } else {
            Some(row.try_get("chip")?)
        },
        acl: Acl {
            visibility,
            principals: row.try_get("acl_principals")?,
            data_class,
        },
        state,
        updated_at: row.try_get("updated_at")?,
    })
}

async fn page(
    db: &Db,
    kind: Kind,
    after: i64,
    since: Option<Timestamp>,
) -> Result<Vec<(i64, EntityMeta)>, GraphError> {
    let ctx = Ctx::system("directory.registry_source", Arc::new(SystemClock));
    let mut tx = Tx::begin(db, SCHEMA, &ctx).await?;
    let rows = sqlx::query(kind.sql())
        .bind(after)
        .bind(since)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("number")?, meta_of(kind, r)?)))
        .collect()
}

impl RegistrySource for DirectorySource {
    fn module(&self) -> &str {
        MODULE
    }

    fn registry_rows(
        &self,
        since: Option<Timestamp>,
    ) -> BoxStream<'_, Result<EntityMeta, GraphError>> {
        // One keyset-paged pass per table, by number: a page is read and released before the next.
        stream::iter(Kind::ALL)
            .map(move |kind| {
                stream::try_unfold(Some(0_i64), move |after| async move {
                    let Some(after) = after else {
                        return Ok(None);
                    };
                    let rows = page(&self.db, kind, after, since).await?;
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
            })
            .flatten()
            .boxed()
    }
}

/// The Directory's authoritative registry rows for the graph consistency job.
#[must_use]
pub fn registry_source(db: Db) -> Arc<dyn RegistrySource> {
    Arc::new(DirectorySource::new(db))
}
