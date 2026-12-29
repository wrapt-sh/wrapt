//! Shared helpers of the write API (ownership, actor, row locks, events) and `update_entity`
//! (plan D6).

use std::collections::HashSet;

use sqlx::{query_as, query_scalar};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::refs::Prefix;
use wrapt_db::{Schema, Tx};

use crate::model::{
    EntityMetaPatch, EntityState, acl_columns, validate_chip_state, validate_title,
};
use crate::registry::{ModuleGraph, PrefixSpec};
use crate::{Acl, Graph, GraphError, GraphEvent, Subject};
use wrapt_authz::Visibility;
use wrapt_core::principal::DataClass;

/// `created_by` and `created_via` for a row written by `actor`.
///
/// # Errors
/// [`GraphError::NoActor`] without an actor.
pub(crate) fn actor_columns(
    actor: Option<&Actor>,
) -> Result<(Uuid, serde_json::Value), GraphError> {
    let actor = actor.ok_or(GraphError::NoActor)?;
    let via = serde_json::to_value(actor)
        .map_err(|e| GraphError::Registry(format!("the actor cannot be serialised: {e}")))?;
    Ok((actor.user_id().as_uuid(), via))
}

/// A `graph.entity` row as the write functions need it.
#[derive(Debug, Clone)]
pub(crate) struct EntityRow {
    pub id: Uuid,
    pub prefix: Option<String>,
    pub number: Option<i64>,
    pub external_key: Option<String>,
    pub module: String,
    pub entity_type: String,
    pub title: String,
    pub chip_state: Option<String>,
    pub state: EntityState,
    pub acl: Acl,
    /// The stored `data_classes` column, as written.
    pub data_classes: Vec<String>,
}

macro_rules! entity_row {
    ($r:expr) => {{
        let r = $r;
        let state = EntityState::parse(&r.state).ok_or_else(|| {
            GraphError::Registry(format!("entity {} has state `{}`", r.id, r.state))
        })?;
        let visibility = Visibility::parse(&r.visibility).ok_or_else(|| {
            GraphError::Registry(format!("entity {} has visibility `{}`", r.id, r.visibility))
        })?;
        EntityRow {
            id: r.id,
            prefix: r.prefix,
            number: r.number,
            external_key: r.external_key,
            module: r.module,
            entity_type: r.entity_type,
            title: r.title,
            chip_state: r.chip_state,
            state,
            data_classes: r.data_classes,
            acl: Acl {
                visibility,
                principals: r.acl_principals,
                data_class: r
                    .data_class
                    .map(|c| c.parse::<DataClass>())
                    .transpose()
                    .map_err(|_| {
                        GraphError::Registry(format!("entity {} has an unknown data class", r.id))
                    })?,
            },
        }
    }};
}

/// Which row lock to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lock {
    /// `FOR SHARE`: the row stays as it is while this transaction links to it or hangs a child
    /// on it.
    Share,
    /// `FOR NO KEY UPDATE`: this transaction changes a column that says nothing about the row's
    /// state or links. A row that refers to this one can be written meanwhile.
    NoKeyUpdate,
    /// `FOR UPDATE`: this transaction changes the row's state or links.
    Update,
}

