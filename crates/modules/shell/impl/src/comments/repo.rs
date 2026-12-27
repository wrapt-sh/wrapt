//! The comments' SQL (plan D10). Reads that return content carry the readable-subject predicate
//! in the same statement; the lock of a comment does too (module author guide section 2).

use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::Version;
use wrapt_core::principal::Principal;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_graph::sql::push_readable;
use wrapt_shell_api::{Comment, CommentId, ShellError};

use crate::inbox::internal;

/// The columns of [`CommentRow`], with the table alias `c`.
pub(crate) const COLUMNS: &str = "c.id, c.subject_id, c.subject_ref, c.parent_id, c.anchor, \
    c.body_md, c.author_user_id, c.author_via, c.version, c.created_at, c.edited_at, c.deleted_at, \
    c.resolved_at, c.resolved_by";

/// A `shell.comment` row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct CommentRow {
    pub id: Uuid,
    pub subject_id: Uuid,
    pub subject_ref: String,
    pub parent_id: Option<Uuid>,
    pub anchor: Option<serde_json::Value>,
    pub body_md: String,
    pub author_user_id: Uuid,
    pub author_via: Option<serde_json::Value>,
    pub version: Version,
    pub created_at: Timestamp,
    pub edited_at: Option<Timestamp>,
    pub deleted_at: Option<Timestamp>,
    pub resolved_at: Option<Timestamp>,
    pub resolved_by: Option<Uuid>,
}

impl CommentRow {
    /// The contract type of the row.
    pub(crate) fn into_comment(self) -> Result<Comment, ShellError> {
        Ok(Comment {
            id: CommentId::from_uuid(self.id),
            subject_ref: self.subject_ref.parse().map_err(internal)?,
            subject_id: self.subject_id,
            parent_id: self.parent_id.map(CommentId::from_uuid),
            anchor: self.anchor,
            body_md: self.body_md,
            author_user_id: wrapt_core::id::UserId::from_uuid(self.author_user_id),
            author_via: self.author_via,
            version: self.version,
            created_at: self.created_at,
            edited_at: self.edited_at,
            deleted_at: self.deleted_at,
            resolved_at: self.resolved_at,
            resolved_by: self.resolved_by.map(wrapt_core::id::UserId::from_uuid),
        })
    }
}

/// The position after which a page continues.
#[derive(Debug, Clone, Copy)]
pub(crate) struct After {
    pub created_at: Timestamp,
    pub id: Uuid,
}

/// A page of the thread on `subject_id`, oldest first, of comments whose subject `viewer` can
/// read (the predicate is part of the statement).
pub(crate) async fn list(
    tx: &mut Tx,
    viewer: &Principal,
    subject_id: Uuid,
    after: Option<After>,
    limit: i64,
) -> Result<Vec<CommentRow>, ShellError> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {COLUMNS} FROM shell.comment c WHERE c.subject_id = "
    ));
    qb.push_bind(subject_id);
    qb.push(" AND ");
    push_readable(&mut qb, viewer, "c.subject_id").map_err(internal)?;
    if let Some(after) = after {
        qb.push(" AND (c.created_at, c.id) > (");
        qb.push_bind(after.created_at);
        qb.push(", ");
        qb.push_bind(after.id);
        qb.push(")");
    }
    qb.push(" ORDER BY c.created_at, c.id LIMIT ");
    qb.push_bind(limit);
    qb.build_query_as()
        .fetch_all(&mut **tx)
        .await
        .map_err(internal)
}

/// Locks a comment whose subject `viewer` can read, in one statement; `None` when there is no
/// such comment or it is not readable (indistinguishable).
pub(crate) async fn lock_readable(
    tx: &mut Tx,
    viewer: &Principal,
    id: Uuid,
) -> Result<Option<CommentRow>, ShellError> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {COLUMNS} FROM shell.comment c WHERE c.id = "
    ));
    qb.push_bind(id);
    qb.push(" AND ");
    push_readable(&mut qb, viewer, "c.subject_id").map_err(internal)?;
    qb.push(" FOR UPDATE OF c");
    qb.build_query_as()
        .fetch_optional(&mut **tx)
        .await
        .map_err(internal)
}

/// The subject (id and reference text) of a comment whose subject `viewer` can read, without
/// locking anything; `None` as for [`lock_readable`].
pub(crate) async fn readable_subject(
    tx: &mut Tx,
    viewer: &Principal,
    id: Uuid,
) -> Result<Option<(Uuid, String)>, ShellError> {
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT c.subject_id, c.subject_ref FROM shell.comment c WHERE c.id = ",
    );
    qb.push_bind(id);
    qb.push(" AND ");
    push_readable(&mut qb, viewer, "c.subject_id").map_err(internal)?;
    qb.build_query_as()
        .fetch_optional(&mut **tx)
        .await
        .map_err(internal)
}

