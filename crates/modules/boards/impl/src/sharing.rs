//! Members and sharing (plan BD1b task 4): who may open a board and with which role. Every
//! change writes the row, the board's ACL principals, the graph mirror and
//! `boards.board.shared` in one transaction.

use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_boards_api::{AddBoardMember, BoardMember, BoardMemberPatch, BoardsError};
use wrapt_core::principal::Role;
use wrapt_core::{Ctx, FieldError};
use wrapt_db::Tx;
use wrapt_identity::UserStatus;

use crate::acl::acl_principals;
use crate::repo::{self, BoardRow, MemberRow, Which, parse_key};
use crate::roles::Need;
use crate::service::{Failure, Loaded, Service, is_agent, me, stamp, unavailable, user};

fn to_member(row: &MemberRow) -> BoardMember {
    BoardMember {
        principal: row.principal,
        role: row.role,
        created_at: row.created_at,
        created_by: user(row.created_by),
    }
}

fn invalid(pointer: &str, code: &str, message: &str) -> BoardsError {
    BoardsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn which_of(key: &str) -> Result<Which, BoardsError> {
    parse_key(key).ok_or(BoardsError::NotFound)
}

fn live(row: &BoardRow) -> Result<(), BoardsError> {
    if row.deleted_at.is_some() {
        Err(BoardsError::NotFound)
    } else {
        Ok(())
    }
}

impl Service {
    pub(crate) async fn members_list(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Vec<BoardMember>, Failure> {
        self.enabled(cx)?;
        let which = which_of(key)?;
        let mut tx = self.begin(cx).await?;
        let loaded = self
            .authorize(&mut tx, cx, which, Action::Read, Need::Read, false)
            .await?;
        live(&loaded.row)?;
        let rows = repo::members(&mut tx, loaded.row.id).await?;
        tx.rollback().await?;
        Ok(rows.iter().map(to_member).collect())
    }

    /// Writes the new member set's ACL principals to the locked board and publishes the change.
    async fn commit_members(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &BoardRow,
        reason: &str,
        member: Uuid,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        let members = repo::members(tx, row.id).await?;
        let mut after = row.clone();
        after.acl_principals = acl_principals(row.owner_id, &members);
        let saved = repo::save(tx, &after, &stamp(cx)?).await?;
        self.publish_acl_for(tx, &saved, reason, Some(member), client_key)
            .await
    }

    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn member_add(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddBoardMember,
        client_key: Option<&str>,
    ) -> Result<BoardMember, Failure> {
        self.enabled(cx)?;
        let which = which_of(key)?;
        // The user lookup takes a connection of its own: it is asked before the transaction
        // holds one, and judged after the board is, so the errors come in the order they did.
        let found = self.deps.identity.user(user(input.principal)).await;
        let hint = self.archived_hint(cx, which, Action::Share).await;
        let mut tx = self.begin_write(cx).await?;
        let Loaded { row, .. } = self
            .authorize_known(&mut tx, cx, which, Action::Share, Need::Own, true, hint)
            .await?;
        live(&row)?;
        let target = found
            .map_err(unavailable)?
            .filter(|u| u.status == UserStatus::Active && !u.is_system)
            .ok_or_else(|| invalid("/principal", "unknown_user", "No such user."))?;
        if target.role == Role::Guest {
            return Err(invalid(
                "/principal",
                "guest",
                "Guests cannot be members of a board.",
            )
            .into());
        }
        if input.principal == row.owner_id {
            return Err(BoardsError::Conflict("The owner already has full access.".into()).into());
        }
        if !repo::insert_member(&mut tx, row.id, input.principal, input.role, &stamp(cx)?).await? {
            return Err(
                BoardsError::Conflict("The user is already a member of the board.".into()).into(),
            );
        }
        self.commit_members(
            &mut tx,
            cx,
            &row,
            "member_added",
            input.principal,
            client_key,
        )
        .await?;
        let member = repo::members(&mut tx, row.id)
            .await?
            .into_iter()
            .find(|m| m.principal == input.principal)
            .ok_or_else(|| unavailable("a member row vanished inside its transaction"))?;
        tx.commit().await?;
        Ok(to_member(&member))
    }

    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn member_update(
        &self,
        cx: &Ctx,
        key: &str,
        principal: Uuid,
        patch: BoardMemberPatch,
        client_key: Option<&str>,
    ) -> Result<BoardMember, Failure> {
        self.enabled(cx)?;
        let which = which_of(key)?;
        let hint = self.archived_hint(cx, which, Action::Share).await;
        let mut tx = self.begin_write(cx).await?;
        let Loaded { row, .. } = self
            .authorize_known(&mut tx, cx, which, Action::Share, Need::Own, true, hint)
            .await?;
        live(&row)?;
        let current = repo::members(&mut tx, row.id)
            .await?
            .into_iter()
            .find(|m| m.principal == principal)
            .ok_or(BoardsError::NotFound)?;
        if principal == row.owner_id {
            return Err(BoardsError::Conflict("The owner's role cannot be changed.".into()).into());
        }
        if current.role == patch.role {
            tx.rollback().await?;
            return Ok(to_member(&current));
        }
        repo::set_member_role(&mut tx, row.id, principal, patch.role).await?;
        self.commit_members(&mut tx, cx, &row, "member_changed", principal, client_key)
            .await?;
        let member = repo::members(&mut tx, row.id)
            .await?
            .into_iter()
            .find(|m| m.principal == principal)
            .ok_or_else(|| unavailable("a member row vanished inside its transaction"))?;
        tx.commit().await?;
        Ok(to_member(&member))
    }

    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn member_remove(
        &self,
        cx: &Ctx,
        key: &str,
        principal: Uuid,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        let which = which_of(key)?;
        // A member may leave on their own; anything else is the owner's call.
        let leaving = principal == me(cx) && !is_agent(cx);
        let hint = self.archived_hint(cx, which, Action::Share).await;
        let mut tx = self.begin_write(cx).await?;
        let Loaded { row, .. } = if leaving {
            self.authorize(&mut tx, cx, which, Action::Read, Need::Read, true)
                .await?
        } else {
            self.authorize_known(&mut tx, cx, which, Action::Share, Need::Own, true, hint)
                .await?
        };
        live(&row)?;
        repo::members(&mut tx, row.id)
            .await?
            .into_iter()
            .find(|m| m.principal == principal)
            .ok_or(BoardsError::NotFound)?;
        if principal == row.owner_id {
            return Err(BoardsError::Conflict("The owner cannot be removed.".into()).into());
        }
        repo::delete_member(&mut tx, row.id, principal).await?;
        self.commit_members(&mut tx, cx, &row, "member_removed", principal, client_key)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Removes every member row that names one of `principals` (a privacy erasure of the
    /// person's own records) and publishes the access change of each live board. Returns how
    /// many rows went. A trashed board keeps its place in the graph and only loses the
    /// principal from its ACL column.
    pub(crate) async fn drop_members_of(
        &self,
        cx: &Ctx,
        principals: &[Uuid],
    ) -> Result<u64, Failure> {
        let mut tx = self.begin_write(cx).await?;
        let boards: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT board_id FROM boards.board_member
             WHERE principal = ANY($1) ORDER BY board_id",
        )
        .bind(principals)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let mut dropped = 0_u64;
        for board in boards {
            let mut tx = self.begin_write(cx).await?;
            let Some(row) = repo::find(&mut tx, Which::Id(board), true).await? else {
                continue;
            };
            let removed: Vec<Uuid> = sqlx::query_scalar(
                "DELETE FROM boards.board_member
                 WHERE board_id = $1 AND principal = ANY($2) RETURNING principal",
            )
            .bind(board)
            .bind(principals)
            .fetch_all(&mut *tx)
            .await?;
            let Some(first) = removed.first().copied() else {
                tx.rollback().await?;
                continue;
            };
            dropped += removed.len() as u64;
            if row.deleted_at.is_some() {
                let members = repo::members(&mut tx, board).await?;
                sqlx::query("UPDATE boards.board SET acl_principals = $2 WHERE id = $1")
                    .bind(board)
                    .bind(acl_principals(row.owner_id, &members))
                    .execute(&mut *tx)
                    .await?;
            } else {
                self.commit_members(&mut tx, cx, &row, "member_removed", first, None)
                    .await?;
            }
            tx.commit().await?;
        }
        Ok(dropped)
    }
}
