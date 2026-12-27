//! Folders of the Boards list (plan BD7b, ADR-0101 section 3): workspace collections without an
//! owner. Any member who can use the module creates, renames and deletes them; guests never do.
//! Deleting a folder files each of its boards under "No folder" in the same transaction, as one
//! change of the board (version, editor, time, `boards.board.moved`).

use sqlx::{Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::{Action, ModuleTerm, Visible, visibility_predicate_in_project};
use wrapt_boards_api::{
    BoardFolder, BoardFolderPatch, BoardMovedV1, BoardsError, CreateBoardFolder, MAX_FOLDER_NAME,
    MAX_FOLDERS, MODULE,
};
use wrapt_core::principal::Role;
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_db::{Tx, fragment};

use crate::events::BOARD_MOVED;
use crate::repo::{self, BoardRow};
use crate::service::{Failure, Service, require_module, stamp};

fn invalid(pointer: &str, code: &str, message: &str) -> BoardsError {
    BoardsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn check_name(name: &str) -> Result<&str, BoardsError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(invalid("/name", "too_short", "The name must not be blank."));
    }
    if trimmed.chars().count() > MAX_FOLDER_NAME {
        return Err(invalid(
            "/name",
            "too_long",
            "The name must be at most 80 characters.",
        ));
    }
    Ok(trimmed)
}

fn taken() -> BoardsError {
    invalid("/name", "duplicate", "A folder with this name exists.")
}

/// Locks a folder row for share, so it cannot be deleted while a board is filed in it. Returns
/// the folder's project (a null reads as the first project), or `None` when there is no such
/// folder or the caller does not reach its project.
pub(crate) async fn lock_shared(tx: &mut Tx, cx: &Ctx, id: Uuid) -> Result<Option<Uuid>, Failure> {
    let found: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT project_id FROM boards.folder WHERE id = $1 FOR SHARE")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
    Ok(found
        .filter(|project| crate::scope::reaches(cx.principal(), *project))
        .map(crate::scope::effective))
}

/// One locked `boards.folder` row.
struct FolderRow {
    name: String,
    version: Version,
}

/// Locks a folder the caller reaches; one of a project they do not reach is not found.
async fn lock_folder(tx: &mut Tx, cx: &Ctx, id: Uuid) -> Result<FolderRow, Failure> {
    let row =
        sqlx::query("SELECT name, version, project_id FROM boards.folder WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(BoardsError::NotFound)?;
    if !crate::scope::reaches(cx.principal(), row.try_get("project_id")?) {
        return Err(BoardsError::NotFound.into());
    }
    Ok(FolderRow {
        name: row.try_get("name")?,
        version: row.try_get("version")?,
    })
}

/// Serializes the writes that depend on the set of names and its size (unique name, the cap).
async fn lock_names(tx: &mut Tx) -> Result<(), Failure> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('boards.folder'))")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn stale(current: Version, expected: Option<Version>) -> Result<(), Failure> {
    match expected.filter(|e| *e != current) {
        Some(_) => Err(BoardsError::VersionConflict { current }.into()),
        None => Ok(()),
    }
}

impl Service {
    /// The module gate of every folder call: the kill switch, members only, and for writes the
    /// token's write scope and the agent's write policy.
    fn folder_gate(&self, cx: &Ctx, write: bool) -> Result<(), BoardsError> {
        self.enabled(cx)?;
        let principal = cx.principal();
        if principal.role == Role::Guest {
            return Err(BoardsError::Forbidden);
        }
        if write {
            require_module(principal, Action::Write).map_err(|e| match e {
                BoardsError::NotFound => BoardsError::Forbidden,
                other => other,
            })?;
            self.agent_grant_write(cx)?;
        } else if !wrapt_authz::module_readable(principal, MODULE) {
            return Err(BoardsError::NotFound);
        }
        Ok(())
    }

    /// The folders (or the one `only`) with the number of live boards the caller can see.
    async fn read_folders(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        only: Option<Uuid>,
        project: Option<(Uuid, bool)>,
    ) -> Result<Vec<BoardFolder>, Failure> {
        let mut q = QueryBuilder::<Postgres>::new(
            "SELECT f.id, f.name, f.version, f.created_at, f.updated_at, f.project_id, (SELECT count(*) \
             FROM boards.board b WHERE b.folder_id = f.id AND b.deleted_at IS NULL \
             AND b.archived_at IS NULL AND NOT b.is_template AND ",
        );
        fragment::push(
            &mut q,
            &visibility_predicate_in_project(
                cx.principal(),
                "b",
                Visible::Content,
                ModuleTerm::Fixed(MODULE),
                crate::scope::PROJECT_TERM,
            )
            .map_err(crate::service::denied)?,
        );
        q.push(") AS board_count FROM boards.folder f WHERE TRUE");
        crate::scope::push_folder_scope(&mut q, cx.principal(), "f");
        crate::scope::push_project_filter(&mut q, "f", project);
        if let Some(id) = only {
            q.push(" AND f.id = ").push_bind(id);
        }
        q.push(" ORDER BY lower(f.name), f.id");
        let rows = q.build().fetch_all(&mut **tx).await?;
        rows.iter()
            .map(|row| {
                Ok(BoardFolder {
                    id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    version: row.try_get("version")?,
                    board_count: row.try_get("board_count")?,
                    created_at: row.try_get::<Timestamp, _>("created_at")?,
                    updated_at: row.try_get::<Timestamp, _>("updated_at")?,
                    project_id: Some(crate::scope::effective(row.try_get("project_id")?)),
                })
            })
            .collect()
    }

