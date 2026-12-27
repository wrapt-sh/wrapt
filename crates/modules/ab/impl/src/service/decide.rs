//! Decisions, iterations and alert acknowledgement (plan D22, ABT-FR-28 to 30).
//!
//! `:decide` validates and records the decision first, in one transaction: it locks the
//! experiment, checks the expected version, the status and everything the decision needs, writes
//! the decision, moves the status, switches the flag for a ship, links the meeting and the note,
//! and enqueues `ab.decision_follow_ups`. The follow-up tasks are created from the
//! recorded decision only, through C1 with idempotency keys: inline right after the commit, and by
//! the job when that fails, so a refused or stale request never creates a task.

use serde_json::Value;
use sqlx::Row as _;
use uuid::Uuid;
use wrapt_ab_api::{
    AbError, AcknowledgeAlert, Alert, AlertId, AlertKind, AlertResolvedV1, CreateExperiment,
    DecideExperiment, DecideResult, Decision, DecisionId, DecisionOutcome, Experiment,
    ExperimentDecidedV1, ExperimentStatus, IterateExperiment, NewMetric, NewVariant, PrimaryResult,
    SnapshotId, StopReason, TaskChip,
};
use wrapt_core::id::UserId;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, FieldError, Timestamp, Version};
use wrapt_db::Tx;
use wrapt_graph::{Access, LinkSource, NewLink};
use wrapt_jobs::JobDraft;
use wrapt_tasks_api::{CreateTask, Mode, SourceInput, Task, TasksError};

use super::read::Row;
use super::{Service, invalid, is_agent, unavailable};
use crate::jobs::DECISION_FOLLOW_UPS;
use crate::lifecycle::Verb;

const DAY_MICROS: i64 = 86_400_000_000;
const EXCERPT: usize = 280;
/// How long the follow-up job waits, so the inline step normally runs first.
const JOB_DELAY_MICROS: i64 = 30_000_000;

/// One follow-up task a decision owes, fixed when the decision is recorded.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct FollowUpSpec {
    /// The task asks to remove the flag; its key is kept as the experiment's `removal_task`.
    pub(crate) removal: bool,
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) due_date: Option<String>,
    pub(crate) idempotency_key: String,
}

/// What `ab.decision_follow_ups` needs to create a decision's tasks. Enqueued in the
/// decision's transaction, unique per decision.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct FollowUpArgs {
    pub(crate) experiment_id: Uuid,
    pub(crate) decision_id: Uuid,
    /// The experiment's key, the tasks' source.
    pub(crate) reference: String,
    pub(crate) owner_id: Uuid,
    pub(crate) tasks: Vec<FollowUpSpec>,
}

/// The result of `decide_tx`.
pub(crate) struct Decided {
    pub(crate) key: String,
    pub(crate) version: Version,
    pub(crate) decision: Decision,
    pub(crate) follow_ups: FollowUpArgs,
}

fn bad(pointer: &str, message: &str) -> FieldError {
    FieldError::new(pointer, "invalid_value", message)
}

/// The verdict of a snapshot's primary metric: the stored one, else read off its interval.
fn verdict_of(stats: &Value) -> Option<String> {
    let primary = stats.get("primary")?;
    if let Some(v) = primary.get("verdict").and_then(Value::as_str) {
        return Some(v.to_owned());
    }
    let (lo, hi) = (
        primary.get("ci_low")?.as_f64()?,
        primary.get("ci_high")?.as_f64()?,
    );
    Some(
        if lo > 0.0 {
            "significant_positive"
        } else if hi < 0.0 {
            "significant_negative"
        } else {
            "inconclusive"
        }
        .to_owned(),
    )
}

/// What the decision knows about the results of the experiment's current phase: a result of an
/// earlier phase (other targeting or weights) does not stand for it.
struct Looks {
    /// The frozen decision-grade snapshot, when one exists.
    frozen: Option<(Uuid, Value)>,
    /// The latest snapshot at decision time.
    latest: Option<(Uuid, Value, bool)>,
}

