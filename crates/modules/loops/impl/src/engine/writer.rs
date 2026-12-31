//! The run writer (AG7 D6): the one path through which a run body writes to other modules.
//!
//! Every write derives its effect key, finds or records its `loops.output` row, charges the
//! run's counters in the database (cumulative across attempts) and refuses past a limit. A test
//! run records what it would have written and calls no module; a normal run calls the owning
//! module with a **fresh** agent context (D3) and records the answer.
//!
//! A step that is retried finds its outputs already recorded and calls no module twice. If the
//! step's transaction is lost after a module call, the retry calls the module again with the
//! same key, which the module answers with the original result.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;
use wrapt_loops_api::{OutputKind, OutputState, RunMode, TaskMode};
use wrapt_notes_api::{CreateNote, NotesError};
use wrapt_shell_api::{GateOutcome, ProposalDraft, ShellError};
use wrapt_tasks_api::{CreateTask, Mode, SourceInput, TasksError};

use super::cx::RunCx;
use super::error::RunError;
use super::store;

/// The most bytes of a test run's output preview.
pub const MAX_PREVIEW_BYTES: usize = 8 * 1024;
/// The default proposal limit of a run.
pub(crate) const DEFAULT_PROPOSALS: u32 = 200;
/// The default limit of task creations (suggestions) of a run.
pub(crate) const DEFAULT_TASK_CREATES: u32 = 20;
/// The default limit of tool calls of a run.
pub(crate) const DEFAULT_TOOL_CALLS: u32 = 200;

/// The reason recorded when the run's policy refused a proposal.
const DENIED: &str = "denied by the run's policy";

/// What a write did, as recorded in the run's `loops.output` row.
#[derive(Debug, Clone, PartialEq)]
pub struct Written {
    /// The output row.
    pub output_id: Uuid,
    /// What kind of output it is.
    pub kind: OutputKind,
    /// Its state: `applied`, `pending`, `recorded`, `failed` or, in a test run, `test`.
    pub state: OutputState,
    /// The entity written, when there is one.
    pub target_ref: Option<String>,
    /// The proposal that carries the write, when there is one.
    pub proposal_ref: Option<String>,
    /// Why the write failed, for a `failed` output (a fixed phrase, never content).
    pub reason: Option<String>,
    /// Whether the output was already recorded (a retried step).
    pub replayed: bool,
}

/// Which counters a write charges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Charge {
    /// A suggested (or created) task: `writes` and `task_creates`.
    Task,
    /// A proposal: `writes` and `proposals`.
    Proposal,
    /// Another module write: `writes` (a note).
    Write,
    /// Nothing (the run's own report).
    Nothing,
}

/// One write, before it is made.
pub(crate) struct Spec {
    pub(crate) kind: OutputKind,
    pub(crate) tool: String,
    pub(crate) key: String,
    pub(crate) target: Option<String>,
    pub(crate) confidence: Option<f64>,
    pub(crate) charge: Charge,
}

/// What a module answered, ready to record.
pub(crate) struct Outcome {
    pub(crate) state: OutputState,
    pub(crate) target_ref: Option<String>,
    pub(crate) proposal_ref: Option<String>,
    pub(crate) reason: Option<String>,
}

impl Outcome {
    pub(crate) fn failed(reason: &str) -> Self {
        Self {
            state: OutputState::Failed,
            target_ref: None,
            proposal_ref: None,
            reason: Some(reason.to_owned()),
        }
    }
}

