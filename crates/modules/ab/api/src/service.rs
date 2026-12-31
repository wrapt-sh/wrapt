//! The A/B tests service boundary. Later groups add the lifecycle, flags and results.

use async_trait::async_trait;
use wrapt_core::page::Page;
use wrapt_core::{Ctx, Version};

use crate::{
    AbError, AcknowledgeAlert, Alert, AlertId, ArchiveExperiment, Checklist, CreateExperiment,
    DecideExperiment, DecideResult, Experiment, ExperimentHealth, ExperimentResults,
    ExperimentSummary, ExtendExperiment, ImportReport, IterateExperiment, ListExperiments,
    ManualResults, PlanResult, PlanSample, PropertyAa, QaCheck, RejectExperiment, ReplanExperiment,
    ResultSnapshot, SetPropertyAa, StopExperiment, UpdateExperiment,
};

/// The A/B tests service; every method authorizes its own caller. In addition to the errors
/// noted per method, every call can return `Disabled` (kill switch) or `Unavailable`.
/// Missing and unreadable resources have the same `NotFound` result.
#[wrapt_core::contract]
#[async_trait]
pub trait AbService: Send + Sync {
    /// Creates a draft experiment from an accepted task (C2).
    ///
    /// # Errors
    /// `Invalid` with field errors (`/origin_task` for a missing, suggested, closed or
    /// unreadable task), `Forbidden`, `MetricsUnavailable` for a catalog metric while the
    /// catalog is not wired.
    async fn create(&self, cx: &Ctx, input: CreateExperiment) -> Result<Experiment, AbError>;

    /// One experiment by key (`AB-n`) or id.
    ///
    /// # Errors
    /// `NotFound`, `Disabled` or `Unavailable`.
    async fn get(&self, cx: &Ctx, key: &str) -> Result<Experiment, AbError>;

    /// Merge-patches an experiment. A person's edit clears `ai_drafted`.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `VersionConflict` when `expected` is stale,
    /// `PreconditionRequired` for an agent without a version.
    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: UpdateExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError>;

    /// Readable experiments of a view, filtered, sorted and paged by the platform query.
    ///
    /// # Errors
    /// `InvalidQuery`, `CursorMismatch`.
    async fn list(
        &self,
        cx: &Ctx,
        request: ListExperiments,
    ) -> Result<Page<ExperimentSummary>, AbError>;

    /// The experiments a task originated, newest first, as the caller may read them.
    ///
    /// # Errors
    /// `NotFound` for a malformed task key.
    async fn summary_for_task(
        &self,
        cx: &Ctx,
        task_key: &str,
    ) -> Result<Vec<ExperimentSummary>, AbError>;

    /// The launch checklist (ABT-FR-05), computed now.
    ///
    /// # Errors
    /// `NotFound`, `Disabled` or `Unavailable`.
    async fn checklist(&self, cx: &Ctx, key: &str) -> Result<Checklist, AbError>;

