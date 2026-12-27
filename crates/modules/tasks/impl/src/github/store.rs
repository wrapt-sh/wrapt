//! Reads and writes of `tasks.code_link` (plan D2). Runtime queries, like the rest of Tasks.
//!
//! Every write must happen while the link's task row is locked (plan D6 step 4); callers own
//! that. Rows are never deleted here: removal is a tombstone (`removed_at` and
//! `removed_reason`) so a pull request's watermark survives the removal of its last link.

use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::service::Failure;

/// Why a link is a tombstone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemovedReason {
    /// A person or agent unlinked it; detection never revives it.
    Unlinked,
    /// The key left the title and body; a newer item with the key revives it.
    KeyRemoved,
}

impl RemovedReason {
    /// The column value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unlinked => "unlinked",
            Self::KeyRemoved => "key_removed",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "unlinked" => Some(Self::Unlinked),
            "key_removed" => Some(Self::KeyRemoved),
            _ => None,
        }
    }
}

/// A row of `tasks.code_link`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinkRow {
    /// Link id.
    pub id: Uuid,
    /// The task.
    pub task_id: Uuid,
    /// GitHub's repository id.
    pub repo_id: i64,
    /// `owner/name`.
    pub repo_full_name: String,
    /// `pr` or `branch`.
    pub kind: String,
    /// Pull-request number.
    pub number: Option<i32>,
    /// Branch name (the head branch for a pull request).
    pub branch: Option<String>,
    /// Web URL.
    pub url: String,
    /// Title.
    pub title: Option<String>,
    /// `active`, `deleted`, `draft`, `open`, `merged` or `closed`.
    pub state: String,
    /// Whether merging completes the task.
    pub closing: bool,
    /// `branch_name`, `title`, `body`, `api` or `thread`.
    pub source: String,
    /// The author's login.
    pub author_login: Option<String>,
    /// When merged.
    pub merged_at: Option<Timestamp>,
    /// The base branch.
    pub base_ref: Option<String>,
    /// GitHub's `updated_at` of the last applied item; kept on tombstones.
    pub provider_updated_at: Option<Timestamp>,
    /// A caller chose `closing`/`source`; detection never changes them.
    pub explicit: bool,
    /// Tombstone time.
    pub removed_at: Option<Timestamp>,
    /// Tombstone reason.
    pub removed_reason: Option<RemovedReason>,
    /// This closed-unmerged pull request raised the R4 notice.
    pub attention: bool,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last write time.
    pub updated_at: Timestamp,
    /// Lifecycle changes so far (every unlink and revive); read-only, `save` advances it.
    pub generation: i64,
}

impl LinkRow {
    /// Whether the row is live (not a tombstone).
    #[must_use]
    pub const fn live(&self) -> bool {
        self.removed_at.is_none()
    }

    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        let reason: Option<String> = row.try_get("removed_reason")?;
        Ok(Self {
            id: row.try_get("id")?,
            task_id: row.try_get("task_id")?,
            repo_id: row.try_get("repo_id")?,
            repo_full_name: row.try_get("repo_full_name")?,
            kind: row.try_get("kind")?,
            number: row.try_get("number")?,
            branch: row.try_get("branch")?,
            url: row.try_get("url")?,
            title: row.try_get("title")?,
            state: row.try_get("state")?,
            closing: row.try_get("closing")?,
            source: row.try_get("source")?,
            author_login: row.try_get("author_login")?,
            merged_at: row.try_get("merged_at")?,
            base_ref: row.try_get("base_ref")?,
            provider_updated_at: row.try_get("provider_updated_at")?,
            explicit: row.try_get("explicit")?,
            removed_at: row.try_get("removed_at")?,
            removed_reason: reason.as_deref().and_then(RemovedReason::parse),
            attention: row.try_get("attention")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            generation: row.try_get("generation")?,
        })
    }
}

macro_rules! columns {
    () => {
        "id,task_id,repo_id,repo_full_name,kind,number,branch,url,title,state,closing,source,author_login,merged_at,base_ref,provider_updated_at,explicit,removed_at,removed_reason,attention,created_at,updated_at"
    };
}