/// The effect key of a write (ADR-0056): `hex(sha256(loop_id, trigger_key, kind, target,
/// field))`. The parts are length-prefixed so that no two part lists share a hash input.
#[must_use]
pub fn effect_key(
    loop_id: Uuid,
    trigger_key: &str,
    kind: OutputKind,
    target: &str,
    field: &str,
) -> String {
    let mut hasher = Sha256::new();
    let mut part = |bytes: &[u8]| {
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(bytes);
    };
    part(loop_id.as_bytes());
    part(trigger_key.as_bytes());
    part(kind.as_str().as_bytes());
    part(target.as_bytes());
    part(field.as_bytes());
    hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            use std::fmt::Write;
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// `value` itself when its text fits the preview bound, else a marker that keeps its start.
#[must_use]
pub fn bounded_preview(value: Value) -> Value {
    let text = value.to_string();
    if text.len() <= MAX_PREVIEW_BYTES {
        return value;
    }
    let keep: String = text.chars().take(MAX_PREVIEW_BYTES / 2).collect();
    json!({"truncated": true, "original_bytes": text.len(), "preview": keep})
}

impl<'a> RunCx<'a> {
    /// The run's writer: the only way a body writes to another module (D6).
    pub fn writer(&mut self) -> RunWriter<'_, 'a> {
        RunWriter { cx: self }
    }
}

/// Writes of one run. Obtained with [`RunCx::writer`].
pub struct RunWriter<'r, 'a> {
    cx: &'r mut RunCx<'a>,
}

impl RunWriter<'_, '_> {
    // ----- public writes -----------------------------------------------------------------

    /// Suggests a task (C1): `TasksService::create` with `mode: suggest`, or `create` when the
    /// version's `task_mode` is `create`. The writer sets the mode, the source (this run), and
    /// the idempotency key; everything else is the caller's `task`. `identity` names this
    /// suggestion within the run (a source row id, for instance) and is part of the effect key,
    /// so the same identity is written once.
    ///
    /// A suggestion is `pending` until a person accepts or dismisses it; a created task is
    /// `applied`.
    ///
    /// # Errors
    /// [`RunError::LimitExceeded`] past the version's task limit; [`RunError::PermissionRevoked`]
    /// when the grant is gone; a transient [`RunError`] when Tasks is unavailable. A refusal by
    /// Tasks is recorded as a `failed` output and returned as `Ok`.
    pub async fn suggest_task(
        &mut self,
        identity: &str,
        mut task: CreateTask,
    ) -> Result<Written, RunError> {
        let confidence = task.confidence;
        let mut spec = self.spec(
            OutputKind::EntityCreate,
            "tasks.create_task",
            identity,
            "",
            Charge::Task,
        );
        spec.confidence = confidence;
        if let Some(done) = self.begin(&spec).await? {
            return Ok(done);
        }
        let suggest = self.cx.definition().task_mode != Some(TaskMode::Create);
        if self.cx.mode() == RunMode::Test {
            let preview = json!({
                "op": "suggest_task",
                "mode": if suggest { "suggest" } else { "create" },
                "title": task.title,
                "type": task.type_key,
                "priority": task.priority,
                "confidence": task.confidence,
            });
            return self.record_test(&spec, preview).await;
        }
        task.mode = Some(if suggest { Mode::Suggest } else { Mode::Create });
        task.source = Some(SourceInput {
            reference: self.cx.run_ref().to_owned(),
            anchor: None,
            meta: None,
            excerpt: None,
            owner: None,
        });
        task.idempotency_key = Some(spec.key.clone());
        let Some(tasks) = self.cx.deps.tasks.get() else {
            return Err(self.cx.deps.module_unavailable("tasks", "Tasks"));
        };
        let agent = self.cx.agent_cx().await?;
        let answer = tasks.create(&agent, task).await;
        match answer {
            Ok(created) => {
                let state = if suggest {
                    OutputState::Pending
                } else {
                    OutputState::Applied
                };
                self.record(
                    &spec,
                    Outcome {
                        state,
                        target_ref: Some(created.key),
                        proposal_ref: None,
                        reason: None,
                    },
                )
                .await
            }
            Err(error) => {
                let outcome = self.tasks_refusal(&spec, &error).await?;
                self.record(&spec, outcome).await
            }
        }
    }

    /// Proposes a change through the review gate (C8): `ProposalService::gate` with the run as
    /// the source. The writer sets `source_ref` (this run), `idempotency_key` and `test`.
    /// `field` names this write within the run (a row id, a field name): with the draft's kind
    /// and target it makes the effect key, so one run writes the same thing once.
    ///
    /// The gate's answer becomes the output: `Applied` → `applied`; `Proposed` and `Pending` →
    /// `pending` with the proposal; `Recorded` → `recorded`; `Denied` → `failed` ("denied by
    /// the run's policy"), and the run continues.
    ///
    /// # Errors
    /// As [`suggest_task`](Self::suggest_task), with the proposal limit.
    pub async fn propose(
        &mut self,
        mut draft: ProposalDraft,
        field: &str,
    ) -> Result<Written, RunError> {
        let target = draft
            .target_ref
            .as_ref()
            .map_or_else(|| "new".to_owned(), ToString::to_string);
        let kind = if draft.target_ref.is_some() {
            OutputKind::EntityPatch
        } else {
            OutputKind::EntityCreate
        };
        let mut spec = self.spec(kind, &draft.kind, &target, field, Charge::Proposal);
        spec.confidence = draft.confidence;
        spec.target = draft.target_ref.as_ref().map(ToString::to_string);
        if let Some(done) = self.begin(&spec).await? {
            return Ok(done);
        }
        if self.cx.mode() == RunMode::Test {
            let preview = json!({
                "op": "propose",
                "kind": draft.kind,
                "target": spec.target,
                "field": field,
                "payload": draft.payload,
                "rationale": draft.rationale_md,
                "confidence": draft.confidence,
            });
            return self.record_test(&spec, preview).await;
        }
        draft.source_ref = Some(self.cx.run_ref().to_owned());
        draft.idempotency_key = spec.key.clone();
        draft.test = false;
        let agent = self.cx.agent_cx().await?;
        let answer = self.cx.deps.proposals()?.gate(&agent, draft).await;
        match answer {
            Ok(outcome) => {
                let outcome = match outcome {
                    GateOutcome::Applied { key, applied } => Outcome {
                        state: OutputState::Applied,
                        target_ref: applied
                            .created_ref
                            .map(|r| r.to_string())
                            .or_else(|| spec.target.clone()),
                        proposal_ref: Some(key.to_string()),
                        reason: None,
                    },
                    GateOutcome::Proposed(key) | GateOutcome::Pending(key) => Outcome {
                        state: OutputState::Pending,
                        target_ref: spec.target.clone(),
                        proposal_ref: Some(key.to_string()),
                        reason: None,
                    },
                    GateOutcome::Recorded(key) => Outcome {
                        state: OutputState::Recorded,
                        target_ref: spec.target.clone(),
                        proposal_ref: Some(key.to_string()),
                        reason: None,
                    },
                    GateOutcome::Denied => Outcome::failed(DENIED),
                };
                self.record(&spec, outcome).await
            }
            Err(error) => {
                let outcome = self.shell_refusal(&spec, &error).await?;
                self.record(&spec, outcome).await
            }
        }
    }

    /// Sets the run's report (summary and result, D15 content) and records a `run_report`
    /// output. Reports write nothing outside Loops, so they charge no counter.
    ///
    /// # Errors
    /// [`RunError::LimitExceeded`] for a result over 16 KB; [`RunError::Store`].
    pub async fn report(
        &mut self,
        summary: &str,
        result: Option<&Value>,
    ) -> Result<Written, RunError> {
        let spec = self.spec(
            OutputKind::RunReport,
            "loops.report_run",
            "run",
            "",
            Charge::Nothing,
        );
        if let Some(done) = self.begin(&spec).await? {
            return Ok(done);
        }
        self.cx.set_report(summary, result).await?;
        if self.cx.mode() == RunMode::Test {
            let preview = json!({"op": "report", "summary": summary});
            return self.record_test(&spec, preview).await;
        }
        self.record(
            &spec,
            Outcome {
                state: OutputState::Recorded,
                target_ref: Some(self.cx.run_ref().to_owned()),
                proposal_ref: None,
                reason: None,
            },
        )
        .await
    }

    /// Creates a Notes page (`NotesService::create`) as the run's agent. `identity` names this
    /// page within the run and is part of the effect key, which is also the page's
    /// `idempotency_key`: a step that is retried after the module call (the answer lost, the
    /// transaction rolled back) asks Notes again and gets the original page, not a second one.
    ///
    /// A created page is `applied` with its key as the target. A test run records a `test`
    /// output with a bounded preview and calls nothing.
    ///
    /// # Errors
    /// [`RunError::LimitExceeded`] past the writes limit; [`RunError::PermissionRevoked`] when
    /// the grant is gone; a transient [`RunError`] when Notes is unavailable. A refusal by Notes
    /// (a destination that does not accept agent writes, a missing space) is recorded as a
    /// `failed` output with a fixed reason and returned as `Ok`; the body decides whether the
    /// run fails.
    pub async fn create_note(
        &mut self,
        identity: &str,
        mut note: CreateNote,
    ) -> Result<Written, RunError> {
        let spec = self.spec(
            OutputKind::EntityCreate,
            "notes.create_note",
            identity,
            "",
            Charge::Write,
        );
        if let Some(done) = self.begin(&spec).await? {
            return Ok(done);
        }
        if self.cx.mode() == RunMode::Test {
            let preview = json!({
                "op": "create_note",
                "space": note.space_id.to_string(),
                "parent": note.parent,
                "title": note.title,
                "markdown": note.markdown,
            });
            return self.record_test(&spec, preview).await;
        }
        note.idempotency_key = Some(spec.key.clone());
        let Some(notes) = self.cx.deps.notes.get() else {
            return Err(self.cx.deps.module_unavailable("notes", "Notes"));
        };
        let agent = self.cx.agent_cx().await?;
        let answer = notes.create(&agent, note).await;
        match answer {
            Ok(created) => {
                self.record(
                    &spec,
                    Outcome {
                        state: OutputState::Applied,
                        target_ref: Some(created.key),
                        proposal_ref: None,
                        reason: None,
                    },
                )
                .await
            }
            Err(error) => {
                let outcome = self.notes_refusal(&spec, &error).await?;
                self.record(&spec, outcome).await
            }
        }
    }

    /// Counts one tool call of the run in the database and refuses past the version's limit
    /// (200 by default). The agent class calls it before it dispatches a tool (G6).
    ///
    /// # Errors
    /// [`RunError::LimitExceeded`] when the run has used its tool calls; [`RunError::Store`].
    pub async fn charge_tool_call(&mut self) -> Result<(), RunError> {
        let limit = self
            .cx
            .definition()
            .limits
            .tool_calls
            .unwrap_or(DEFAULT_TOOL_CALLS);
        let run_id = self.cx.run.id;
        let tx = self.cx.tx().await?;
        if !charge_tool_call_in(tx, run_id, limit).await? {
            return Err(RunError::LimitExceeded(format!(
                "The run reached its limit of {limit} tool calls."
            )));
        }
        Ok(())
    }

    // ----- the common path ---------------------------------------------------------------

    fn spec(
        &self,
        kind: OutputKind,
        tool: &str,
        target: &str,
        field: &str,
        charge: Charge,
    ) -> Spec {
        Spec {
            kind,
            tool: tool.to_owned(),
            key: effect_key(
                self.cx.loop_row.id,
                &self.cx.run.trigger_key,
                kind,
                target,
                field,
            ),
            target: None,
            confidence: None,
            charge,
        }
    }

    /// The recorded output when this write was already made; otherwise charges the counters
    /// (refusing past a limit, recording nothing) and returns `None`.
    async fn begin(&mut self, spec: &Spec) -> Result<Option<Written>, RunError> {
        let tx = self.cx.tx().await?;
        if let Some(row) = sqlx::query(
            "SELECT id, kind, state, target_ref, proposal_ref, reason
             FROM loops.output WHERE idempotency_key = $1",
        )
        .bind(&spec.key)
        .fetch_optional(&mut **tx)
        .await?
        {
            return Ok(Some(written_of(&row, true)?));
        }
        let limits = &self.cx.definition().limits;
        let proposals = i64::from(limits.proposals.unwrap_or(DEFAULT_PROPOSALS));
        let task_creates = i64::from(limits.task_creates.unwrap_or(DEFAULT_TASK_CREATES));
        let (writes, p, t) = match spec.charge {
            Charge::Task => (1_i32, 0_i32, 1_i32),
            Charge::Proposal => (1, 1, 0),
            Charge::Write => (1, 0, 0),
            Charge::Nothing => return Ok(None),
        };
        let run_id = self.cx.run.id;
        let tx = self.cx.tx().await?;
        let charged: Option<Uuid> = sqlx::query_scalar(
            "UPDATE loops.run
             SET writes = writes + $2, proposals = proposals + $3, task_creates = task_creates + $4
             WHERE id = $1
               AND ($3 = 0 OR proposals + $3 <= $5)
               AND ($4 = 0 OR task_creates + $4 <= $6)
             RETURNING id",
        )
        .bind(run_id)
        .bind(writes)
        .bind(p)
        .bind(t)
        .bind(proposals)
        .bind(task_creates)
        .fetch_optional(&mut **tx)
        .await?;
        if charged.is_none() {
            let what = if t > 0 {
                format!("{task_creates} task suggestions")
            } else {
                format!("{proposals} proposals")
            };
            return Err(RunError::LimitExceeded(format!(
                "The run reached its limit of {what}."
            )));
        }
        Ok(None)
    }

    /// Gives back what [`begin`](Self::begin) charged for a write that did not happen and will
    /// be tried again.
    async fn uncharge(&mut self, spec: &Spec) -> Result<(), RunError> {
        let (writes, p, t) = match spec.charge {
            Charge::Task => (1_i32, 0_i32, 1_i32),
            Charge::Proposal => (1, 1, 0),
            Charge::Write => (1, 0, 0),
            Charge::Nothing => return Ok(()),
        };
        let run_id = self.cx.run.id;
        let tx = self.cx.tx().await?;
        sqlx::query(
            "UPDATE loops.run
             SET writes = writes - $2, proposals = proposals - $3, task_creates = task_creates - $4
             WHERE id = $1",
        )
        .bind(run_id)
        .bind(writes)
        .bind(p)
        .bind(t)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// A refusal or failure of Tasks: a transient failure gives the charge back and retries; any
    /// other answer is a `failed` output with a fixed reason.
    async fn tasks_refusal(
        &mut self,
        spec: &Spec,
        error: &TasksError,
    ) -> Result<Outcome, RunError> {
        let reason = match error {
            TasksError::Disabled | TasksError::Unavailable | TasksError::ProviderUnavailable => {
                self.uncharge(spec).await?;
                return Err(RunError::transient(
                    wrapt_loops_api::ErrorClass::ExecutorError,
                    "Tasks is unavailable.",
                ));
            }
            // The per-source create limit (PRD-01 §9) is retryable, like Notes' rate limit.
            TasksError::RateLimited { .. } => {
                self.uncharge(spec).await?;
                return Err(RunError::transient(
                    wrapt_loops_api::ErrorClass::ExecutorError,
                    "Tasks rate-limited the run's creates.",
                ));
            }
            TasksError::Forbidden => "tasks refused the write: not permitted",
            TasksError::Invalid(_) | TasksError::PullRequestNotFound | TasksError::InvalidUrl => {
                "tasks refused the write: invalid task"
            }
            TasksError::Conflict(_) | TasksError::CodedConflict(_) => {
                "tasks refused the write: conflict"
            }
            TasksError::ProjectRequired
            | TasksError::ProjectModuleDisabled
            | TasksError::ProjectArchived
            | TasksError::ProjectNotFound => "tasks refused the write: project not available",
            TasksError::NotFound => "tasks refused the write: source not found",
            TasksError::VersionConflict { .. }
            | TasksError::PreconditionRequired
            | TasksError::SuggestionEdited => "tasks refused the write: version conflict",
        };
        Ok(Outcome::failed(reason))
    }

    /// As [`tasks_refusal`](Self::tasks_refusal), for Notes.
    async fn notes_refusal(
        &mut self,
        spec: &Spec,
        error: &NotesError,
    ) -> Result<Outcome, RunError> {
        let reason = match error {
            NotesError::Disabled | NotesError::Unavailable | NotesError::RateLimited => {
                self.uncharge(spec).await?;
                return Err(RunError::transient(
                    wrapt_loops_api::ErrorClass::ExecutorError,
                    "Notes is unavailable.",
                ));
            }
            NotesError::NotForAgents => {
                "notes refused the write: the destination does not accept agent writes"
            }
            NotesError::Forbidden | NotesError::Denied(_) => {
                "notes refused the write: not permitted"
            }
            NotesError::NotFound => "notes refused the write: space or parent not found",
            NotesError::Invalid(_) | NotesError::Ops(_) => "notes refused the write: invalid page",
            NotesError::ProjectRequired
            | NotesError::ProjectModuleDisabled
            | NotesError::ProjectArchived
            | NotesError::ProjectNotFound => "notes refused the write: project not available",
            NotesError::Conflict(_)
            | NotesError::CodedConflict(_)
            | NotesError::VersionConflict { .. }
            | NotesError::PreconditionRequired
            | NotesError::IdempotencyKeyReused => "notes refused the write: conflict",
        };
        Ok(Outcome::failed(reason))
    }

    /// As [`tasks_refusal`](Self::tasks_refusal), for the proposal gate.
    async fn shell_refusal(
        &mut self,
        spec: &Spec,
        error: &ShellError,
    ) -> Result<Outcome, RunError> {
        let reason = match error {
            ShellError::Unavailable(_) | ShellError::Internal(_) => {
                self.uncharge(spec).await?;
                return Err(RunError::transient(
                    wrapt_loops_api::ErrorClass::ExecutorError,
                    "The review service is unavailable.",
                ));
            }
            ShellError::Forbidden | ShellError::PolicyRefused(_) => DENIED,
            ShellError::NotFound => "the proposal target was not found",
            ShellError::ProjectRequired
            | ShellError::ProjectModuleDisabled
            | ShellError::ProjectArchived => "the proposal's project is not available",
            ShellError::Invalid(_) | ShellError::UnknownType(_) | ShellError::TooLarge => {
                "the proposal was refused as invalid"
            }
            ShellError::Conflict(_)
            | ShellError::Stale { .. }
            | ShellError::RevertConflict { .. }
            | ShellError::VersionConflict
            | ShellError::IdempotencyKeyReused => "the proposal conflicts with the current state",
        };
        Ok(Outcome::failed(reason))
    }

    /// Records a test run's would-be output: state `test` and a bounded preview. No module is
    /// called and nothing reaches the Inbox.
    async fn record_test(&mut self, spec: &Spec, preview: Value) -> Result<Written, RunError> {
        let preview = bounded_preview(preview);
        self.insert(
            spec,
            &Outcome {
                state: OutputState::Test,
                target_ref: None,
                proposal_ref: None,
                reason: None,
            },
            Some(preview),
        )
        .await
    }

    async fn record(&mut self, spec: &Spec, outcome: Outcome) -> Result<Written, RunError> {
        self.insert(spec, &outcome, None).await
    }

    async fn insert(
        &mut self,
        spec: &Spec,
        outcome: &Outcome,
        preview: Option<Value>,
    ) -> Result<Written, RunError> {
        let (run_id, now) = (self.cx.run.id, self.cx.now());
        let tx = self.cx.tx().await?;
        insert_output(tx, run_id, now, spec, outcome, preview).await
    }
}

/// Counts one tool call of run `run_id` in `tx`; `false` (nothing counted) when the run already
/// used `limit` of them.
pub(crate) async fn charge_tool_call_in(
    tx: &mut wrapt_db::Tx,
    run_id: Uuid,
    limit: u32,
) -> Result<bool, RunError> {
    let charged: Option<i32> = sqlx::query_scalar(
        "UPDATE loops.run SET tool_calls = tool_calls + 1
         WHERE id = $1 AND tool_calls < $2 RETURNING tool_calls",
    )
    .bind(run_id)
    .bind(i64::from(limit))
    .fetch_optional(&mut **tx)
    .await?;
    Ok(charged.is_some())
}

/// Inserts (or finds, by its key) the output row and logs it. The run log names the output by
/// kind, state and refs: no content.
pub(crate) async fn insert_output(
    tx: &mut wrapt_db::Tx,
    run_id: Uuid,
    now: wrapt_core::time::Timestamp,
    spec: &Spec,
    outcome: &Outcome,
    preview: Option<Value>,
) -> Result<Written, RunError> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO loops.output
            (id, run_id, kind, idempotency_key, tool, target_ref, proposal_ref, state,
             confidence, reason, preview, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::float8::numeric(4, 3), $10, $11, $12, $12)
         ON CONFLICT (idempotency_key) DO NOTHING",
    )
    .bind(id)
    .bind(run_id)
    .bind(spec.kind.as_str())
    .bind(&spec.key)
    .bind(&spec.tool)
    .bind(&outcome.target_ref)
    .bind(&outcome.proposal_ref)
    .bind(outcome.state.as_str())
    .bind(spec.confidence.map(|c| c.clamp(0.0, 1.0)))
    .bind(&outcome.reason)
    .bind(&preview)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    let row = sqlx::query(
        "SELECT id, kind, state, target_ref, proposal_ref, reason
         FROM loops.output WHERE idempotency_key = $1",
    )
    .bind(&spec.key)
    .fetch_one(&mut **tx)
    .await?;
    let written = written_of(&row, false)?;
    store::append_event(
        tx,
        run_id,
        now,
        "output",
        json!({
            "kind": written.kind.as_str(),
            "tool": spec.tool,
            "state": written.state.as_str(),
            "target_ref": written.target_ref,
            "proposal_ref": written.proposal_ref,
        }),
    )
    .await?;
    Ok(written)
}

