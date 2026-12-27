//! `tasks_suggest` (plan D9, D10, D13, C1): the internal-side action items that have no task yet
//! become suggested tasks in Tasks; reprocessing owes Tasks an update or a withdrawal for the
//! items it changed (`c1_pending`). Every call is made as the Meetings system actor and is safe
//! to repeat: `create` carries an idempotency key, and the other two clear their flag only once
//! Tasks has answered. A private meeting's tasks are restricted to its internal participants and
//! carry no excerpt (D10, D11).

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::refs::Anchor;
use wrapt_core::{Ctx, Date};
use wrapt_db::Tx;
use wrapt_jobs::{Next, StepError};
use wrapt_tasks_api::{
    CancelReason, CreateTask, DismissSuggestion, Mode, SourceInput, SuggestionPatch,
    TaskVisibility, TasksError,
};

use super::spans::from_json;
use super::{Cx, Gate, fail, gate};
use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::meeting::{self, MeetingRow};

const MAX_EXCERPT: usize = 500;
const MAX_TITLE: usize = 255;

pub(crate) async fn run(deps: &MeetingsDeps, cx: &mut Cx) -> Result<Next, StepError> {
    let data = cx.data().clone();
    let ctx = cx.ctx().clone();
    if matches!(gate(deps, &ctx, &data).await?, Gate::Stale) {
        return Ok(Next::Complete);
    }
    let system = Ctx::system("meetings", deps.clock.clone());
    sync(deps, &system, data.meeting_id).await.map_err(fail)?;
    Ok(Next::Goto("search_publish"))
}

/// Sends what Tasks is owed for `meeting_id` (the step's work, also for retries and tools).
pub(crate) async fn sync(
    deps: &MeetingsDeps,
    system: &Ctx,
    meeting_id: Uuid,
) -> Result<(), Failure> {
    if deps.tasks_service().is_none() {
        // Tasks is not enabled (PL5): nothing is sent; the items keep what they owe.
        tracing::info!("Tasks is unavailable; the suggested tasks are skipped");
        return Ok(());
    }
    let plan = read(deps, system, meeting_id).await?;
    for item in &plan.items {
        match (&item.task_ref, item.pending.as_deref()) {
            (None, _) => create(deps, system, &plan, item).await?,
            (Some(task), Some("update")) => update(deps, system, &plan, item, task).await?,
            (Some(task), Some("dismiss")) => dismiss(deps, system, &plan, item, task).await?,
            (Some(task), Some("clear")) => clear(deps, system, item, task).await?,
            _ => {}
        }
    }
    Ok(())
}

/// What one item needs, read once.
struct Item {
    id: Uuid,
    text: String,
    owner: Option<Uuid>,
    due_date: Option<String>,
    due_phrase: Option<String>,
    kind_hint: Option<String>,
    anchor: Option<String>,
    excerpt: Option<String>,
    provenance: Value,
    task_ref: Option<String>,
    pending: Option<String>,
    basis: Option<String>,
    confidence: Option<f64>,
}

/// The least owner confidence at which a series that creates tasks on its own does so
/// (MTG-FR-47).
const AUTO_CREATE_CONFIDENCE: f64 = 0.9;

impl Item {
    /// A clear owner: a commitment or a named assignment, at high confidence (MTG-FR-47).
    fn clear_owner(&self) -> bool {
        self.owner.is_some()
            && matches!(
                self.basis.as_deref(),
                Some("self_commitment" | "assigned_by_name")
            )
            && self.confidence.is_some_and(|c| c >= AUTO_CREATE_CONFIDENCE)
    }
}

/// Where the tasks of a meeting's action items belong (ADR-0112, PJ4 plan decisions 6 and 12;
/// FU1): the meeting's own project, sent as `CreateTask.project` and never as the Threads
/// `CreateTask.project_id`. It is set once on the request, so the suggest, automatic-create and
/// fallback paths all carry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskTarget {
    /// The meeting's project; null before the backfill (the request then names none, as before).
    pub project: Option<Uuid>,
}

impl TaskTarget {
    /// Puts the target on a task request.
    fn apply(self, input: &mut CreateTask) {
        input.project = self.project.map(|p| p.to_string());
    }
}

