//! The Inbox's static statements (compile-checked): occurrences, dedupe, the hourly count, item
//! inserts and the state changes that return what an event needs. Statements that carry a
//! visibility predicate are built in `read.rs`.

use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_shell_api::ShellError;

use super::model::{ItemRow, internal};

/// What a new item stores.
#[derive(Debug)]
pub(crate) struct NewItem<'a> {
    pub id: Uuid,
    pub recipient_id: Uuid,
    pub type_id: &'a str,
    pub class: &'a str,
    pub severity: &'a str,
    pub subject_ref: Option<&'a str>,
    pub subject_id: Option<Uuid>,
    pub source_ref: Option<&'a str>,
    pub source_event_id: Option<Uuid>,
    pub actor: &'a serde_json::Value,
    pub title: &'a str,
    pub body_md: &'a str,
    pub group_key: Option<&'a str>,
    pub dedupe_key: Option<&'a str>,
    pub primary_action: &'a str,
    pub lifecycle: &'a str,
    pub due_at: Option<Timestamp>,
    pub overflow: bool,
    /// The item's project (a soft reference, ADR-0112).
    pub project_id: Option<Uuid>,
    pub now: Timestamp,
}

/// Records that an occurrence was processed. `false`: it already was (a replay).
pub(crate) async fn insert_occurrence(
    tx: &mut Tx,
    event_id: Uuid,
    recipient_id: Uuid,
    type_id: &str,
    subject_id: Option<Uuid>,
    at: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query!(
        "INSERT INTO shell.inbox_occurrence (event_id, recipient_id, type_id, subject_id, at) \
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        event_id,
        recipient_id,
        type_id,
        subject_id,
        at,
    )
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Points an occurrence at the item that carries it.
pub(crate) async fn link_occurrence(
    tx: &mut Tx,
    event_id: Uuid,
    recipient_id: Uuid,
    type_id: &str,
    item_id: Uuid,
    folded: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE shell.inbox_occurrence SET item_id = $4, folded = $5 \
         WHERE event_id = $1 AND recipient_id = $2 AND type_id = $3",
        event_id,
        recipient_id,
        type_id,
        item_id,
        folded,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// What an occurrence did that was processed before: the item that carries it, and how.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct Done {
    /// The item; missing when the recipient got none.
    pub item_id: Option<Uuid>,
    pub folded: bool,
    /// Whether the item is there because of it.
    pub created: bool,
}

/// What the occurrence did for this recipient.
pub(crate) async fn done(
    tx: &mut Tx,
    event_id: Uuid,
    recipient_id: Uuid,
    type_id: &str,
) -> Result<Done, sqlx::Error> {
    sqlx::query_as(
        "SELECT o.item_id, o.folded, coalesce(i.created_at = o.at, false) AS created \
         FROM shell.inbox_occurrence o LEFT JOIN shell.inbox_item i ON i.id = o.item_id \
         WHERE o.event_id = $1 AND o.recipient_id = $2 AND o.type_id = $3",
    )
    .bind(event_id)
    .bind(recipient_id)
    .bind(type_id)
    .fetch_one(&mut **tx)
    .await
}

/// The open or snoozed item with this dedupe key, locked.
pub(crate) async fn lock_by_dedupe(
    tx: &mut Tx,
    recipient_id: Uuid,
    type_id: &str,
    dedupe_key: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    let row = sqlx::query!(
        "SELECT id FROM shell.inbox_item \
         WHERE recipient_id = $1 AND type_id = $2 AND dedupe_key = $3 \
           AND state IN ('open', 'snoozed') FOR UPDATE",
        recipient_id,
        type_id,
        dedupe_key,
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| r.id))
}

