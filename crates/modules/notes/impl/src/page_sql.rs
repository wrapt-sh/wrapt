//! The SQL of pages (plan D4, D16). Every read of page content selects the row together with the
//! Content visibility predicate in one statement (module author guide section 2); every write path
//! locks the row with the predicate first. The tree lock (`notes.tree:<space>`) is taken by the
//! service before any hierarchy check.

use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::{Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::{
    ModuleTerm, ProjectScope, ProjectTerm, Visible, visibility_predicate_in_project,
};
use wrapt_core::Version;
use wrapt_core::principal::Principal;
use wrapt_core::refs::HumanKey;
use wrapt_core::time::Timestamp;
use wrapt_db::{Tx, fragment};
use wrapt_notes_api::{AgentPolicy, MODULE, NotesError, PREFIX, SpaceKind, SpaceRole};

use crate::content::Stored;
use crate::service::{Failure, unavailable};

/// The columns of [`NoteRow`] (table alias `n`).
pub(crate) const NOTE_COLS: &str = "n.id, n.number, n.version, n.visibility, n.acl_principals, \
    n.data_class, n.space_id, n.parent_id, n.rank, n.title, n.icon, n.owner_id, n.agent_policy, \
    n.trash_batch, n.created_at, n.created_by, n.created_via, n.updated_at, n.updated_by, \
    n.updated_via, n.archived_at, n.deleted_at, n.project_id";

/// The ancestors of the page `n`, nearest first, as JSON (live pages only), up to the `readable`
/// term, which the caller's Content predicate over the alias `a` completes (see [`push_ancestors`]).
///
/// The chain is complete: the walk has no depth cap, because the agent policy of a page is the
/// nearest ancestor's non-null policy and a truncated chain would let a deep page escape it.
/// Postgres's `CYCLE` clause stops a (corrupt) cycle instead of looping.
const ANCESTORS_HEAD: &str = "COALESCE((WITH RECURSIVE anc AS (
        SELECT a.id, a.parent_id, a.number, a.title, a.agent_policy, 1 AS depth
          FROM notes.note a WHERE a.id = n.parent_id AND a.deleted_at IS NULL
        UNION ALL
        SELECT a.id, a.parent_id, a.number, a.title, a.agent_policy, anc.depth + 1
          FROM notes.note a JOIN anc ON a.id = anc.parent_id
         WHERE a.deleted_at IS NULL)
      CYCLE id SET is_cycle USING path
      SELECT jsonb_agg(jsonb_build_object('number', a.number, 'title', a.title,
                                          'agent_policy', a.agent_policy,
                                          'readable', ";

/// Closes [`ANCESTORS_HEAD`] after the predicate.
const ANCESTORS_TAIL: &str = ") ORDER BY anc.depth)
        FROM anc JOIN notes.note a ON a.id = anc.id WHERE NOT anc.is_cycle), '[]'::jsonb)";

/// Pushes the ancestors expression: every live ancestor with its own `readable` flag, the caller's
/// Content predicate evaluated per ancestor. The DTO shows only readable ancestors (an agent granted
/// one child page must not learn the keys or titles of the pages above it); the policy resolution
/// uses all of them.
fn push_ancestors(q: &mut QueryBuilder<Postgres>, principal: &Principal) -> Result<(), NotesError> {
    q.push(ANCESTORS_HEAD);
    visible(q, principal, "a")?;
    q.push(ANCESTORS_TAIL);
    Ok(())
}

/// A row of `notes.note`.
#[derive(Debug, Clone)]
pub(crate) struct NoteRow {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) version: Version,
    pub(crate) visibility: String,
    pub(crate) acl_principals: Vec<Uuid>,
    pub(crate) data_class: Option<String>,
    pub(crate) space_id: Uuid,
    pub(crate) parent_id: Option<Uuid>,
    pub(crate) rank: String,
    pub(crate) title: String,
    pub(crate) icon: Option<String>,
    pub(crate) owner_id: Uuid,
    pub(crate) agent_policy: Option<String>,
    pub(crate) trash_batch: Option<Uuid>,
    pub(crate) created_at: Timestamp,
    pub(crate) created_by: Uuid,
    pub(crate) created_via: Value,
    pub(crate) updated_at: Timestamp,
    pub(crate) updated_by: Uuid,
    pub(crate) updated_via: Value,
    pub(crate) archived_at: Option<Timestamp>,
    pub(crate) deleted_at: Option<Timestamp>,
    /// The workspace project (ADR-0112), the space's; `None` only on a row no backfill has
    /// reached.
    pub(crate) project_id: Option<Uuid>,
}