/// The subject and root of a comment, for a reply to attach to (no content is returned).
pub(crate) async fn parent_of(
    tx: &mut Tx,
    id: Uuid,
) -> Result<Option<(Uuid, Option<Uuid>)>, ShellError> {
    sqlx::query_as("SELECT subject_id, parent_id FROM shell.comment WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(internal)
}

/// The authors of the live comments of the thread rooted at `root`.
pub(crate) async fn thread_authors(tx: &mut Tx, root: Uuid) -> Result<Vec<Uuid>, ShellError> {
    sqlx::query_scalar(
        "SELECT DISTINCT author_user_id FROM shell.comment \
         WHERE (id = $1 OR parent_id = $1) AND deleted_at IS NULL ORDER BY author_user_id",
    )
    .bind(root)
    .fetch_all(&mut **tx)
    .await
    .map_err(internal)
}

/// What a new comment stores.
#[derive(Debug)]
pub(crate) struct NewRow<'a> {
    pub id: Uuid,
    pub subject_id: Uuid,
    pub subject_ref: &'a str,
    pub parent_id: Option<Uuid>,
    pub anchor: Option<&'a serde_json::Value>,
    pub body_md: &'a str,
    pub author_user_id: Uuid,
    pub author_via: Option<&'a serde_json::Value>,
    pub now: Timestamp,
}

/// Inserts a comment at version 1 and returns it.
pub(crate) async fn insert(tx: &mut Tx, new: &NewRow<'_>) -> Result<CommentRow, ShellError> {
    sqlx::query_as(
        "INSERT INTO shell.comment AS c \
         (id, subject_id, subject_ref, parent_id, anchor, body_md, author_user_id, author_via, \
         created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         RETURNING c.id, c.subject_id, c.subject_ref, c.parent_id, c.anchor, c.body_md, \
         c.author_user_id, c.author_via, c.version, c.created_at, c.edited_at, c.deleted_at, \
         c.resolved_at, c.resolved_by",
    )
    .bind(new.id)
    .bind(new.subject_id)
    .bind(new.subject_ref)
    .bind(new.parent_id)
    .bind(new.anchor)
    .bind(new.body_md)
    .bind(new.author_user_id)
    .bind(new.author_via)
    .bind(new.now)
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)
}

/// Replaces the body of a comment and bumps its version.
pub(crate) async fn set_body(
    tx: &mut Tx,
    id: Uuid,
    body_md: &str,
    now: Timestamp,
) -> Result<CommentRow, ShellError> {
    sqlx::query_as(
        "UPDATE shell.comment AS c SET body_md = $2, edited_at = $3, version = c.version + 1 \
         WHERE c.id = $1 \
         RETURNING c.id, c.subject_id, c.subject_ref, c.parent_id, c.anchor, c.body_md, \
         c.author_user_id, c.author_via, c.version, c.created_at, c.edited_at, c.deleted_at, \
         c.resolved_at, c.resolved_by",
    )
    .bind(id)
    .bind(body_md)
    .bind(now)
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)
}

/// Turns a comment into a tombstone: the body is emptied, the row stays.
pub(crate) async fn tombstone(
    tx: &mut Tx,
    id: Uuid,
    now: Timestamp,
) -> Result<CommentRow, ShellError> {
    sqlx::query_as(
        "UPDATE shell.comment AS c SET body_md = '', deleted_at = $2, version = c.version + 1 \
         WHERE c.id = $1 \
         RETURNING c.id, c.subject_id, c.subject_ref, c.parent_id, c.anchor, c.body_md, \
         c.author_user_id, c.author_via, c.version, c.created_at, c.edited_at, c.deleted_at, \
         c.resolved_at, c.resolved_by",
    )
    .bind(id)
    .bind(now)
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)
}

/// Sets or clears the resolved state of a root comment (no new version: closing a thread does
/// not conflict with an edit in progress).
pub(crate) async fn set_resolved(
    tx: &mut Tx,
    id: Uuid,
    resolved: Option<(Timestamp, Uuid)>,
) -> Result<CommentRow, ShellError> {
    sqlx::query_as(
        "UPDATE shell.comment AS c SET resolved_at = $2, resolved_by = $3 WHERE c.id = $1 \
         RETURNING c.id, c.subject_id, c.subject_ref, c.parent_id, c.anchor, c.body_md, \
         c.author_user_id, c.author_via, c.version, c.created_at, c.edited_at, c.deleted_at, \
         c.resolved_at, c.resolved_by",
    )
    .bind(id)
    .bind(resolved.map(|r| r.0))
    .bind(resolved.map(|r| r.1))
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)
}