async fn looks_of(tx: &mut Tx, experiment: Uuid, phase: i64) -> Result<Looks, AbError> {
    // The scheduler's decision-grade snapshot is frozen at the first one; a hand-entered
    // (manual) decision-grade snapshot can be corrected, so the newest one counts.
    let frozen = sqlx::query(
        "SELECT id, stats FROM experiments.result_snapshot
         WHERE experiment_id = $1 AND phase = $2 AND decision_grade AND kind <> 'manual'
         ORDER BY computed_at, id LIMIT 1",
    )
    .bind(experiment)
    .bind(phase)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let frozen = match frozen {
        Some(r) => Some(r),
        None => sqlx::query(
            "SELECT id, stats FROM experiments.result_snapshot
             WHERE experiment_id = $1 AND phase = $2 AND decision_grade AND kind = 'manual'
             ORDER BY computed_at DESC, id DESC LIMIT 1",
        )
        .bind(experiment)
        .bind(phase)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?,
    };
    let latest = sqlx::query(
        "SELECT id, stats, decision_grade FROM experiments.result_snapshot
         WHERE experiment_id = $1 AND phase = $2 ORDER BY computed_at DESC, id DESC LIMIT 1",
    )
    .bind(experiment)
    .bind(phase)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(Looks {
        frozen: frozen
            .map(|r| {
                Ok::<_, AbError>((
                    r.try_get("id").map_err(unavailable)?,
                    r.try_get("stats").map_err(unavailable)?,
                ))
            })
            .transpose()?,
        latest: latest
            .map(|r| {
                Ok::<_, AbError>((
                    r.try_get("id").map_err(unavailable)?,
                    r.try_get("stats").map_err(unavailable)?,
                    r.try_get("decision_grade").map_err(unavailable)?,
                ))
            })
            .transpose()?,
    })
}

/// A reference to a meeting or note that must exist and be readable.
struct Linked {
    reference: String,
    id: Uuid,
}

impl Service {
    pub(crate) async fn decision_of(
        &self,
        tx: &mut Tx,
        experiment: Uuid,
    ) -> Result<Option<Decision>, AbError> {
        let found = sqlx::query(
            "SELECT d.id, d.outcome, d.variant_key, d.rationale, d.decided_by, d.decided_at,
                    d.meeting_ref, d.note_ref, d.decision_grade_snapshot_id, d.latest_snapshot_id,
                    d.early_decision_reason, d.replanned_after_view, s.stats AS frozen_stats
             FROM experiments.decision d
             LEFT JOIN experiments.result_snapshot s ON s.id = d.decision_grade_snapshot_id
             WHERE d.experiment_id = $1 ORDER BY d.decided_at DESC, d.id DESC LIMIT 1",
        )
        .bind(experiment)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        let Some(r) = found else { return Ok(None) };
        let e = unavailable;
        let outcome: String = r.try_get("outcome").map_err(e)?;
        let by: Uuid = r.try_get("decided_by").map_err(e)?;
        let frozen: Option<Value> = r.try_get("frozen_stats").map_err(e)?;
        let snapshot = |column: &str| -> Result<Option<SnapshotId>, AbError> {
            Ok(r.try_get::<Option<Uuid>, _>(column)
                .map_err(unavailable)?
                .map(SnapshotId::from_uuid))
        };
        Ok(Some(Decision {
            id: DecisionId::from_uuid(r.try_get("id").map_err(e)?),
            outcome: DecisionOutcome::parse(&outcome).ok_or_else(|| unavailable("bad outcome"))?,
            variant_key: r.try_get("variant_key").map_err(e)?,
            rationale: r.try_get("rationale").map_err(e)?,
            decided_by: self.person(by).await?,
            decided_at: r.try_get("decided_at").map_err(e)?,
            meeting_ref: r.try_get("meeting_ref").map_err(e)?,
            note_ref: r.try_get("note_ref").map_err(e)?,
            decision_grade_snapshot_id: snapshot("decision_grade_snapshot_id")?,
            latest_snapshot_id: snapshot("latest_snapshot_id")?,
            early_decision_reason: r.try_get("early_decision_reason").map_err(e)?,
            replanned_after_view: r.try_get("replanned_after_view").map_err(e)?,
            verdict: frozen.as_ref().and_then(verdict_of),
        }))
    }

