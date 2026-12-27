//! Members and roles (plan D9; THR-FR-60).

use serde_json::json;
use std::collections::BTreeMap;
use wrapt_authz::{Visible, can_see};
use wrapt_core::{Ctx, id::UserId, principal::PrincipalKind};
use wrapt_db::Tx;
use wrapt_identity::UserStatus;
use wrapt_threads_api::{AddMember, FieldChange, MemberRole, MemberView, ThreadsError};

use super::{Failure, Service, conflict, invalid, unavailable};
use crate::acl::can_read;
use crate::view;

impl Service {
    pub(crate) async fn add_member_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: AddMember,
    ) -> Result<Vec<MemberView>, Failure> {
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, None)?;
        if !caps.manages() {
            return Err(ThreadsError::Forbidden.into());
        }
        if !matches!(input.role, MemberRole::Collaborator | MemberRole::Viewer) {
            return Err(invalid("/role", "Choose collaborator or viewer.").into());
        }
        let target = input.user_id.as_uuid();
        if target == row.owner_id {
            return Err(invalid("/user_id", "The owner is already a member.").into());
        }
        self.deps
            .identity
            .user(input.user_id)
            .await
            .map_err(unavailable)?
            .filter(|u| u.status == UserStatus::Active && !u.is_system)
            .ok_or_else(|| invalid("/user_id", "That person cannot be added."))?;
        let (before, _) = self.member_ids(tx, row.id).await?;
        // The person must be able to read the thread once they are a member.
        sqlx::query(
            "INSERT INTO threads.thread_member (thread_id, user_id, role, added_by, added_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (thread_id, user_id) DO UPDATE SET role = EXCLUDED.role",
        )
        .bind(row.id)
        .bind(target)
        .bind(input.role.as_str())
        .bind(cx.principal().user_id.as_uuid())
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        let changed = self.recompute_acl(tx, &mut row).await?;
        let principal = self
            .deps
            .identity
            .principal_for(input.user_id, PrincipalKind::Session)
            .await
            .map_err(unavailable)?
            .ok_or_else(|| invalid("/user_id", "That person cannot be added."))?;
        let readable = can_see(&principal, &row.acl()?.resource(row.id), Visible::Content)
            && can_read(&principal, &row);
        if !readable {
            return Err(invalid("/user_id", "That person could not read the thread.").into());
        }
        self.after_member_change(tx, cx, &mut row, &before, changed)
            .await?;
        Ok(view::members(tx, row.id).await?)
    }

    pub(crate) async fn remove_member_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        user: UserId,
    ) -> Result<(), Failure> {
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, None)?;
        if !caps.manages() {
            return Err(ThreadsError::Forbidden.into());
        }
        if user.as_uuid() == row.owner_id {
            return Err(
                conflict("The owner cannot be removed; hand the thread over first.").into(),
            );
        }
        let (before, _) = self.member_ids(tx, row.id).await?;
        let removed =
            sqlx::query("DELETE FROM threads.thread_member WHERE thread_id = $1 AND user_id = $2")
                .bind(row.id)
                .bind(user.as_uuid())
                .execute(&mut **tx)
                .await?
                .rows_affected();
        if removed == 0 {
            return Err(ThreadsError::NotFound.into());
        }
        let changed = self.recompute_acl(tx, &mut row).await?;
        self.after_member_change(tx, cx, &mut row, &before, changed)
            .await
    }

    /// Saves the ACL columns, mirrors them into the graph and announces the change, so a
    /// subscriber re-authorizes at once.
    async fn after_member_change(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut crate::repo::ThreadRow,
        before: &[uuid::Uuid],
        acl_changed: bool,
    ) -> Result<(), Failure> {
        crate::repo::save(tx, cx, row).await?;
        if acl_changed {
            self.graph_update(tx, row).await?;
        }
        let (after, _) = self.member_ids(tx, row.id).await?;
        let mut changes = BTreeMap::new();
        changes.insert(
            "members".to_owned(),
            FieldChange {
                from: json!(before.len()),
                to: json!(after.len()),
            },
        );
        self.emit_updated(tx, row, changes).await
    }
}