/// Locks and reads one entity row; `None` when it does not exist.
pub(crate) async fn lock_entity(
    tx: &mut Tx,
    id: Uuid,
    lock: Lock,
) -> Result<Option<EntityRow>, GraphError> {
    match lock {
        Lock::Update => {
            let r = query_as!(
                RawRow,
                "SELECT id, prefix, number, external_key, module, entity_type, title, chip_state, state, visibility, \
                 acl_principals, data_class, data_classes FROM graph.entity WHERE id = $1 FOR UPDATE",
                id
            )
            .fetch_optional(&mut **tx)
            .await?;
            r.map(|r| Ok(entity_row!(r))).transpose()
        }
        Lock::NoKeyUpdate => {
            let r = query_as!(
                RawRow,
                "SELECT id, prefix, number, external_key, module, entity_type, title, chip_state, state, visibility, \
                 acl_principals, data_class, data_classes FROM graph.entity WHERE id = $1 FOR NO KEY UPDATE",
                id
            )
            .fetch_optional(&mut **tx)
            .await?;
            r.map(|r| Ok(entity_row!(r))).transpose()
        }
        Lock::Share => {
            let r = query_as!(
                RawRow,
                "SELECT id, prefix, number, external_key, module, entity_type, title, chip_state, state, visibility, \
                 acl_principals, data_class, data_classes FROM graph.entity WHERE id = $1 FOR SHARE",
                id
            )
            .fetch_optional(&mut **tx)
            .await?;
            r.map(|r| Ok(entity_row!(r))).transpose()
        }
    }
}

/// Locks and reads several entity rows `FOR UPDATE`, in one statement ordered by id (the lock
/// order of merges). Missing ids are absent from the result.
pub(crate) async fn lock_entities_for_update(
    tx: &mut Tx,
    ids: &[Uuid],
) -> Result<Vec<EntityRow>, GraphError> {
    let rows = query_as!(
        RawRow,
        "SELECT id, prefix, number, external_key, module, entity_type, title, chip_state, state, \
         visibility, acl_principals, data_class, data_classes FROM graph.entity WHERE id = ANY($1) \
         ORDER BY id FOR UPDATE",
        ids
    )
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(|r| Ok(entity_row!(r))).collect()
}

/// Rounds of reading and locking mention sources before the last one is accepted as final.
const MAX_SOURCE_ROUNDS: usize = 3;

/// Locks `ids` `FOR UPDATE` after the source rows of every incoming `mention:` link of
/// `targets`, so that the lock order is the one `sync_mentions` uses: mention sources first (by
/// id), then the entities being changed (by id). The sources are read plainly, locked in one
/// statement ordered by id, the entity rows locked, and the sources read again: a source whose
/// mention committed in between is locked too (bounded rounds; a lock cycle that remains
/// surfaces as PostgreSQL's deadlock error). Sources that are in `ids` are locked with them.
/// Missing ids are absent from the result.
///
/// Two lock cycles are accepted as residual and surface as PostgreSQL deadlock errors (SQLSTATE
/// 40P01) rather than being avoided by a different lock order:
/// - F-19: a source found only in a re-read round, after the entity rows are locked, is locked
///   out of order, so a concurrent `sync_mentions` that holds it can deadlock with this call;
/// - F-20: a winner that mentions the loser is locked together with the entity pair, not as a
///   source, so a merge and a concurrent sync of the winner can deadlock.
pub(crate) async fn lock_entities_after_mention_sources(
    tx: &mut Tx,
    ids: &[Uuid],
    targets: &[Uuid],
) -> Result<Vec<EntityRow>, GraphError> {
    let mut locked: HashSet<Uuid> = HashSet::new();
    let mut rows = None;
    for _ in 0..=MAX_SOURCE_ROUNDS {
        let mut fresh: Vec<Uuid> = query_scalar!(
            r#"SELECT DISTINCT from_id AS "from_id!" FROM graph.link
               WHERE to_id = ANY($1) AND source LIKE 'mention:%' AND NOT (from_id = ANY($2))"#,
            targets,
            ids
        )
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .filter(|id| !locked.contains(id))
        .collect();
        if fresh.is_empty() && rows.is_some() {
            break;
        }
        fresh.sort_unstable();
        if !fresh.is_empty() {
            query_scalar!(
                r#"SELECT id AS "id!" FROM graph.entity WHERE id = ANY($1) ORDER BY id FOR UPDATE"#,
                &fresh
            )
            .fetch_all(&mut **tx)
            .await?;
            locked.extend(fresh);
        }
        if rows.is_none() {
            rows = Some(lock_entities_for_update(tx, ids).await?);
        }
    }
    Ok(rows.unwrap_or_default())
}