/// The target of the tasks made from `meeting_id`'s action items.
///
/// # Errors
/// [`wrapt_meetings_api::MeetingsError::Unavailable`] when the store does not answer, and
/// `NotFound` when there is no such meeting.
pub async fn task_target(
    deps: &MeetingsDeps,
    meeting_id: Uuid,
) -> Result<TaskTarget, wrapt_meetings_api::MeetingsError> {
    let system = Ctx::system("meetings", deps.clock.clone());
    let mut tx = Tx::begin(&deps.db, SCHEMA, &system)
        .await
        .map_err(|_| wrapt_meetings_api::MeetingsError::Unavailable)?;
    let row = meeting::load(&mut tx, meeting_id, false).await;
    tx.rollback()
        .await
        .map_err(|_| wrapt_meetings_api::MeetingsError::Unavailable)?;
    row.map(|r| TaskTarget {
        project: r.project_id,
    })
    .map_err(|_| wrapt_meetings_api::MeetingsError::NotFound)
}

struct Plan {
    key: String,
    /// Where the tasks go (the seam for Tasks' platform project).
    target: TaskTarget,
    title: String,
    private: bool,
    /// Items with a clear owner become tasks without a suggestion: the meeting is internal and
    /// standard and its series creates tasks on its own (MTG-FR-47).
    auto_create: bool,
    /// The meeting was skipped or purged: its excerpts must leave Tasks (plan D12).
    purged: bool,
    owner: Option<Uuid>,
    participants: Vec<Uuid>,
    /// The primary matched company's key, when the meeting has one (A1-9).
    company: Option<String>,
    items: Vec<Item>,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    text: String,
    suggested_owner_user_id: Option<Uuid>,
    due_date: Option<String>,
    due_phrase: Option<String>,
    kind_hint: Option<String>,
    evidence_spans: Value,
    task_ref: Option<String>,
    c1_pending: Option<String>,
    origin_run_id: Option<Uuid>,
    owner_basis: Option<String>,
    owner_confidence: Option<f64>,
}

async fn read(deps: &MeetingsDeps, system: &Ctx, meeting_id: Uuid) -> Result<Plan, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, system).await?;
    let plan = read_in(&mut tx, meeting_id).await;
    tx.rollback().await?;
    plan
}

