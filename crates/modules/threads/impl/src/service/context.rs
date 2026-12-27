//! Context refs: entities attached to a thread (plan D9, THR-FR-05).

use serde_json::json;
use std::collections::BTreeMap;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::{Ctx, refs::Ref};
use wrapt_db::Tx;
use wrapt_graph::{Access, LinkKey, LinkSource, NewLink, ResolveState};
use wrapt_threads_api::{AddContext, ContextRefView, FieldChange, ThreadsError};

use super::{Failure, Service, diff, invalid};
use crate::view;

impl Service {
    pub(crate) async fn add_context_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: AddContext,
        by_tool: bool,
    ) -> Result<ContextRefView, Failure> {
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        self.writable_by(cx, &row, None, by_tool)?;
        if !caps.drives() {
            return Err(ThreadsError::Forbidden.into());
        }
        let note = input.note.unwrap_or_default();
        if note.chars().count() > 1000 {
            return Err(invalid("/note", "The note must be at most 1,000 characters.").into());
        }
        let bad = || invalid("/ref", "That entity is not available.");
        let reference: Ref = input.reference.parse().map_err(|_| bad())?;
        let resolved = self
            .deps
            .graph
            .resolve_one(tx, cx.principal(), &reference)
            .await?;
        let (Some(entity_id), true) = (
            resolved.id,
            matches!(
                resolved.state,
                ResolveState::Active | ResolveState::Archived
            ),
        ) else {
            return Err(bad().into());
        };
        let canonical = resolved
            .canonical_ref
            .as_ref()
            .map_or_else(|| input.reference.clone(), ToString::to_string);

        // Only the owner's reach counts for the agent: the ref must be readable by the owner too,
        // and what it restricts narrows the thread for good.
        let acls = self
            .deps
            .graph
            .entity_acl(tx, cx.principal(), &[entity_id])
            .await?;
        let entity = acls.get(&entity_id).ok_or_else(bad)?;
        let owner = crate::view::owner_principal(&self.deps, row.owner_id)
            .await?
            .ok_or_else(bad)?;
        if !self
            .deps
            .graph
            .entity_acl(tx, &owner, &[entity_id])
            .await?
            .contains_key(&entity_id)
        {
            return Err(bad().into());
        }
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM threads.context_ref WHERE thread_id = $1 AND entity_id = $2 AND removed_at IS NULL",
        )
        .bind(row.id)
        .bind(entity_id)
        .fetch_optional(&mut **tx)
        .await?;
        let id = if let Some(id) = existing {
            id
        } else {
            // A restricted ref's class joins the thread's classes (plan D5).
            let new_classes: Vec<_> = entity.classes.iter().collect();
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO threads.context_ref (id, thread_id, ref, entity_id, note, added_by, added_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(id)
            .bind(row.id)
            .bind(&canonical)
            .bind(entity_id)
            .bind(&note)
            .bind(cx.principal().user_id.as_uuid())
            .bind(cx.now())
            .execute(&mut **tx)
            .await?;
            self.deps
                .graph
                .link(
                    tx,
                    Access::Viewer(cx.principal()),
                    NewLink {
                        from: row.id,
                        to: entity_id,
                        kind: "attached".to_owned(),
                        source: LinkSource::User,
                        anchor: None,
                    },
                )
                .await?;
            let before = (row.classes.clone(), row.source_principals.clone());
            let class_changed = row.raise_classes(&new_classes)?;
            let acl_changed = if entity.acl.visibility == Visibility::Restricted {
                self.use_source(tx, &mut row, &entity.acl.principals)
                    .await?
            } else {
                self.recompute_acl(tx, &mut row).await?
            };
            if class_changed || acl_changed || before.1 != row.source_principals {
                crate::repo::save(tx, cx, &mut row).await?;
                self.graph_update(tx, &row).await?;
                let mut changes = BTreeMap::new();
                changes.insert(
                    "context".to_owned(),
                    FieldChange {
                        from: json!(null),
                        to: json!(canonical),
                    },
                );
                diff(&mut changes, "classes", &before.0, &row.classes)?;
                self.emit_updated(tx, &row, changes).await?;
            }
            id
        };
        let all = view::context(tx, &self.deps, cx.principal(), row.id).await?;
        all.into_iter()
            .find(|c| c.id == id)
            .ok_or_else(|| super::unavailable("context").into())
    }

    pub(crate) async fn remove_context_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        id: Uuid,
    ) -> Result<(), Failure> {
        let (row, caps) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, None)?;
        if !caps.drives() {
            return Err(ThreadsError::Forbidden.into());
        }
        let entity: Option<Uuid> = sqlx::query_scalar(
            "UPDATE threads.context_ref SET removed_at = $3
             WHERE id = $1 AND thread_id = $2 AND removed_at IS NULL RETURNING entity_id",
        )
        .bind(id)
        .bind(row.id)
        .bind(cx.now())
        .fetch_optional(&mut **tx)
        .await?;
        let entity = entity.ok_or(ThreadsError::NotFound)?;
        // Detach the graph link. A restriction the ref caused is not lifted (plan D9).
        self.deps
            .graph
            .unlink(
                tx,
                Access::System,
                LinkKey {
                    from: row.id,
                    to: entity,
                    kind: "attached".to_owned(),
                    source: LinkSource::User,
                    anchor: None,
                },
            )
            .await?;
        Ok(())
    }
}
