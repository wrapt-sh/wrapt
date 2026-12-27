//! The SQL of boards, members and versions. Rows are read with their locks held by the caller's
//! transaction; permissions are decided from the rows by the service (`roles`).

use std::str::FromStr;

use serde_json::Value;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_boards_api::{AgentPolicy, BoardRole, BoardVisibility, PREFIX};
use wrapt_core::Version;
use wrapt_core::refs::HumanKey;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::service::{Failure, unavailable};

/// Who is writing, and when.
#[derive(Debug, Clone)]
pub(crate) struct Stamp {
    pub(crate) at: Timestamp,
    pub(crate) by: Uuid,
    pub(crate) via: Value,
}

/// The columns of [`BoardRow`] (table alias `b`).
pub(crate) const COLS: &str = "b.id, b.number, b.version, b.title, b.description, b.owner_id, \
    b.visibility, b.acl_principals, b.data_class, b.org_role, b.agent_policy, b.is_template, \
    b.template_scope, b.template_category, b.template_kind, b.source, b.thumbnail_file_id, b.item_count, \
    b.doc_seq, b.projected_seq, b.folder_id, b.starred_by, b.last_opened, b.created_at, b.created_by, b.updated_at, \
    b.updated_by, b.archived_at, b.deleted_at, b.deleted_by, b.project_id";

/// One `boards.board` row.
#[derive(Debug, Clone)]
pub(crate) struct BoardRow {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) version: Version,
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) owner_id: Uuid,
    pub(crate) visibility: BoardVisibility,
    pub(crate) acl_principals: Vec<Uuid>,
    pub(crate) data_class: Option<String>,
    pub(crate) org_role: BoardRole,
    pub(crate) agent_policy: AgentPolicy,
    pub(crate) is_template: bool,
    pub(crate) template_scope: Option<String>,
    pub(crate) template_category: Option<String>,
    /// `board` or `frame` (company templates).
    pub(crate) template_kind: String,
    pub(crate) source: Option<Value>,
    pub(crate) thumbnail_file_id: Option<Uuid>,
    pub(crate) item_count: i32,
    pub(crate) doc_seq: i64,
    pub(crate) projected_seq: i64,
    pub(crate) folder_id: Option<Uuid>,
    pub(crate) starred_by: Vec<Uuid>,
    pub(crate) last_opened: Value,
    pub(crate) created_at: Timestamp,
    pub(crate) created_by: Uuid,
    pub(crate) updated_at: Timestamp,
    pub(crate) updated_by: Uuid,
    pub(crate) archived_at: Option<Timestamp>,
    pub(crate) deleted_at: Option<Timestamp>,
    pub(crate) deleted_by: Option<Uuid>,
    /// The platform project (ADR-0112); null only before the backfill, read as the first project.
    pub(crate) project_id: Option<Uuid>,
}

impl BoardRow {
    pub(crate) fn key(&self) -> String {
        format!("{PREFIX}-{}", self.number)
    }

    /// The authz visibility.
    pub(crate) fn authz_visibility(&self) -> Visibility {
        match self.visibility {
            BoardVisibility::Org => Visibility::Org,
            BoardVisibility::Restricted => Visibility::Restricted,
        }
    }
}

fn text<T>(row: &PgRow, column: &str, parse: impl Fn(&str) -> Option<T>) -> Result<T, Failure> {
    let value: String = row.try_get(column)?;
    parse(&value).ok_or_else(|| unavailable(format!("a board row has a bad {column}")))
}

pub(crate) fn board_row(row: &PgRow) -> Result<BoardRow, Failure> {
    Ok(BoardRow {
        id: row.try_get("id")?,
        number: row.try_get("number")?,
        version: row.try_get("version")?,
        title: row.try_get("title")?,
        description: row.try_get("description")?,
        owner_id: row.try_get("owner_id")?,
        visibility: text(row, "visibility", BoardVisibility::parse)?,
        acl_principals: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
        org_role: text(row, "org_role", BoardRole::parse)?,
        agent_policy: text(row, "agent_policy", AgentPolicy::parse)?,
        is_template: row.try_get("is_template")?,
        template_scope: row.try_get("template_scope")?,
        template_category: row.try_get("template_category")?,
        template_kind: row.try_get("template_kind")?,
        source: row.try_get("source")?,
        thumbnail_file_id: row.try_get("thumbnail_file_id")?,
        item_count: row.try_get("item_count")?,
        doc_seq: row.try_get("doc_seq")?,
        projected_seq: row.try_get("projected_seq")?,
        folder_id: row.try_get("folder_id")?,
        starred_by: row.try_get("starred_by")?,
        last_opened: row.try_get("last_opened")?,
        created_at: row.try_get("created_at")?,
        created_by: row.try_get("created_by")?,
        updated_at: row.try_get("updated_at")?,
        updated_by: row.try_get("updated_by")?,
        archived_at: row.try_get("archived_at")?,
        deleted_at: row.try_get("deleted_at")?,
        deleted_by: row.try_get("deleted_by")?,
        project_id: row.try_get("project_id")?,
    })
}