impl NoteRow {
    /// The key, `N-12`.
    pub(crate) fn key(&self) -> String {
        format!("{PREFIX}-{}", self.number)
    }
}

pub(crate) fn note_of(row: &PgRow) -> Result<NoteRow, sqlx::Error> {
    Ok(NoteRow {
        id: row.try_get("id")?,
        number: row.try_get("number")?,
        version: row.try_get("version")?,
        visibility: row.try_get("visibility")?,
        acl_principals: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
        space_id: row.try_get("space_id")?,
        parent_id: row.try_get("parent_id")?,
        rank: row.try_get("rank")?,
        title: row.try_get("title")?,
        icon: row.try_get("icon")?,
        owner_id: row.try_get("owner_id")?,
        agent_policy: row.try_get("agent_policy")?,
        trash_batch: row.try_get("trash_batch")?,
        created_at: row.try_get("created_at")?,
        created_by: row.try_get("created_by")?,
        created_via: row.try_get("created_via")?,
        updated_at: row.try_get("updated_at")?,
        updated_by: row.try_get("updated_by")?,
        updated_via: row.try_get("updated_via")?,
        archived_at: row.try_get("archived_at")?,
        deleted_at: row.try_get("deleted_at")?,
        project_id: row.try_get("project_id")?,
    })
}

/// A page identified by key or id.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Which {
    Number(i64),
    Id(Uuid),
}

/// Parses a canonical `N-12` key or a UUID; anything else names no page.
pub(crate) fn parse_key(key: &str) -> Option<Which> {
    if key.len() == 36 {
        return Uuid::parse_str(key).ok().map(Which::Id);
    }
    let parsed: HumanKey = key.parse().ok()?;
    if parsed.prefix() != PREFIX || parsed.to_string() != key {
        return None;
    }
    i64::try_from(parsed.number()).ok().map(Which::Number)
}

fn push_which(q: &mut QueryBuilder<Postgres>, which: Which) {
    match which {
        Which::Number(n) => {
            q.push("n.number = ").push_bind(n);
        }
        Which::Id(id) => {
            q.push("n.id = ").push_bind(id);
        }
    }
}

/// Where Notes keeps a page's project, for the predicate and the query compiler (ADR-0112).
pub(crate) const PROJECT_TERM: ProjectTerm<'static> =
    ProjectTerm::own("project_id", ProjectScope::PerProject);

/// Pushes the Content predicate of `principal` over `alias`, with the project and module-off
/// terms (nothing is added while isolation is off).
pub(crate) fn visible(
    q: &mut QueryBuilder<Postgres>,
    principal: &Principal,
    alias: &str,
) -> Result<(), NotesError> {
    fragment::push(
        q,
        &visibility_predicate_in_project(
            principal,
            alias,
            Visible::Content,
            ModuleTerm::Fixed(MODULE),
            PROJECT_TERM,
        )
        .map_err(unavailable)?,
    );
    Ok(())
}

/// The space facts a page read carries (one statement with the page).
#[derive(Debug, Clone)]
pub(crate) struct PageSpace {
    pub(crate) name: String,
    pub(crate) kind: SpaceKind,
    pub(crate) owner_id: Option<Uuid>,
    pub(crate) default_role: SpaceRole,
    pub(crate) default_agent_policy: AgentPolicy,
    pub(crate) member_role: Option<SpaceRole>,
    /// The role of the best share that reaches this page, for the caller (NTS-FR-91). It belongs
    /// to the page, not to the space: see [`crate::pages::page_role`].
    pub(crate) share_role: Option<SpaceRole>,
}

/// One ancestor of a page.
#[derive(Debug, Clone)]
pub(crate) struct Ancestor {
    pub(crate) number: i64,
    /// Whether the caller can read this ancestor (the Content predicate). Unreadable ancestors
    /// take part in the policy resolution but never appear in a DTO.
    pub(crate) readable: bool,
    pub(crate) title: String,
    pub(crate) agent_policy: Option<AgentPolicy>,
}

