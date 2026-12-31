//! Keys and registration: `allocate_key`, `register_entity`, `register_child`,
//! `register_external` (plan D6, "Keys").

use serde_json::{Value, json};
use sqlx::query_scalar;
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Opener};
use wrapt_core::refs::{ChildKey, HumanKey, Prefix, Ref};
use wrapt_db::Tx;

use crate::entity::{IN_USE, Lock, acl_json, actor_columns, read_entities, read_entity};
use crate::model::{validate_chip_state, validate_title};
use crate::{Acl, Graph, GraphError, GraphEvent, NewChild, NewEntity, NewExternal, Subject};

/// The next number of a prefix's sequence.
async fn next_number(tx: &mut Tx, prefix: Prefix) -> Result<HumanKey, GraphError> {
    let n: i64 = query_scalar("SELECT wrapt_api_v1.key_next($1)")
        .bind(prefix.as_str())
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| missing_sequence(e, prefix))?;
    human_key(prefix, n)
}

/// `nextval` of a relation that does not exist.
fn missing_sequence(e: sqlx::Error, prefix: Prefix) -> GraphError {
    match &e {
        sqlx::Error::Database(d) if d.code().as_deref() == Some("42P01") => {
            GraphError::MissingSequence(prefix)
        }
        _ => GraphError::from(e),
    }
}

fn human_key(prefix: Prefix, n: i64) -> Result<HumanKey, GraphError> {
    u64::try_from(n)
        .ok()
        .and_then(|n| HumanKey::new(prefix, n).ok())
        .ok_or_else(|| GraphError::Registry(format!("the number of {prefix} is out of range")))
}

/// Adds a record (`entity_add`) and returns its number.
async fn add_entity(tx: &mut Tx, entity: Value) -> Result<Option<i64>, sqlx::Error> {
    query_scalar("SELECT wrapt_api_v1.entity_add($1)")
        .bind(entity)
        .fetch_one(&mut **tx)
        .await
}

/// `acl` and `rest` as one object.
fn with_acl(acl: &Acl, rest: Value) -> Value {
    let mut entity = acl_json(acl);
    if let (Value::Object(entity), Value::Object(rest)) = (&mut entity, rest) {
        entity.extend(rest);
    }
    entity
}

/// The `data_classes` column of a single-class write: the class itself, or empty.
fn single_class_set(data_class: Option<DataClass>) -> Vec<String> {
    data_class
        .map(|c| vec![c.as_str().to_owned()])
        .unwrap_or_default()
}

impl Graph {
    /// Takes the next number of `prefix`. Numbers are never reused: a rolled-back
    /// transaction still consumes its number, and the sequence is never reset.
    ///
    /// # Errors
    /// [`GraphError::UnknownPrefix`], [`GraphError::NotOwner`] unless the transaction's schema
    /// owns the prefix, [`GraphError::MissingSequence`].
    #[tracing::instrument(skip_all, fields(prefix = %prefix))]
    pub async fn allocate_key(&self, tx: &mut Tx, prefix: Prefix) -> Result<HumanKey, GraphError> {
        self.prefix_owner(tx, prefix)?;
        next_number(tx, prefix).await
    }

    /// Allocates a key and inserts the registry row in one call.
    ///
    /// # Errors
    /// As [`allocate_key`](Graph::allocate_key), plus [`GraphError::NoActor`],
    /// [`GraphError::Invalid`] for a bad title, chip state or data class, and a conflict for a
    /// duplicate id.
    #[tracing::instrument(skip_all, fields(entity = %e.id, prefix = %e.prefix))]
    pub async fn register_entity(&self, tx: &mut Tx, e: NewEntity) -> Result<HumanKey, GraphError> {
        let classes = single_class_set(e.acl.data_class);
        self.register_entity_set(tx, e, classes, None).await
    }

    /// As [`register_entity`](Graph::register_entity), and stores `project_id` as the entity's
    /// home project (`graph.entity.project_id`, ADR-0112). `None` is exactly `register_entity`:
    /// a null project is read as the Default project until the contract step.
    ///
    /// # Errors
    /// As [`register_entity`](Graph::register_entity).
    #[tracing::instrument(skip_all, fields(entity = %e.id, prefix = %e.prefix))]
    pub async fn register_entity_in_project(
        &self,
        tx: &mut Tx,
        e: NewEntity,
        project_id: Option<Uuid>,
    ) -> Result<HumanKey, GraphError> {
        let classes = single_class_set(e.acl.data_class);
        self.register_entity_set(tx, e, classes, project_id).await
    }