/// A board named by key or id.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Which {
    Number(i64),
    Id(Uuid),
}

/// Parses a canonical `B-12` key or a UUID; anything else names no board.
pub(crate) fn parse_key(key: &str) -> Option<Which> {
    if key.len() == 36 {
        return Uuid::parse_str(key).ok().map(Which::Id);
    }
    let parsed = HumanKey::from_str(key).ok()?;
    if parsed.prefix() != PREFIX || parsed.to_string() != key {
        return None;
    }
    i64::try_from(parsed.number()).ok().map(Which::Number)
}

/// Reads a board by key or id, locking the row when `lock`. Trashed boards are returned: the
/// caller decides what a trashed board means for its operation.
pub(crate) async fn find(
    tx: &mut Tx,
    which: Which,
    lock: bool,
) -> Result<Option<BoardRow>, Failure> {
    let (column, value) = match which {
        Which::Number(n) => ("b.number", Bound::Number(n)),
        Which::Id(id) => ("b.id", Bound::Id(id)),
    };
    let sql = format!(
        "SELECT {COLS} FROM boards.board b WHERE {column} = $1{}",
        if lock { " FOR UPDATE OF b" } else { "" }
    );
    let query = sqlx::query(sqlx::AssertSqlSafe(sql));
    let row = match value {
        Bound::Number(n) => query.bind(n),
        Bound::Id(id) => query.bind(id),
    }
    .fetch_optional(&mut **tx)
    .await?;
    row.as_ref().map(board_row).transpose()
}

enum Bound {
    Number(i64),
    Id(Uuid),
}

/// One `boards.board_member` row.
#[derive(Debug, Clone)]
pub(crate) struct MemberRow {
    pub(crate) principal: Uuid,
    pub(crate) role: BoardRole,
    pub(crate) created_at: Timestamp,
    pub(crate) created_by: Uuid,
}

fn member_row(row: &PgRow) -> Result<MemberRow, Failure> {
    Ok(MemberRow {
        principal: row.try_get("principal")?,
        role: text(row, "role", BoardRole::parse)?,
        created_at: row.try_get("created_at")?,
        created_by: row.try_get("created_by")?,
    })
}

/// Every member row of a board, the highest role first, then oldest.
pub(crate) async fn members(tx: &mut Tx, board: Uuid) -> Result<Vec<MemberRow>, Failure> {
    let rows = sqlx::query(
        "SELECT principal, role, created_at, created_by FROM boards.board_member
         WHERE board_id = $1
         ORDER BY CASE role WHEN 'owner' THEN 0 WHEN 'editor' THEN 1 WHEN 'commenter' THEN 2
                  ELSE 3 END, created_at, principal",
    )
    .bind(board)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(member_row).collect()
}

/// The member rows of `boards` that name one of `principals`, as (board, principal, role).
pub(crate) async fn rows_for(
    tx: &mut Tx,
    boards: &[Uuid],
    principals: &[Uuid],
) -> Result<Vec<(Uuid, Uuid, BoardRole)>, Failure> {
    let rows = sqlx::query(
        "SELECT board_id, principal, role FROM boards.board_member
         WHERE board_id = ANY($1) AND principal = ANY($2)",
    )
    .bind(boards)
    .bind(principals)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("board_id")?,
                row.try_get("principal")?,
                text(row, "role", BoardRole::parse)?,
            ))
        })
        .collect()
}