/// A page with the facts its DTO and authorization need, read in one statement.
#[derive(Debug, Clone)]
pub(crate) struct Loaded {
    pub(crate) row: NoteRow,
    pub(crate) space: PageSpace,
    pub(crate) doc_version: i64,
    /// The parent's number, for the module's own use (events, hierarchy checks); a DTO shows it
    /// only when [`Loaded::parent_readable`].
    pub(crate) parent_number: Option<i64>,
    /// Whether the caller can read the parent page.
    pub(crate) parent_readable: bool,
    /// Every live ancestor, nearest first (including those the caller cannot read).
    pub(crate) ancestors: Vec<Ancestor>,
    /// How many people a share that reaches this page is for.
    pub(crate) share_count: i64,
}

/// Which pages a load looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Life {
    Live,
    Trashed,
}

fn parse_enum<T>(text: &str, parse: fn(&str) -> Option<T>, what: &str) -> Result<T, NotesError> {
    parse(text).ok_or_else(|| unavailable(format!("unknown stored {what} `{text}`")))
}

fn loaded_of(row: &PgRow) -> Result<Loaded, Failure> {
    let kind: String = row.try_get("space_kind")?;
    let default_role: String = row.try_get("space_default_role")?;
    let policy: String = row.try_get("space_default_policy")?;
    let member: Option<String> = row.try_get("member_role")?;
    let share: Option<String> = row.try_get("share_role")?;
    let role = |text: Option<String>| {
        text.as_deref()
            .map(|m| parse_enum(m, SpaceRole::parse, "role"))
            .transpose()
    };
    let ancestors: Value = row.try_get("ancestors")?;
    let ancestors = ancestors
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|a| {
                    Ok(Ancestor {
                        number: a["number"]
                            .as_i64()
                            .ok_or_else(|| unavailable("an ancestor without a number"))?,
                        readable: a["readable"].as_bool().unwrap_or(false),
                        title: a["title"].as_str().unwrap_or_default().to_owned(),
                        agent_policy: a["agent_policy"]
                            .as_str()
                            .map(|p| parse_enum(p, AgentPolicy::parse, "agent policy"))
                            .transpose()?,
                    })
                })
                .collect::<Result<Vec<_>, NotesError>>()
        })
        .transpose()?
        .unwrap_or_default();
    Ok(Loaded {
        row: note_of(row)?,
        space: PageSpace {
            name: row.try_get("space_name")?,
            kind: parse_enum(&kind, SpaceKind::parse, "space kind")?,
            owner_id: row.try_get("space_owner")?,
            default_role: parse_enum(&default_role, SpaceRole::parse, "role")?,
            default_agent_policy: parse_enum(&policy, AgentPolicy::parse, "agent policy")?,
            member_role: role(member)?,
            share_role: role(share)?,
        },
        doc_version: row
            .try_get::<Option<i64>, _>("doc_version")?
            .unwrap_or_default(),
        parent_number: row.try_get("parent_number")?,
        parent_readable: row.try_get("parent_readable")?,
        ancestors,
        share_count: row.try_get("share_count")?,
    })
}

/// The role of the best share that reaches the page `n` for a person; the person's id is bound
/// after it, and [`SHARE_ROLE_TAIL`] closes it. A share reaches the pages whose ACL has its id.
pub(crate) const SHARE_ROLE_HEAD: &str = "(SELECT ps.role FROM notes.page_share ps
    WHERE ps.id = ANY(n.acl_principals) AND ps.user_id = ";
pub(crate) const SHARE_ROLE_TAIL: &str =
    " ORDER BY array_position(ARRAY['editor', 'commenter', 'viewer'], ps.role) LIMIT 1)";

fn load_head(principal: &Principal) -> Result<QueryBuilder<Postgres>, NotesError> {
    load_head_with(principal, "")
}

