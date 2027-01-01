//! What a viewer may read of a set of entities, and the lifecycle state of any set of them
//! (ADR-0008, ADR-0009). Used by modules that must copy an entity's ACL (an Inbox item, an
//! event) or look at lifecycle states without a visibility filter (retention).

use std::collections::HashMap;

use sqlx::{FromRow, PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_authz::Visible;
use wrapt_core::principal::{DataClass, DataClassSet, Opener, Principal};
use wrapt_core::refs::Ref;
use wrapt_db::Tx;
use wrapt_events::AclSnapshot;

use crate::entity::{Lock, read_entity};
use crate::sql::push_visible;
use crate::{Acl, EntityState, Graph, GraphError, Visibility};

/// An entity with the columns a dependent record copies. [`Graph::entity_acl`] returns only
/// readable live entities; [`Graph::entity_acl_any`] is an unfiltered system lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityAcl {
    /// The entity id.
    pub id: Uuid,
    /// The owning module.
    pub module: String,
    /// Its access-control columns (the primary data class only).
    pub acl: Acl,
    /// Every data class a reader must hold: the union of `data_class` and `data_classes`
    /// (multi-class entities, ADR-0009).
    pub classes: DataClassSet,
    /// Its lifecycle state (`Active` or `Archived` for a viewer-filtered lookup).
    pub state: EntityState,
    /// Its home project (`graph.entity.project_id`, ADR-0112), if it has one.
    pub project_id: Option<Uuid>,
    /// The other projects it is shared with (`graph.entity.shared_project_ids`, PJ4S).
    pub shared_project_ids: Vec<Uuid>,
    /// A contact's openers (`graph.entity.openers`, ADR-0126 section 9); `None` for every other
    /// entity and for a contact that was not told them yet.
    pub openers: Option<Vec<Opener>>,
}

/// What an entity is, of [`Graph::entity_names_any`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityName {
    /// The owning module.
    pub module: String,
    /// The entity type.
    pub entity_type: String,
    /// Its canonical reference.
    pub reference: Ref,
}

impl EntityAcl {
    /// The entity's ACL as an event snapshot: visibility and principals copied, the primary class
    /// and, for two or more classes, the whole set (`AclSnapshot::with_classes`), and for a contact
    /// the term that opens it.
    #[must_use]
    pub fn snapshot(&self) -> AclSnapshot {
        let visibility = match self.acl.visibility {
            Visibility::Org => wrapt_events::Visibility::Org,
            Visibility::Restricted => wrapt_events::Visibility::Restricted,
        };
        AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
            visibility,
            principals: self.acl.principals.clone(),
            data_class: None,
            data_classes: Vec::new(),
        }
        .with_classes(self.classes)
        .in_project(self.project_id)
        .shared_with(self.shared_project_ids.iter().copied())
        .about_contact(self.id, self.openers.clone())
    }
}

#[derive(Debug, FromRow)]
struct Row {
    id: Uuid,
    module: String,
    visibility: String,
    acl_principals: Vec<Uuid>,
    data_class: Option<String>,
    data_classes: Vec<String>,
    state: String,
    project_id: Option<Uuid>,
    shared_project_ids: Vec<Uuid>,
    openers: Option<Vec<String>>,
}

/// The openers a row stores, as values.
pub(crate) fn openers_of(stored: Option<Vec<String>>) -> Option<Vec<Opener>> {
    stored.map(|list| list.into_iter().map(Opener::from).collect())
}

/// The openers that the merged contacts among `ids` had when they were merged away: their rows keep
/// them. An entity that is not merged, or that was never told its openers, is left out.
///
/// # Errors
/// Database errors.
pub async fn openers_before_merge(
    c: &mut PgConnection,
    ids: &[Uuid],
) -> Result<Vec<(Uuid, Vec<Opener>)>, sqlx::Error> {
    let rows: Vec<(Uuid, Option<Vec<String>>)> = sqlx::query_as(
        "SELECT id, openers FROM graph.entity WHERE id = ANY($1) AND state = 'merged'",
    )
    .bind(ids)
    .fetch_all(c)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, list)| Some((id, openers_of(list)?)))
        .collect())
}