/// Whether another open or snoozed item holds this row's dedupe key. The target row is already
/// locked by the action. A concurrent insert can still win after this check; `restore` handles
/// precisely that unique violation as a domain conflict too.
pub(crate) async fn dedupe_holder(tx: &mut Tx, item: &ItemRow) -> Result<bool, sqlx::Error> {
    let Some(key) = item.dedupe_key.as_deref() else {
        return Ok(false);
    };
    let holder = sqlx::query!(
        "SELECT id FROM shell.inbox_item WHERE recipient_id = $1 AND type_id = $2 \
         AND dedupe_key = $3 AND state IN ('open', 'snoozed') AND id <> $4",
        item.recipient_id,
        item.type_id,
        key,
        item.id,
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(holder.is_some())
}

pub(crate) fn replaced() -> ShellError {
    ShellError::Conflict("a newer item replaced this one".to_owned())
}

/// Restores an item locked by the caller, clearing its one-step history in the same write.
/// A dedupe race aborts the transaction; the action must roll back all its writes and events.
pub(crate) async fn restore(
    tx: &mut Tx,
    id: Uuid,
    to_state: &str,
    until: Option<Timestamp>,
    seen_at: Option<Timestamp>,
    now: Timestamp,
) -> Result<bool, ShellError> {
    let result = sqlx::query!(
        "UPDATE shell.inbox_item SET state = $2, snoozed_until = $3, seen_at = $4, \
         updated_at = $5, version = version + 1, prior_state = NULL, \
         prior_snoozed_until = NULL, prior_seen_at = NULL WHERE id = $1 \
         AND (state IS DISTINCT FROM $2 OR snoozed_until IS DISTINCT FROM $3)",
        id,
        to_state,
        until,
        seen_at,
        now,
    )
    .execute(&mut **tx)
    .await;
    match result {
        Ok(done) => Ok(done.rows_affected() == 1),
        Err(sqlx::Error::Database(error))
            if error.code().as_deref() == Some("23505")
                && error.constraint() == Some("inbox_item_dedupe_idx") =>
        {
            Err(replaced())
        }
        Err(error) => Err(internal(error)),
    }
}

/// Updates an item a second occurrence with the same dedupe key refers to.
pub(crate) async fn update_for_dedupe(
    tx: &mut Tx,
    id: Uuid,
    title: &str,
    body_md: &str,
    due_at: Option<Timestamp>,
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE shell.inbox_item SET title = $2, body_md = $3, due_at = $4, updated_at = $5 \
         WHERE id = $1",
        id,
        title,
        body_md,
        due_at,
        now,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// How many items of the type the recipient got since `since` (overflow items excluded).
pub(crate) async fn count_created_since(
    tx: &mut Tx,
    recipient_id: Uuid,
    type_id: &str,
    since: Timestamp,
) -> Result<i64, sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT count(*) AS "count!" FROM shell.inbox_item
           WHERE recipient_id = $1 AND type_id = $2 AND created_at > $3 AND NOT overflow"#,
        recipient_id,
        type_id,
        since,
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.count)
}

/// The newest open item of the recipient and type about the same subject and group: where an
/// over-limit occurrence is folded.
pub(crate) async fn fold_target(
    tx: &mut Tx,
    recipient_id: Uuid,
    type_id: &str,
    subject_id: Option<Uuid>,
    group_key: Option<&str>,
) -> Result<Option<Uuid>, sqlx::Error> {
    let row = sqlx::query!(
        "SELECT id FROM shell.inbox_item \
         WHERE recipient_id = $1 AND type_id = $2 AND state = 'open' AND NOT overflow \
           AND subject_id IS NOT DISTINCT FROM $3 AND group_key IS NOT DISTINCT FROM $4 \
         ORDER BY created_at DESC, id DESC LIMIT 1",
        recipient_id,
        type_id,
        subject_id,
        group_key,
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| r.id))
}

/// Inserts an item. `None`: another item with the same dedupe key is open or snoozed (a race
/// lost to a concurrent producer).
pub(crate) async fn insert_item(
    tx: &mut Tx,
    item: &NewItem<'_>,
) -> Result<Option<Uuid>, sqlx::Error> {
    let row = sqlx::query!(
        "INSERT INTO shell.inbox_item \
           (id, recipient_id, type_id, class, severity, subject_ref, subject_id, source_ref, \
            source_event_id, actor, title, body_md, group_key, dedupe_key, primary_action, \
            lifecycle, state, due_at, overflow, created_at, updated_at, project_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, 'open', \
                 $17, $18, $19, $19, $20) \
         ON CONFLICT (recipient_id, type_id, dedupe_key) \
           WHERE state IN ('open', 'snoozed') AND dedupe_key IS NOT NULL DO NOTHING \
         RETURNING id",
        item.id,
        item.recipient_id,
        item.type_id,
        item.class,
        item.severity,
        item.subject_ref,
        item.subject_id,
        item.source_ref,
        item.source_event_id,
        item.actor,
        item.title,
        item.body_md,
        item.group_key,
        item.dedupe_key,
        item.primary_action,
        item.lifecycle,
        item.due_at,
        item.overflow,
        item.now,
        item.project_id,
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| r.id))
}