    /// The body of [`register_entity`](Graph::register_entity) and
    /// [`register_entity_with_classes`](Graph::register_entity_with_classes): `data_classes` is
    /// written as given.
    pub(crate) async fn register_entity_set(
        &self,
        tx: &mut Tx,
        e: NewEntity,
        data_classes: Vec<String>,
        project_id: Option<Uuid>,
    ) -> Result<HumanKey, GraphError> {
        let (spec, module) = self.prefix_owner(tx, e.prefix)?;
        actor_columns(tx.actor())?;
        let title = validate_title(&e.title)?;
        if let Some(c) = &e.chip_state {
            validate_chip_state(c)?;
        }
        let entity = with_acl(
            &e.acl,
            json!({
                "id": e.id,
                "prefix": e.prefix.as_str(),
                "module": module.module,
                "entity_type": spec.entity_type,
                "title": title,
                "chip_state": e.chip_state,
                "data_classes": data_classes,
                "project_id": project_id,
            }),
        );
        let number = add_entity(tx, entity)
            .await
            .map_err(|error| missing_sequence(error, e.prefix))?
            .ok_or_else(|| GraphError::Registry("a keyed entity got no number".into()))?;
        human_key(e.prefix, number)
    }

    /// Registers a child of a keyed entity (`WG-1/part-2`). The parent is locked `FOR SHARE`
    /// before its state is validated, so a concurrent delete or merge of the parent is either
    /// fully before this call (it fails) or fully after it.
    ///
    /// # Errors
    /// [`GraphError::NotFound`] for an unknown parent, [`GraphError::NotOwner`] unless the
    /// transaction's schema owns the parent's prefix, [`GraphError::Invalid`] for a child kind
    /// not registered for it (or a parent that is itself a child or external),
    /// [`GraphError::InvalidState`] unless the parent is active or archived.
    #[tracing::instrument(skip_all, fields(entity = %e.id, parent = %e.parent, kind = %e.kind))]
    pub async fn register_child(
        &self,
        tx: &mut Tx,
        e: NewChild,
    ) -> Result<(HumanKey, ChildKey), GraphError> {
        actor_columns(tx.actor())?;
        let title = validate_title(&e.title)?;
        if let Some(c) = &e.chip_state {
            validate_chip_state(c)?;
        }
        let parent = read_entity(tx, e.parent, Lock::Share)
            .await?
            .ok_or(GraphError::NotFound)?;
        self.require_row_owner(tx, &parent)?;
        let (Some(prefix_text), Some(number)) = (&parent.prefix, parent.number) else {
            return Err(GraphError::Invalid(format!(
                "entity {} is not a keyed entity and cannot have children",
                parent.id
            )));
        };
        let prefix = Prefix::try_new(prefix_text)
            .map_err(|_| GraphError::UnknownPrefix(prefix_text.clone()))?;
        let (spec, module) = self.prefix_owner(tx, prefix)?;
        if !spec.children.iter().any(|c| c.kind == e.kind) {
            return Err(GraphError::Invalid(format!(
                "child kind `{}` is not registered for prefix {prefix}",
                e.kind
            )));
        }
        if !parent.state()?.is_live() {
            return Err(GraphError::InvalidState(format!(
                "parent {} is {}",
                parent.id,
                parent.state()?.as_str()
            )));
        }
        // The function gives the child the project of its parent.
        let entity = with_acl(
            &e.acl,
            json!({
                "id": e.id,
                "parent_id": e.parent,
                "child_kind": e.kind,
                "module": module.module,
                "entity_type": format!("{}_{}", spec.entity_type, e.kind),
                "title": title,
                "chip_state": e.chip_state,
            }),
        );
        let child_number = add_entity(tx, entity).await?;
        let child_key = child_number
            .and_then(|n| u64::try_from(n).ok())
            .and_then(|n| ChildKey::new(&e.kind, n).ok())
            .ok_or_else(|| GraphError::Registry("child number out of range".into()))?;
        Ok((human_key(prefix, number)?, child_key))
    }

