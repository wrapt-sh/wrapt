//! The SQL of spaces and members. Every statement that reads a space also reads the caller's
//! member row (one statement, one snapshot); a write first locks the space row, which
//! serializes every change to the space and its members (module author guide §2).

use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;
use wrapt_core::Version;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_notes_api::{AgentPolicy, SpaceKind, SpaceRole};

use crate::service::unavailable;
use wrapt_notes_api::NotesError;

/// The columns of [`SpaceRow`] (table alias `s`).
const SPACE_COLS: &str = "s.id, s.name, s.icon, s.kind, s.owner_id, s.rank, s.default_role, \
    s.default_agent_policy, s.version, s.created_at, s.updated_at, s.archived_at, s.project_id";

/// [`SpaceRow::member_count`] for the reads whose row is shown: the list, and a space being changed.
const MEMBER_COUNT: &str = "CASE WHEN s.kind = 'restricted' THEN \
    (SELECT count(*) FROM notes.space_member mc WHERE mc.space_id = s.id) END AS member_count";

/// The same column for the reads that only check access, which every page request makes.
const NO_MEMBER_COUNT: &str = "NULL::int8 AS member_count";

/// A row of `notes.space`.
#[derive(Debug, Clone)]
pub(crate) struct SpaceRow {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) icon: Option<String>,
    pub(crate) kind: SpaceKind,
    pub(crate) owner_id: Option<Uuid>,
    pub(crate) rank: String,
    pub(crate) default_role: SpaceRole,
    pub(crate) default_agent_policy: AgentPolicy,
    pub(crate) version: Version,
    pub(crate) created_at: Timestamp,
    pub(crate) updated_at: Timestamp,
    pub(crate) archived_at: Option<Timestamp>,
    /// The workspace project (ADR-0112); `None` only on a row no backfill has reached.
    pub(crate) project_id: Option<Uuid>,
    /// The people in a restricted space; `None` for the other kinds, and from a read that only
    /// checks access ([`read_space`] without `lock`, [`read_space_shared`]).
    pub(crate) member_count: Option<i64>,
}

/// A space together with the reading caller's own member row.
#[derive(Debug, Clone)]
pub(crate) struct Loaded {
    pub(crate) space: SpaceRow,
    pub(crate) member_row: Option<SpaceRole>,
}

fn parse<T>(text: &str, parse: fn(&str) -> Option<T>, what: &str) -> Result<T, NotesError> {
    parse(text).ok_or_else(|| unavailable(format!("unknown stored {what} `{text}`")))
}

fn loaded_of(row: &PgRow) -> Result<Loaded, NotesError> {
    let get = |e: sqlx::Error| unavailable(e);
    let kind: String = row.try_get("kind").map_err(get)?;
    let default_role: String = row.try_get("default_role").map_err(get)?;
    let policy: String = row.try_get("default_agent_policy").map_err(get)?;
    let member: Option<String> = row.try_get("member_role").map_err(get)?;
    Ok(Loaded {
        space: SpaceRow {
            id: row.try_get("id").map_err(get)?,
            name: row.try_get("name").map_err(get)?,
            icon: row.try_get("icon").map_err(get)?,
            kind: parse(&kind, SpaceKind::parse, "space kind")?,
            owner_id: row.try_get("owner_id").map_err(get)?,
            rank: row.try_get("rank").map_err(get)?,
            default_role: parse(&default_role, SpaceRole::parse, "role")?,
            default_agent_policy: parse(&policy, AgentPolicy::parse, "agent policy")?,
            version: row.try_get("version").map_err(get)?,
            created_at: row.try_get("created_at").map_err(get)?,
            updated_at: row.try_get("updated_at").map_err(get)?,
            archived_at: row.try_get("archived_at").map_err(get)?,
            project_id: row.try_get("project_id").map_err(get)?,
            member_count: row.try_get("member_count").map_err(get)?,
        },
        member_row: member
            .as_deref()
            .map(|m| parse(m, SpaceRole::parse, "role"))
            .transpose()?,
    })
}