async fn read_in(tx: &mut Tx, meeting_id: Uuid) -> Result<Plan, Failure> {
    let row: MeetingRow = meeting::load(tx, meeting_id, false).await?;
    let private = row.is_private();
    let participants: Vec<Uuid> = meeting::internal_users(tx, meeting_id)
        .await?
        .into_iter()
        .map(|u| u.as_uuid())
        .collect();
    let company: Option<String> = sqlx::query_scalar(
        "SELECT company_ref FROM meetings.meeting_company \
         WHERE meeting_id = $1 AND is_primary ORDER BY company_ref LIMIT 1",
    )
    .bind(meeting_id)
    .fetch_optional(&mut **tx)
    .await?;
    // Owed: a new internal item (no task yet), or an update or withdrawal of an existing task.
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, text, suggested_owner_user_id, due_date::text AS due_date, due_phrase, \
                kind_hint, evidence_spans, task_ref, c1_pending, origin_run_id, owner_basis, \
                owner_confidence \
         FROM meetings.action_item WHERE meeting_id = $1 AND \
           ((state = 'suggested' AND task_id IS NULL) OR \
            (task_ref IS NOT NULL AND c1_pending IS NOT NULL)) \
         ORDER BY created_at, id",
    )
    .bind(meeting_id)
    .fetch_all(&mut **tx)
    .await?;
    let transcript: Option<Uuid> = match row.primary_capture_id {
        Some(capture) => {
            sqlx::query_scalar(
                "SELECT id FROM meetings.transcript WHERE capture_id = $1 AND is_current",
            )
            .bind(capture)
            .fetch_optional(&mut **tx)
            .await?
        }
        None => None,
    };
    let mut items = Vec::with_capacity(rows.len());
    for r in rows {
        let spans = from_json(&r.evidence_spans);
        let first = spans.first().copied();
        let anchor = first
            .and_then(|s| u32::try_from(s.start_ms / 1000).ok())
            .map(|secs| Anchor::Time(secs).to_string());
        let excerpt = match (private, first, transcript) {
            (false, Some(span), Some(transcript)) => {
                let lines: Vec<String> = sqlx::query_scalar(
                    "SELECT text FROM meetings.transcript_segment WHERE transcript_id = $1 \
                     AND start_ms >= $2 AND end_ms <= $3 ORDER BY seq",
                )
                .bind(transcript)
                .bind(span.start_ms)
                .bind(span.end_ms)
                .fetch_all(&mut **tx)
                .await?;
                let joined: String = lines.join(" ");
                let quote: String = joined.trim().chars().take(MAX_EXCERPT).collect();
                (!quote.is_empty()).then_some(quote)
            }
            _ => None,
        };
        let provenance = provenance_of(tx, r.origin_run_id).await?;
        items.push(Item {
            id: r.id,
            text: r.text,
            owner: r.suggested_owner_user_id,
            due_date: r.due_date,
            due_phrase: r.due_phrase,
            kind_hint: r.kind_hint,
            anchor,
            excerpt,
            provenance,
            task_ref: r.task_ref,
            pending: r.c1_pending,
            basis: r.owner_basis,
            confidence: r.owner_confidence,
        });
    }
    let auto_create = !private
        && row.kind == "internal"
        && row.purged_at.is_none()
        && row.deleted_at.is_none()
        && row.record_decision == "import"
        && crate::series::auto_creates(tx, meeting_id).await?;
    Ok(Plan {
        key: row.key(),
        target: TaskTarget {
            project: row.project_id,
        },
        title: row.title.clone(),
        private,
        auto_create,
        purged: row.purged_at.is_some()
            || row.deleted_at.is_some()
            || row.record_decision == "skip",
        owner: row.owner_user_id,
        participants,
        company,
        items,
    })
}

/// The run that wrote the item, as the small provenance object Tasks keeps (at most 4 KB).
async fn provenance_of(tx: &mut Tx, run: Option<Uuid>) -> Result<Value, Failure> {
    let Some(run) = run else {
        return Ok(json!({"source": "meetings.insights"}));
    };
    let found: Option<(Option<String>, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT model, ai_call_id, prompt_version FROM meetings.insight_run WHERE id = $1",
    )
    .bind(run)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(match found {
        Some((model, call, version)) => json!({
            "source": "meetings.insights",
            "model": model,
            "ai_call_id": call,
            "prompt_version": version,
            "insight_run": run,
        }),
        None => json!({"source": "meetings.insights"}),
    })
}

/// A kind hint as a Tasks type key; unknown hints take the default.
fn type_of(hint: Option<&str>) -> &'static str {
    match hint.map(str::trim) {
        Some("ab" | "a/b" | "experiment") => "ab",
        Some("sales") => "sales",
        Some("mkt" | "marketing") => "mkt",
        Some("infra" | "infrastructure" | "ops") => "infra",
        Some("harness") => "harness",
        _ => "dev",
    }
}

fn title_of(text: &str) -> String {
    text.trim().chars().take(MAX_TITLE).collect()
}

fn description_of(plan: &Plan, item: &Item) -> String {
    let from = if plan.private {
        format!("From meeting {}.", plan.key)
    } else {
        format!("From meeting {} ({}).", plan.key, plan.title.trim())
    };
    match item.due_phrase.as_deref() {
        Some(phrase) => format!("{}\n\n{from}\nDue: {phrase}.", item.text.trim()),
        None => format!("{}\n\n{from}", item.text.trim()),
    }
}

/// The recipient hint: for a private meeting only a participant.
fn hint_of(plan: &Plan, item: &Item) -> Option<Uuid> {
    item.owner
        .filter(|u| !plan.private || plan.participants.contains(u))
}

fn due_of(item: &Item) -> Option<Date> {
    item.due_date.as_deref().and_then(|d| d.parse().ok())
}