/// [`load_head`] with more columns (each starting with a comma) after the standard ones.
fn load_head_with(
    principal: &Principal,
    extra: &str,
) -> Result<QueryBuilder<Postgres>, NotesError> {
    let mut q = QueryBuilder::new(format!(
        "SELECT {NOTE_COLS}, s.name AS space_name, s.kind AS space_kind, s.owner_id AS space_owner,
            s.default_role AS space_default_role, s.default_agent_policy AS space_default_policy,
            m.role AS member_role, pr.doc_seq AS doc_version, pn.number AS parent_number,
            (pn.id IS NOT NULL AND "
    ));
    visible(&mut q, principal, "pn")?;
    q.push(") AS parent_readable, ");
    push_ancestors(&mut q, principal)?;
    q.push(" AS ancestors, ").push(SHARE_ROLE_HEAD);
    q.push_bind(principal.user_id.as_uuid())
        .push(SHARE_ROLE_TAIL);
    q.push(format!(
        " AS share_role,
            (SELECT count(DISTINCT ps.user_id) FROM notes.page_share ps
              WHERE ps.id = ANY(n.acl_principals)) AS share_count{extra}
         FROM notes.note n
         JOIN notes.space s ON s.id = n.space_id
         LEFT JOIN notes.space_member m ON m.space_id = s.id AND m.user_id = "
    ));
    q.push_bind(principal.user_id.as_uuid());
    q.push(
        " LEFT JOIN notes.projection pr ON pr.note_id = n.id
          LEFT JOIN notes.note pn ON pn.id = n.parent_id
          WHERE ",
    );
    Ok(q)
}

fn life_term(life: Life) -> &'static str {
    match life {
        Life::Live => " AND n.deleted_at IS NULL AND ",
        // A page whose purge is claimed is hidden like trash and cannot be restored.
        Life::Trashed => " AND n.deleted_at IS NOT NULL AND n.purge_claimed_at IS NULL AND ",
    }
}

/// Reads (or, with `lock`, locks) the page `which` names when `principal` can read its content:
/// one statement selects the row and applies the predicate. No row is `None`.
pub(crate) async fn load(
    tx: &mut Tx,
    principal: &Principal,
    which: Which,
    life: Life,
    lock: bool,
) -> Result<Option<Loaded>, Failure> {
    let mut q = load_head(principal)?;
    q.push("(");
    push_which(&mut q, which);
    q.push(")");
    q.push(life_term(life));
    visible(&mut q, principal, "n")?;
    if lock {
        q.push(" FOR UPDATE OF n");
    }
    let row = q.build().fetch_optional(&mut **tx).await?;
    row.as_ref().map(loaded_of).transpose()
}

/// [`load`] (a live page, not locked) together with the stored projection, in the same statement
/// as the Content predicate. A page that was never projected has no projection.
pub(crate) async fn load_content(
    tx: &mut Tx,
    principal: &Principal,
    which: Which,
) -> Result<Option<(Loaded, Option<Stored>)>, Failure> {
    let mut q = load_head_with(
        principal,
        ", pr.markdown AS pr_markdown, pr.doc_json AS pr_json, pr.outline AS pr_outline",
    )?;
    q.push("(");
    push_which(&mut q, which);
    q.push(")");
    q.push(life_term(Life::Live));
    visible(&mut q, principal, "n")?;
    let Some(row) = q.build().fetch_optional(&mut **tx).await? else {
        return Ok(None);
    };
    let loaded = loaded_of(&row)?;
    let markdown: Option<String> = row.try_get("pr_markdown")?;
    let stored = match markdown {
        Some(markdown) => Some(Stored {
            doc_seq: loaded.doc_version,
            markdown,
            doc_json: row.try_get("pr_json")?,
            outline: row.try_get("pr_outline")?,
        }),
        None => None,
    };
    Ok(Some((loaded, stored)))
}

/// Reads the live pages with these ids that `principal` can read.
pub(crate) async fn load_many(
    tx: &mut Tx,
    principal: &Principal,
    ids: &[Uuid],
) -> Result<Vec<Loaded>, Failure> {
    let mut q = load_head(principal)?;
    q.push("n.id = ANY(").push_bind(ids.to_vec()).push(")");
    q.push(life_term(Life::Live));
    visible(&mut q, principal, "n")?;
    q.push(" ORDER BY n.updated_at DESC, n.id");
    let rows = q.build().fetch_all(&mut **tx).await?;
    rows.iter().map(loaded_of).collect()
}