    async fn one_folder(&self, tx: &mut Tx, cx: &Ctx, id: Uuid) -> Result<BoardFolder, Failure> {
        self.read_folders(tx, cx, Some(id), None)
            .await?
            .pop()
            .ok_or_else(|| BoardsError::NotFound.into())
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn folder_list(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<BoardFolder>, Failure> {
        self.folder_gate(cx, false)?;
        let only = self.project_filter(cx.principal(), project).await?;
        let mut tx = self.begin(cx).await?;
        let folders = self.read_folders(&mut tx, cx, None, only).await?;
        tx.rollback().await?;
        Ok(folders)
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn folder_create(
        &self,
        cx: &Ctx,
        input: CreateBoardFolder,
    ) -> Result<BoardFolder, Failure> {
        self.folder_gate(cx, true)?;
        // The project (ADR-0112): reachable, Boards on there, live.
        let project = self
            .project_for(cx.principal(), input.project.as_deref(), true)
            .await?;
        let name = check_name(&input.name)?;
        let mut tx = self.begin_write(cx).await?;
        lock_names(&mut tx).await?;
        let (same, count): (bool, i64) = sqlx::query_as(
            "SELECT bool_or(lower(name) = lower($1)) IS TRUE, count(*) FROM boards.folder",
        )
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
        if same {
            return Err(taken().into());
        }
        if usize::try_from(count).unwrap_or(usize::MAX) >= MAX_FOLDERS {
            return Err(BoardsError::Conflict(
                "A workspace holds at most 200 folders; delete one first.".into(),
            )
            .into());
        }
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO boards.folder (id, name, created_at, updated_at, project_id)
             VALUES ($1, $2, $3, $3, $4)",
        )
        .bind(id)
        .bind(name)
        .bind(cx.now())
        .bind(project.project.id.as_uuid())
        .execute(&mut *tx)
        .await?;
        let folder = self.one_folder(&mut tx, cx, id).await?;
        tx.commit().await?;
        Ok(folder)
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn folder_rename(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: BoardFolderPatch,
        expected: Option<Version>,
    ) -> Result<BoardFolder, Failure> {
        self.folder_gate(cx, true)?;
        let name = check_name(&patch.name)?;
        let mut tx = self.begin_write(cx).await?;
        lock_names(&mut tx).await?;
        let row = lock_folder(&mut tx, cx, id).await?;
        stale(row.version, expected)?;
        let clash: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM boards.folder WHERE lower(name) = lower($1) AND id <> $2)",
        )
        .bind(name)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if clash {
            return Err(taken().into());
        }
        if row.name != name {
            sqlx::query(
                "UPDATE boards.folder SET name = $2, version = version + 1, updated_at = $3
                 WHERE id = $1",
            )
            .bind(id)
            .bind(name)
            .bind(cx.now())
            .execute(&mut *tx)
            .await?;
        }
        let folder = self.one_folder(&mut tx, cx, id).await?;
        tx.commit().await?;
        Ok(folder)
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn folder_delete(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<Version>,
    ) -> Result<(), Failure> {
        self.folder_gate(cx, true)?;
        let mut tx = self.begin_write(cx).await?;
        let row = lock_folder(&mut tx, cx, id).await?;
        stale(row.version, expected)?;
        // Every board in the folder, trashed and archived ones too, in id order.
        let boards = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {} FROM boards.board b WHERE b.folder_id = $1 ORDER BY b.id FOR UPDATE OF b",
            repo::COLS
        )))
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        let stamp = stamp(cx)?;
        for board in &boards {
            let before: BoardRow = repo::board_row(board)?;
            let mut after = before.clone();
            after.folder_id = None;
            let saved = repo::save(&mut tx, &after, &stamp).await?;
            let payload = BoardMovedV1 {
                from_folder: Some(id),
                to_folder: None,
            };
            self.emit(&mut tx, BOARD_MOVED, &saved, &payload, None)
                .await?;
        }
        sqlx::query("DELETE FROM boards.folder WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
