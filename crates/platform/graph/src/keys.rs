//! Keys and registration: `allocate_key`, `register_entity`, `register_child`,
//! `register_external` (plan D6, "Keys").

use sqlx::{AssertSqlSafe, query_scalar};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Opener};
use wrapt_core::refs::{ChildKey, HumanKey, Prefix, Ref, keyseq};
use wrapt_db::Tx;

use crate::entity::{Lock, actor_columns, lock_entity};
use crate::model::EntityState;
use crate::model::{acl_columns, validate_chip_state, validate_title};
use crate::{Graph, GraphError, GraphEvent, NewChild, NewEntity, NewExternal, Subject};

/// The next number of a prefix's sequence.
async fn next_number(tx: &mut Tx, prefix: Prefix) -> Result<HumanKey, GraphError> {
    // The name is `graph.key_seq_` plus a `Prefix` (1 to 4 ASCII capitals, lower-cased): a
    // validated identifier, which `nextval` takes as a literal (D1, D5).
    let sql = format!("SELECT nextval('{}')", keyseq::sequence_name(prefix));
    let n = query_scalar::<_, i64>(AssertSqlSafe(sql))
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| match &e {
            // `nextval` of a relation that does not exist
            sqlx::Error::Database(d) if d.code().as_deref() == Some("42P01") => {
                GraphError::MissingSequence(prefix)
            }
            _ => GraphError::from(e),
        })?;
    u64::try_from(n)
        .ok()
        .and_then(|n| HumanKey::new(prefix, n).ok())
        .ok_or_else(|| {
            GraphError::Registry(format!("the key sequence of {prefix} is out of range"))
        })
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
        let acl = acl_columns(&e.acl);
        let key = next_number(tx, e.prefix).await?;
        let prefix = e.prefix.as_str();
        let number = i64::try_from(key.number())
            .map_err(|_| GraphError::Registry("key number out of range".into()))?;
        sqlx::query!(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, chip_state, \
             visibility, acl_principals, data_class, data_classes, project_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
            e.id,
            prefix,
            number,
            module.module,
            spec.entity_type,
            title,
            e.chip_state,
            acl.visibility,
            &acl.principals,
            acl.data_class.map(DataClass::as_str),
            &data_classes,
            project_id,
        )
        .execute(&mut **tx)
        .await?;
        Ok(key)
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
        let acl = acl_columns(&e.acl);
        let data_classes = single_class_set(e.acl.data_class);
        let parent = lock_entity(tx, e.parent, Lock::Share)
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
        if !parent.state.is_live() {
            return Err(GraphError::InvalidState(format!(
                "parent {} is {}",
                parent.id,
                parent.state.as_str()
            )));
        }
        debug_assert!(parent.state == EntityState::Active || parent.state == EntityState::Archived);
        let child_number = query_scalar!(
            "INSERT INTO graph.child_counter (parent_id, child_kind, next) VALUES ($1, $2, 1) \
             ON CONFLICT (parent_id, child_kind) DO UPDATE SET next = graph.child_counter.next + 1 \
             RETURNING next",
            e.parent,
            e.kind,
        )
        .fetch_one(&mut **tx)
        .await?;
        let entity_type = format!("{}_{}", spec.entity_type, e.kind);
        // The parent row is locked FOR SHARE: its project cannot change under this insert.
        let project_id = query_scalar!(
            "SELECT project_id FROM graph.entity WHERE id = $1",
            e.parent
        )
        .fetch_one(&mut **tx)
        .await?;
        sqlx::query!(
            "INSERT INTO graph.entity (id, prefix, parent_id, child_kind, child_number, module, \
             entity_type, title, chip_state, visibility, acl_principals, data_class, data_classes, \
             project_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
            e.id,
            prefix_text,
            e.parent,
            e.kind,
            child_number,
            module.module,
            entity_type,
            title,
            e.chip_state,
            acl.visibility,
            &acl.principals,
            acl.data_class.map(DataClass::as_str),
            &data_classes,
            project_id,
        )
        .execute(&mut **tx)
        .await?;
        let parent_key = u64::try_from(number)
            .ok()
            .and_then(|n| HumanKey::new(prefix, n).ok())
            .ok_or_else(|| GraphError::Registry(format!("entity {} has a bad key", parent.id)))?;
        let child_key = u64::try_from(child_number)
            .ok()
            .and_then(|n| ChildKey::new(&e.kind, n).ok())
            .ok_or_else(|| GraphError::Registry("child number out of range".into()))?;
        Ok((parent_key, child_key))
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
        let row = lock_entity(tx, entity_id, Lock::Update)
            .await?
            .ok_or(GraphError::NotFound)?;
        self.require_row_owner(tx, &row)?;
        if matches!(
            row.state,
            EntityState::Merged | EntityState::Erased | EntityState::Purged
        ) {
            return Err(GraphError::InvalidState(format!(
                "entity {entity_id} is {} and cannot be shared",
                row.state.as_str()
            )));
        }
        let home = query_scalar!(
            "SELECT project_id FROM graph.entity WHERE id = $1",
            entity_id
        )
        .fetch_one(&mut **tx)
        .await?;
        let mut shared: Vec<Uuid> = projects
            .iter()
            .copied()
            .filter(|p| Some(*p) != home)
            .collect();
        shared.sort_unstable();
        shared.dedup();
        let changed = query_scalar!(
            "UPDATE graph.entity SET shared_project_ids = $2, updated_at = now() \
             WHERE id = $1 AND shared_project_ids IS DISTINCT FROM $2 RETURNING true",
            entity_id,
            &shared,
        )
        .fetch_optional(&mut **tx)
        .await?
        .is_some();
        if changed {
            self.emit(tx, GraphEvent::EntityAclChanged { entity_id })
                .await?;
        }
        Ok(changed)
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
        let row = lock_entity(tx, entity_id, Lock::NoKeyUpdate)
            .await?
            .ok_or(GraphError::NotFound)?;
        self.require_row_owner(tx, &row)?;
        if matches!(
            row.state,
            EntityState::Merged | EntityState::Erased | EntityState::Purged
        ) {
            return Ok(false);
        }
        let mut list: Vec<String> = openers.iter().map(ToString::to_string).collect();
        list.sort_unstable();
        list.dedup();
        let before: Option<Vec<String>> =
            query_scalar("SELECT openers FROM graph.entity WHERE id = $1")
                .bind(entity_id)
                .fetch_one(&mut **tx)
                .await?;
        if before.as_ref() == Some(&list) {
            return Ok(false);
        }
        sqlx::query("UPDATE graph.entity SET openers = $2, updated_at = now() WHERE id = $1")
            .bind(entity_id)
            .bind(&list)
            .execute(&mut **tx)
            .await?;
        let same_rule = before.is_none() && openers.iter().all(|o| o.plugin == "crm");
        if !same_rule {
            self.emit(tx, GraphEvent::EntityAclChanged { entity_id })
                .await?;
        }
        Ok(true)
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
        sqlx::query("SELECT id FROM graph.entity WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE")
            .bind(ids)
            .execute(&mut **tx)
            .await?;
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
            "SELECT id, openers FROM graph.entity \
             WHERE id = ANY($1) AND state NOT IN ('merged', 'erased', 'purged')",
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
        let row = lock_entity(tx, entity_id, Lock::Update)
            .await?
            .ok_or(GraphError::NotFound)?;
        self.require_row_owner(tx, &row)?;
        let terminal = matches!(
            row.state,
            EntityState::Merged | EntityState::Erased | EntityState::Purged
        );
        if !terminal {
            return self.set_shared_projects(tx, entity_id, &[]).await;
        }
        Ok(sqlx::query_scalar::<_, bool>(
            "UPDATE graph.entity SET shared_project_ids = '{}', updated_at = now() \
             WHERE id = $1 AND shared_project_ids <> '{}' RETURNING true",
        )
        .bind(entity_id)
        .fetch_optional(&mut **tx)
        .await?
        .is_some())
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
        let Some(project_id) = project_id else {
            return self.register_external(tx, e).await;
        };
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
        let acl = acl_columns(&e.acl);
        let data_classes = single_class_set(e.acl.data_class);
        let external_key = Ref::External(e.external.clone()).to_string();
        sqlx::query(
            "INSERT INTO graph.entity (id, external_key, module, entity_type, title, chip_state, \
             visibility, acl_principals, data_class, data_classes, project_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(e.id)
        .bind(external_key)
        .bind(module.module)
        .bind(spec.entity_type)
        .bind(title)
        .bind(e.chip_state)
        .bind(acl.visibility)
        .bind(&acl.principals)
        .bind(acl.data_class.map(DataClass::as_str))
        .bind(&data_classes)
        .bind(project_id)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Registers an external entity (`gx:acct_1`) in a namespace the transaction's schema owns.
    ///
    /// # Errors
    /// [`GraphError::UnknownNamespace`], [`GraphError::NotOwner`], [`GraphError::NoActor`],
    /// [`GraphError::Invalid`], and a conflict for a duplicate external key or id.
    #[tracing::instrument(skip_all, fields(entity = %e.id, namespace = e.external.namespace()))]
    pub async fn register_external(&self, tx: &mut Tx, e: NewExternal) -> Result<(), GraphError> {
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
        let acl = acl_columns(&e.acl);
        let data_classes = single_class_set(e.acl.data_class);
        let external_key = Ref::External(e.external.clone()).to_string();
        sqlx::query!(
            "INSERT INTO graph.entity (id, external_key, module, entity_type, title, chip_state, \
             visibility, acl_principals, data_class, data_classes) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            e.id,
            external_key,
            module.module,
            spec.entity_type,
            title,
            e.chip_state,
            acl.visibility,
            &acl.principals,
            acl.data_class.map(DataClass::as_str),
            &data_classes,
        )
        .execute(&mut **tx)
        .await?;
        Ok(())
    }
}