struct RawRow {
    id: Uuid,
    prefix: Option<String>,
    number: Option<i64>,
    external_key: Option<String>,
    module: String,
    entity_type: String,
    title: String,
    chip_state: Option<String>,
    state: String,
    visibility: String,
    acl_principals: Vec<Uuid>,
    data_class: Option<String>,
    data_classes: Vec<String>,
}

impl Graph {
    /// The spec and module of `prefix`, which the transaction's schema must own.
    pub(crate) fn prefix_owner(
        &self,
        tx: &Tx,
        prefix: Prefix,
    ) -> Result<(&PrefixSpec, &ModuleGraph), GraphError> {
        let spec = self
            .registry()
            .prefix(&prefix)
            .ok_or_else(|| GraphError::UnknownPrefix(prefix.to_string()))?;
        let module = self
            .registry()
            .module_of(Subject::Prefix(prefix))
            .ok_or_else(|| GraphError::UnknownPrefix(prefix.to_string()))?;
        require_schema(tx, module, format!("prefix {prefix}"))?;
        Ok((spec, module))
    }

    /// Checks that the transaction's schema owns an existing row (by its prefix or namespace and
    /// by its `module` column).
    ///
    /// For a prefix with a [`previous_owner`](PrefixSpec::previous_owner) the owner group is
    /// {module, previous_owner} (ADR-0126 section 15, DR5a): the row's `module` may be either
    /// member and the transaction may be either member's schema, so a release can keep writing
    /// rows whose module the other release moved. Nothing else is widened: a third module, a
    /// prefix without a previous owner and a namespace entity are checked exactly as before.
    pub(crate) fn require_row_owner(&self, tx: &Tx, row: &EntityRow) -> Result<(), GraphError> {
        let what = format!("entity {}", row.id);
        if let Some(prefix) = row.prefix.as_deref().and_then(|p| Prefix::try_new(p).ok())
            && let Some(spec) = self.registry().prefix(&prefix)
            && let Some(previous) = spec.previous_owner
        {
            let current = self.registry().module_of(Subject::Prefix(prefix));
            let previous_schema = self
                .registry()
                .modules()
                .iter()
                .find(|m| m.module == previous)
                .map(|m| m.schema.clone())
                .unwrap_or_else(|| Schema::new(previous));
            let schema_ok = current.is_some_and(|m| m.schema == *tx.schema())
                || previous_schema == *tx.schema();
            return if spec.in_owner_group(&row.module) && schema_ok {
                Ok(())
            } else {
                Err(not_owner(tx, what))
            };
        }
        let module = match (&row.prefix, &row.external_key) {
            (Some(p), _) => Prefix::try_new(p)
                .ok()
                .and_then(|p| self.registry().module_of(Subject::Prefix(p))),
            (None, Some(key)) => key
                .split_once(':')
                .and_then(|(ns, _)| self.registry().module_of(Subject::Namespace(ns))),
            (None, None) => None,
        };
        match module {
            Some(m) if m.module == row.module => require_schema(tx, m, what),
            _ => Err(not_owner(tx, what)),
        }
    }

    /// Hands an event to the sink inside the transaction.
    pub(crate) async fn emit(&self, tx: &mut Tx, event: GraphEvent) -> Result<(), GraphError> {
        self.sink.record(tx, event).await
    }

    /// Hands events to the sink, in order, inside the transaction.
    pub(crate) async fn emit_many(
        &self,
        tx: &mut Tx,
        events: Vec<GraphEvent>,
    ) -> Result<(), GraphError> {
        self.sink.record_many(tx, events).await
    }

