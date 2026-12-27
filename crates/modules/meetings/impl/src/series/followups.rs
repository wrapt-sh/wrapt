//! Follow-ups of a series (CC3 plan D12; MTG-FR-36, ADR-0043 "Context"): the previous
//! occurrence's open action items go into Pass A's context when that meeting's audience covers
//! this one's, the answer's `carried_over` entries are stored, and the meeting shows the
//! previous items with the AI's status and the task's status.

use std::collections::{BTreeMap, HashMap};

use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::principal::Principal;
use wrapt_db::Tx;
use wrapt_graph::Acl;
use wrapt_meetings_api::dto::FollowUp;
use wrapt_meetings_api::{ActionItemId, ActionTaskStatus, FollowUpStatus, MeetingsError};

use crate::access::{People, push_visible, unavailable};
use crate::acl::audience_covers;
use crate::failure::Failure;
use crate::insights::output::CarriedOut;
use crate::insights::prompt::PreviousItemFacts;
use crate::meeting::{self, MeetingRow};
use crate::process::spans::{spans_of, to_json};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

/// The most previous items shown to the model or on the page.
const MAX_ITEMS: i64 = 30;
const SORT_AT: &str = "COALESCE(m.actual_start, m.scheduled_start, m.created_at)";

/// An open action item of the previous occurrence.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct PrevItem {
    pub id: Uuid,
    pub meeting_number: i64,
    pub text: String,
    pub owner: Option<Uuid>,
    pub task_ref: Option<String>,
    pub task_status: Option<String>,
}

/// The occurrence before `row` in its series: the latest earlier one that has imported notes.
/// With `reader`, only one that reader may see.
async fn previous_meeting(
    tx: &mut Tx,
    row: &MeetingRow,
    reader: Option<&Principal>,
) -> Result<Option<MeetingRow>, MeetingsError> {
    let Some(series) = row.series_id else {
        return Ok(None);
    };
    let mut qb =
        QueryBuilder::<Postgres>::new("SELECT m.* FROM meetings.meeting m WHERE m.series_id = ");
    qb.push_bind(series).push(" AND m.id <> ").push_bind(row.id);
    // A series is one row across projects (PJ4 decision 4): a follow-up only ever comes from an
    // occurrence in this meeting's own project, so no other project's item leaks through it.
    qb.push(" AND m.project_id = ")
        .push_bind(row.project_id.unwrap_or(DEFAULT_PROJECT_ID));
    qb.push(
        " AND m.merged_into IS NULL AND m.deleted_at IS NULL AND m.purged_at IS NULL \
         AND m.record_decision <> 'skip' AND EXISTS (SELECT 1 FROM meetings.capture c \
           WHERE c.meeting_id = m.id AND c.status = 'imported')",
    );
    qb.push(format!(
        " AND ({SORT_AT}, m.id) < (COALESCE(\
           (SELECT COALESCE(c.actual_start, c.scheduled_start, c.created_at) \
            FROM meetings.meeting c WHERE c.id = "
    ))
    .push_bind(row.id)
    .push("), '-infinity'::timestamptz), ")
    .push_bind(row.id)
    .push(")");
    if let Some(p) = reader {
        qb.push(" AND ");
        push_visible(&mut qb, p, "m").map_err(|_| MeetingsError::Unavailable)?;
    }
    qb.push(format!(" ORDER BY {SORT_AT} DESC, m.id DESC LIMIT 1"));
    qb.build_query_as()
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)
}

/// The open items of `previous`: suggested or accepted, with no finished task.
async fn open_items(tx: &mut Tx, previous: &MeetingRow) -> Result<Vec<PrevItem>, MeetingsError> {
    sqlx::query_as(
        "SELECT a.id, $2::bigint AS meeting_number, a.text, a.suggested_owner_user_id AS owner, \
                a.task_ref, a.task_status \
         FROM meetings.action_item a WHERE a.meeting_id = $1 \
           AND a.state IN ('suggested', 'accepted') AND a.text <> '' \
           AND COALESCE(a.task_status, 'open') = 'open' \
         ORDER BY a.created_at, a.id LIMIT $3",
    )
    .bind(previous.id)
    .bind(previous.number)
    .bind(MAX_ITEMS)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)
}