/// Reads (or, with `lock`, locks) a live space and the caller's member row in one statement.
/// No row is `None`. Locking is `FOR UPDATE OF s`: it waits for a concurrent writer and then
/// sees the newest member row.
pub(crate) async fn read_space(
    tx: &mut Tx,
    caller: Uuid,
    id: Uuid,
    lock: bool,
) -> Result<Option<Loaded>, NotesError> {
    let (count, locking) = if lock {
        (MEMBER_COUNT, " FOR UPDATE OF s")
    } else {
        (NO_MEMBER_COUNT, "")
    };
    let sql = format!(
        "SELECT {SPACE_COLS}, {count}, m.role AS member_role FROM notes.space s
         LEFT JOIN notes.space_member m ON m.space_id = s.id AND m.user_id = $1
         WHERE s.id = $2 AND s.archived_at IS NULL{locking}"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(caller)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
    row.as_ref().map(loaded_of).transpose()
}

/// [`read_space`] that holds the space row `FOR SHARE`: a role or settings change (which locks the
/// row for update) waits for the transaction, and this waits for one in progress.
pub(crate) async fn read_space_shared(
    tx: &mut Tx,
    caller: Uuid,
    id: Uuid,
) -> Result<Option<Loaded>, NotesError> {
    let sql = format!(
        "SELECT {SPACE_COLS}, {NO_MEMBER_COUNT}, m.role AS member_role FROM notes.space s
         LEFT JOIN notes.space_member m ON m.space_id = s.id AND m.user_id = $1
         WHERE s.id = $2 AND s.archived_at IS NULL FOR SHARE OF s"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(caller)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
    row.as_ref().map(loaded_of).transpose()
}

/// The live spaces the caller could see (private: their own; restricted: where they have a
/// member row; workspace: all), in order. The service drops what a guest cannot see.
/// With `project`, only that project's spaces (a space with no project counts as the first
/// project); the caller's project reach is checked by the service.
pub(crate) async fn list_spaces(
    tx: &mut Tx,
    caller: Uuid,
    project: Option<Uuid>,
) -> Result<Vec<Loaded>, NotesError> {
    let sql = format!(
        "SELECT {SPACE_COLS}, {MEMBER_COUNT}, m.role AS member_role FROM notes.space s
         LEFT JOIN notes.space_member m ON m.space_id = s.id AND m.user_id = $1
         WHERE s.archived_at IS NULL
           AND (s.kind <> 'private' OR s.owner_id = $1)
           AND (s.kind <> 'restricted' OR m.user_id IS NOT NULL)
           AND ($2::uuid IS NULL OR s.project_id = $2)
         ORDER BY s.rank, s.id"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(caller)
        .bind(project)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
    rows.iter().map(loaded_of).collect()
}

/// Who changed a row, when, and through which actor.
#[derive(Debug, Clone)]
pub(crate) struct Stamp {
    pub(crate) at: Timestamp,
    pub(crate) by: Uuid,
    pub(crate) via: serde_json::Value,
}

/// What a new space holds.
pub(crate) struct NewSpace<'a> {
    pub(crate) id: Uuid,
    pub(crate) name: &'a str,
    pub(crate) icon: Option<&'a str>,
    pub(crate) kind: SpaceKind,
    pub(crate) owner_id: Option<Uuid>,
    pub(crate) default_role: SpaceRole,
    pub(crate) default_agent_policy: AgentPolicy,
    /// The workspace project the space belongs to.
    pub(crate) project_id: Uuid,
}

/// Inserts a space at version 1. A private space that already exists for its owner (a
/// concurrent first list, or one in another project: the caller tells them apart with
/// [`private_space_of`]) inserts nothing and returns `false`. The conflict clause names no
/// arbiter, so it holds for the global and the per-project unique indexes alike (ADR-0112, PJ3).
pub(crate) async fn insert_space(
    tx: &mut Tx,
    space: &NewSpace<'_>,
    stamp: &Stamp,
) -> Result<bool, NotesError> {
    let rank = format!("{:016}", stamp.at.as_microsecond());
    let done = sqlx::query(
        "INSERT INTO notes.space
            (id, name, icon, kind, owner_id, rank, default_role, default_agent_policy,
             created_at, created_by, created_via, updated_at, updated_by, updated_via, project_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $9, $10, $11, $12)
         ON CONFLICT DO NOTHING",
    )
    .bind(space.id)
    .bind(space.name)
    .bind(space.icon)
    .bind(space.kind.as_str())
    .bind(space.owner_id)
    .bind(rank)
    .bind(space.default_role.as_str())
    .bind(space.default_agent_policy.as_str())
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .bind(space.project_id)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(done.rows_affected() == 1)
}

/// The id of `owner`'s private space in `project` (a row with no project counts as the first
/// project), if it exists (archived or not).
pub(crate) async fn private_space_of(
    tx: &mut Tx,
    owner: Uuid,
    project: Uuid,
) -> Result<Option<Uuid>, NotesError> {
    sqlx::query_scalar(
        "SELECT id FROM notes.space
         WHERE kind = 'private' AND owner_id = $1 AND project_id = $2",
    )
    .bind(owner)
    .bind(project)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)
}

/// Whether `owner` has a private space at all (in any project).
pub(crate) async fn has_private_space(tx: &mut Tx, owner: Uuid) -> Result<bool, NotesError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM notes.space WHERE kind = 'private' AND owner_id = $1)",
    )
    .bind(owner)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

