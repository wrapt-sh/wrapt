//! Shared helpers of the write API (ownership, actor, row locks, events) and `update_entity`
//! (plan D6).

use std::collections::HashSet;

use serde_json::{Map, Value, json};
use sqlx::{FromRow, query, query_as, query_scalar};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::refs::Prefix;
use wrapt_db::{Schema, Tx};
use wrapt_events::EventsError;

use crate::model::{
    EntityMetaPatch, EntityState, acl_columns, validate_chip_state, validate_title,
};
use crate::registry::{ModuleGraph, PrefixSpec};
use crate::{Acl, Graph, GraphError, GraphEvent, Subject};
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

/// An ACL as `entity_add` and `entity_set` take it.
pub(crate) fn acl_json(acl: &Acl) -> Value {
    let columns = acl_columns(acl);
    json!({
        "visibility": columns.visibility,
        "principals": columns.principals,
        "data_class": columns.data_class.map(DataClass::as_str),
    })
}

/// What the write functions need to know about a record they are given by id: whose it is and what
/// state it is in (`wrapt_api_v1.source_resolve`).
#[derive(Debug, Clone, FromRow)]
pub(crate) struct EntityRow {
    pub id: Uuid,
    pub prefix: Option<String>,
    pub number: Option<i64>,
    pub external_key: Option<String>,
    pub module: String,
    pub merged_into: Option<Uuid>,
    state: String,
}

impl EntityRow {
    pub(crate) fn state(&self) -> Result<EntityState, GraphError> {
        EntityState::parse(&self.state).ok_or_else(|| {
            GraphError::Registry(format!("entity {} has state `{}`", self.id, self.state))
        })
    }
}

/// The states of a record that can still change.
pub(crate) const IN_USE: [EntityState; 3] = [
    EntityState::Active,
    EntityState::Archived,
    EntityState::Deleted,
];

/// Which row lock to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lock {
    /// None.
    None,
    /// `FOR SHARE`: the row stays as it is while this transaction links to it or hangs a child
    /// on it.
    Share,
    /// `FOR NO KEY UPDATE`: this transaction changes a column that says nothing about the row's
    /// state or links. A row that refers to this one can be written meanwhile.
    NoKeyUpdate,
    /// `FOR UPDATE`: this transaction changes the row's state or links.
    Update,
}

impl Lock {
    /// As `source_resolve` takes it.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Share => "share",
            Self::NoKeyUpdate => "no_key_update",
            Self::Update => "update",
        }
    }
}

/// Reads records by id, and locks them in the order of their ids. Missing ids are absent.
pub(crate) async fn read_entities(
    tx: &mut Tx,
    ids: &[Uuid],
    lock: Lock,
) -> Result<Vec<EntityRow>, GraphError> {
    Ok(query_as(
        "SELECT id, prefix, number, external_key, module, merged_into, state \
         FROM wrapt_api_v1.source_resolve($1, $2)",
    )
    .bind(ids)
    .bind(lock.as_str())
    .fetch_all(&mut **tx)
    .await?)
}