/// Takes `pg_advisory_xact_lock('notes.tree:<space>')` for every space, in ascending id order
/// (plan D4). Call it before validating parents or enumerating a subtree.
pub(crate) async fn lock_tree(tx: &mut Tx, spaces: &[Uuid]) -> Result<(), sqlx::Error> {
    let mut ids = spaces.to_vec();
    ids.sort_unstable();
    ids.dedup();
    for id in ids {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("notes.tree:{id}"))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// A sibling group: pages with the same space and parent.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Group {
    pub(crate) space: Uuid,
    pub(crate) parent: Option<Uuid>,
}

/// The rank after the last live sibling of `group` other than `exclude`.
pub(crate) async fn last_rank(
    tx: &mut Tx,
    group: Group,
    exclude: Option<Uuid>,
) -> Result<String, Failure> {
    let last: Option<String> = sqlx::query_scalar(
        "SELECT rank FROM notes.note
         WHERE space_id = $1 AND parent_id IS NOT DISTINCT FROM $2 AND deleted_at IS NULL
           AND ($3::uuid IS NULL OR id <> $3)
         ORDER BY rank DESC LIMIT 1",
    )
    .bind(group.space)
    .bind(group.parent)
    .bind(exclude)
    .fetch_optional(&mut **tx)
    .await?;
    rank_after(last.as_deref())
}

fn rank_after(rank: Option<&str>) -> Result<String, Failure> {
    wrapt_core::rank::between(rank, None).map_err(|e| Failure::Error(unavailable(e)))
}

/// The live sibling rank directly after `rank` in `group`, other than `exclude`.
async fn next_rank(
    tx: &mut Tx,
    group: Group,
    exclude: Option<Uuid>,
    rank: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT rank FROM notes.note
         WHERE space_id = $1 AND parent_id IS NOT DISTINCT FROM $2 AND deleted_at IS NULL
           AND ($3::uuid IS NULL OR id <> $3) AND rank > $4
         ORDER BY rank LIMIT 1",
    )
    .bind(group.space)
    .bind(group.parent)
    .bind(exclude)
    .bind(rank)
    .fetch_optional(&mut **tx)
    .await
}

/// The live sibling rank directly before `rank` in `group`, other than `exclude`.
async fn previous_rank(
    tx: &mut Tx,
    group: Group,
    exclude: Option<Uuid>,
    rank: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT rank FROM notes.note
         WHERE space_id = $1 AND parent_id IS NOT DISTINCT FROM $2 AND deleted_at IS NULL
           AND ($3::uuid IS NULL OR id <> $3) AND rank < $4
         ORDER BY rank DESC LIMIT 1",
    )
    .bind(group.space)
    .bind(group.parent)
    .bind(exclude)
    .bind(rank)
    .fetch_optional(&mut **tx)
    .await
}

/// A rank directly after the anchor's rank, between it and its CURRENT next sibling (WK1a D5).
pub(crate) async fn rank_after_anchor(
    tx: &mut Tx,
    group: Group,
    exclude: Option<Uuid>,
    anchor_rank: &str,
) -> Result<String, Failure> {
    let next = next_rank(tx, group, exclude, anchor_rank).await?;
    wrapt_core::rank::between(Some(anchor_rank), next.as_deref())
        .map_err(|e| Failure::Error(unavailable(e)))
}

/// A rank directly before the anchor's rank, between its CURRENT previous sibling and it.
pub(crate) async fn rank_before_anchor(
    tx: &mut Tx,
    group: Group,
    exclude: Option<Uuid>,
    anchor_rank: &str,
) -> Result<String, Failure> {
    let previous = previous_rank(tx, group, exclude, anchor_rank).await?;
    wrapt_core::rank::between(previous.as_deref(), Some(anchor_rank))
        .map_err(|e| Failure::Error(unavailable(e)))
}

/// The rank of the live sibling just before `rank` in `group` and the rank a restored page
/// would take after it: `None` when there is no such sibling.
pub(crate) async fn rank_after_previous_of(
    tx: &mut Tx,
    group: Group,
    exclude: Option<Uuid>,
    rank: &str,
) -> Result<Option<String>, Failure> {
    let Some(previous) = previous_rank(tx, group, exclude, rank).await? else {
        return Ok(None);
    };
    rank_after_anchor(tx, group, exclude, &previous)
        .await
        .map(Some)
}