    /// Moves entities to another project (ADR-0112 "Creating and listing", `:moveToProject`):
    /// sets `graph.entity.project_id` of every entity in `ids`, and of the children registered
    /// under them, so a child keeps its parent's project. Keys, titles, states, ACLs, links and
    /// mentions are untouched. The rows are locked first in ascending id order; the transaction's
    /// schema must own every one of them. Returns how many entities changed project (an entity
    /// already in `project_id` is not counted and not written).
    ///
    /// # Errors
    /// [`GraphError::NotFound`] for an unknown id, [`GraphError::NotOwner`] for an entity of
    /// another module, [`GraphError::InvalidState`] for a merged, erased or purged one.
    #[tracing::instrument(skip_all, fields(entities = ids.len(), project = %project_id))]
    pub async fn set_project(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
        project_id: Uuid,
    ) -> Result<u64, GraphError> {
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        for id in &ids {
            let row = lock_entity(tx, *id, Lock::Update)
                .await?
                .ok_or(GraphError::NotFound)?;
            self.require_row_owner(tx, &row)?;
            if matches!(
                row.state,
                EntityState::Merged | EntityState::Erased | EntityState::Purged
            ) {
                return Err(GraphError::InvalidState(format!(
                    "entity {id} is {} and cannot change project",
                    row.state.as_str()
                )));
            }
        }
        let done = sqlx::query(
            "UPDATE graph.entity SET project_id = $2, updated_at = now() \
             WHERE (id = ANY($1) OR parent_id = ANY($1)) AND project_id IS DISTINCT FROM $2",
        )
        .bind(&ids)
        .bind(project_id)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        Ok(done)
    }

    /// Changes the title, chip state or ACL of an entity. Refuses `merged`, `erased` and
    /// `purged` rows. Emits [`GraphEvent::EntityAclChanged`] only when the ACL changed
    /// (principals compare as sets).
    ///
    /// A new ACL carries one data class, so the class set (`data_classes`) follows it: a class
    /// already in the set keeps the set (a single-class write never lowers a multi-class
    /// publisher's set), any other class replaces it and `None` clears it. A patch without an ACL
    /// leaves the set alone. Multi-class publishers use [`Graph::set_acl`] instead.
    ///
    /// # Errors
    /// [`GraphError::NotFound`], [`GraphError::NotOwner`], [`GraphError::InvalidState`],
    /// [`GraphError::Invalid`] for a bad title, chip state or data class.
    #[tracing::instrument(skip_all, fields(entity = %id))]
    pub async fn update_entity(
        &self,
        tx: &mut Tx,
        id: Uuid,
        patch: EntityMetaPatch,
    ) -> Result<(), GraphError> {
        let title = patch.title.as_deref().map(validate_title).transpose()?;
        if let Some(Some(c)) = &patch.chip_state {
            validate_chip_state(c)?;
        }
        let new_acl = patch.acl.as_ref().map(acl_columns);
        let row = lock_entity(tx, id, Lock::Update)
            .await?
            .ok_or(GraphError::NotFound)?;
        self.require_row_owner(tx, &row)?;
        if matches!(
            row.state,
            EntityState::Merged | EntityState::Erased | EntityState::Purged
        ) {
            return Err(GraphError::InvalidState(format!(
                "entity {id} is {} and cannot be updated",
                row.state.as_str()
            )));
        }

        let acl_given = new_acl.is_some();
        let acl_changed = new_acl.as_ref().is_some_and(|n| {
            let mut old = row.acl.principals.clone();
            old.sort_unstable();
            old.dedup();
            n.visibility != row.acl.visibility.as_str()
                || n.principals != old
                || n.data_class != row.acl.data_class
        });
        let title = title.map_or(row.title, str::to_owned);
        let chip_state = patch.chip_state.unwrap_or(row.chip_state);
        let (visibility, principals, data_class) = match new_acl {
            Some(n) => (n.visibility, n.principals, n.data_class),
            None => (
                row.acl.visibility.as_str(),
                row.acl.principals,
                row.acl.data_class,
            ),
        };
        sqlx::query!(
            "UPDATE graph.entity SET title = $2, chip_state = $3, visibility = $4, \
             acl_principals = $5, data_class = $6, \
             data_classes = CASE WHEN NOT $7::bool THEN data_classes \
               WHEN $6::text IS NULL THEN '{}'::text[] \
               WHEN $6::text = ANY(data_classes) THEN data_classes \
               ELSE ARRAY[$6::text] END, \
             updated_at = now() WHERE id = $1",
            id,
            title,
            chip_state,
            visibility,
            &principals,
            data_class.map(DataClass::as_str),
            acl_given,
        )
        .execute(&mut **tx)
        .await?;
        if acl_changed {
            self.emit(tx, GraphEvent::EntityAclChanged { entity_id: id })
                .await?;
        }
        Ok(())
    }

