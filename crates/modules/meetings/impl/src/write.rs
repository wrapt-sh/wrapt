//! The edits of the Meetings REST API (plan D11, D13, D16, D17): title, category and visibility,
//! the summary, speakers, decisions and action items, and "accept all". Every searchable change
//! bumps the meeting's version and emits `meetings.meeting.updated` with field names only.
//! Agents get no writes in M0.

use serde_json::json;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};
use wrapt_graph::EntityMetaPatch;
use wrapt_meetings_api::dto::{
    AcceptAllResult, AcceptedItem, MeetingDetail, PatchActionItem, PatchDecision, PatchMeeting,
    PatchSpeaker, PatchSummary,
};
use wrapt_meetings_api::events::{MEETING_ACL_CHANGED, MeetingAclChangedV1};
use wrapt_meetings_api::{ActionItemId, DecisionId, MeetingVisibility, MeetingsError};
use wrapt_tasks_api::{AcceptSuggestion, TaskPatch, TasksError};

use crate::SCHEMA;
use crate::access::{
    check_version, facts_for, load_visible, require_edit, require_owner, unavailable,
};
use crate::deps::MeetingsDeps;
use crate::events::{emit, emit_updated};
use crate::failure::Failure;
use crate::meeting::{self, MeetingRow, privacy_of};
use crate::read;
use crate::settings::ensure_enabled;

/// The longest title the graph and the column accept.
const MAX_TITLE: usize = 255;
/// The most Markdown a summary edit may carry.
const MAX_SUMMARY_BYTES: usize = 100 * 1024;
const MAX_TEXT: usize = 2000;
const MAX_NAME: usize = 80;
const MAX_REASON: usize = 500;

pub(crate) fn invalid(pointer: &str, code: &str, message: &str) -> MeetingsError {
    MeetingsError::Invalid(vec![wrapt_core::FieldError::new(pointer, code, message)])
}

/// Who may do a write.
#[derive(Clone, Copy)]
pub(crate) enum Need {
    /// Anyone who may edit the meeting.
    Edit,
    /// The meeting owner.
    Owner,
}

/// An open write: the transaction and the locked meeting row.
pub(crate) struct Open {
    pub tx: Tx,
    pub row: MeetingRow,
}

/// Checks the switch, loads and locks the meeting, and checks rights and version, in that order.
pub(crate) async fn open(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    expected: Option<Version>,
    need: Need,
) -> Result<Open, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let row = lock_in(deps, &mut tx, cx, key, expected, need).await?;
    Ok(Open { tx, row })
}

/// [`open`] in a transaction the caller already holds (the apply handler's, which also holds the
/// ledger row): loads and locks the meeting, and checks rights and version. The caller checks the
/// switch.
pub(crate) async fn lock_in(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    key: &str,
    expected: Option<Version>,
    need: Need,
) -> Result<MeetingRow, MeetingsError> {
    let p = cx.principal();
    let row = load_visible(tx, p, key, true).await?;
    let facts = facts_for(deps, p, &row).await?;
    match need {
        Need::Edit => require_edit(p, &row, &facts)?,
        Need::Owner => require_owner(p, &row, &facts)?,
    }
    check_version(&row, expected)?;
    Ok(row)
}