/// An anchor sibling: a live page in `group` the caller can read.
pub(crate) async fn read_sibling(
    tx: &mut Tx,
    principal: &Principal,
    which: Which,
    group: Group,
    exclude: Uuid,
) -> Result<Option<NoteRow>, Failure> {
    let mut q =
        QueryBuilder::<Postgres>::new(format!("SELECT {NOTE_COLS} FROM notes.note n WHERE ("));
    push_which(&mut q, which);
    q.push(") AND n.deleted_at IS NULL AND n.space_id = ")
        .push_bind(group.space)
        .push(" AND n.parent_id IS NOT DISTINCT FROM ")
        .push_bind(group.parent)
        .push(" AND n.id <> ")
        .push_bind(exclude)
        .push(" AND ");
    visible(&mut q, principal, "n")?;
    let row = q.build().fetch_optional(&mut **tx).await?;
    Ok(row.as_ref().map(note_of).transpose()?)
}

/// A live page of `space` the caller can read (a parent candidate).
pub(crate) async fn read_in_space(
    tx: &mut Tx,
    principal: &Principal,
    which: Which,
    space: Uuid,
) -> Result<Option<NoteRow>, Failure> {
    let mut q =
        QueryBuilder::<Postgres>::new(format!("SELECT {NOTE_COLS} FROM notes.note n WHERE ("));
    push_which(&mut q, which);
    q.push(") AND n.deleted_at IS NULL AND n.space_id = ")
        .push_bind(space)
        .push(" AND ");
    visible(&mut q, principal, "n")?;
    let row = q.build().fetch_optional(&mut **tx).await?;
    Ok(row.as_ref().map(note_of).transpose()?)
}

/// The ids of the live subtree rooted at `root` (the root included), at most `limit + 1` of them.
pub(crate) async fn live_subtree(
    tx: &mut Tx,
    root: Uuid,
    limit: i64,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "WITH RECURSIVE sub AS (
            SELECT id FROM notes.note WHERE id = $1 AND deleted_at IS NULL
            UNION ALL
            SELECT c.id FROM notes.note c JOIN sub ON c.parent_id = sub.id
             WHERE c.deleted_at IS NULL)
         SELECT id FROM sub ORDER BY id LIMIT $2",
    )
    .bind(root)
    .bind(limit + 1)
    .fetch_all(&mut **tx)
    .await
}

/// Whether `candidate` is `ancestor` or lies below it (live pages).
pub(crate) async fn is_in_subtree(
    tx: &mut Tx,
    ancestor: Uuid,
    candidate: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "WITH RECURSIVE up AS (
            SELECT id, parent_id, 1 AS depth FROM notes.note WHERE id = $2
            UNION ALL
            SELECT p.id, p.parent_id, up.depth + 1 FROM notes.note p JOIN up ON p.id = up.parent_id
             WHERE up.depth < 4096)
         SELECT EXISTS (SELECT 1 FROM up WHERE id = $1)",
    )
    .bind(ancestor)
    .bind(candidate)
    .fetch_one(&mut **tx)
    .await
}

/// Locks the rows with these ids, in id order, and returns them.
pub(crate) async fn lock_rows(tx: &mut Tx, ids: &[Uuid]) -> Result<Vec<NoteRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {NOTE_COLS} FROM notes.note n WHERE n.id = ANY($1) ORDER BY n.id FOR UPDATE OF n"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(ids.to_vec())
        .fetch_all(&mut **tx)
        .await?;
    rows.iter().map(note_of).collect()
}

/// Who changed a row and when, for the writers below.
pub(crate) use crate::repo::Stamp;

/// What a new page holds.
pub(crate) struct NewNote<'a> {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) visibility: &'a str,
    pub(crate) acl_principals: &'a [Uuid],
    pub(crate) space_id: Uuid,
    pub(crate) parent_id: Option<Uuid>,
    pub(crate) rank: &'a str,
    pub(crate) title: &'a str,
    pub(crate) icon: Option<&'a str>,
    pub(crate) owner_id: Uuid,
    /// The project of the page's space.
    pub(crate) project_id: Option<Uuid>,
}

