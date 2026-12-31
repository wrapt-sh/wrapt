//! Multi-class publishers (ADR-0009 "As built (multi-class-entities)", ADR-0008): entities whose
//! reader must hold several data classes, such as a thread. Both calls are additive; single-class
//! publishers keep using `register_entity` and `update_entity`.

use serde_json::Map;
use uuid::Uuid;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_db::Tx;

use crate::entity::{IN_USE, Lock, acl_json};
use crate::{Acl, Graph, GraphError, NewEntity};
use wrapt_core::refs::HumanKey;

/// The class names of `classes` in canonical order: the value of the `data_classes` column.
fn class_names(classes: DataClassSet) -> Vec<String> {
    classes.iter().map(|c| c.as_str().to_owned()).collect()
}

/// `acl.data_class` must be the first class of the set (none for the empty set).
fn check_primary(acl: &Acl, classes: DataClassSet) -> Result<(), GraphError> {
    let first: Option<DataClass> = classes.iter().next();
    if acl.data_class == first {
        Ok(())
    } else {
        Err(GraphError::Invalid(format!(
            "acl.data_class must be the first class of the set ({})",
            first.map_or("none", DataClass::as_str)
        )))
    }
}

impl Graph {
    /// [`register_entity`](Graph::register_entity) for an entity with a class set: `data_class`
    /// is the first class and `data_classes` all of them, in one insert. Like `register_entity`
    /// it emits nothing.
    ///
    /// # Errors
    /// As [`register_entity`](Graph::register_entity), plus [`GraphError::Invalid`] when
    /// `e.acl.data_class` is not the first class of `classes` (none for the empty set).
    #[tracing::instrument(skip_all, fields(entity = %e.id, prefix = %e.prefix))]
    pub async fn register_entity_with_classes(
        &self,
        tx: &mut Tx,
        e: NewEntity,
        classes: DataClassSet,
    ) -> Result<HumanKey, GraphError> {
        check_primary(&e.acl, classes)?;
        self.register_entity_set(tx, e, class_names(classes), None)
            .await
    }

    /// As [`register_entity_with_classes`](Graph::register_entity_with_classes), with the
    /// entity's home project (`graph.entity.project_id`, ADR-0112).
    ///
    /// # Errors
    /// As [`register_entity_with_classes`](Graph::register_entity_with_classes).
    #[tracing::instrument(skip_all, fields(entity = %e.id, prefix = %e.prefix))]
    pub async fn register_entity_with_classes_in_project(
        &self,
        tx: &mut Tx,
        e: NewEntity,
        classes: DataClassSet,
        project_id: Option<Uuid>,
    ) -> Result<HumanKey, GraphError> {
        check_primary(&e.acl, classes)?;
        self.register_entity_set(tx, e, class_names(classes), project_id)
            .await
    }

    /// Sets the whole ACL of an entity and its class set in one statement: visibility,
    /// principals, `data_class` (the first class) and `data_classes` (all of them; the empty set
    /// clears both). The transaction's module must own the entity, and merged, erased and purged
    /// rows are refused, as for [`update_entity`](Graph::update_entity).
    ///
    /// Emits exactly one [`GraphEvent::EntityAclChanged`] when a stored value changed (principals
    /// compare as sets), built after the update so its snapshot carries the full set, and nothing
    /// for a no-op. Returns whether anything changed.
    ///
    /// # Errors
    /// [`GraphError::Invalid`] when `acl.data_class` is not the first class of `classes`;
    /// [`GraphError::NotFound`], [`GraphError::NotOwner`], [`GraphError::InvalidState`].
    #[tracing::instrument(skip_all, fields(entity = %id))]
    pub async fn set_acl(
        &self,
        tx: &mut Tx,
        id: Uuid,
        acl: &Acl,
        classes: DataClassSet,
    ) -> Result<bool, GraphError> {
        check_primary(acl, classes)?;
        self.lock_own(tx, &[id], Lock::Update, &IN_USE, " and cannot be updated")
            .await?;
        let mut columns = acl_json(acl);
        columns["data_classes"] = class_names(classes).into();
        let change = Map::from_iter([("acl".to_owned(), columns)]);
        Ok(!self.set_entities(tx, &[id], change).await?.is_empty())
    }
}
