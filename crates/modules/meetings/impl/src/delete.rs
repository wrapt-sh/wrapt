//! Deleting a meeting (plan D10, MTG-FR-75, ADR-0045 §5 tombstone).
//!
//! `DELETE /api/v1/meetings/{key}` by the owner or an admin, and the same effect for a privacy
//! erasure in `Delete` mode, in one transaction: the content and every recording are purged (the
//! videos with a final reason, so none comes back), suggested tasks are withdrawn and accepted
//! tasks lose their excerpt (owed to Tasks until done), the graph entity loses its links, the
//! participants, the calendar links and the company links go, and the row stays as a tombstone
//! with its key, title, date, who deleted it and why. Playback grants end after the commit, before
//! the bytes. A legal hold on the meeting or one of its companies refuses the delete.

use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_graph::GraphError;
use wrapt_meetings_api::MeetingsError;
use wrapt_meetings_api::events::{MEETING_DELETED, MeetingDeletedV1};

use crate::access::{is_owner, unavailable};
use crate::deps::MeetingsDeps;
use crate::events::emit;
use crate::failure::Failure;
use crate::meeting::{self, MeetingRow};
use crate::purge::{purge_content, settle_tasks};
use crate::recordings::{PurgeReason, mark_media_revocation, meetings_held, settle_meeting};
use crate::write::{Need, Open, open, touch};

/// Why a meeting was deleted (`meeting.deletion_reason`).
pub(crate) const BY_OWNER: &str = "owner";
pub(crate) const BY_ADMIN: &str = "admin";
pub(crate) const BY_PRIVACY: &str = "privacy_request";

/// The REST delete: the owner or an admin, with the version; `LegalHold` while the meeting or one
/// of its companies is held.
pub(crate) async fn delete(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    expected: Option<Version>,
) -> Result<(), MeetingsError> {
    let Open { mut tx, row } = open(deps, cx, key, expected, Need::Edit).await?;
    let p = cx.principal();
    let admin = p.role == Role::Admin;
    if !(is_owner(p, &row) || admin) {
        return Err(MeetingsError::Forbidden);
    }
    let system = Ctx::system("meetings", deps.clock.clone());
    if meetings_held(deps, &system, &[row.id])
        .await
        .map_err(unavailable)?
    {
        return Err(MeetingsError::LegalHold);
    }
    let reason = if is_owner(p, &row) {
        BY_OWNER
    } else {
        BY_ADMIN
    };
    delete_in_tx(deps, &mut tx, cx, &row, reason)
        .await
        .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    settle_after(deps, row.id).await;
    Ok(())
}

/// What the delete does, in the caller's transaction (the meeting row is locked).
///
/// # Errors
/// A store, graph or event failure.
pub(crate) async fn delete_in_tx(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    row: &MeetingRow,
    reason: &str,
) -> Result<(), Failure> {
    let id = row.id;
    let now = cx.now();
    // Content, summaries, mentions with their links, action items (owed to Tasks) and every
    // recording, final.
    purge_content(deps, tx, cx, id, PurgeReason::Retention).await?;
    sqlx::query("DELETE FROM meetings.participant WHERE meeting_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM meetings.calendar_event_link WHERE meeting_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM meetings.meeting_company WHERE meeting_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    // The shares into other projects go with the meeting (PJ4S); the delete event follows.
    crate::share::clear_all(deps, tx, cx, id, false).await?;
    // The entity leaves the graph: `deleted`, then `purged`, which removes every link (attached,
    // meeting_with, discussed_in) and clears the title the graph shows.
    match deps.graph.delete(tx, id).await {
        Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
        Err(e) => return Err(e.into()),
    }
    match deps.graph.purge(tx, id).await {
        Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
        Err(e) => return Err(e.into()),
    }
    let actor = cx.actor().user_id().as_uuid();
    sqlx::query(
        "UPDATE meetings.meeting SET deleted_at = $2, deleted_by = $3, deletion_reason = $4, \
           purged_at = COALESCE(purged_at, $2), insights_state = 'none', \
           primary_capture_id = NULL, tasks_restrict_due_at = NULL WHERE id = $1",
    )
    .bind(id)
    .bind(now)
    .bind(actor)
    .bind(reason)
    .execute(&mut **tx)
    .await?;
    mark_media_revocation(tx, id, now).await?;
    touch(tx, cx, id).await?;
    let facts = meeting::facts(tx, id).await?;
    emit(
        deps,
        tx,
        &facts,
        MEETING_DELETED,
        &MeetingDeletedV1 {
            meeting_id: id,
            meeting_ref: facts.key(),
            deleted_by: actor,
            reason: reason.to_owned(),
        },
    )
    .await?;
    Ok(())
}

/// After the commit: ends the playback grants, pays the Files purges and tells Tasks what the
/// delete owes it. Failures stay owed for the recordings sweep.
pub(crate) async fn settle_after(deps: &MeetingsDeps, meeting: Uuid) {
    settle_meeting(deps, meeting).await;
    settle_tasks(deps, meeting).await;
}
