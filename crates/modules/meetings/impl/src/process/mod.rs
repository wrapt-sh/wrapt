//! The steps of `meetings.process` (plan D9 to D13, ADR-0043). Each step re-checks that its
//! run is still wanted before it does anything: the transcript is still the current one, the
//! generation is still the newest, and the meeting has not become private.

use serde_json::Value;
use uuid::Uuid;
use wrapt_ai_api::{AiResult, Usage};
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{Next, StepCx, StepError};

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::meeting::{self, MeetingRow};
use crate::workflow::ProcessData;

pub(crate) mod facts;
pub(crate) mod generate;
pub(crate) mod links;
pub(crate) mod persist;
pub(crate) mod publish;
pub(crate) mod spans;
pub(crate) mod suggest;
pub(crate) mod topics;

pub(crate) type Cx = StepCx<ProcessData>;

/// A step's failure as the retryable job error (content-free).
pub(crate) fn fail<E: Into<Failure>>(e: E) -> StepError {
    e.into().job_error()
}

/// Whether the run goes on.
pub(crate) enum Gate {
    /// Process; the meeting row as read.
    Go(Box<MeetingRow>),
    /// The transcript is no longer current, a newer generation exists, or the meeting is
    /// skipped: nothing to do.
    Stale,
    /// The meeting is private: no route is called (plan D10).
    Private,
}

pub(crate) async fn gate(
    deps: &MeetingsDeps,
    ctx: &Ctx,
    data: &ProcessData,
) -> Result<Gate, StepError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, ctx).await.map_err(fail)?;
    let row = meeting::load(&mut tx, data.meeting_id, false)
        .await
        .map_err(fail)?;
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM meetings.transcript WHERE id = $1 AND is_current)",
    )
    .bind(data.transcript_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(fail)?;
    tx.rollback().await.map_err(fail)?;
    if !current
        || row.record_decision == "skip"
        || row.purged_at.is_some()
        || row.processing_generation != data.generation
    {
        return Ok(Gate::Stale);
    }
    if row.is_private() {
        return Ok(Gate::Private);
    }
    Ok(Gate::Go(Box::new(row)))
}

/// The recheck every step that writes does in its own transaction, under the meeting's row lock
/// (plan D12): a skip, a purge, a merge, a switch to private, a newer generation or a
/// newer transcript that happened while the model was answering stops the write. A `Private`
/// answer parks the meeting; `Stale` ends the run quietly.
pub(crate) async fn recheck(tx: &mut Tx, data: &ProcessData) -> Result<Gate, StepError> {
    let row = meeting::load(tx, data.meeting_id, true)
        .await
        .map_err(fail)?;
    let merged: bool =
        sqlx::query_scalar("SELECT merged_into IS NOT NULL FROM meetings.meeting WHERE id = $1")
            .bind(data.meeting_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(fail)?;
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM meetings.transcript WHERE id = $1 AND is_current)",
    )
    .bind(data.transcript_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(fail)?;
    if !current
        || merged
        || row.purged_at.is_some()
        || row.record_decision == "skip"
        || row.processing_generation != data.generation
        || !row.classified()
    {
        return Ok(Gate::Stale);
    }
    if row.is_private() {
        return Ok(Gate::Private);
    }
    Ok(Gate::Go(Box::new(row)))
}

/// Rechecks in the step's transaction. `Ok(None)` means the step may write; `Ok(Some(next))` is
/// how the run ends instead, with nothing written.
pub(crate) async fn guard(
    cx: &mut Cx,
    ctx: &Ctx,
    data: &ProcessData,
) -> Result<Option<Next>, StepError> {
    let tx = cx.tx().await?;
    Ok(match recheck(tx, data).await? {
        Gate::Go(_) => None,
        Gate::Stale => Some(Next::Complete),
        Gate::Private => {
            set_state(tx, ctx, data.meeting_id, "waiting_eu_route").await?;
            Some(Next::Complete)
        }
    })
}

/// Sets `insights_state` (and bumps the version, so readers see the change).
pub(crate) async fn set_state(
    tx: &mut Tx,
    ctx: &Ctx,
    meeting: Uuid,
    state: &str,
) -> Result<(), StepError> {
    sqlx::query(
        "UPDATE meetings.meeting SET insights_state = $2, version = version + 1, updated_at = $3 \
         WHERE id = $1 AND insights_state <> $2",
    )
    .bind(meeting)
    .bind(state)
    .bind(ctx.now())
    .execute(&mut **tx)
    .await
    .map_err(fail)?;
    Ok(())
}

/// A private meeting waits for an EU route and the run ends (plan D10).
pub(crate) async fn stop_private(cx: &mut Cx) -> Result<Next, StepError> {
    let ctx = cx.ctx().clone();
    let id = cx.data().meeting_id;
    let tx = cx.tx().await?;
    set_state(tx, &ctx, id, "waiting_eu_route").await?;
    Ok(Next::Complete)
}

/// Takes the output of an AI call apart into the pieces the run keeps.
#[derive(Default)]
pub(crate) struct Tally {
    pub usage: Usage,
    pub call: Option<Uuid>,
    pub model: Option<String>,
}

impl Tally {
    pub fn add<T>(&mut self, r: &AiResult<T>) {
        self.usage.input_tokens += r.usage.input_tokens;
        self.usage.output_tokens += r.usage.output_tokens;
        self.call = Some(r.provenance.ai_call_id.as_uuid());
        self.model = Some(r.served_model.clone());
    }
}

/// Which run a record is about: the key steps are idempotent on (plan D9).
pub(crate) struct RunKey {
    pub meeting: Uuid,
    pub transcript: Uuid,
    pub generation: i64,
    pub pass: &'static str,
    pub version: &'static str,
}

impl RunKey {
    pub(crate) fn insights(meeting: Uuid, data: &ProcessData) -> Self {
        Self {
            meeting,
            transcript: data.transcript_id,
            generation: data.generation,
            pass: "insights",
            version: crate::insights::output::INSIGHTS_PROMPT_VERSION,
        }
    }

    pub(crate) fn topics(meeting: Uuid, data: &ProcessData) -> Self {
        Self {
            meeting,
            transcript: data.transcript_id,
            generation: data.generation,
            pass: "topics",
            version: crate::insights::output::TOPICS_PROMPT_VERSION,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_run(
    tx: &mut Tx,
    ctx: &Ctx,
    key: &RunKey,
    tally: &Tally,
    status: &str,
    error: Option<&str>,
    output: Option<Value>,
    stats: Value,
) -> Result<Uuid, Failure> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO meetings.insight_run (id, meeting_id, transcript_id, generation, pass, \
         prompt_version, model, ai_call_id, status, error_code, input_tokens, output_tokens, \
         output, stats, started_at, finished_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $15)",
    )
    .bind(id)
    .bind(key.meeting)
    .bind(key.transcript)
    .bind(key.generation)
    .bind(key.pass)
    .bind(key.version)
    .bind(&tally.model)
    .bind(tally.call)
    .bind(status)
    .bind(error)
    .bind(i64::try_from(tally.usage.input_tokens).unwrap_or(i64::MAX))
    .bind(i64::try_from(tally.usage.output_tokens).unwrap_or(i64::MAX))
    .bind(output)
    .bind(stats)
    .bind(ctx.now())
    .execute(&mut **tx)
    .await?;
    Ok(id)
}