    /// Sends a draft to review. An agent may submit on the owner's behalf. Under
    /// `ab.self_approval = no_review` a person's submission is also the approval.
    ///
    /// # Errors
    /// `Invalid` listing the missing checklist items (`/checklist/<key>`), `Conflict` when the
    /// experiment is not a draft, `Forbidden`, `VersionConflict`.
    async fn submit(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError>;

    /// A reviewer, or the owner while `ab.self_approval` allows it, approves. Never an agent.
    ///
    /// # Errors
    /// `Forbidden`, `Conflict` outside review, `VersionConflict`.
    async fn approve(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError>;

    /// Sends a submitted experiment back to draft with a reason.
    ///
    /// # Errors
    /// `Invalid` without a reason, `Forbidden`, `Conflict` outside review.
    async fn reject(
        &self,
        cx: &Ctx,
        key: &str,
        input: RejectExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError>;

    /// Starts an approved experiment, or schedules it when `start_at` is in the future. Never
    /// an agent.
    ///
    /// # Errors
    /// `Invalid` naming what blocks the start, `Forbidden`, `Conflict`.
    async fn start(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError>;

    /// Stops a running experiment for one of the PRD's reasons.
    ///
    /// # Errors
    /// `Forbidden`, `Conflict` unless running.
    async fn stop(
        &self,
        cx: &Ctx,
        key: &str,
        input: StopExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError>;

    /// Moves the planned end of a running experiment.
    ///
    /// # Errors
    /// `Invalid`, `Forbidden`, `Conflict` unless running.
    async fn extend(
        &self,
        cx: &Ctx,
        key: &str,
        input: ExtendExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError>;

    /// Declares a new planned sample size on the record.
    ///
    /// # Errors
    /// `Invalid`, `Forbidden`, `Conflict` unless running or once a decision-grade result exists.
    async fn replan(
        &self,
        cx: &Ctx,
        key: &str,
        input: ReplanExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError>;

    /// Archives a decided experiment whose flag-removal task is closed or waived.
    ///
    /// # Errors
    /// `Invalid` when neither holds, `Forbidden`, `Conflict` unless decided.
    async fn archive(
        &self,
        cx: &Ctx,
        key: &str,
        input: ArchiveExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError>;

    /// Marks an arm QA-checked, or clears the mark.
    ///
    /// # Errors
    /// `Invalid` for an unknown arm, `Forbidden`, `NotFound`.
    async fn qa(
        &self,
        cx: &Ctx,
        key: &str,
        input: QaCheck,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError>;

    /// The A/A state of a property.
    ///
    /// # Errors
    /// `NotFound` for an unknown property.
    async fn property_aa(&self, cx: &Ctx, property: &str) -> Result<PropertyAa, AbError>;

    /// Records or clears the A/A state of a property; reviewers and admins only.
    ///
    /// # Errors
    /// `Invalid` (a waiver needs a reason and `mandatory` refuses waivers), `Forbidden`,
    /// `NotFound`.
    async fn set_property_aa(
        &self,
        cx: &Ctx,
        property: &str,
        input: SetPropertyAa,
    ) -> Result<PropertyAa, AbError>;

    /// The power calculator (ABT-FR-17): units per arm, duration in whole weeks and the
    /// detectable lift for explicit inputs. With `experiment` the plan is written to that
    /// draft.
    ///
    /// # Errors
    /// `Invalid` with field errors, `MetricsUnavailable` when a catalog metric is given,
    /// `Forbidden` and `NotFound` for the experiment written to.
    async fn plan(
        &self,
        cx: &Ctx,
        input: PlanSample,
        expected: Option<Version>,
    ) -> Result<PlanResult, AbError>;

    /// Stores hand-entered results as a `manual` snapshot (ABT-FR-23), audited.
    ///
    /// # Errors
    /// `Invalid`, `Forbidden`, `Conflict` unless the experiment is stopped, or running with
    /// `results_mode = manual`.
    async fn manual_results(
        &self,
        cx: &Ctx,
        key: &str,
        input: ManualResults,
    ) -> Result<ResultSnapshot, AbError>;

    /// Imports experiments from CSV (PRD-08 section 13). Without `commit` nothing is written.
    ///
    /// # Errors
    /// `Invalid` with `/rows/<n>/<column>` pointers when a commit finds problems, `Forbidden`.
    async fn import(&self, cx: &Ctx, csv: &str, commit: bool) -> Result<ImportReport, AbError>;

    /// Records the decision of a stopped experiment (ABT-FR-28 to 30); a running one is stopped
    /// first. Agents never decide; they propose.
    ///
    /// # Errors
    /// `Invalid` (rationale, variant, early-decision reason, an open SRM alert), `Forbidden`,
    /// `Conflict` unless stopped or running, `VersionConflict`.
    async fn decide(
        &self,
        cx: &Ctx,
        key: &str,
        input: DecideExperiment,
        expected: Option<Version>,
    ) -> Result<DecideResult, AbError>;

    /// A new draft prefilled from a decided experiment: same origin task, an `iterates` link.
    ///
    /// # Errors
    /// `Conflict` unless the experiment is decided, `Forbidden`, `NotFound`.
    async fn iterate(
        &self,
        cx: &Ctx,
        key: &str,
        input: IterateExperiment,
    ) -> Result<Experiment, AbError>;

    /// Acknowledges an open alert so a decision is no longer blocked by it.
    ///
    /// # Errors
    /// `Invalid` without a reason for sample ratio mismatch and guardrail alerts, `Forbidden`,
    /// `NotFound`, `Conflict` when the alert is already resolved.
    async fn acknowledge_alert(
        &self,
        cx: &Ctx,
        key: &str,
        alert: AlertId,
        input: AcknowledgeAlert,
    ) -> Result<Alert, AbError>;

    /// The results page of an experiment: the latest snapshot per metric, the health, alerts and
    /// the exposure series. A person's read marks the returned snapshots as viewed (D21); an
    /// agent's does not.
    ///
    /// # Errors
    /// `NotFound`.
    async fn results(&self, cx: &Ctx, key: &str) -> Result<ExperimentResults, AbError>;

    /// The frozen decision-grade snapshot the experiment's decision points to
    /// (`Decision::decision_grade_snapshot_id`), whatever refreshed the results since. `None`
    /// when there is no decision or it was made without a decision-grade result. Reads with the
    /// authorization of `get`; it does not mark the snapshot as viewed.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`.
    async fn decision_snapshot(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<ResultSnapshot>, AbError>;

    /// Runs the health check now, at most once per 10 minutes per experiment.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `Conflict` unless the experiment is running, `RateLimited`.
    async fn refresh(&self, cx: &Ctx, key: &str) -> Result<ExperimentHealth, AbError>;
}