/// Sets the report of a run held by someone else's step (the run agent's `report_run`) and
/// records the `run_report` output once. The caller has locked the run and checked its state and
/// the sizes.
pub(crate) async fn report_in_tx(
    tx: &mut wrapt_db::Tx,
    run: &store::RunRow,
    loop_id: Uuid,
    run_ref: &str,
    now: wrapt_core::time::Timestamp,
    summary: &str,
    result: Option<&Value>,
) -> Result<(), RunError> {
    sqlx::query("UPDATE loops.run SET summary = $2, result = $3 WHERE id = $1")
        .bind(run.id)
        .bind(summary)
        .bind(result)
        .execute(&mut **tx)
        .await?;
    let spec = Spec {
        kind: OutputKind::RunReport,
        tool: "loops.report_run".to_owned(),
        key: effect_key(loop_id, &run.trigger_key, OutputKind::RunReport, "run", ""),
        target: None,
        confidence: None,
        charge: Charge::Nothing,
    };
    let test = run.mode() == RunMode::Test;
    let outcome = Outcome {
        state: if test {
            OutputState::Test
        } else {
            OutputState::Recorded
        },
        target_ref: Some(run_ref.to_owned()),
        proposal_ref: None,
        reason: None,
    };
    let preview = test.then(|| json!({"op": "report", "summary": summary}));
    insert_output(tx, run.id, now, &spec, &outcome, preview).await?;
    Ok(())
}