/// Inserts a page at version 1.
pub(crate) async fn insert(
    tx: &mut Tx,
    note: &NewNote<'_>,
    stamp: &Stamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO notes.note
            (id, number, visibility, acl_principals, space_id, parent_id, rank, title, icon,
             owner_id, created_at, created_by, created_via, updated_at, updated_by, updated_via,
             project_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $11, $12, $13, $14)",
    )
    .bind(note.id)
    .bind(note.number)
    .bind(note.visibility)
    .bind(note.acl_principals)
    .bind(note.space_id)
    .bind(note.parent_id)
    .bind(note.rank)
    .bind(note.title)
    .bind(note.icon)
    .bind(note.owner_id)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .bind(note.project_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Appends the first (or only) document update of a new page and returns its sequence.
pub(crate) async fn insert_first_update(
    tx: &mut Tx,
    note: Uuid,
    update: &[u8],
    author: Uuid,
    now: Timestamp,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO notes.doc_update (note_id, update, actor_ids, created_at)
         VALUES ($1, $2, ARRAY[$3]::uuid[], $4) RETURNING seq",
    )
    .bind(note)
    .bind(update)
    .bind(author)
    .bind(now)
    .fetch_one(&mut **tx)
    .await
}

/// The metadata changes of a locked page; `None` leaves a column alone.
pub(crate) struct MetaChanges<'a> {
    pub(crate) title: Option<&'a str>,
    /// `Some(None)` clears the icon.
    pub(crate) icon: Option<Option<&'a str>>,
    /// `Some(None)` clears the policy.
    pub(crate) agent_policy: Option<Option<AgentPolicy>>,
}

/// Applies metadata changes to a locked page and bumps its version.
pub(crate) async fn update_meta(
    tx: &mut Tx,
    id: Uuid,
    changes: &MetaChanges<'_>,
    stamp: &Stamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE notes.note SET
            title = COALESCE($2, title),
            icon = CASE WHEN $3 THEN $4 ELSE icon END,
            agent_policy = CASE WHEN $5 THEN $6 ELSE agent_policy END,
            version = version + 1, updated_at = $7, updated_by = $8, updated_via = $9
         WHERE id = $1",
    )
    .bind(id)
    .bind(changes.title)
    .bind(changes.icon.is_some())
    .bind(changes.icon.flatten())
    .bind(changes.agent_policy.is_some())
    .bind(changes.agent_policy.flatten().map(AgentPolicy::as_str))
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Bumps a locked page's version without changing a column (an attachment change).
pub(crate) async fn touch(tx: &mut Tx, id: Uuid, stamp: &Stamp) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE notes.note SET version = version + 1, updated_at = $2, updated_by = $3,
            updated_via = $4 WHERE id = $1",
    )
    .bind(id)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Tells the collaboration leader (D9) to re-evaluate the open sessions of one page. The
/// notification is delivered at commit and never on rollback.
pub(crate) async fn notify_note(tx: &mut Tx, note: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_notify('notes_access', $1)")
        .bind(format!("note:{note}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// As [`notify_note`] for every page in `notes`, with one statement; one notification per page.
pub(crate) async fn notify_notes(tx: &mut Tx, notes: &[Uuid]) -> Result<(), sqlx::Error> {
    if notes.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "SELECT pg_notify('notes_access', 'note:' || id::text) FROM unnest($1::uuid[]) AS t(id)",
    )
    .bind(notes)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The row with this id, whatever its state (the caller holds the lock or the tree lock).
pub(crate) async fn row(tx: &mut Tx, id: Uuid) -> Result<Option<NoteRow>, sqlx::Error> {
    let sql = format!("SELECT {NOTE_COLS} FROM notes.note n WHERE n.id = $1");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    row.as_ref().map(note_of).transpose()
}

/// Locks the rows of a trash batch, in id order.
pub(crate) async fn lock_batch(tx: &mut Tx, batch: Uuid) -> Result<Vec<NoteRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {NOTE_COLS} FROM notes.note n WHERE n.trash_batch = $1 ORDER BY n.id FOR UPDATE OF n"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(batch)
        .fetch_all(&mut **tx)
        .await?;
    rows.iter().map(note_of).collect()
}

/// Where a relocated subtree ends up. Its ACL follows from the place: `shares::refresh` writes it.
pub(crate) struct Relocation<'a> {
    pub(crate) space_id: Uuid,
    pub(crate) parent_id: Option<Uuid>,
    pub(crate) rank: &'a str,
    /// The new project of every page (`:moveToProject`); `None` keeps it.
    pub(crate) project: Option<Uuid>,
}

/// Moves a page (the subtree root) and its descendants to another space: every page takes the
/// space, the root also its new parent and rank. Versions move.
pub(crate) async fn relocate(
    tx: &mut Tx,
    root: Uuid,
    descendants: &[Uuid],
    to: &Relocation<'_>,
    stamp: &Stamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE notes.note SET space_id = $2,
            version = version + 1, updated_at = $3, updated_by = $4, updated_via = $5,
            project_id = COALESCE($6, project_id)
         WHERE id = ANY($1)",
    )
    .bind(descendants.to_vec())
    .bind(to.space_id)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .bind(to.project)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE notes.note SET space_id = $2, parent_id = $3, rank = $4,
            version = version + 1, updated_at = $5, updated_by = $6, updated_via = $7,
            project_id = COALESCE($8, project_id)
         WHERE id = $1",
    )
    .bind(root)
    .bind(to.space_id)
    .bind(to.parent_id)
    .bind(to.rank)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .bind(to.project)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Moves a page within its space: only the parent and the rank change.