/// Applies the changed settings to a locked space and bumps its version.
pub(crate) struct SpaceChanges<'a> {
    pub(crate) name: Option<&'a str>,
    /// `Some(None)` clears the icon.
    pub(crate) icon: Option<Option<&'a str>>,
    pub(crate) default_role: Option<SpaceRole>,
    pub(crate) default_agent_policy: Option<AgentPolicy>,
}

pub(crate) async fn update_space(
    tx: &mut Tx,
    id: Uuid,
    changes: &SpaceChanges<'_>,
    stamp: &Stamp,
) -> Result<(), NotesError> {
    sqlx::query(
        "UPDATE notes.space SET
            name = COALESCE($2, name),
            icon = CASE WHEN $3 THEN $4 ELSE icon END,
            default_role = COALESCE($5, default_role),
            default_agent_policy = COALESCE($6, default_agent_policy),
            version = version + 1, updated_at = $7, updated_by = $8, updated_via = $9
         WHERE id = $1",
    )
    .bind(id)
    .bind(changes.name)
    .bind(changes.icon.is_some())
    .bind(changes.icon.flatten())
    .bind(changes.default_role.map(SpaceRole::as_str))
    .bind(changes.default_agent_policy.map(AgentPolicy::as_str))
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// Bumps a locked space's version without changing a setting (a membership change).
pub(crate) async fn touch_space(tx: &mut Tx, id: Uuid, stamp: &Stamp) -> Result<(), NotesError> {
    sqlx::query(
        "UPDATE notes.space SET version = version + 1, updated_at = $2, updated_by = $3,
            updated_via = $4 WHERE id = $1",
    )
    .bind(id)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(())
}

pub(crate) async fn archive_space(tx: &mut Tx, id: Uuid, stamp: &Stamp) -> Result<(), NotesError> {
    sqlx::query(
        "UPDATE notes.space SET archived_at = $2, version = version + 1, updated_at = $2,
            updated_by = $3, updated_via = $4 WHERE id = $1",
    )
    .bind(id)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// A locked space's row after a write, whatever its state.
pub(crate) async fn reload_space(tx: &mut Tx, id: Uuid) -> Result<SpaceRow, NotesError> {
    let sql = format!(
        "SELECT {SPACE_COLS}, {MEMBER_COUNT}, NULL::text AS member_role
         FROM notes.space s WHERE s.id = $1"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(loaded_of(&row)?.space)
}

/// Whether any page (live or trashed) is in the space.
pub(crate) async fn space_has_pages(tx: &mut Tx, id: Uuid) -> Result<bool, NotesError> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM notes.note WHERE space_id = $1)")
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)
}