pub(crate) fn written_of(row: &sqlx::postgres::PgRow, replayed: bool) -> Result<Written, RunError> {
    let kind: String = row.try_get("kind")?;
    let state: String = row.try_get("state")?;
    Ok(Written {
        output_id: row.try_get("id")?,
        kind: OutputKind::parse(&kind).unwrap_or(OutputKind::RunReport),
        state: OutputState::parse(&state).unwrap_or(OutputState::Recorded),
        target_ref: row.try_get("target_ref")?,
        proposal_ref: row.try_get("proposal_ref")?,
        reason: row.try_get("reason")?,
        replayed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_effect_key_depends_on_every_part() {
        let id = Uuid::from_u128(1);
        let base = effect_key(id, "t", OutputKind::EntityCreate, "a", "f");
        assert_eq!(base.len(), 64);
        assert_eq!(
            base,
            effect_key(id, "t", OutputKind::EntityCreate, "a", "f")
        );
        for other in [
            effect_key(Uuid::from_u128(2), "t", OutputKind::EntityCreate, "a", "f"),
            effect_key(id, "u", OutputKind::EntityCreate, "a", "f"),
            effect_key(id, "t", OutputKind::EntityPatch, "a", "f"),
            effect_key(id, "t", OutputKind::EntityCreate, "b", "f"),
            effect_key(id, "t", OutputKind::EntityCreate, "a", "g"),
            // parts do not run together
            effect_key(id, "ta", OutputKind::EntityCreate, "", "f"),
        ] {
            assert_ne!(base, other);
        }
    }

    #[test]
    fn a_preview_over_the_bound_is_cut_and_marked() {
        let small = json!({"a": 1});
        assert_eq!(bounded_preview(small.clone()), small);
        let big = bounded_preview(json!({"text": "x".repeat(20_000)}));
        assert_eq!(big["truncated"], true);
        assert!(big.to_string().len() <= MAX_PREVIEW_BYTES);
    }
}