/// [`read_entities`] for one record; `None` when it does not exist.
pub(crate) async fn read_entity(
    tx: &mut Tx,
    id: Uuid,
    lock: Lock,
) -> Result<Option<EntityRow>, GraphError> {
    Ok(read_entities(tx, &[id], lock).await?.pop())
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

    /// Locks own records for a change, in the order of their ids, and checks that all are there
    /// and in one of `states`. The function that makes the change checks the same; asked first
    /// here, a wrong call leaves the transaction usable.
    pub(crate) async fn lock_own(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
        lock: Lock,
        states: &[EntityState],
        refusal: &str,
    ) -> Result<Vec<EntityRow>, GraphError> {
        let rows = read_entities(tx, ids, lock).await?;
        if rows.len() != ids.iter().collect::<HashSet<_>>().len() {
            return Err(GraphError::NotFound);
        }
        for row in &rows {
            self.require_row_owner(tx, row)?;
            let state = row.state()?;
            if !states.contains(&state) {
                return Err(GraphError::InvalidState(format!(
                    "entity {} is {}{refusal}",
                    row.id,
                    state.as_str()
                )));
            }
        }
        Ok(rows)
    }

    /// Locks own records whose links to or from others are about to change, after the records
    /// that mention one of `targets` (`entity_hold`): the lock order that `sync_mentions` uses.
    ///
    /// Two lock cycles are accepted as residual and surface as PostgreSQL deadlock errors
    /// (SQLSTATE 40P01) rather than being avoided by a different lock order:
    /// - F-19: a source found only in a re-read round, after the entity rows are locked, is locked
    ///   out of order, so a concurrent `sync_mentions` that holds it can deadlock with this call;
    /// - F-20: a winner that mentions the loser is locked together with the entity pair, not as a
    ///   source, so a merge and a concurrent sync of the winner can deadlock.
    pub(crate) async fn hold(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
        targets: &[Uuid],
    ) -> Result<(), GraphError> {
        query("SELECT wrapt_api_v1.entity_hold($1, $2)")
            .bind(ids)
            .bind(targets)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Who makes the change, as the database functions take it. They write the events of the
    /// change themselves, unless this graph's events go to another sink.
    ///
    /// # Errors
    /// [`GraphError::NoActor`] without an actor, [`GraphError::Events`] without a correlation id.
    pub(crate) fn origin(&self, tx: &Tx) -> Result<Value, GraphError> {
        let (user_id, actor) = actor_columns(tx.actor())?;
        if !self.sink.in_database() {
            return Ok(json!({"actor": actor, "user_id": user_id, "silent": true}));
        }
        let correlation_id = tx.correlation_id().ok_or(EventsError::NoActor)?;
        Ok(json!({
            "actor": actor,
            "user_id": user_id,
            "correlation_id": correlation_id.as_uuid(),
        }))
    }

    /// [`origin`](Self::origin) of a change that needs no actor when it writes no event.
    pub(crate) fn origin_if_told(&self, tx: &Tx) -> Result<Value, GraphError> {
        match tx.actor() {
            None if !self.sink.in_database() => Ok(json!({"silent": true})),
            _ => self.origin(tx),
        }
    }

    /// Hands an event to the sink inside the transaction.
    pub(crate) async fn emit(&self, tx: &mut Tx, event: GraphEvent) -> Result<(), GraphError> {
        if self.sink.in_database() {
            return Ok(());
        }
        self.sink.record(tx, event).await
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
        self.lock_own(tx, ids, Lock::Update, &IN_USE, " and cannot change project")
            .await?;
        let changed: i64 = query_scalar("SELECT wrapt_api_v1.entity_project_set($1, $2)")
            .bind(ids)
            .bind(project_id)
            .fetch_one(&mut **tx)
            .await?;
        Ok(changed.unsigned_abs())
    }

    /// Changes own records (`entity_set`) and returns those whose access changed.
    pub(crate) async fn set_entities(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
        change: Map<String, Value>,
    ) -> Result<Vec<Uuid>, GraphError> {
        let origin = if change.contains_key("acl") {
            self.origin(tx)?
        } else {
            self.origin_if_told(tx)?
        };
        let changed: Vec<Uuid> = query_scalar("SELECT wrapt_api_v1.entity_set($1, $2, $3)")
            .bind(ids)
            .bind(Value::Object(change))
            .bind(origin)
            .fetch_one(&mut **tx)
            .await?;
        for id in &changed {
            self.emit(tx, GraphEvent::EntityAclChanged { entity_id: *id })
                .await?;
        }
        Ok(changed)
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
        let mut change = Map::new();
        if let Some(title) = &patch.title {
            change.insert("title".into(), validate_title(title)?.into());
        }
        if let Some(chip) = patch.chip_state {
            if let Some(c) = &chip {
                validate_chip_state(c)?;
            }
            change.insert("chip_state".into(), chip.into());
        }
        if let Some(acl) = &patch.acl {
            change.insert("acl".into(), acl_json(acl));
        }
        self.lock_own(tx, &[id], Lock::Update, &IN_USE, " and cannot be updated")
            .await?;
        self.set_entities(tx, &[id], change).await?;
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
        self.lock_own(tx, ids, Lock::Update, &IN_USE, " and cannot be updated")
            .await?;
        let change = Map::from_iter([("acl".to_owned(), acl_json(acl))]);
        self.set_entities(tx, ids, change).await?;
        Ok(())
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