/// A member row.
#[derive(Debug, Clone)]
pub(crate) struct MemberRow {
    pub(crate) user_id: Uuid,
    pub(crate) role: SpaceRole,
    pub(crate) created_at: Timestamp,
    pub(crate) created_by: Uuid,
}

fn member_of(row: &PgRow) -> Result<MemberRow, NotesError> {
    let get = |e: sqlx::Error| unavailable(e);
    let role: String = row.try_get("role").map_err(get)?;
    Ok(MemberRow {
        user_id: row.try_get("user_id").map_err(get)?,
        role: parse(&role, SpaceRole::parse, "role")?,
        created_at: row.try_get("created_at").map_err(get)?,
        created_by: row.try_get("created_by").map_err(get)?,
    })
}

pub(crate) async fn members(tx: &mut Tx, space: Uuid) -> Result<Vec<MemberRow>, NotesError> {
    let rows = sqlx::query(
        "SELECT user_id, role, created_at, created_by FROM notes.space_member
         WHERE space_id = $1 ORDER BY created_at, user_id",
    )
    .bind(space)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    rows.iter().map(member_of).collect()
}

pub(crate) async fn member(
    tx: &mut Tx,
    space: Uuid,
    user: Uuid,
) -> Result<Option<MemberRow>, NotesError> {
    let row = sqlx::query(
        "SELECT user_id, role, created_at, created_by FROM notes.space_member
         WHERE space_id = $1 AND user_id = $2",
    )
    .bind(space)
    .bind(user)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    row.as_ref().map(member_of).transpose()
}

/// Inserts a member row; `false` when the user is already a member.
pub(crate) async fn insert_member(
    tx: &mut Tx,
    space: Uuid,
    user: Uuid,
    role: SpaceRole,
    stamp: &Stamp,
) -> Result<bool, NotesError> {
    let done = sqlx::query(
        "INSERT INTO notes.space_member (space_id, user_id, role, created_at, created_by)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
    )
    .bind(space)
    .bind(user)
    .bind(role.as_str())
    .bind(stamp.at)
    .bind(stamp.by)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(done.rows_affected() == 1)
}

pub(crate) async fn set_member_role(
    tx: &mut Tx,
    space: Uuid,
    user: Uuid,
    role: SpaceRole,
) -> Result<(), NotesError> {
    sqlx::query("UPDATE notes.space_member SET role = $3 WHERE space_id = $1 AND user_id = $2")
        .bind(space)
        .bind(user)
        .bind(role.as_str())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(())
}

pub(crate) async fn delete_member(tx: &mut Tx, space: Uuid, user: Uuid) -> Result<(), NotesError> {
    sqlx::query("DELETE FROM notes.space_member WHERE space_id = $1 AND user_id = $2")
        .bind(space)
        .bind(user)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(())
}

/// How many member rows hold the `admin` role.
pub(crate) async fn count_admins(tx: &mut Tx, space: Uuid) -> Result<i64, NotesError> {
    sqlx::query_scalar(
        "SELECT count(*) FROM notes.space_member WHERE space_id = $1 AND role = 'admin'",
    )
    .bind(space)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

/// Tells the collaboration leader (D9) that access to `space` changed. The notification is
/// delivered when the transaction commits, and never when it rolls back.
pub(crate) async fn notify_access(tx: &mut Tx, space: Uuid) -> Result<(), NotesError> {
    sqlx::query("SELECT pg_notify('notes_access', $1)")
        .bind(space.to_string())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(())
}