macro_rules! select_columns {
    () => {
        concat!(columns!(), ",generation")
    };
}

async fn fetch(
    tx: &mut Tx,
    sql: &'static str,
    repo_id: i64,
    key: impl for<'q> sqlx::Encode<'q, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send,
) -> Result<Vec<LinkRow>, Failure> {
    let rows = sqlx::query(sql)
        .bind(repo_id)
        .bind(key)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows
        .iter()
        .map(LinkRow::from_row)
        .collect::<Result<_, _>>()?)
}

/// Every row of a pull request, tombstones included, in task-id order.
///
/// # Errors
/// A database failure.
pub(crate) async fn pr_rows(
    tx: &mut Tx,
    repo_id: i64,
    number: i32,
) -> Result<Vec<LinkRow>, Failure> {
    fetch(
        tx,
        concat!("SELECT ", select_columns!(), " FROM tasks.code_link WHERE provider='github' AND kind='pr' AND repo_id=$1 AND number=$2 ORDER BY task_id"),
        repo_id,
        number,
    )
    .await
}

/// Every row of a branch, tombstones included, in task-id order.
///
/// # Errors
/// A database failure.
pub(crate) async fn branch_rows(
    tx: &mut Tx,
    repo_id: i64,
    branch: &str,
) -> Result<Vec<LinkRow>, Failure> {
    fetch(
        tx,
        concat!("SELECT ", select_columns!(), " FROM tasks.code_link WHERE provider='github' AND kind='branch' AND repo_id=$1 AND branch=$2 ORDER BY task_id"),
        repo_id,
        branch.to_owned(),
    )
    .await
}

/// The live links of a task: pull requests first, then branches, each newest first.
///
/// # Errors
/// A database failure.
pub(crate) async fn task_links(tx: &mut Tx, task_id: Uuid) -> Result<Vec<LinkRow>, Failure> {
    let rows = sqlx::query(concat!(
        "SELECT ",
        select_columns!(),
        " FROM tasks.code_link WHERE task_id=$1 AND removed_at IS NULL ORDER BY (kind='pr') DESC,created_at DESC,id DESC"
    ))
    .bind(task_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(LinkRow::from_row)
        .collect::<Result<_, _>>()?)
}

/// One live link of a task by id; a tombstone, a missing row and another task's row are all
/// `None`.
///
/// # Errors
/// A database failure.
pub(crate) async fn live_link(
    tx: &mut Tx,
    task_id: Uuid,
    link_id: Uuid,
) -> Result<Option<LinkRow>, Failure> {
    let row = sqlx::query(concat!(
        "SELECT ",
        select_columns!(),
        " FROM tasks.code_link WHERE id=$1 AND task_id=$2 AND removed_at IS NULL"
    ))
    .bind(link_id)
    .bind(task_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(LinkRow::from_row).transpose()?)
}

/// One row by id, live or tombstone.
///
/// # Errors
/// A database failure.
pub(crate) async fn link_by_id(tx: &mut Tx, id: Uuid) -> Result<Option<LinkRow>, Failure> {
    let row = sqlx::query(concat!(
        "SELECT ",
        select_columns!(),
        " FROM tasks.code_link WHERE id=$1"
    ))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(LinkRow::from_row).transpose()?)
}

/// The pull-request links that matter to the R4 predicate: every live one, and any tombstone
/// that still carries `attention`.
///
/// # Errors
/// A database failure.
pub(crate) async fn attention_candidates(
    tx: &mut Tx,
    task_id: Uuid,
) -> Result<Vec<LinkRow>, Failure> {
    let rows = sqlx::query(concat!(
        "SELECT ",
        select_columns!(),
        " FROM tasks.code_link WHERE task_id=$1 AND kind='pr' AND (removed_at IS NULL OR attention) ORDER BY created_at,id"
    ))
    .bind(task_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(LinkRow::from_row)
        .collect::<Result<_, _>>()?)
}

