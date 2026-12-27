//! `insights_generate` (plan D9): builds ADR-0043's input, calls `meetings.insights`, validates,
//! retries once with the validator's errors, and either stores the validated output on its
//! `insight_run` for `insights_persist` or ends the meeting's insights as failed.

use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_ai_api::{AiError, CallInput, Retry, call_json};
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{JobError, Next, StepError};
use wrapt_meetings_api::events::{CAPTURE_FAILED, CaptureFailedV1};

use super::RunKey;
use super::facts::{self, Loaded};
use super::{Cx, Gate, Tally, fail, gate, guard, insert_run, set_state, stop_private};
use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::events::emit;
use crate::failure::Failure;
use crate::insights::output::{INSIGHTS_PROMPT_VERSION, INSIGHTS_ROUTE, InsightsOutput};
use crate::insights::prompt::{
    render_context, render_header, render_participants, render_previous_items, render_retry,
    render_transcript,
};
use crate::insights::validate::{Expect, Validated, collect_refs, validate};
use crate::meeting::{self, MeetingRow};
use crate::workflow::{MAX_ATTEMPTS, ProcessData};

fn call_input(
    row: &MeetingRow,
    run: &str,
    transcript: Uuid,
    loaded: &Loaded,
    errors: &[String],
) -> CallInput {
    let mut variables = Map::new();
    variables.insert(
        "header".into(),
        Value::String(render_header(&loaded.header)),
    );
    variables.insert(
        "participants".into(),
        Value::String(render_participants(&loaded.participants)),
    );
    variables.insert(
        "context".into(),
        Value::String(render_context(&loaded.context)),
    );
    variables.insert(
        "previous_items".into(),
        Value::String(render_previous_items(&loaded.previous)),
    );
    variables.insert(
        "transcript".into(),
        Value::String(render_transcript(&loaded.lines)),
    );
    variables.insert("retry_errors".into(), Value::String(render_retry(errors)));
    CallInput {
        variables,
        classes: Vec::new(),
        input_refs: vec![row.key(), format!("transcript:{transcript}")],
        subject_ref: Some(row.key()),
        run_ref: Some(format!("workflow:{run}")),
        thread_ref: None,
    }
}

/// An existing succeeded run for this key makes a retried step reuse it (plan D9).
async fn has_run(tx: &mut Tx, data: &ProcessData) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM meetings.insight_run WHERE meeting_id = $1 AND \
         transcript_id = $2 AND generation = $3 AND pass = 'insights' AND prompt_version = $4 \
         AND status = 'succeeded' AND output IS NOT NULL)",
    )
    .bind(data.meeting_id)
    .bind(data.transcript_id)
    .bind(data.generation)
    .bind(INSIGHTS_PROMPT_VERSION)
    .fetch_one(&mut **tx)
    .await?)
}

async fn set_running(deps: &MeetingsDeps, ctx: &Ctx, meeting: Uuid) -> Result<(), StepError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, ctx).await.map_err(fail)?;
    set_state(&mut tx, ctx, meeting, "running").await?;
    tx.commit().await.map_err(fail)?;
    Ok(())
}

/// What the model's answer came to.
enum Judged {
    Valid(Box<Validated>),
    Invalid(Vec<String>),
}

async fn judge(
    deps: &MeetingsDeps,
    ctx: &Ctx,
    row: &MeetingRow,
    loaded: &Loaded,
    out: &InsightsOutput,
) -> Result<Judged, StepError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, ctx).await.map_err(fail)?;
    let acl = meeting::acl_from_db(&mut tx, row).await.map_err(fail)?;
    let known = facts::resolve_refs(deps, &mut tx, row.id, &acl, &collect_refs(out))
        .await
        .map_err(fail)?;
    tx.rollback().await.map_err(fail)?;
    let expect = Expect {
        segments: loaded.segments,
        participants: loaded.participants.iter().map(|p| p.id.clone()).collect(),
        meeting_date: loaded.meeting_date,
        known_refs: known.keys().cloned().collect(),
        previous_items: loaded.previous.iter().map(|i| i.id.clone()).collect(),
    };
    Ok(match validate(out, &expect) {
        Ok(v) => Judged::Valid(Box::new(v)),
        Err(errors) => Judged::Invalid(errors),
    })
}