    /// Replaces the projects entity `entity_id` is shared with (`graph.entity.shared_project_ids`,
    /// ADR-0112, PJ4S) by `projects` (sorted, deduplicated; the entity's home project is dropped
    /// from it). The row is locked first and the transaction's schema must own it. When the list
    /// changes it emits `graph.entity.acl_changed` in the same transaction, the notice the ACL
    /// setters send, so realtime purges queued frames and search re-indexes. Returns whether the
    /// list changed; an unchanged list writes and emits nothing. Only the owning module calls this
    /// (Meetings, from the share service); the array is never written by anyone else.
    ///
    /// # Errors
    /// [`GraphError::NotFound`] for an unknown id, [`GraphError::NotOwner`] for an entity of
    /// another module, [`GraphError::InvalidState`] for a merged, erased or purged one.
    #[tracing::instrument(skip_all, fields(entity = %entity_id, shared = projects.len()))]
    pub async fn set_shared_projects(
        &self,
        tx: &mut Tx,
        entity_id: Uuid,
        projects: &[Uuid],
    ) -> Result<bool, GraphError> {
        self.lock_own(
            tx,
            &[entity_id],
            Lock::Update,
            &IN_USE,
            " and cannot be shared",
        )
        .await?;
        self.share(tx, entity_id, projects).await
    }

    /// Replaces the openers of the contact `entity_id` (`graph.entity.openers`, ADR-0126 section 9)
    /// by `openers` (sorted, deduplicated): who may see it, in the copy that the graph's and the
    /// search's reads use, because neither may read the Directory's tables. The Directory calls it
    /// in the transaction that changes what a plugin states about the contact, and when it
    /// compares its tables with the copies; nobody else writes the column.
    ///
    /// When the list changes it emits `graph.entity.acl_changed` in the same transaction, as the
    /// ACL setters do. A contact that is told its openers for the first time and opens through
    /// the CRM alone is written without an event: the rule it followed until then says the same.
    /// A merged, erased or purged contact keeps its last list. Returns whether the list changed.
    ///
    /// # Errors
    /// [`GraphError::NotFound`] for an unknown id, [`GraphError::NotOwner`] for an entity of
    /// another module.
    #[tracing::instrument(skip_all, fields(entity = %entity_id, openers = openers.len()))]
    pub async fn set_openers(
        &self,
        tx: &mut Tx,
        entity_id: Uuid,
        openers: &[Opener],
    ) -> Result<bool, GraphError> {
        let row = read_entity(tx, entity_id, Lock::NoKeyUpdate)
            .await?
            .ok_or(GraphError::NotFound)?;
        self.require_row_owner(tx, &row)?;
        let list: Vec<String> = openers.iter().map(ToString::to_string).collect();
        let done: String = query_scalar("SELECT wrapt_api_v1.entity_openers_set($1, $2, $3)")
            .bind(entity_id)
            .bind(&list)
            .bind(self.origin_if_told(tx)?)
            .fetch_one(&mut **tx)
            .await?;
        if done == "changed" {
            self.emit(tx, GraphEvent::EntityAclChanged { entity_id })
                .await?;
        }
        Ok(done != "same")
    }

    /// Holds the contacts `ids` until the transaction ends, before the Directory reads what is
    /// stated about them for [`set_openers`](Graph::set_openers): another transaction that states
    /// something about one of them waits here, then reads what this one committed.
    ///
    /// One statement, in the order of the ids, as every lock on several entities. `FOR NO KEY
    /// UPDATE`: a link to the contact waits, a row that only refers to it does not.
    ///
    /// # Errors
    /// Database errors.
    pub async fn hold_contacts(&self, tx: &mut Tx, ids: &[Uuid]) -> Result<(), GraphError> {
        read_entities(tx, ids, Lock::NoKeyUpdate).await?;
        Ok(())
    }