/// Bumps the meeting's version and records who changed it.
pub(crate) async fn touch(tx: &mut Tx, cx: &Ctx, id: Uuid) -> Result<(), Failure> {
    let actor = cx.actor();
    sqlx::query(
        "UPDATE meetings.meeting SET version = version + 1, updated_at = $2, updated_by = $3, \
         updated_via = $4, crm_fact_version = crm_fact_version + 1 WHERE id = $1",
    )
    .bind(id)
    .bind(cx.now())
    .bind(actor.user_id().as_uuid())
    .bind(serde_json::to_value(actor).map_err(|_| Failure::Invalid("actor"))?)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn feedback(
    tx: &mut Tx,
    cx: &Ctx,
    meeting: Uuid,
    kind: &str,
    subject: Option<Uuid>,
    action: &str,
    reason: Option<&str>,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO meetings.feedback \
           (id, meeting_id, subject_kind, subject_id, action, reason, user_id, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(Uuid::now_v7())
    .bind(meeting)
    .bind(kind)
    .bind(subject)
    .bind(action)
    .bind(reason)
    .bind(cx.actor().user_id().as_uuid())
    .bind(cx.now())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Commits and returns the meeting as the caller now sees it.
async fn finish(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    tx: Tx,
) -> Result<MeetingDetail, MeetingsError> {
    tx.commit().await.map_err(unavailable)?;
    read::get(deps, cx, key).await
}

fn trimmed(value: &str, pointer: &str, max: usize, what: &str) -> Result<String, MeetingsError> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > max {
        return Err(invalid(
            pointer,
            "invalid_length",
            &format!("The {what} must have 1 to {max} characters."),
        ));
    }
    Ok(value.to_owned())
}

// ---- the meeting -----------------------------------------------------------------------------

pub(crate) async fn update_meeting(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    patch: PatchMeeting,
    expected: Option<Version>,
) -> Result<MeetingDetail, MeetingsError> {
    let title = checked_patch(&patch)?;
    let Open { mut tx, row } = open(deps, cx, key, expected, Need::Edit).await?;
    let id = row.id;
    let patched = patch_in(deps, cx, &mut tx, &row, title, &patch).await?;

    if !patched.changed {
        // Nothing differs from what is stored: no new version, no event.
        tx.rollback().await.map_err(unavailable)?;
        let detail = read::get(deps, cx, key).await;
        patched.after_commit(deps, id, false).await?;
        return detail;
    }
    let detail = match finish(deps, cx, key, tx).await {
        // The owner made it private and does not hold the class: they get the metadata only.
        Err(MeetingsError::NotFound) if patched.restrict => {
            read::metadata_only(deps, cx, key).await
        }
        other => other,
    };
    patched.after_commit(deps, id, true).await?;
    detail
}

/// Checks a meeting patch and returns the trimmed title it carries.
pub(crate) fn checked_patch(patch: &PatchMeeting) -> Result<Option<String>, MeetingsError> {
    if patch.title.is_none() && patch.category.is_none() && patch.visibility.is_none() {
        return Err(invalid(
            "/",
            "empty_patch",
            "Name at least one field to change.",
        ));
    }
    patch
        .title
        .as_deref()
        .map(|t| trimmed(t, "/title", MAX_TITLE, "title"))
        .transpose()
}

/// What a patch did, and what is owed after the commit.
pub(crate) struct Patched {
    /// Whether anything was stored (a version was taken).
    pub changed: bool,
    /// Whether the visibility moved.
    moved: bool,
    /// Whether derived tasks are narrowed after the commit.
    pub restrict: bool,
}

impl Patched {
    /// The work that follows the commit: playback grants issued under the old audience end, and
    /// derived tasks are narrowed (the persisted obligation is the guarantee, this the fast path).
    pub(crate) async fn after_commit(
        &self,
        deps: &MeetingsDeps,
        id: Uuid,
        committed: bool,
    ) -> Result<(), MeetingsError> {
        if committed && self.moved {
            // Playback grants issued under the old audience end now.
            crate::recordings::revoke_media(deps, id).await;
        }
        if self.restrict {
            crate::derived::restrict_derived_tasks(deps, id).await?;
        }
        Ok(())
    }
}

/// Applies a checked meeting patch to the locked `row` in the caller's transaction.
pub(crate) async fn patch_in(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    row: &MeetingRow,
    title: Option<String>,
    patch: &PatchMeeting,
) -> Result<Patched, MeetingsError> {
    let p = cx.principal();
    let id = row.id;
    let mut fields: Vec<&str> = Vec::new();

    if let Some(title) = title
        && title != row.title
    {
        sqlx::query("UPDATE meetings.meeting SET title = $2 WHERE id = $1")
            .bind(id)
            .bind(&title)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        deps.graph
            .update_entity(
                tx,
                id,
                EntityMetaPatch {
                    title: Some(title),
                    chip_state: None,
                    acl: None,
                },
            )
            .await
            .map_err(unavailable)?;
        fields.push("title");
    }
    if let Some(category) = patch.category {
        if row.kind != "internal" {
            return Err(invalid(
                "/category",
                "external_meeting",
                "Only internal meetings have a category.",
            ));
        }
        if row.category != category.as_str() || !row.category_manual {
            sqlx::query(
                "UPDATE meetings.meeting SET category = $2, category_manual = true WHERE id = $1",
            )
            .bind(id)
            .bind(category.as_str())
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
            fields.push("category");
        }
    }

    let mut restrict = false;
    let mut moved = false;
    if let Some(target) = patch.visibility {
        require_owner(p, row, &facts_for(deps, p, row).await?)?;
        let current = privacy_of(row.is_private());
        if target != current {
            change_visibility(deps, cx, tx, row, target).await?;
            moved = true;
            restrict = target == MeetingVisibility::Private;
        } else if target == MeetingVisibility::Private {
            // Asking again for private repeats the restriction of derived tasks (idempotent).
            restrict = true;
        }
    }

    if fields.is_empty() && !moved {
        return Ok(Patched {
            changed: false,
            moved,
            restrict,
        });
    }
    touch(tx, cx, id).await.map_err(unavailable)?;
    if !fields.is_empty() {
        emit_updated(deps, tx, id, &fields)
            .await
            .map_err(unavailable)?;
    }
    Ok(Patched {
        changed: true,
        moved,
        restrict,
    })
}

/// Owner-only: moves the meeting between standard and private in the caller's transaction (plan
/// D11): the privacy columns, the one ACL function through the graph, `acl_changed` and an audit
/// entry. Derived tasks are narrowed by the caller after the commit.
async fn change_visibility(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    row: &MeetingRow,
    target: MeetingVisibility,
) -> Result<(), MeetingsError> {
    let id = row.id;
    let private = target == MeetingVisibility::Private;
    // A private meeting is never sent to a model without an EU route; one that was ready for
    // processing waits, and one that waited is released.
    sqlx::query(
        "UPDATE meetings.meeting SET privacy = $2, privacy_manual = true, \
         insights_state = CASE \
           WHEN $3 AND insights_state IN ('none', 'queued', 'running', 'failed') THEN 'waiting_eu_route' \
           WHEN NOT $3 AND insights_state = 'waiting_eu_route' THEN 'none' \
           ELSE insights_state END \
         WHERE id = $1",
    )
    .bind(id)
    .bind(target.as_str())
    .bind(private)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    meeting::refresh_acl(deps, tx, id)
        .await
        .map_err(unavailable)?;
    if private && meeting::has_content(tx, id).await.map_err(unavailable)? {
        // Persisted with the change: the call after the commit is the fast path, the job the
        // guarantee.
        crate::derived::owe_restriction(deps, tx, cx, id)
            .await
            .map_err(unavailable)?;
    }
    if !private {
        meeting::start_process(deps, tx, cx, id, "visibility")
            .await
            .map_err(unavailable)?;
    }
    let facts = meeting::facts(tx, id).await.map_err(unavailable)?;
    emit(
        deps,
        tx,
        &facts,
        MEETING_ACL_CHANGED,
        &MeetingAclChangedV1 {
            meeting_id: id,
            meeting: row.key(),
            from: privacy_of(row.is_private()),
            to: target,
            changed_by: cx.actor().user_id().as_uuid(),
            kind: facts.kind,
        },
    )
    .await
    .map_err(unavailable)?;
    audit::record(
        tx,
        AuditDraft::new(
            AuditCategory::Security,
            "meetings.visibility_changed",
            AuditOutcome::Success,
        )
        .subject(
            row.key()
                .parse::<Ref>()
                .map_err(|_| MeetingsError::Unavailable)?,
            id,
        )
        .details(json!({"to": target.as_str()})),
    )
    .await
    .map_err(unavailable)?;
    Ok(())
}

// ---- summary and speakers --------------------------------------------------------------------

pub(crate) async fn edit_summary(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    patch: PatchSummary,
    expected: Option<Version>,
) -> Result<MeetingDetail, MeetingsError> {
    if patch.markdown.trim().is_empty() || patch.markdown.len() > MAX_SUMMARY_BYTES {
        return Err(invalid(
            "/markdown",
            "invalid_length",
            "The summary must have text and at most 100 KiB.",
        ));
    }
    let Open { mut tx, row } = open(deps, cx, key, expected, Need::Edit).await?;
    let id = row.id;
    let capture: Option<Uuid> = match row.primary_capture_id {
        Some(c) => sqlx::query_scalar(
            "SELECT id FROM meetings.capture WHERE id = $1 AND (status = 'imported' OR content_kept)",
        )
        .bind(c)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?,
        None => None,
    };
    let Some(capture) = capture else {
        return Err(MeetingsError::Conflict(
            "The meeting has no summary to edit.".into(),
        ));
    };
    sqlx::query(
        "UPDATE meetings.capture SET summary_edited_md = $2, summary_edited_by = $3, \
         summary_edited_at = $4, updated_at = $4 WHERE id = $1",
    )
    .bind(capture)
    .bind(&patch.markdown)
    .bind(cx.actor().user_id().as_uuid())
    .bind(cx.now())
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    feedback(&mut tx, cx, id, "summary", Some(capture), "edited", None)
        .await
        .map_err(unavailable)?;
    touch(&mut tx, cx, id).await.map_err(unavailable)?;
    emit_updated(deps, &mut tx, id, &["summary"])
        .await
        .map_err(unavailable)?;
    finish(deps, cx, key, tx).await
}

pub(crate) async fn rename_speaker(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    speaker: Uuid,
    patch: PatchSpeaker,
    expected: Option<Version>,
) -> Result<MeetingDetail, MeetingsError> {
    let name = match patch.display_name.flatten() {
        Some(n) if !n.trim().is_empty() => Some(trimmed(&n, "/display_name", MAX_NAME, "name")?),
        _ => None,
    };
    let Open { mut tx, row } = open(deps, cx, key, expected, Need::Owner).await?;
    let id = row.id;
    let found: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT sp.rule, sp.participant_id FROM meetings.transcript_speaker sp \
         JOIN meetings.transcript t ON t.id = sp.transcript_id \
         WHERE sp.id = $1 AND t.meeting_id = $2 AND t.is_current",
    )
    .bind(speaker)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some((rule, participant)) = found else {
        return Err(MeetingsError::NotFound);
    };
    if rule != "label" || participant.is_some() {
        return Err(MeetingsError::Conflict(
            "Only an anonymous speaker label can be renamed.".into(),
        ));
    }
    sqlx::query("UPDATE meetings.transcript_speaker SET display_override = $2 WHERE id = $1")
        .bind(speaker)
        .bind(&name)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    touch(&mut tx, cx, id).await.map_err(unavailable)?;
    emit_updated(deps, &mut tx, id, &["speaker"])
        .await
        .map_err(unavailable)?;
    finish(deps, cx, key, tx).await
}

// ---- decisions -------------------------------------------------------------------------------

async fn lock_decision(
    tx: &mut Tx,
    meeting: Uuid,
    decision: DecisionId,
) -> Result<String, MeetingsError> {
    let state: Option<String> = sqlx::query_scalar(
        "SELECT state FROM meetings.decision WHERE id = $1 AND meeting_id = $2 AND text <> '' \
         FOR UPDATE",
    )
    .bind(decision.as_uuid())
    .bind(meeting)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    state.ok_or(MeetingsError::NotFound)
}

pub(crate) async fn edit_decision(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    decision: DecisionId,
    patch: PatchDecision,
    expected: Option<Version>,
) -> Result<MeetingDetail, MeetingsError> {
    let text = trimmed(&patch.text, "/text", MAX_TEXT, "decision")?;
    let Open { mut tx, row } = open(deps, cx, key, expected, Need::Edit).await?;
    let id = row.id;
    if lock_decision(&mut tx, id, decision).await? != "active" {
        return Err(MeetingsError::Conflict(
            "Only an active decision can be edited.".into(),
        ));
    }
    sqlx::query(
        "UPDATE meetings.decision SET text = $2, edited = true, updated_at = $3 WHERE id = $1",
    )
    .bind(decision.as_uuid())
    .bind(&text)
    .bind(cx.now())
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    feedback(
        &mut tx,
        cx,
        id,
        "decision",
        Some(decision.as_uuid()),
        "edited",
        None,
    )
    .await
    .map_err(unavailable)?;
    touch(&mut tx, cx, id).await.map_err(unavailable)?;
    emit_updated(deps, &mut tx, id, &["decision"])
        .await
        .map_err(unavailable)?;
    finish(deps, cx, key, tx).await
}

pub(crate) async fn dismiss_decision(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    decision: DecisionId,
    reason: Option<String>,
    expected: Option<Version>,
) -> Result<MeetingDetail, MeetingsError> {
    let reason = match reason.as_deref().map(str::trim) {
        Some("") | None => None,
        Some(r) => Some(trimmed(r, "/reason", MAX_REASON, "reason")?),
    };
    let Open { mut tx, row } = open(deps, cx, key, expected, Need::Edit).await?;
    let id = row.id;
    if lock_decision(&mut tx, id, decision).await? != "active" {
        return Err(MeetingsError::Conflict(
            "Only an active decision can be dismissed.".into(),
        ));
    }
    sqlx::query(
        "UPDATE meetings.decision SET state = 'dismissed', dismiss_reason = $2, updated_at = $3 \
         WHERE id = $1",
    )
    .bind(decision.as_uuid())
    .bind(&reason)
    .bind(cx.now())
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    feedback(
        &mut tx,
        cx,
        id,
        "decision",
        Some(decision.as_uuid()),
        "dismissed",
        reason.as_deref(),
    )
    .await
    .map_err(unavailable)?;
    touch(&mut tx, cx, id).await.map_err(unavailable)?;
    emit_updated(deps, &mut tx, id, &["decision"])
        .await
        .map_err(unavailable)?;
    finish(deps, cx, key, tx).await
}

// ---- action items ----------------------------------------------------------------------------

/// What Tasks answered, as the service reports it.
fn from_tasks(e: TasksError) -> MeetingsError {
    match e {
        TasksError::Forbidden => MeetingsError::Forbidden,
        TasksError::Invalid(errors) => MeetingsError::Invalid(errors),
        TasksError::Conflict(message) => MeetingsError::Conflict(message),
        TasksError::SuggestionEdited => MeetingsError::Conflict(
            "A person has edited the suggested task; change it in Tasks.".into(),
        ),
        TasksError::Disabled => MeetingsError::Disabled,
        other => {
            tracing::warn!(error = %other, "Tasks did not answer an action item edit");
            MeetingsError::Unavailable
        }
    }
}

pub(crate) async fn edit_action_item(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    item: ActionItemId,
    patch: PatchActionItem,
    expected: Option<Version>,
) -> Result<MeetingDetail, MeetingsError> {
    if patch.text.is_none() && patch.owner_id.is_none() && patch.due_date.is_none() {
        return Err(invalid(
            "/",
            "empty_patch",
            "Name at least one field to change.",
        ));
    }
    let text = patch
        .text
        .as_deref()
        .map(|t| trimmed(t, "/text", MAX_TEXT, "text"))
        .transpose()?;
    let Open { mut tx, row } = open(deps, cx, key, expected, Need::Edit).await?;
    let id = row.id;
    let found: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT state, task_ref FROM meetings.action_item \
         WHERE id = $1 AND meeting_id = $2 AND text <> '' FOR UPDATE",
    )
    .bind(item.as_uuid())
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some((state, task_ref)) = found else {
        return Err(MeetingsError::NotFound);
    };
    if state != "suggested" {
        return Err(MeetingsError::Conflict(
            "Only a suggestion can be edited here; change an accepted task in Tasks.".into(),
        ));
    }

    // The person's own edit of the task: Tasks authorizes it and records a human edit, which
    // later regenerations respect (plan D17).
    if let Some(task) = &task_ref {
        let tasks_patch = TaskPatch {
            title: text.clone(),
            due_date: patch.due_date,
            assignee_id: patch.owner_id,
            ..TaskPatch::default()
        };
        if let Some(tasks) = deps.tasks_service() {
            match tasks.update(cx, task, tasks_patch, None).await {
                Ok(_) | Err(TasksError::NotFound) => {}
                Err(e) => return Err(from_tasks(e)),
            }
        } else {
            // Tasks is not enabled (PL5): the item's own edit still lands.
            tracing::info!("Tasks is unavailable; the task of an edited suggestion is not updated");
        }
    }

    let mut edited: Vec<&str> = Vec::new();
    if let Some(text) = &text {
        sqlx::query("UPDATE meetings.action_item SET text = $2 WHERE id = $1")
            .bind(item.as_uuid())
            .bind(text)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        edited.push("text");
    }
    if let Some(owner) = patch.owner_id {
        sqlx::query(
            "UPDATE meetings.action_item SET suggested_owner_user_id = $2, owner_basis = 'manual' \
             WHERE id = $1",
        )
        .bind(item.as_uuid())
        .bind(owner.map(|u| u.as_uuid()))
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        edited.push("owner");
    }
    if let Some(due) = patch.due_date {
        sqlx::query(
            "UPDATE meetings.action_item SET due_date = $2, due_phrase = NULL WHERE id = $1",
        )
        .bind(item.as_uuid())
        .bind(due)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        edited.push("due");
    }
    let edited: Vec<String> = edited.into_iter().map(str::to_owned).collect();
    sqlx::query(
        "UPDATE meetings.action_item SET updated_at = $2, edited_fields = \
         (SELECT COALESCE(array_agg(DISTINCT f ORDER BY f), '{}') \
          FROM unnest(edited_fields || $3::text[]) f) WHERE id = $1",
    )
    .bind(item.as_uuid())
    .bind(cx.now())
    .bind(&edited)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    feedback(
        &mut tx,
        cx,
        id,
        "action_item",
        Some(item.as_uuid()),
        "edited",
        None,
    )
    .await
    .map_err(unavailable)?;
    touch(&mut tx, cx, id).await.map_err(unavailable)?;
    emit_updated(deps, &mut tx, id, &["action_item"])
        .await
        .map_err(unavailable)?;
    finish(deps, cx, key, tx).await
}