pub(crate) async fn run(deps: &MeetingsDeps, cx: &mut Cx) -> Result<Next, StepError> {
    let data = cx.data().clone();
    let ctx = cx.ctx().clone();
    // A stage retry skips what an earlier run of the meeting already did (plan D9).
    if let Some(step) = data.from.as_deref().and_then(|stage| {
        crate::workflow::STAGES
            .iter()
            .find(|(name, _)| *name == stage)
            .map(|(_, step)| *step)
    }) && step != "insights_generate"
    {
        return Ok(Next::Goto(step));
    }
    let row = match gate(deps, &ctx, &data).await? {
        Gate::Stale => return Ok(Next::Complete),
        Gate::Private => return stop_private(cx).await,
        Gate::Go(row) => *row,
    };
    {
        let mut tx = Tx::begin(&deps.db, SCHEMA, &ctx).await.map_err(fail)?;
        let done = has_run(&mut tx, &data).await.map_err(fail)?;
        tx.rollback().await.map_err(fail)?;
        if done {
            return Ok(Next::Goto("insights_persist"));
        }
    }
    let loaded = {
        let mut tx = Tx::begin(&deps.db, SCHEMA, &ctx).await.map_err(fail)?;
        let loaded = facts::load(deps, &mut tx, &row, data.transcript_id, ctx.now())
            .await
            .map_err(fail)?;
        tx.rollback().await.map_err(fail)?;
        loaded
    };
    set_running(deps, &ctx, row.id).await?;

    let run_ref = cx.run_id().to_string();
    let mut tally = Tally::default();
    let mut errors: Vec<String> = Vec::new();
    for attempt in 0..2 {
        let input = call_input(&row, &run_ref, data.transcript_id, &loaded, &errors);
        match call_json::<InsightsOutput>(&*deps.ai, &ctx, &INSIGHTS_ROUTE, input).await {
            Ok(result) => {
                tally.add(&result);
                match judge(deps, &ctx, &row, &loaded, &result.value).await? {
                    Judged::Valid(valid) => return store(deps, cx, &row, tally, &valid).await,
                    Judged::Invalid(found) => errors = found,
                }
            }
            Err(AiError::SchemaInvalid { errors: found }) => errors = found,
            Err(e) => return ai_failure(deps, cx, &row, &tally, &e).await,
        }
        tracing::info!(attempt, "meeting insights rejected");
    }
    fail_run(deps, cx, &row, &tally, "validation_failed").await
}

/// An AI error that is not a schema failure: snooze, retry, or give up (plan D9).
async fn ai_failure(
    deps: &MeetingsDeps,
    cx: &mut Cx,
    row: &MeetingRow,
    tally: &Tally,
    e: &AiError,
) -> Result<Next, StepError> {
    match e.retry() {
        Retry::After(wait) => Err(JobError::snooze(wait)),
        Retry::Backoff if cx.attempt() < MAX_ATTEMPTS => {
            Err(JobError::retryable("the model is unavailable"))
        }
        _ => fail_run(deps, cx, row, tally, e.code()).await,
    }
}

async fn store(
    deps: &MeetingsDeps,
    cx: &mut Cx,
    row: &MeetingRow,
    tally: Tally,
    valid: &Validated,
) -> Result<Next, StepError> {
    let data = cx.data().clone();
    let ctx = cx.ctx().clone();
    if let Some(next) = guard(cx, &ctx, &data).await? {
        return Ok(next);
    }
    let tx = cx.tx().await?;
    let output = serde_json::to_value(&valid.output).map_err(|_| JobError::retryable("encode"))?;
    insert_run(
        tx,
        &ctx,
        &RunKey::insights(row.id, &data),
        &tally,
        "succeeded",
        None,
        Some(output),
        json!({
            "dropped_refs": valid.dropped_refs,
            "language": valid.output.language,
        }),
    )
    .await
    .map_err(fail)?;
    let _ = deps;
    Ok(Next::Goto("insights_persist"))
}

/// The insights of this meeting failed for good: the run is recorded, the state is `failed`, the
/// meeting owner and the admins are told, and the workflow ends without its later steps.
async fn fail_run(
    deps: &MeetingsDeps,
    cx: &mut Cx,
    row: &MeetingRow,
    tally: &Tally,
    code: &str,
) -> Result<Next, StepError> {
    let data = cx.data().clone();
    let ctx = cx.ctx().clone();
    let admins = admin_ids(deps, &ctx).await.map_err(fail)?;
    if let Some(next) = guard(cx, &ctx, &data).await? {
        return Ok(next);
    }
    let tx = cx.tx().await?;
    insert_run(
        tx,
        &ctx,
        &RunKey::insights(row.id, &data),
        tally,
        "failed",
        Some(code),
        None,
        json!({}),
    )
    .await
    .map_err(fail)?;
    set_state(tx, &ctx, row.id, "failed").await?;
    let facts = meeting::facts(tx, row.id).await.map_err(fail)?;
    let capture = row.primary_capture_id.unwrap_or(data.transcript_id);
    let mut recipients: Vec<Uuid> = admins;
    recipients.extend(row.owner_user_id);
    recipients.sort_unstable();
    recipients.dedup();
    emit(
        deps,
        tx,
        &facts,
        CAPTURE_FAILED,
        &CaptureFailedV1 {
            meeting_id: row.id,
            meeting: row.key(),
            capture_id: capture,
            note_id: String::new(),
            reason: code.to_owned(),
            owner_id: facts.owner,
            visibility: facts.privacy,
            title: facts.event_title(),
            stage: Some("insights".to_owned()),
            recipients,
            source: None,
        },
    )
    .await
    .map_err(fail)?;
    Ok(Next::Complete)
}

/// The active admins, who also hear of a failed run.
pub(crate) async fn admin_ids(deps: &MeetingsDeps, ctx: &Ctx) -> Result<Vec<Uuid>, Failure> {
    let mut out = Vec::new();
    let mut after = None;
    loop {
        let page = deps.identity.list_users(ctx, after, 200).await?;
        out.extend(
            page.users
                .iter()
                .filter(|u| {
                    u.role == wrapt_core::principal::Role::Admin
                        && u.status == wrapt_identity::UserStatus::Active
                })
                .map(|u| u.id.as_uuid()),
        );
        match page.next {
            Some(next) => after = Some(next),
            None => return Ok(out),
        }
    }
}