/// Whether Tasks' refusal ends this item's turn without failing the step.
/// The Tasks service; `sync` checked that it is there, so the error is a race at most.
fn tasks_of(
    deps: &MeetingsDeps,
) -> Result<std::sync::Arc<dyn wrapt_tasks_api::TasksService>, Failure> {
    deps.tasks_service()
        .ok_or(Failure::Invalid("Tasks is unavailable"))
}

pub(crate) fn skippable(e: &TasksError) -> bool {
    matches!(
        e,
        TasksError::NotFound
            | TasksError::Forbidden
            | TasksError::Invalid(_)
            | TasksError::Conflict(_)
            // The meeting's project refuses the task for good (archived, module off there, gone):
            // retrying cannot help, so the item stays unlinked and the step is not retried.
            | TasksError::ProjectArchived
            | TasksError::ProjectModuleDisabled
            | TasksError::ProjectNotFound
    )
}

fn tasks_failure(e: &TasksError) -> Failure {
    tracing::warn!(error = %e, "Tasks did not answer the suggestion");
    Failure::Invalid("Tasks is unavailable")
}

async fn create(
    deps: &MeetingsDeps,
    system: &Ctx,
    plan: &Plan,
    item: &Item,
) -> Result<(), Failure> {
    let auto = plan.auto_create && item.clear_owner();
    let mut type_key = type_of(item.kind_hint.as_deref());
    let mut custom = serde_json::Map::new();
    if let Some(company) = &plan.company {
        // Tasks accepts `custom.company` on type `sales` only (A1-9); an explicit other hint
        // keeps its type and carries no link.
        if type_key == "dev" {
            type_key = "sales";
        }
        if type_key == "sales" {
            custom.insert("company".to_owned(), json!(company));
        }
    }
    let mut input = CreateTask {
        mode: Some(if auto { Mode::Create } else { Mode::Suggest }),
        title: title_of(&item.text),
        type_key: type_key.to_owned(),
        status: None,
        cancel_reason: None,
        priority: None,
        assignee_id: item.owner.filter(|_| auto).map(UserId::from_uuid),
        labels: Vec::new(),
        due_date: due_of(item),
        parent: None,
        description_md: Some(description_of(plan, item)),
        project: None,
        custom,
        visibility: None,
        principals: Vec::new(),
        source: Some(SourceInput {
            reference: plan.key.clone(),
            anchor: item.anchor.clone(),
            meta: None,
            excerpt: item.excerpt.clone(),
            owner: plan.owner.map(UserId::from_uuid),
        }),
        assignee_hint: hint_of(plan, item).filter(|_| !auto).map(UserId::from_uuid),
        confidence: item.confidence.filter(|_| auto),
        ai_provenance: Some(item.provenance.clone()),
        idempotency_key: Some(format!("meetings:{}:action:{}", plan.key, item.id)),
    };
    plan.target.apply(&mut input);
    if plan.private {
        input.visibility = Some(TaskVisibility::Restricted);
        input.principals = plan.participants.clone();
    }
    let tasks = tasks_of(deps)?;
    let mut answer = tasks.create(system, input.clone()).await;
    if auto && matches!(answer, Err(TasksError::Forbidden | TasksError::Invalid(_))) {
        // Tasks would not create it outright: fall back to the suggestion a person triages.
        tracing::warn!("Tasks refused to create a task outright; suggesting it instead");
        input.mode = Some(Mode::Suggest);
        input.assignee_id = None;
        input.assignee_hint = hint_of(plan, item).map(UserId::from_uuid);
        input.confidence = None;
        answer = tasks.create(system, input.clone()).await;
    }
    let created_outright = input.mode == Some(Mode::Create);
    if matches!(answer, Err(TasksError::Invalid(_))) && input.assignee_hint.is_some() {
        // The hint may be someone who cannot read the task: suggest it without a recipient.
        input.assignee_hint = None;
        answer = tasks.create(system, input).await;
    }
    match answer {
        Ok(task) => {
            let mut tx = Tx::begin(&deps.db, SCHEMA, system).await?;
            // A purge that started while Tasks created the task owns it now: the reference is
            // written with the obligation to withdraw the suggestion (or clear the excerpt of a
            // task created outright), so the next purge settles it instead of losing it (PL5).
            let fenced = crate::fence::is_set(&mut tx).await?;
            sqlx::query(
                "UPDATE meetings.action_item SET task_id = $2, task_ref = $3, updated_at = $4, \
                   state = CASE WHEN $5 THEN 'accepted' ELSE state END, \
                   task_status = CASE WHEN $5 THEN 'open' ELSE task_status END, \
                   c1_pending = CASE WHEN $6 THEN (CASE WHEN $5 THEN 'clear' ELSE 'dismiss' END) \
                                     ELSE c1_pending END \
                 WHERE id = $1 AND task_id IS NULL",
            )
            .bind(item.id)
            .bind(task.id.as_uuid())
            .bind(&task.key)
            .bind(system.now())
            .bind(created_outright)
            .bind(fenced)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(())
        }
        Err(e) if skippable(&e) => {
            tracing::warn!(error = %e, "Tasks refused a suggestion; the item stays unlinked");
            Ok(())
        }
        Err(e) => Err(tasks_failure(&e)),
    }
}