    /// The stored openers of the live entities among `ids` (`None`: never told). A merged, erased
    /// or purged entity is left out, as [`set_openers`](Graph::set_openers) leaves it alone. The
    /// Directory compares them with its own tables.
    ///
    /// # Errors
    /// Database errors.
    pub async fn openers_of(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, Option<Vec<Opener>>>, GraphError> {
        if ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let rows: Vec<(Uuid, Option<Vec<String>>)> = sqlx::query_as(
            "SELECT id, openers FROM wrapt_api_v1.source_resolve($1, 'none') \
             WHERE state NOT IN ('merged', 'erased', 'purged')",
        )
        .bind(ids)
        .fetch_all(&mut **tx)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, list)| (id, list.map(|l| l.into_iter().map(Opener::from).collect())))
            .collect())
    }

    /// Empties the shared-project list of an entity in any state, including a merged, erased or
    /// purged one that [`set_shared_projects`](Graph::set_shared_projects) refuses: a terminal
    /// entity keeps no audience, and a list left on one would be drift nothing can repair. Emits
    /// no change notice (a terminal entity is not read live). Returns whether it changed.
    ///
    /// # Errors
    /// [`GraphError::NotFound`] for an unknown id, [`GraphError::NotOwner`] for an entity of
    /// another module.
    #[tracing::instrument(skip_all, fields(entity = %entity_id))]
    pub async fn clear_shared_projects(
        &self,
        tx: &mut Tx,
        entity_id: Uuid,
    ) -> Result<bool, GraphError> {
        let row = read_entity(tx, entity_id, Lock::Update)
            .await?
            .ok_or(GraphError::NotFound)?;
        self.require_row_owner(tx, &row)?;
        self.share(tx, entity_id, &[]).await
    }

    async fn share(
        &self,
        tx: &mut Tx,
        entity_id: Uuid,
        projects: &[Uuid],
    ) -> Result<bool, GraphError> {
        let changed: bool = query_scalar("SELECT wrapt_api_v1.entity_share_set($1, $2, $3)")
            .bind(entity_id)
            .bind(projects)
            .bind(self.origin_if_told(tx)?)
            .fetch_one(&mut **tx)
            .await?;
        if changed {
            self.emit(tx, GraphEvent::EntityAclChanged { entity_id })
                .await?;
        }
        Ok(changed)
    }

    /// As [`register_external`](Graph::register_external), and stores `project_id` as the entity's
    /// home project (`graph.entity.project_id`, ADR-0112): an external entity of a per-project
    /// module (an analytics annotation, a revenue customer) belongs to its project. `None` is
    /// exactly `register_external`.
    ///
    /// # Errors
    /// As [`register_external`](Graph::register_external).
    #[tracing::instrument(skip_all, fields(entity = %e.id, namespace = e.external.namespace()))]
    pub async fn register_external_in_project(
        &self,
        tx: &mut Tx,
        e: NewExternal,
        project_id: Option<Uuid>,
    ) -> Result<(), GraphError> {
        let ns = e.external.namespace();
        let spec = self
            .registry()
            .namespace(ns)
            .ok_or_else(|| GraphError::UnknownNamespace(ns.to_owned()))?;
        let module = self
            .registry()
            .module_of(Subject::Namespace(ns))
            .ok_or_else(|| GraphError::UnknownNamespace(ns.to_owned()))?;
        if module.schema != *tx.schema() {
            return Err(GraphError::NotOwner {
                schema: tx.schema().name().to_owned(),
                what: format!("namespace {ns}"),
            });
        }
        actor_columns(tx.actor())?;
        let title = validate_title(&e.title)?;
        if let Some(c) = &e.chip_state {
            validate_chip_state(c)?;
        }
        let entity = with_acl(
            &e.acl,
            json!({
                "id": e.id,
                "external_key": Ref::External(e.external.clone()).to_string(),
                "module": module.module,
                "entity_type": spec.entity_type,
                "title": title,
                "chip_state": e.chip_state,
                "project_id": project_id,
            }),
        );
        add_entity(tx, entity).await?;
        Ok(())
    }

    /// Registers an external entity (`gx:acct_1`) in a namespace the transaction's schema owns.
    ///
    /// # Errors
    /// [`GraphError::UnknownNamespace`], [`GraphError::NotOwner`], [`GraphError::NoActor`],
    /// [`GraphError::Invalid`], and a conflict for a duplicate external key or id.
    #[tracing::instrument(skip_all, fields(entity = %e.id, namespace = e.external.namespace()))]
    pub async fn register_external(&self, tx: &mut Tx, e: NewExternal) -> Result<(), GraphError> {
        self.register_external_in_project(tx, e, None).await
    }
}