pub(crate) async fn reposition(
    tx: &mut Tx,
    id: Uuid,
    parent_id: Option<Uuid>,
    rank: &str,
    stamp: &Stamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE notes.note SET parent_id = $2, rank = $3, version = version + 1,
            updated_at = $4, updated_by = $5, updated_via = $6 WHERE id = $1",
    )
    .bind(id)
    .bind(parent_id)
    .bind(rank)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Puts the pages in the trash as one batch. Their ACL is what the space gives from now on: a
/// page in the trash is nobody's through a share (the shares stay stored, for a restore).
pub(crate) async fn trash(
    tx: &mut Tx,
    ids: &[Uuid],
    batch: Uuid,
    acl_principals: &[Uuid],
    stamp: &Stamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE notes.note SET deleted_at = $3, trash_batch = $2, version = version + 1,
            updated_at = $3, updated_by = $4, updated_via = $5, acl_principals = $6
         WHERE id = ANY($1)",
    )
    .bind(ids.to_vec())
    .bind(batch)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .bind(acl_principals)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Brings a trash batch back: every page is live again; the root also takes its (possibly new)
/// parent and rank. `shares::refresh` then writes the ACL.
pub(crate) async fn restore(
    tx: &mut Tx,
    root: Uuid,
    batch: Uuid,
    to: &Relocation<'_>,
    stamp: &Stamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE notes.note SET deleted_at = NULL, trash_batch = NULL, version = version + 1,
            updated_at = $3, updated_by = $4, updated_via = $5
         WHERE trash_batch = $2 AND id <> $1",
    )
    .bind(root)
    .bind(batch)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE notes.note SET deleted_at = NULL, trash_batch = NULL, parent_id = $3, rank = $4,
            version = version + 1, updated_at = $5, updated_by = $6, updated_via = $7
         WHERE id = $1 AND trash_batch = $2",
    )
    .bind(root)
    .bind(batch)
    .bind(to.parent_id)
    .bind(to.rank)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use wrapt_authz::visibility_predicate;
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{PrincipalKind, ProjectSet, Role};

    fn sql(p: &Principal) -> String {
        let mut q = QueryBuilder::<Postgres>::new("");
        visible(&mut q, p, "n").unwrap();
        q.sql().as_str().to_owned()
    }

    fn member() -> Principal {
        Principal::new(UserId::new(), Role::Member, PrincipalKind::Session)
    }

    #[test]
    fn an_unscoped_principal_gets_exactly_the_legacy_predicate() {
        let p = member();
        let legacy =
            visibility_predicate(&p, "n", Visible::Content, ModuleTerm::Fixed(MODULE)).unwrap();
        let mut q = QueryBuilder::<Postgres>::new("");
        fragment::push(&mut q, &legacy);
        assert_eq!(sql(&p), q.sql().as_str());
        assert!(!sql(&p).contains("project_id"));
    }

    #[test]
    fn a_scoped_principal_is_limited_to_its_projects_and_a_row_with_no_project_is_hidden() {
        let one = member().with_projects(ProjectSet::list([Uuid::from_u128(1)]));
        assert!(
            sql(&one).contains(" and n.project_id = any("),
            "{}",
            sql(&one)
        );
        let all = member().with_projects(ProjectSet::All);
        assert!(
            sql(&all).contains(" and n.project_id is not null"),
            "{}",
            sql(&all)
        );
    }
}