async fn finish(
    deps: &MeetingsDeps,
    system: &Ctx,
    item: &Item,
    edited: bool,
) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, system).await?;
    sqlx::query(
        "UPDATE meetings.action_item SET c1_pending = NULL, updated_at = $3, \
         edited_fields = CASE WHEN $2 AND cardinality(edited_fields) = 0 \
                              THEN ARRAY['task'] ELSE edited_fields END WHERE id = $1",
    )
    .bind(item.id)
    .bind(edited)
    .bind(system.now())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Keeps an item whose task a person edited: clears the obligation, records the edit and brings
/// back an item that a regeneration superseded.
async fn restore_edited(deps: &MeetingsDeps, system: &Ctx, item: &Item) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, system).await?;
    sqlx::query(
        "UPDATE meetings.action_item SET c1_pending = NULL, updated_at = $2, \
         edited_fields = CASE WHEN cardinality(edited_fields) = 0 \
                              THEN ARRAY['task'] ELSE edited_fields END, \
         state = CASE WHEN state = 'superseded' THEN 'suggested' ELSE state END \
         WHERE id = $1",
    )
    .bind(item.id)
    .bind(system.now())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn update(
    deps: &MeetingsDeps,
    system: &Ctx,
    plan: &Plan,
    item: &Item,
    task: &str,
) -> Result<(), Failure> {
    let patch = SuggestionPatch {
        title: Some(title_of(&item.text)),
        description_md: Some(description_of(plan, item)),
        due_date: Some(due_of(item)),
        assignee_hint: Some(hint_of(plan, item).map(UserId::from_uuid)),
        ..SuggestionPatch::default()
    };
    match tasks_of(deps)?
        .update_suggestion(system, task, patch, None)
        .await
    {
        Ok(_) => finish(deps, system, item, false).await,
        // A person edited the task: it is theirs now and stays as it is (ADR-0043 rule 3).
        Err(TasksError::SuggestionEdited) => finish(deps, system, item, true).await,
        Err(e) if skippable(&e) => {
            tracing::warn!(error = %e, "Tasks refused a suggestion update");
            finish(deps, system, item, false).await
        }
        Err(e) => Err(tasks_failure(&e)),
    }
}

/// A purge owes Tasks the clearing of the excerpt of an accepted task (plan D12).
async fn clear(deps: &MeetingsDeps, system: &Ctx, item: &Item, task: &str) -> Result<(), Failure> {
    match tasks_of(deps)?
        .clear_source_excerpt(system, task, None)
        .await
    {
        Ok(_) => finish(deps, system, item, false).await,
        Err(e) if skippable(&e) => {
            tracing::warn!(error = %e, "Tasks refused to clear an excerpt");
            finish(deps, system, item, false).await
        }
        Err(e) => Err(tasks_failure(&e)),
    }
}