    /// A meeting (`M-n`) or note (`N-n`) reference the viewer can read.
    async fn linked(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        pointer: &str,
        prefix: &str,
        value: Option<&str>,
        errors: &mut Vec<FieldError>,
    ) -> Result<Option<Linked>, AbError> {
        let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
            return Ok(None);
        };
        let what = if prefix == "M" { "meeting" } else { "note" };
        let found = match value.parse::<Ref>() {
            Ok(r) if r.to_string().starts_with(&format!("{prefix}-")) => {
                self.deps
                    .graph
                    .resolve_one(tx, cx.principal(), &r)
                    .await
                    .map_err(unavailable)?
                    .id
            }
            _ => None,
        };
        match found {
            Some(id) => Ok(Some(Linked {
                reference: value.to_owned(),
                id,
            })),
            None => {
                errors.push(bad(pointer, &format!("The {what} was not found.")));
                Ok(None)
            }
        }
    }

    /// Creates one follow-up task through C1 (a person decided, so `create`). The idempotency key
    /// makes a repeat return the task the first call created.
    async fn follow_up_task(
        &self,
        cx: &Ctx,
        args: &FollowUpArgs,
        spec: &FollowUpSpec,
    ) -> Result<Task, AbError> {
        let input = CreateTask {
            mode: Some(Mode::Create),
            title: spec.title.clone(),
            type_key: "dev".to_owned(),
            status: None,
            cancel_reason: None,
            priority: None,
            assignee_id: None,
            labels: Vec::new(),
            due_date: spec.due_date.as_deref().and_then(|d| d.parse().ok()),
            parent: None,
            // An empty description still takes the type's template (an explicit empty string stays blank).
            description_md: Some(spec.description.clone()).filter(|d| !d.is_empty()),
            project: None,
            custom: serde_json::Map::new(),
            visibility: None,
            principals: Vec::new(),
            source: Some(SourceInput {
                reference: args.reference.clone(),
                anchor: None,
                meta: None,
                excerpt: None,
                owner: Some(UserId::from_uuid(args.owner_id)),
            }),
            assignee_hint: None,
            confidence: None,
            ai_provenance: None,
            idempotency_key: Some(spec.idempotency_key.clone()),
        };
        self.tasks()?.create(cx, input).await.map_err(|e| match e {
            TasksError::Forbidden => AbError::Forbidden,
            TasksError::Invalid(errors) => AbError::Invalid(errors),
            other => unavailable(format!("tasks: {other}")),
        })
    }

    /// The follow-up step of a recorded decision: creates its tasks through C1 under
    /// their idempotency keys, links them to the experiment and records the removal task. It is
    /// idempotent (a repeat finds the tasks by their keys and the links exist already), so the
    /// inline run after the commit and the `ab.decision_follow_ups` job can both run it.
    pub(crate) async fn run_follow_ups(
        &self,
        cx: &Ctx,
        args: &FollowUpArgs,
    ) -> Result<Vec<Task>, AbError> {
        let mut tasks = Vec::with_capacity(args.tasks.len());
        for spec in &args.tasks {
            tasks.push(self.follow_up_task(cx, args, spec).await?);
        }
        if tasks.is_empty() {
            return Ok(tasks);
        }
        let mut tx = self.begin_write(cx).await?;
        for (spec, task) in args.tasks.iter().zip(&tasks) {
            self.deps
                .graph
                .link(
                    &mut tx,
                    Access::System,
                    NewLink {
                        from: args.experiment_id,
                        to: task.id.as_uuid(),
                        kind: "follow_up".to_owned(),
                        source: LinkSource::User,
                        anchor: None,
                    },
                )
                .await
                .map_err(unavailable)?;
            if spec.removal {
                sqlx::query(
                    "UPDATE experiments.experiment SET removal_task_key = $2 WHERE id = $1",
                )
                .bind(args.experiment_id)
                .bind(&task.key)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            }
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(tasks)
    }

    /// Everything `:decide` can refuse without writing; run before Tasks is called and again
    /// under the row lock.
    async fn decide_checks(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &Row,
        input: &DecideExperiment,
    ) -> Result<(Vec<FieldError>, Looks, Option<Linked>, Option<Linked>), AbError> {
        let mut errors = Vec::new();
        if input.rationale.trim().is_empty() {
            errors.push(bad("/rationale", "Say why you decided this."));
        }
        if input.rationale.chars().count() > 10_000 {
            errors.push(bad(
                "/rationale",
                "The rationale is at most 10,000 characters.",
            ));
        }
        if input.outcome == DecisionOutcome::Ship {
            let variants = super::read::variants_of(tx, row.id).await?;
            match input.variant_key.as_deref() {
                Some(k) if variants.iter().any(|v| v.key == k && !v.is_control) => {}
                Some(_) => errors.push(bad(
                    "/variant_key",
                    "Ship one of the test arms; the control is the rollback.",
                )),
                None => errors.push(bad("/variant_key", "Say which variant to ship.")),
            }
        }
        let looks = looks_of(tx, row.id, row.phase.max(1)).await?;
        if looks.frozen.is_none()
            && input
                .early_decision_reason
                .as_deref()
                .is_none_or(|r| r.trim().is_empty())
        {
            errors.push(bad(
                "/early_decision_reason",
                "There is no decision-grade result yet; say why you decide now.",
            ));
        }
        let open_srm: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM experiments.alert WHERE experiment_id = $1 AND kind = 'srm' AND resolved_at IS NULL",
        )
        .bind(row.id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        if open_srm.is_some() {
            errors.push(bad(
                "/alerts",
                "A sample ratio mismatch alert is open; acknowledge it with a reason first.",
            ));
        }
        let meeting = self
            .linked(
                tx,
                cx,
                "/meeting_ref",
                "M",
                input.meeting_ref.as_deref(),
                &mut errors,
            )
            .await?;
        let note = self
            .linked(
                tx,
                cx,
                "/note_ref",
                "N",
                input.note_ref.as_deref(),
                &mut errors,
            )
            .await?;
        Ok((errors, looks, meeting, note))
    }

    /// `:decide`: the decision transaction, then the follow-up tasks from the recorded decision.
    pub(crate) async fn decide_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        input: DecideExperiment,
        expected: Option<Version>,
    ) -> Result<DecideResult, AbError> {
        let mut tx = self.begin_write(cx).await?;
        let decided = self.decide_tx(&mut tx, cx, key, &input, expected).await?;
        tx.commit().await.map_err(unavailable)?;
        // Best effort: when Tasks is unavailable the decision stands, the response lists no task
        // and the `ab.decision_follow_ups` job creates them.
        let tasks = match self.run_follow_ups(cx, &decided.follow_ups).await {
            Ok(tasks) => tasks,
            Err(error) => {
                tracing::warn!(%error, "the decision's follow-up tasks are left to the job");
                Vec::new()
            }
        };
        Ok(DecideResult {
            experiment: self.get_experiment(cx, &decided.key).await?,
            decision: decided.decision,
            tasks: tasks
                .iter()
                .map(|t| TaskChip {
                    key: t.key.clone(),
                    title: t.title.clone(),
                    status: Some(t.status.as_str().to_owned()),
                })
                .collect(),
        })
    }

    /// The decision in the caller's transaction: authorizes, locks the experiment, checks the
    /// expected version, the status and everything the decision needs, stops a running test,
    /// records the decision, moves the status, switches the flag for a ship, links the meeting
    /// and the note, writes the event and enqueues the follow-up job. Nothing outside the
    /// transaction is touched, so a refused or stale request creates no task.
    pub(crate) async fn decide_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: &DecideExperiment,
        expected: Option<Version>,
    ) -> Result<Decided, AbError> {
        self.enabled(cx)?;
        // Agents never decide; they propose (`ab.propose_change`).
        if is_agent(cx) {
            return Err(AbError::Forbidden);
        }
        let (which, seen) = self.pre_in(tx, cx, key).await?;
        self.owner_or_reviewer(cx, &seen)?;
        if !matches!(
            seen.status,
            ExperimentStatus::Stopped | ExperimentStatus::Running
        ) {
            return Err(AbError::Conflict { existing: None });
        }

        let mut row = self.lock_in(tx, &which, expected).await?;
        if !matches!(
            row.status,
            ExperimentStatus::Stopped | ExperimentStatus::Running
        ) {
            return Err(AbError::Conflict { existing: None });
        }
        let (errors, looks, meeting, note) = self.decide_checks(tx, cx, &row, input).await?;
        if !errors.is_empty() {
            return Err(AbError::Invalid(errors));
        }
        let flag_key: Option<String> = match row.flag_id {
            Some(flag) => sqlx::query_scalar("SELECT key FROM experiments.flag WHERE id = $1")
                .bind(flag)
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?,
            None => None,
        };
        let outcome = input.outcome.as_str();
        let excerpt: String = input.rationale.trim().chars().take(EXCERPT).collect();
        if row.status == ExperimentStatus::Running {
            Verb::Stop.admits(row.status)?;
            self.do_stop(
                tx,
                cx,
                &mut row,
                StopReason::Business,
                Some("Decided before the planned end.".to_owned()),
            )
            .await?;
        }
        Verb::Decide.admits(row.status)?;
        let replanned_after_view: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM experiments.replan WHERE experiment_id = $1 AND last_snapshot_viewed_at IS NOT NULL)",
        )
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        let decision_id = Uuid::now_v7();
        let early = input
            .early_decision_reason
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty() && looks.frozen.is_none());
        let variant = (input.outcome == DecisionOutcome::Ship)
            .then(|| input.variant_key.clone())
            .flatten();
        sqlx::query(
            "INSERT INTO experiments.decision (id, experiment_id, outcome, variant_key, rationale,
                decided_by, decided_at, meeting_ref, note_ref, decision_grade_snapshot_id,
                latest_snapshot_id, early_decision_reason, replanned_after_view)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(decision_id)
        .bind(row.id)
        .bind(outcome)
        .bind(&variant)
        .bind(input.rationale.trim())
        .bind(cx.actor().user_id().as_uuid())
        .bind(cx.now())
        .bind(meeting.as_ref().map(|m| m.reference.clone()))
        .bind(note.as_ref().map(|n| n.reference.clone()))
        .bind(looks.frozen.as_ref().map(|f| f.0))
        .bind(looks.latest.as_ref().map(|l| l.0))
        .bind(early)
        .bind(replanned_after_view)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        sqlx::query("UPDATE experiments.experiment SET status = 'decided' WHERE id = $1")
            .bind(row.id)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        let version = self.touch(tx, cx, &row).await?;
        self.chip(tx, row.id, ExperimentStatus::Decided).await?;
        row.status = ExperimentStatus::Decided;
        if let (DecisionOutcome::Ship, Some(variant), Some(_)) =
            (input.outcome, variant.as_deref(), row.flag_id)
        {
            self.force_experiment_value(tx, row.id, variant)
                .await
                .map_err(|e| match e {
                    AbError::NotFound => {
                        invalid("/variant_key", "The variant has no flag value to roll out.")
                    }
                    other => other,
                })?;
        }
        let access = Access::Viewer(cx.principal());
        let link = |from: Uuid, to: Uuid, kind: &str| NewLink {
            from,
            to,
            kind: kind.to_owned(),
            source: LinkSource::User,
            anchor: None,
        };
        if let Some(m) = &meeting {
            self.deps
                .graph
                .link(tx, access, link(row.id, m.id, "discussed_in"))
                .await
                .map_err(unavailable)?;
        }
        if let Some(n) = &note {
            self.deps
                .graph
                .link(tx, access, link(n.id, row.id, "attached"))
                .await
                .map_err(unavailable)?;
        }
        let authoritative = looks
            .frozen
            .as_ref()
            .map(|f| &f.1)
            .or(looks.latest.as_ref().map(|l| &l.1));
        let primary_result = authoritative.and_then(|stats| {
            let p = stats.get("primary")?;
            Some(PrimaryResult {
                metric: p
                    .get("metric")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                lift: p.get("lift").and_then(Value::as_f64),
                ci_low: p.get("ci_low").and_then(Value::as_f64),
                ci_high: p.get("ci_high").and_then(Value::as_f64),
                decision_grade: looks.frozen.is_some(),
            })
        });
        self.emit(
            tx,
            "ab.experiment.decided",
            &row,
            version,
            &ExperimentDecidedV1 {
                origin_task: Some(row.origin_task_key.clone()),
                outcome: input.outcome,
                variant_key: variant.clone(),
                rationale_excerpt: excerpt.clone(),
                primary_result,
            },
        )
        .await?;
        let decision = self
            .decision_of(tx, row.id)
            .await?
            .ok_or_else(|| unavailable("decision vanished"))?;
        // The follow-up tasks are created from the recorded decision, after this transaction
        // commits: inline by the caller, and by the job when that fails.
        let mut tasks = Vec::new();
        let due = |days: i64| -> Result<Option<String>, AbError> {
            let at = Timestamp::from_microsecond(cx.now().as_microsecond() + days * DAY_MICROS)
                .map_err(unavailable)?
                .to_string();
            Ok(at.get(..10).map(str::to_owned))
        };
        let name = row.key();
        let id = row.id;
        let mut n = 0;
        if input.outcome == DecisionOutcome::Ship {
            n += 1;
            let variant = input.variant_key.clone().unwrap_or_default();
            tasks.push(FollowUpSpec {
                removal: false,
                title: format!("Roll out {name} variant {variant} to 100%"),
                description: format!("{name} decided to ship variant {variant}. {excerpt}"),
                due_date: due(14)?,
                idempotency_key: format!("ab:{id}:decision:{outcome}:{n}"),
            });
        }
        if input.outcome != DecisionOutcome::Iterate
            && let Some(flag) = flag_key.as_deref()
        {
            n += 1;
            tasks.push(FollowUpSpec {
                removal: true,
                title: format!("Remove flag `{flag}`"),
                description: format!("{name} is decided ({outcome}). Remove the feature flag `{flag}` once the change is in the code. {excerpt}"),
                due_date: due(14)?,
                idempotency_key: format!("ab:{id}:decision:{outcome}:{n}"),
            });
        }
        let follow_ups = FollowUpArgs {
            experiment_id: id,
            decision_id,
            reference: name.clone(),
            owner_id: row.owner_id,
            tasks,
        };
        if !follow_ups.tasks.is_empty() {
            let jobs = self
                .deps
                .jobs
                .get()
                .ok_or_else(|| unavailable("the jobs registry is not bound"))?;
            // Delayed a little so the inline step normally finishes first; the job is then a
            // no-op that finds the tasks by their idempotency keys.
            let at = Timestamp::from_microsecond(cx.now().as_microsecond() + JOB_DELAY_MICROS)
                .map_err(unavailable)?;
            jobs.enqueue(
                tx,
                JobDraft::new(DECISION_FOLLOW_UPS, &follow_ups)
                    .run_at(at)
                    .unique_key(&format!("ab-decision:{decision_id}")),
            )
            .await
            .map_err(unavailable)?;
        }
        Ok(Decided {
            key: name,
            version,
            decision,
            follow_ups,
        })
    }

    pub(crate) async fn iterate_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        input: IterateExperiment,
    ) -> Result<Experiment, AbError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(AbError::Forbidden);
        }
        let (_, seen) = self.pre(cx, key).await?;
        self.owner_or_reviewer(cx, &seen)?;
        if seen.status != ExperimentStatus::Decided {
            return Err(AbError::Conflict { existing: None });
        }
        let old = self.get_experiment(cx, key).await?;
        let title = input.title.map_or_else(
            || {
                let suffix = " (iteration)";
                let room = 200 - suffix.chars().count();
                format!(
                    "{}{suffix}",
                    old.title.chars().take(room).collect::<String>()
                )
            },
            |t| t.trim().to_owned(),
        );
        let project = seen.project_id.map(|p| p.to_string());
        let draft = self
            .create_experiment(
                cx,
                CreateExperiment {
                    title,
                    hypothesis: old.hypothesis.clone(),
                    origin_task: Some(old.origin_task.key.clone()),
                    surface: Some(old.surface),
                    unit_type: Some(old.unit_type),
                    delivery: old.delivery,
                    owner_id: None,
                    property: old.property.as_ref().map(|p| p.slug.clone()),
                    variants: Some(
                        old.variants
                            .iter()
                            .map(|v| NewVariant {
                                key: v.key.clone(),
                                name: v.name.clone(),
                                description: v.description.clone(),
                                weight: v.weight,
                            })
                            .collect(),
                    ),
                    metrics: old
                        .metrics
                        .iter()
                        .map(|m| NewMetric {
                            key: m.key.clone().filter(|_| !m.free_text),
                            version: m.version,
                            name: m.free_text.then(|| m.name.clone()),
                            role: m.role,
                            direction: Some(m.direction),
                            ni_margin: m.ni_margin,
                            capping: m.capping,
                        })
                        .collect(),
                    audience_id: old.audience_id,
                    condition: old.condition.clone(),
                    coverage: Some(old.coverage),
                    results_mode: Some(old.results_mode),
                    analysis_mode: Some(old.analysis_mode),
                    planned_units_per_arm: None,
                    mde_rel: old.mde_rel,
                    alpha: Some(old.alpha),
                    power: Some(old.power),
                    max_duration_days: Some(old.max_duration_days),
                    cuped: Some(old.cuped),
                    auto_stop_on_breach: Some(old.auto_stop_on_breach),
                    sticky_bucketing: Some(old.sticky_bucketing),
                    ai_drafted: false,
                    environment: Some(old.environment.clone()),
                },
                project.as_deref(),
            )
            .await?;
        let mut tx = self.begin_write(cx).await?;
        self.deps
            .graph
            .link(
                &mut tx,
                Access::Viewer(cx.principal()),
                NewLink {
                    from: draft.id.as_uuid(),
                    to: old.id.as_uuid(),
                    kind: "iterates".to_owned(),
                    source: LinkSource::User,
                    anchor: None,
                },
            )
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        self.get_experiment(cx, &draft.key).await
    }

    pub(crate) async fn ack_alert(
        &self,
        cx: &Ctx,
        key: &str,
        alert: AlertId,
        input: AcknowledgeAlert,
    ) -> Result<Alert, AbError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(AbError::Forbidden);
        }
        let (which, seen) = self.pre(cx, key).await?;
        self.owner_or_reviewer(cx, &seen)?;
        let (mut tx, row) = self.lock(cx, &which, None).await?;
        let found = sqlx::query(
            "SELECT kind, opened_at, resolved_at FROM experiments.alert WHERE id = $1 AND experiment_id = $2 FOR UPDATE",
        )
        .bind(alert.as_uuid())
        .bind(row.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?
        .ok_or(AbError::NotFound)?;
        let kind: String = found.try_get("kind").map_err(unavailable)?;
        let kind = AlertKind::parse(&kind).ok_or_else(|| unavailable("bad alert kind"))?;
        let opened_at: Timestamp = found.try_get("opened_at").map_err(unavailable)?;
        let resolved: Option<Timestamp> = found.try_get("resolved_at").map_err(unavailable)?;
        if resolved.is_some() {
            return Err(AbError::Conflict { existing: None });
        }
        let reason = input
            .reason
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty());
        if reason.is_none() && matches!(kind, AlertKind::Srm | AlertKind::Guardrail) {
            return Err(invalid(
                "/reason",
                "Say why this alert is acknowledged; the decision record keeps the reason.",
            ));
        }
        let now = cx.now();
        let by = cx.actor().user_id().as_uuid();
        sqlx::query(
            "UPDATE experiments.alert SET resolved_at = $2, ack_by = $3, ack_at = $2, ack_reason = $4 WHERE id = $1",
        )
        .bind(alert.as_uuid())
        .bind(now)
        .bind(by)
        .bind(&reason)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        self.emit(
            &mut tx,
            "ab.alert.resolved",
            &row,
            row.version,
            &AlertResolvedV1 {
                kind,
                alert_id: alert.as_uuid(),
                acknowledged: true,
            },
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(Alert {
            id: alert,
            kind,
            opened_at,
            resolved_at: Some(now),
            ack_by: Some(UserId::from_uuid(by)),
            ack_at: Some(now),
            ack_reason: reason,
        })
    }
}