/// What Pass A is told of the previous occurrence: its open items, only when its audience
/// covers this meeting's (the B6 rule of CC2a, as for entity keys).
pub(crate) async fn for_pass_a(
    tx: &mut Tx,
    row: &MeetingRow,
    acl: &Acl,
    names: &mut People<'_>,
) -> Result<Vec<PreviousItemFacts>, Failure> {
    let Some(previous) = previous_meeting(tx, row, None).await? else {
        return Ok(Vec::new());
    };
    let previous_acl = meeting::acl_from_db(tx, &previous).await?;
    if !audience_covers(&previous_acl, acl) {
        return Ok(Vec::new());
    }
    let items = open_items(tx, &previous).await?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let owner = match item.owner {
            Some(user) => Some(names.person(Some(user), "", None, true).await.name),
            None => None,
        };
        out.push(PreviousItemFacts {
            id: item.id.to_string(),
            text: item.text,
            owner,
            task: item
                .task_ref
                .map(|t| format!("{t} ({})", item.task_status.as_deref().unwrap_or("open"))),
        });
    }
    Ok(out)
}

/// Replaces the stored answer for `meeting` with `carried`; ids that no longer exist are skipped.
pub(crate) async fn store(
    tx: &mut Tx,
    meeting: Uuid,
    prompt_version: &str,
    carried: &[CarriedOut],
    times: &BTreeMap<i64, (i64, i64)>,
    now: wrapt_core::Timestamp,
) -> Result<(), Failure> {
    sqlx::query("DELETE FROM meetings.action_item_followup WHERE meeting_id = $1")
        .bind(meeting)
        .execute(&mut **tx)
        .await?;
    for c in carried {
        let Ok(previous) = c.previous_action_item_id.trim().parse::<Uuid>() else {
            continue;
        };
        sqlx::query(
            "INSERT INTO meetings.action_item_followup \
               (meeting_id, previous_action_item_id, status, evidence_spans, prompt_version, created_at) \
             SELECT $1, a.id, $3, $4, $5, $6 FROM meetings.action_item a WHERE a.id = $2 \
             ON CONFLICT (meeting_id, previous_action_item_id) DO NOTHING",
        )
        .bind(meeting)
        .bind(previous)
        .bind(c.status.as_str())
        .bind(to_json(&spans_of(&c.evidence, times)))
        .bind(prompt_version)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// The previous occurrence's open items as the reader sees them, with what the insights of this
/// meeting say became of each (null without insights).
pub(crate) async fn view(
    tx: &mut Tx,
    reader: &Principal,
    row: &MeetingRow,
    people: &mut People<'_>,
) -> Result<Vec<FollowUp>, MeetingsError> {
    let Some(previous) = previous_meeting(tx, row, Some(reader)).await? else {
        return Ok(Vec::new());
    };
    let items = open_items(tx, &previous).await?;
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<Uuid> = items.iter().map(|i| i.id).collect();
    let said: HashMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT previous_action_item_id, status FROM meetings.action_item_followup \
         WHERE meeting_id = $1 AND previous_action_item_id = ANY($2)",
    )
    .bind(row.id)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?
    .into_iter()
    .collect();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let owner = match item.owner {
            Some(user) => Some(people.person(Some(user), "", None, true).await),
            None => None,
        };
        let task_status = item.task_ref.as_ref().map(|_| {
            item.task_status
                .as_deref()
                .and_then(ActionTaskStatus::parse)
                .unwrap_or(ActionTaskStatus::Open)
        });
        out.push(FollowUp {
            action_item_id: ActionItemId::from_uuid(item.id),
            meeting: format!("M-{}", item.meeting_number),
            text: item.text,
            owner,
            ai_status: said.get(&item.id).and_then(|s| FollowUpStatus::parse(s)),
            task_ref: item.task_ref,
            task_status,
        });
    }
    Ok(out)
}