/// Marks that the item still owes Tasks the clearing of its source excerpt.
async fn owe_clearing(deps: &MeetingsDeps, system: &Ctx, item: &Item) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, system).await?;
    sqlx::query(
        "UPDATE meetings.action_item SET c1_pending = 'clear', updated_at = $2 WHERE id = $1",
    )
    .bind(item.id)
    .bind(system.now())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn dismiss(
    deps: &MeetingsDeps,
    system: &Ctx,
    plan: &Plan,
    item: &Item,
    task: &str,
) -> Result<(), Failure> {
    let input = DismissSuggestion {
        reason: CancelReason::Superseded,
        merged_into: None,
    };
    match tasks_of(deps)?.dismiss(system, task, input, None).await {
        Ok(_) => finish(deps, system, item, false).await,
        // The task is no longer a suggestion (a person accepted or edited it before Meetings
        // heard): after a purge it keeps the excerpt, so the obligation becomes a clearing and
        // stays until the clearing succeeds.
        Err(TasksError::SuggestionEdited | TasksError::Invalid(_)) if plan.purged => {
            owe_clearing(deps, system, item).await?;
            clear(deps, system, item, task).await
        }
        // A person edited the suggestion: it is theirs. The regeneration superseded the item, so
        // it returns to `suggested`, protected by `edited_fields` (A1-3).
        Err(TasksError::SuggestionEdited) => restore_edited(deps, system, item).await,
        Err(e) if skippable(&e) => {
            tracing::warn!(error = %e, "Tasks refused a withdrawal");
            finish(deps, system, item, false).await
        }
        Err(e) => Err(tasks_failure(&e)),
    }
}

/// Late company match (A1-9, best effort): the still-suggested tasks of `meeting_id` get
/// `custom.company` of its primary company. Tasks cannot change a type through a suggestion
/// patch, so only tasks that are already `sales` take the link; every refusal is skipped, and a
/// failure never fails the match.
pub(crate) async fn link_company(deps: &MeetingsDeps, system: &Ctx, meeting_id: Uuid) {
    let found: Result<(Option<String>, Vec<String>), Failure> = async {
        let mut tx = Tx::begin(&deps.db, SCHEMA, system).await?;
        let company: Option<String> = sqlx::query_scalar(
            "SELECT company_ref FROM meetings.meeting_company \
             WHERE meeting_id = $1 AND is_primary ORDER BY company_ref LIMIT 1",
        )
        .bind(meeting_id)
        .fetch_optional(&mut *tx)
        .await?;
        let tasks: Vec<String> = sqlx::query_scalar(
            "SELECT task_ref FROM meetings.action_item WHERE meeting_id = $1 \
             AND state = 'suggested' AND task_ref IS NOT NULL AND c1_pending IS NULL \
             ORDER BY created_at, id",
        )
        .bind(meeting_id)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok((company, tasks))
    }
    .await;
    let Ok((Some(company), tasks)) = found else {
        return;
    };
    let Some(tasks_api) = deps.tasks_service() else {
        return;
    };
    for task in tasks {
        let mut custom = serde_json::Map::new();
        custom.insert("company".to_owned(), json!(company));
        let patch = SuggestionPatch {
            custom: Some(custom),
            ..SuggestionPatch::default()
        };
        if let Err(e) = tasks_api
            .update_suggestion(system, &task, patch, None)
            .await
        {
            tracing::debug!(error = %e, "Tasks did not take the company link");
        }
    }
}

/// Participants as the people who can read the tasks of a private meeting, for tools that
/// restrict what exists (D11).
pub(crate) async fn participants(
    deps: &MeetingsDeps,
    system: &Ctx,
    meeting_id: Uuid,
) -> Result<Vec<Uuid>, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, system).await?;
    let users = meeting::internal_users(&mut tx, meeting_id).await;
    tx.rollback().await?;
    Ok(users?.into_iter().map(|u| u.as_uuid()).collect())
}

/// Sends what Tasks is owed for a meeting now (the step's work, also for tools and tests).
///
/// # Errors
/// [`wrapt_meetings_api::MeetingsError::Unavailable`] when the store or Tasks does not answer.
pub async fn suggest_tasks(
    deps: &MeetingsDeps,
    meeting_id: Uuid,
) -> Result<(), wrapt_meetings_api::MeetingsError> {
    let system = Ctx::system("meetings", deps.clock.clone());
    sync(deps, &system, meeting_id)
        .await
        .map_err(|_| wrapt_meetings_api::MeetingsError::Unavailable)
}