pub(crate) async fn insert_member(
    tx: &mut Tx,
    board: Uuid,
    principal: Uuid,
    role: BoardRole,
    stamp: &Stamp,
) -> Result<bool, Failure> {
    let done = sqlx::query(
        "INSERT INTO boards.board_member (board_id, principal, role, created_at, created_by)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (board_id, principal) DO NOTHING",
    )
    .bind(board)
    .bind(principal)
    .bind(role.as_str())
    .bind(stamp.at)
    .bind(stamp.by)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

pub(crate) async fn set_member_role(
    tx: &mut Tx,
    board: Uuid,
    principal: Uuid,
    role: BoardRole,
) -> Result<(), Failure> {
    sqlx::query("UPDATE boards.board_member SET role = $3 WHERE board_id = $1 AND principal = $2")
        .bind(board)
        .bind(principal)
        .bind(role.as_str())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) async fn delete_member(
    tx: &mut Tx,
    board: Uuid,
    principal: Uuid,
) -> Result<(), Failure> {
    sqlx::query("DELETE FROM boards.board_member WHERE board_id = $1 AND principal = $2")
        .bind(board)
        .bind(principal)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The new board's fields.
pub(crate) struct NewBoard<'a> {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) title: &'a str,
    pub(crate) description: &'a str,
    pub(crate) owner_id: Uuid,
    pub(crate) visibility: BoardVisibility,
    pub(crate) acl_principals: &'a [Uuid],
    pub(crate) data_class: Option<&'a str>,
    pub(crate) org_role: BoardRole,
    pub(crate) agent_policy: AgentPolicy,
    pub(crate) source: Option<&'a Value>,
    pub(crate) item_count: i32,
    /// `(scope, category, kind)` of a company template.
    pub(crate) template: Option<(&'a str, &'a str, &'a str)>,
    /// The board's platform project (ADR-0112).
    pub(crate) project_id: Uuid,
}

pub(crate) async fn insert_board(
    tx: &mut Tx,
    new: &NewBoard<'_>,
    stamp: &Stamp,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO boards.board (id, number, title, description, owner_id, visibility,
            acl_principals, data_class, org_role, agent_policy, source, item_count,
            created_at, created_by, created_via, updated_at, updated_by, updated_via,
            is_template, template_scope, template_category, template_kind, project_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $13, $14, $15,
            $16, $17, $18, $19, $20)",
    )
    .bind(new.id)
    .bind(new.number)
    .bind(new.title)
    .bind(new.description)
    .bind(new.owner_id)
    .bind(new.visibility.as_str())
    .bind(new.acl_principals)
    .bind(new.data_class)
    .bind(new.org_role.as_str())
    .bind(new.agent_policy.as_str())
    .bind(new.source)
    .bind(new.item_count)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .bind(new.template.is_some())
    .bind(new.template.map(|(scope, _, _)| scope))
    .bind(new.template.map(|(_, category, _)| category))
    .bind(new.template.map_or("board", |(_, _, kind)| kind))
    .bind(new.project_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Writes every mutable column of `row` to its locked board, bumps the version and stamps the
/// change; returns the stored row.
pub(crate) async fn save(tx: &mut Tx, row: &BoardRow, stamp: &Stamp) -> Result<BoardRow, Failure> {
    let saved = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE boards.board b SET title = $2, description = $3, visibility = $4,
            acl_principals = $5, data_class = $6, org_role = $7, agent_policy = $8,
            archived_at = $9, deleted_at = $10, deleted_by = $11, version = b.version + 1,
            updated_at = $12, updated_by = $13, updated_via = $14, folder_id = $15
         WHERE b.id = $1 RETURNING {COLS}"
    )))
    .bind(row.id)
    .bind(&row.title)
    .bind(&row.description)
    .bind(row.visibility.as_str())
    .bind(&row.acl_principals)
    .bind(&row.data_class)
    .bind(row.org_role.as_str())
    .bind(row.agent_policy.as_str())
    .bind(row.archived_at)
    .bind(row.deleted_at)
    .bind(row.deleted_by)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .bind(row.folder_id)
    .fetch_one(&mut **tx)
    .await?;
    board_row(&saved)
}

/// Tells the collaboration leaders that access to `board` changed (plan task 9 listens).
pub(crate) async fn notify_access(tx: &mut Tx, board: Uuid) -> Result<(), Failure> {
    sqlx::query("SELECT pg_notify('boards_access', $1)")
        .bind(board.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}