/// Resolves the open and snoozed condition items of `type_ids` about `subject_ref` that existed at
/// `now` (the event's time, so a replay never resolves an item raised after the event); returns
/// them.
pub(crate) async fn resolve_by_subject(
    tx: &mut Tx,
    type_ids: &[String],
    subject_ref: &str,
    reason: &str,
    now: Timestamp,
) -> Result<Vec<ItemRow>, sqlx::Error> {
    sqlx::query_as!(
        ItemRow,
        "UPDATE shell.inbox_item i SET state = 'resolved', resolved_reason = $3, \
                updated_at = $4, snoozed_until = NULL, version = i.version + 1, \
                prior_state = NULL, prior_snoozed_until = NULL, prior_seen_at = NULL \
         WHERE i.type_id = ANY($1) AND i.subject_ref = $2 AND i.lifecycle = 'condition' \
           AND i.state IN ('open', 'snoozed') AND i.created_at <= $4 \
         RETURNING i.id, i.recipient_id, i.type_id, i.class, i.severity, i.subject_ref, \
                   i.subject_id, i.source_ref, i.actor, i.title, i.body_md, i.group_key, \
                   i.dedupe_key, i.primary_action, i.lifecycle, i.state, i.snoozed_until, \
                   i.seen_at, i.due_at, i.resolved_reason, i.overflow, i.created_at, i.updated_at, \
                   i.version, i.prior_state, i.prior_snoozed_until, i.prior_seen_at",
        type_ids,
        subject_ref,
        reason,
        now,
    )
    .fetch_all(&mut **tx)
    .await
}

/// Resolves exactly the open and snoozed items of the type with this dedupe key; returns them.
pub(crate) async fn resolve_by_key(
    tx: &mut Tx,
    type_id: &str,
    dedupe_key: &str,
    reason: &str,
    now: Timestamp,
) -> Result<Vec<ItemRow>, sqlx::Error> {
    sqlx::query_as!(
        ItemRow,
        "UPDATE shell.inbox_item i SET state = 'resolved', resolved_reason = $3, \
                updated_at = $4, snoozed_until = NULL, version = i.version + 1, \
                prior_state = NULL, prior_snoozed_until = NULL, prior_seen_at = NULL \
         WHERE i.type_id = $1 AND i.dedupe_key = $2 AND i.state IN ('open', 'snoozed') \
         RETURNING i.id, i.recipient_id, i.type_id, i.class, i.severity, i.subject_ref, \
                   i.subject_id, i.source_ref, i.actor, i.title, i.body_md, i.group_key, \
                   i.dedupe_key, i.primary_action, i.lifecycle, i.state, i.snoozed_until, \
                   i.seen_at, i.due_at, i.resolved_reason, i.overflow, i.created_at, i.updated_at, \
                   i.version, i.prior_state, i.prior_snoozed_until, i.prior_seen_at",
        type_id,
        dedupe_key,
        reason,
        now,
    )
    .fetch_all(&mut **tx)
    .await
}

/// Marks an open or snoozed item done; `None` when it is in another state.
pub(crate) async fn mark_done(
    tx: &mut Tx,
    id: Uuid,
    now: Timestamp,
) -> Result<Option<ItemRow>, sqlx::Error> {
    sqlx::query_as!(
        ItemRow,
        "UPDATE shell.inbox_item i SET state = 'done', snoozed_until = NULL, \
                seen_at = COALESCE(i.seen_at, $2), updated_at = $2, version = i.version + 1, \
                prior_state = i.state, prior_snoozed_until = i.snoozed_until, \
                prior_seen_at = i.seen_at \
         WHERE i.id = $1 AND i.state IN ('open', 'snoozed') \
           AND (i.state IS DISTINCT FROM 'done' OR i.snoozed_until IS DISTINCT FROM NULL) \
         RETURNING i.id, i.recipient_id, i.type_id, i.class, i.severity, i.subject_ref, \
                   i.subject_id, i.source_ref, i.actor, i.title, i.body_md, i.group_key, \
                   i.dedupe_key, i.primary_action, i.lifecycle, i.state, i.snoozed_until, \
                   i.seen_at, i.due_at, i.resolved_reason, i.overflow, i.created_at, i.updated_at, \
                   i.version, i.prior_state, i.prior_snoozed_until, i.prior_seen_at",
        id,
        now,
    )
    .fetch_optional(&mut **tx)
    .await
}

/// Snoozes an open or snoozed item until `until`; `None` when it is in another state.
pub(crate) async fn mark_snoozed(
    tx: &mut Tx,
    id: Uuid,
    until: Timestamp,
    now: Timestamp,
) -> Result<Option<ItemRow>, sqlx::Error> {
    sqlx::query_as!(
        ItemRow,
        "UPDATE shell.inbox_item i SET state = 'snoozed', snoozed_until = $2, \
                seen_at = COALESCE(i.seen_at, $3), updated_at = $3, version = i.version + 1, \
                prior_state = i.state, prior_snoozed_until = i.snoozed_until, \
                prior_seen_at = i.seen_at \
         WHERE i.id = $1 AND i.state IN ('open', 'snoozed') \
           AND (i.state IS DISTINCT FROM 'snoozed' OR i.snoozed_until IS DISTINCT FROM $2) \
         RETURNING i.id, i.recipient_id, i.type_id, i.class, i.severity, i.subject_ref, \
                   i.subject_id, i.source_ref, i.actor, i.title, i.body_md, i.group_key, \
                   i.dedupe_key, i.primary_action, i.lifecycle, i.state, i.snoozed_until, \
                   i.seen_at, i.due_at, i.resolved_reason, i.overflow, i.created_at, i.updated_at, \
                   i.version, i.prior_state, i.prior_snoozed_until, i.prior_seen_at",
        id,
        until,
        now,
    )
    .fetch_optional(&mut **tx)
    .await
}