impl Row {
    fn into_entity_acl(self) -> Result<EntityAcl, GraphError> {
        let bad =
            |what: &str| GraphError::Registry(format!("entity {} has an unknown {what}", self.id));
        let state = EntityState::parse(&self.state).ok_or_else(|| bad("state"))?;
        let visibility = Visibility::parse(&self.visibility).ok_or_else(|| bad("visibility"))?;
        let data_class = self
            .data_class
            .as_deref()
            .map(str::parse::<DataClass>)
            .transpose()
            .map_err(|_| bad("data class"))?;
        let mut classes = DataClassSet::empty();
        for c in data_class
            .iter()
            .map(|c| Ok(*c))
            .chain(self.data_classes.iter().map(|n| n.parse::<DataClass>()))
        {
            classes.insert(c.map_err(|_| bad("data class"))?);
        }
        Ok(EntityAcl {
            id: self.id,
            classes,
            module: self.module,
            acl: Acl {
                visibility,
                principals: self.acl_principals,
                data_class,
            },
            state,
            project_id: self.project_id,
            shared_project_ids: self.shared_project_ids,
            openers: openers_of(self.openers),
        })
    }
}

/// An entity's home project and the projects it is shared with.
pub type ProjectAndShared = (Option<Uuid>, Vec<Uuid>);

impl Graph {
    /// The module, ACL and state of every entity in `ids` that is live (`active` or `archived`)
    /// and that `viewer` can read at content level, in one statement with the visibility
    /// predicate of `wrapt-authz`. Unknown, merged, deleted, purged, erased and unreadable
    /// entities are absent, indistinguishably.
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure; [`GraphError::Registry`] for a row with a
    /// value this build does not know.
    #[tracing::instrument(skip_all, fields(ids = ids.len()))]
    pub async fn entity_acl(
        &self,
        tx: &mut Tx,
        viewer: &Principal,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, EntityAcl>, GraphError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut qb = QueryBuilder::<Postgres>::new(
            "SELECT e.id, e.module, e.visibility, e.acl_principals, e.data_class, e.data_classes, e.state, e.project_id, e.shared_project_ids, e.openers \
             FROM wrapt_api_v1.source_resolve(",
        );
        qb.push_bind(ids.to_vec());
        qb.push(", 'none') e WHERE e.state IN ('active', 'archived') AND ");
        push_visible(&mut qb, viewer, "e", Visible::Content)?;
        let rows = qb.build_query_as::<Row>().fetch_all(&mut **tx).await?;
        rows.into_iter()
            .map(|r| r.into_entity_acl().map(|e| (e.id, e)))
            .collect()
    }

    /// Locks the entity row `id` `FOR UPDATE` in the caller's transaction and returns its id, or
    /// `None` when no such row exists. It takes the lock the graph's own mention sync takes, so a
    /// caller that locks first (before it reads the ACL and authorizes) queues with those writers
    /// instead of deadlocking. It applies no visibility predicate: read the ACL with
    /// [`Graph::entity_acl`] afterwards.
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn lock_entity_row(&self, tx: &mut Tx, id: Uuid) -> Result<Option<Uuid>, GraphError> {
        Ok(read_entity(tx, id, Lock::Update).await?.map(|row| row.id))
    }

    /// Locks the entity row `id` `FOR SHARE` in the caller's transaction, to its end, and returns
    /// its lifecycle state as of the lock, or `None` when no such row exists. Lifecycle changes
    /// (`delete`, `purge`, `erase`, `merge`) lock the row `FOR UPDATE`, so a writer that holds
    /// this lock commits before they run, and one that asks after them sees their state. A
    /// module that registers a dependent row for an entity (an upload) takes it, checks the
    /// state and inserts in the same transaction; shared holders do not wait for each other.
    /// No visibility predicate: authorize with [`Graph::entity_acl`].
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure; [`GraphError::Registry`] for an unknown state.
    #[tracing::instrument(skip_all)]
    pub async fn share_entity_row(
        &self,
        tx: &mut Tx,
        id: Uuid,
    ) -> Result<Option<EntityState>, GraphError> {
        read_entity(tx, id, Lock::Share)
            .await?
            .map(|row| row.state())
            .transpose()
    }