/// Whether the task already has another live, closing pull request that raised the R4 notice,
/// apart from `except` (the link being decided).
///
/// # Errors
/// A database failure.
pub(crate) async fn other_attention(
    tx: &mut Tx,
    task_id: Uuid,
    except_repo_id: i64,
    except_number: Option<i32>,
) -> Result<bool, Failure> {
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM tasks.code_link WHERE task_id=$1 AND kind='pr' \
         AND removed_at IS NULL AND closing AND attention AND state='closed' \
         AND NOT (repo_id=$2 AND number IS NOT DISTINCT FROM $3))",
    )
    .bind(task_id)
    .bind(except_repo_id)
    .bind(except_number)
    .fetch_one(&mut **tx)
    .await?;
    Ok(found)
}

/// The pull request's watermark: the newest `provider_updated_at` over all its rows,
/// tombstones included. An item older than this is stale.
#[must_use]
pub(crate) fn watermark(rows: &[LinkRow]) -> Option<Timestamp> {
    rows.iter().filter_map(|r| r.provider_updated_at).max()
}

/// Whether the task has another live, closing pull-request link in draft or open, apart from
/// `except` (the link being decided).
///
/// # Errors
/// A database failure.
pub(crate) async fn other_open_closing(
    tx: &mut Tx,
    task_id: Uuid,
    except_repo_id: i64,
    except_number: Option<i32>,
) -> Result<bool, Failure> {
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM tasks.code_link WHERE task_id=$1 AND kind='pr' \
         AND removed_at IS NULL AND closing AND state IN ('draft','open') \
         AND NOT (repo_id=$2 AND number IS NOT DISTINCT FROM $3))",
    )
    .bind(task_id)
    .bind(except_repo_id)
    .bind(except_number)
    .fetch_one(&mut **tx)
    .await?;
    Ok(found)
}

/// Inserts a new row.
///
/// # Errors
/// A database failure, including the unique indexes.
pub(crate) async fn insert(tx: &mut Tx, r: &LinkRow) -> Result<(), Failure> {
    sqlx::query(concat!(
        "INSERT INTO tasks.code_link (",
        columns!(),
        ") VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22)"
    ))
    .bind(r.id)
    .bind(r.task_id)
    .bind(r.repo_id)
    .bind(&r.repo_full_name)
    .bind(&r.kind)
    .bind(r.number)
    .bind(&r.branch)
    .bind(&r.url)
    .bind(&r.title)
    .bind(&r.state)
    .bind(r.closing)
    .bind(&r.source)
    .bind(&r.author_login)
    .bind(r.merged_at)
    .bind(&r.base_ref)
    .bind(r.provider_updated_at)
    .bind(r.explicit)
    .bind(r.removed_at)
    .bind(r.removed_reason.map(RemovedReason::as_str))
    .bind(r.attention)
    .bind(r.created_at)
    .bind(r.updated_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Writes every mutable column of an existing row: state and metadata, `closing`/`source`,
/// `explicit`, the tombstone and `attention`. This covers update, revive and tombstone.
///
/// # Errors
/// A database failure.
pub(crate) async fn save(tx: &mut Tx, r: &LinkRow) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE tasks.code_link SET repo_full_name=$2,branch=$3,url=$4,title=$5,state=$6,closing=$7,source=$8,author_login=$9,merged_at=$10,base_ref=$11,provider_updated_at=$12,explicit=$13,removed_at=$14,removed_reason=$15,attention=$16,updated_at=$17,generation=generation+CASE WHEN (removed_at IS NULL)<>($14::timestamptz IS NULL) THEN 1 ELSE 0 END WHERE id=$1",
    )
    .bind(r.id)
    .bind(&r.repo_full_name)
    .bind(&r.branch)
    .bind(&r.url)
    .bind(&r.title)
    .bind(&r.state)
    .bind(r.closing)
    .bind(&r.source)
    .bind(&r.author_login)
    .bind(r.merged_at)
    .bind(&r.base_ref)
    .bind(r.provider_updated_at)
    .bind(r.explicit)
    .bind(r.removed_at)
    .bind(r.removed_reason.map(RemovedReason::as_str))
    .bind(r.attention)
    .bind(r.updated_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