    /// [`update_entity`](Graph::update_entity) with only an ACL, for many entities with the same
    /// validation: one statement locks the rows in ascending id order, one writes the ACL, and
    /// one [`GraphEvent::EntityAclChanged`] per entity whose ACL changed goes to the sink as one
    /// batch. The class set follows the ACL as in `update_entity`. An empty `ids` does nothing.
    ///
    /// # Errors
    /// As `update_entity`, for the first entity (in id order) that fails.
    #[tracing::instrument(skip_all, fields(entities = ids.len()))]
    pub async fn update_acl_many(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
        acl: &Acl,
    ) -> Result<(), GraphError> {
        if ids.is_empty() {
            return Ok(());
        }
        let new = acl_columns(acl);
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        let rows = lock_entities_for_update(tx, &ids).await?;
        if rows.len() != ids.len() {
            return Err(GraphError::NotFound);
        }
        let mut changed = Vec::new();
        for row in rows {
            self.require_row_owner(tx, &row)?;
            if matches!(
                row.state,
                EntityState::Merged | EntityState::Erased | EntityState::Purged
            ) {
                return Err(GraphError::InvalidState(format!(
                    "entity {} is {} and cannot be updated",
                    row.id,
                    row.state.as_str()
                )));
            }
            let mut old = row.acl.principals.clone();
            old.sort_unstable();
            old.dedup();
            if new.visibility != row.acl.visibility.as_str()
                || new.principals != old
                || new.data_class != row.acl.data_class
            {
                changed.push(GraphEvent::EntityAclChanged { entity_id: row.id });
            }
        }
        sqlx::query(
            "UPDATE graph.entity SET visibility = $2, acl_principals = $3, data_class = $4, \
             data_classes = CASE WHEN $4::text IS NULL THEN '{}'::text[] \
               WHEN $4::text = ANY(data_classes) THEN data_classes \
               ELSE ARRAY[$4::text] END, \
             updated_at = now() WHERE id = ANY($1)",
        )
        .bind(&ids)
        .bind(new.visibility)
        .bind(&new.principals)
        .bind(new.data_class.map(DataClass::as_str))
        .execute(&mut **tx)
        .await?;
        self.emit_many(tx, changed).await
    }
}

fn not_owner(tx: &Tx, what: String) -> GraphError {
    GraphError::NotOwner {
        schema: tx.schema().name().to_owned(),
        what,
    }
}

fn require_schema(tx: &Tx, module: &ModuleGraph, what: String) -> Result<(), GraphError> {
    if module.schema == *tx.schema() {
        Ok(())
    } else {
        Err(not_owner(tx, what))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_core::id::UserId;

    #[test]
    fn a_transaction_without_an_actor_has_no_created_by() {
        assert!(matches!(actor_columns(None), Err(GraphError::NoActor)));
    }

    #[test]
    fn created_by_is_the_accountable_user_and_created_via_the_actor() {
        let user = UserId::from_uuid(Uuid::from_u128(7));
        let actor = Actor::User { user_id: user };
        let (by, via) = actor_columns(Some(&actor)).unwrap();
        assert_eq!(by, user.as_uuid());
        assert_eq!(via["type"], "user");
    }
}