/// Clears `seen_at` (the item is unread again).
pub(crate) async fn clear_seen(tx: &mut Tx, id: Uuid, now: Timestamp) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE shell.inbox_item SET seen_at = NULL, updated_at = $2 WHERE id = $1",
        id,
        now,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Sets `seen_at` when it is not set.
pub(crate) async fn set_seen(tx: &mut Tx, id: Uuid, now: Timestamp) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE shell.inbox_item SET seen_at = $2 WHERE id = $1 AND seen_at IS NULL",
        id,
        now,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The snoozed items whose time has come, oldest first. Not locked: each is changed by a
/// guarded update of its own.
pub(crate) async fn due_snoozed(
    tx: &mut Tx,
    now: Timestamp,
    after: Option<(Timestamp, uuid::Uuid)>,
    limit: i64,
) -> Result<Vec<ItemRow>, sqlx::Error> {
    // Keyset pagination: `after` is the last row of the previous batch, so rows the job kept
    // snoozed are not selected again and cannot fill every batch.
    sqlx::query_as::<_, ItemRow>(
        "SELECT i.id, i.recipient_id, i.type_id, i.class, i.severity, i.subject_ref, \
                i.subject_id, i.source_ref, i.actor, i.title, i.body_md, i.group_key, \
                i.dedupe_key, i.primary_action, i.lifecycle, i.state, i.snoozed_until, \
                i.seen_at, i.due_at, i.resolved_reason, i.overflow, i.created_at, i.updated_at, \
                   i.version, i.prior_state, i.prior_snoozed_until, i.prior_seen_at \
         FROM shell.inbox_item i \
         WHERE i.state = 'snoozed' AND i.snoozed_until <= $1 \
           AND ($2::timestamptz IS NULL OR (i.snoozed_until, i.id) > ($2::timestamptz, $3::uuid)) \
         ORDER BY i.snoozed_until, i.id LIMIT $4",
    )
    .bind(now)
    .bind(after.map(|(at, _)| at))
    .bind(after.map(|(_, id)| id))
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
}

/// Brings a snoozed item back: open and unseen. `observed` is the row as the job read it; the
/// update applies only while the row is still exactly that (same deadline, same `updated_at`),
/// so a later snooze or any other change in between wins. `false`: it changed.
pub(crate) async fn reopen(
    tx: &mut Tx,
    observed: &ItemRow,
    now: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query!(
        "UPDATE shell.inbox_item SET state = 'open', snoozed_until = NULL, seen_at = NULL, \
                updated_at = $2, version = version + 1, \
                prior_state = NULL, prior_snoozed_until = NULL, prior_seen_at = NULL \
         WHERE id = $1 AND state = 'snoozed' AND snoozed_until <= $2 \
           AND snoozed_until IS NOT DISTINCT FROM $3 AND updated_at = $4",
        observed.id,
        now,
        observed.snoozed_until,
        observed.updated_at,
    )
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Resolves a snoozed item whose condition no longer holds; returns it. `observed` is the row as
/// the job read it before it asked the condition: the update applies only while the row is still
/// exactly that. `None`: it changed (a user or a newer snooze won).
pub(crate) async fn resolve_snoozed(
    tx: &mut Tx,
    observed: &ItemRow,
    reason: &str,
    now: Timestamp,
) -> Result<Option<ItemRow>, sqlx::Error> {
    sqlx::query_as!(
        ItemRow,
        "UPDATE shell.inbox_item i SET state = 'resolved', resolved_reason = $2, \
                snoozed_until = NULL, updated_at = $3, version = i.version + 1, \
                prior_state = NULL, prior_snoozed_until = NULL, prior_seen_at = NULL \
         WHERE i.id = $1 AND i.state = 'snoozed' \
           AND i.snoozed_until IS NOT DISTINCT FROM $4 AND i.updated_at = $5 \
         RETURNING i.id, i.recipient_id, i.type_id, i.class, i.severity, i.subject_ref, \
                   i.subject_id, i.source_ref, i.actor, i.title, i.body_md, i.group_key, \
                   i.dedupe_key, i.primary_action, i.lifecycle, i.state, i.snoozed_until, \
                   i.seen_at, i.due_at, i.resolved_reason, i.overflow, i.created_at, i.updated_at, \
                   i.version, i.prior_state, i.prior_snoozed_until, i.prior_seen_at",
        observed.id,
        reason,
        now,
        observed.snoozed_until,
        observed.updated_at,
    )
    .fetch_optional(&mut **tx)
    .await
}