pub(crate) async fn accept_all(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    expected: Option<Version>,
) -> Result<AcceptAllResult, MeetingsError> {
    // Accepting is Tasks' work: without Tasks (PL5) the route answers Unavailable.
    let Some(tasks) = deps.tasks_service() else {
        return Err(MeetingsError::Unavailable);
    };
    let Open { mut tx, row } = open(deps, cx, key, expected, Need::Edit).await?;
    let id = row.id;
    let suggestions: Vec<(Uuid, Option<String>, i32)> = sqlx::query_as(
        "SELECT id, task_ref, cardinality(edited_fields) FROM meetings.action_item \
         WHERE meeting_id = $1 AND state = 'suggested' AND text <> '' \
         ORDER BY created_at, id FOR UPDATE",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let mut accepted = Vec::new();
    let mut skipped = 0_u32;
    for (item, task_ref, edits) in suggestions {
        let Some(task) = task_ref.filter(|_| edits == 0) else {
            skipped += 1;
            continue;
        };
        match tasks
            .accept(cx, &task, AcceptSuggestion::default(), None)
            .await
        {
            Ok(_) => {
                sqlx::query(
                    "UPDATE meetings.action_item SET state = 'accepted', updated_at = $2 WHERE id = $1",
                )
                .bind(item)
                .bind(cx.now())
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                accepted.push(AcceptedItem {
                    item_id: ActionItemId::from_uuid(item),
                    task_ref: task,
                });
            }
            Err(e) => {
                tracing::info!(error = %e, "Tasks did not accept a suggestion for acceptAll");
                skipped += 1;
            }
        }
    }
    if accepted.is_empty() {
        tx.rollback().await.map_err(unavailable)?;
    } else {
        touch(&mut tx, cx, id).await.map_err(unavailable)?;
        emit_updated(deps, &mut tx, id, &["action_item"])
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
    }
    Ok(AcceptAllResult { accepted, skipped })
}