    /// The home project (`graph.entity.project_id`, ADR-0112) of one entity, with no visibility
    /// filter: `None` for an entity with no project and for an unknown one. For system use (the
    /// search indexer copies it into its own rows); never expose it without a read check.
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn project_of(
        &self,
        tx: &mut Tx,
        entity_id: Uuid,
    ) -> Result<Option<Uuid>, GraphError> {
        Ok(sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT project_id FROM wrapt_api_v1.source_resolve(ARRAY[$1::uuid], 'none')",
        )
        .bind(entity_id)
        .fetch_optional(&mut **tx)
        .await?
        .flatten())
    }

    /// [`project_of`](Graph::project_of) for many entities in one statement: the entities that
    /// exist, each with its project (`None` when it has none). Unknown ids are absent.
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure.
    #[tracing::instrument(skip_all, fields(ids = ids.len()))]
    pub async fn projects_of(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, Option<Uuid>>, GraphError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(Uuid, Option<Uuid>)> =
            sqlx::query_as("SELECT id, project_id FROM wrapt_api_v1.source_resolve($1, 'none')")
                .bind(ids.to_vec())
                .fetch_all(&mut **tx)
                .await?;
        Ok(rows.into_iter().collect())
    }

    /// The projects entity `entity_id` is shared with (`graph.entity.shared_project_ids`,
    /// ADR-0112, PJ4S), sorted; empty for an unshared or unknown entity. No visibility filter: for
    /// system use (the search indexer copies it into its own rows).
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn shared_projects_of(
        &self,
        tx: &mut Tx,
        entity_id: Uuid,
    ) -> Result<Vec<Uuid>, GraphError> {
        Ok(sqlx::query_scalar::<_, Vec<Uuid>>(
            "SELECT shared_project_ids FROM wrapt_api_v1.source_resolve(ARRAY[$1::uuid], 'none')",
        )
        .bind(entity_id)
        .fetch_optional(&mut **tx)
        .await?
        .unwrap_or_default())
    }

    /// [`shared_projects_of`](Graph::shared_projects_of) for many entities in one statement: the
    /// entities that exist, each with its (possibly empty) list. Unknown ids are absent.
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure.
    #[tracing::instrument(skip_all, fields(ids = ids.len()))]
    pub async fn shared_projects_of_many(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<Uuid>>, GraphError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(Uuid, Vec<Uuid>)> = sqlx::query_as(
            "SELECT id, shared_project_ids FROM wrapt_api_v1.source_resolve($1, 'none')",
        )
        .bind(ids.to_vec())
        .fetch_all(&mut **tx)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// The home project and the shared projects of many entities in one statement
    /// ([`projects_of`](Graph::projects_of) and
    /// [`shared_projects_of_many`](Graph::shared_projects_of_many) together): the entities that
    /// exist, each with its project (`None` when it has none) and its (possibly empty) list.
    /// Unknown ids are absent; empty input runs nothing. No visibility filter: for system use
    /// (the search indexer copies both into its rows).
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure.
    #[tracing::instrument(skip_all, fields(ids = ids.len()))]
    pub async fn project_and_shared_of_many(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, ProjectAndShared>, GraphError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(Uuid, Option<Uuid>, Vec<Uuid>)> = sqlx::query_as(
            "SELECT id, project_id, shared_project_ids FROM wrapt_api_v1.source_resolve($1, 'none')",
        )
        .bind(ids.to_vec())
        .fetch_all(&mut **tx)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, project, shared)| (id, (project, shared)))
            .collect())
    }

    /// The module, ACL and state of every existing entity in `ids`, in one statement, without
    /// a visibility predicate or lifecycle filter. For system use only (events and ACL sync
    /// for records about deleted, merged or purged targets); never expose the result to a
    /// caller without a read check of its own. Empty input executes no query.
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure; [`GraphError::Registry`] for an unknown value.
    #[tracing::instrument(skip_all, fields(ids = ids.len()))]
    pub async fn entity_acl_any(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, EntityAcl>, GraphError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, module, visibility, acl_principals, data_class, data_classes, state, project_id, shared_project_ids, openers \
             FROM wrapt_api_v1.source_resolve($1, 'none')",
        )
        .bind(ids.to_vec())
        .fetch_all(&mut **tx)
        .await?;
        rows.into_iter()
            .map(|r| r.into_entity_acl().map(|e| (e.id, e)))
            .collect()
    }

    /// The ids of every entity linked to any of `ids`, in either direction, with no visibility
    /// or lifecycle filter. For system use (a legal hold on an entity protects what is linked to
    /// it, ADR-0019); never expose the result to a caller without a read check of its own. Empty
    /// input executes no query. The input ids are not part of the result unless linked to each
    /// other.
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure.
    #[tracing::instrument(skip_all, fields(ids = ids.len()))]
    pub async fn linked_entity_ids_any(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
    ) -> Result<Vec<Uuid>, GraphError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let linked: Vec<Uuid> = sqlx::query_scalar(
            "SELECT to_id FROM graph.link WHERE from_id = ANY($1) \
             UNION SELECT from_id FROM graph.link WHERE to_id = ANY($1)",
        )
        .bind(ids.to_vec())
        .fetch_all(&mut **tx)
        .await?;
        Ok(linked)
    }

    /// The owning module and entity type of every entity in `ids` that exists, with no
    /// visibility or lifecycle filter. For system use (the plugin purge safeguards ask which
    /// held entities belong to one plugin's entity types); never expose the result to a caller
    /// without a read check of its own.
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure.
    #[tracing::instrument(skip_all, fields(ids = ids.len()))]
    pub async fn entity_kinds_any(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, (String, String)>, GraphError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT id, module, entity_type FROM wrapt_api_v1.source_resolve($1, 'none')",
        )
        .bind(ids.to_vec())
        .fetch_all(&mut **tx)
        .await?;
        Ok(rows.into_iter().map(|(id, m, t)| (id, (m, t))).collect())
    }

    /// What every entity in `ids` is that exists, with no visibility or lifecycle filter. For
    /// system use (whether what a plugin says is about the record it was asked for); never expose
    /// the result to a caller without a read check of its own.
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure; [`GraphError::Registry`] for a key that cannot
    /// be read.
    #[tracing::instrument(skip_all, fields(ids = ids.len()))]
    pub async fn entity_names_any(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, EntityName>, GraphError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(Uuid, String, String, String)> = sqlx::query_as(
            "SELECT id, module, entity_type, coalesce(external_key, prefix || '-' || \
               coalesce(parent_number, number) || \
               coalesce('/' || child_kind || '-' || child_number, '')) \
             FROM wrapt_api_v1.source_resolve($1, 'none')",
        )
        .bind(ids.to_vec())
        .fetch_all(&mut **tx)
        .await?;
        rows.into_iter()
            .map(|(id, module, entity_type, key)| {
                let wrong = |e| GraphError::Registry(format!("entity {id} has a wrong key: {e}"));
                let name = EntityName {
                    module,
                    entity_type,
                    reference: key.parse().map_err(wrong)?,
                };
                Ok((id, name))
            })
            .collect()
    }

    /// The lifecycle state of every entity in `ids` that exists, with no visibility filter. For
    /// system use (retention of records about purged or erased entities); never expose the
    /// result to a caller without a read check of its own.
    ///
    /// # Errors
    /// [`GraphError::Db`] for a database failure; [`GraphError::Registry`] for a state this
    /// build does not know.
    #[tracing::instrument(skip_all, fields(ids = ids.len()))]
    pub async fn entity_states(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, EntityState>, GraphError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT id, state FROM wrapt_api_v1.source_resolve($1, 'none')")
                .bind(ids.to_vec())
                .fetch_all(&mut **tx)
                .await?;
        rows.into_iter()
            .map(|(id, s)| {
                EntityState::parse(&s)
                    .map(|state| (id, state))
                    .ok_or_else(|| GraphError::Registry(format!("entity {id} has state `{s}`")))
            })
            .collect()
    }
}
