//! The Loops service. Every method takes the caller's `Ctx`, authorizes itself and checks the
//! `loops.enabled` kill switch first. The run methods are declared here and implemented with the
//! run engine; until then they answer [`LoopsError::NotImplemented`].

use async_trait::async_trait;
use wrapt_core::{Ctx, Timestamp, Version};

use crate::{
    CreateLoop, EffectiveAccess, FreezeLoops, FreezeResult, ListLoops, ListRuns, Loop, LoopDetail,
    LoopPage, LoopVersion, LoopsError, PauseLoop, PluginToolListing, PreviewSchedule, PublishLoop,
    ReportRun, ReviewItem, Run, RunDetail, RunLogEntry, RunLoop, RunPage, SandboxOutcome,
    SaveDraft, TemplateInfo, UpdateLoop, VersionSummary,
};

/// The Loops service. In addition to the errors noted per method, every call can return
/// `Disabled` (kill switch) or `Unavailable` (dependency). Missing and unreadable loops have the
/// same `NotFound` result. Agents may create drafts and save draft versions; they never publish,
/// pause, resume, archive or freeze.
#[wrapt_core::contract]
#[async_trait]
pub trait LoopsService: Send + Sync {
    /// Creates a loop in `draft` with version 1 (a draft) and its triggers.
    ///
    /// # Errors
    /// `Forbidden` (guests, run agents), `InvalidDefinition`, `Invalid`.
    async fn create(&self, cx: &Ctx, input: CreateLoop) -> Result<LoopDetail, LoopsError>;

    /// [`create`](Self::create) with a caller-chosen idempotency key (the agent tool
    /// `loops.create`): the same user repeating the same request under the same key gets the loop
    /// the first call made; another request under the key is `Conflict("idempotency_key_reused")`.
    ///
    /// # Errors
    /// As `create`, plus `Conflict`.
    async fn create_with_key(
        &self,
        cx: &Ctx,
        idempotency_key: &str,
        input: CreateLoop,
    ) -> Result<LoopDetail, LoopsError>;

    /// Reads a loop by key or id with its current and draft versions.
    ///
    /// # Errors
    /// `NotFound`.
    async fn get(&self, cx: &Ctx, key: &str) -> Result<LoopDetail, LoopsError>;

    /// A simple page of the loops the caller can read, newest first. The query-language list
    /// arrives with the REST layer.
    ///
    /// # Errors
    /// `Invalid` for a bad cursor or limit.
    async fn list(&self, cx: &Ctx, query: ListLoops) -> Result<LoopPage, LoopsError>;

    /// Changes the name, the linked task or (admin only) the owner.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `NotOwner`, `VersionConflict`, `PreconditionRequired`, `Invalid`.
    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: UpdateLoop,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError>;

    /// Creates or replaces the draft version. Published versions are never changed.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `VersionConflict`, `PreconditionRequired`, `InvalidDefinition`.
    async fn save_draft(
        &self,
        cx: &Ctx,
        key: &str,
        input: SaveDraft,
        expected: Option<Version>,
    ) -> Result<LoopVersion, LoopsError>;

    /// The tools of enabled service plugins a loop may declare, with what each needs (PL8-4).
    ///
    /// # Errors
    /// `Forbidden` (no write on Loops), `Unavailable` (the catalog could not be read).
    async fn plugin_tools(&self, _cx: &Ctx) -> Result<PluginToolListing, LoopsError> {
        Err(LoopsError::NotImplemented)
    }

    /// The versions of a loop, newest first.
    ///
    /// # Errors
    /// `NotFound`.
    async fn list_versions(&self, cx: &Ctx, key: &str) -> Result<Vec<VersionSummary>, LoopsError>;

    /// One version by number.
    ///
    /// # Errors
    /// `NotFound`.
    async fn get_version(
        &self,
        cx: &Ctx,
        key: &str,
        version: u32,
    ) -> Result<LoopVersion, LoopsError>;

    /// The effective access of the draft (else the current version): the publish confirmation.
    ///
    /// # Errors
    /// `NotFound`.
    async fn effective_access(&self, cx: &Ctx, key: &str) -> Result<EffectiveAccess, LoopsError>;

    /// Publishes the draft: only a person, with the digest of the access they confirmed.
    ///
    /// # Errors
    /// `Forbidden` (agents), `NotOwner`, `AccessChanged`, `ClassUnavailable`, `Conflict` (no
    /// draft), `VersionConflict`.
    async fn publish(
        &self,
        cx: &Ctx,
        key: &str,
        input: PublishLoop,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError>;

    /// Pauses an active loop with a reason (cause `manual`).
    ///
    /// # Errors
    /// `Forbidden` (agents), `NotOwner`, `Invalid` (no reason), `LoopNotActive`.
    async fn pause(
        &self,
        cx: &Ctx,
        key: &str,
        input: PauseLoop,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError>;

    /// Resumes a paused loop.
    ///
    /// # Errors
    /// `Forbidden` (agents), `NotOwner`, `LoopNotActive` (not paused).
    async fn resume(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError>;

    /// Archives a loop; its schedules are removed.
    ///
    /// # Errors
    /// `Forbidden` (agents), `NotOwner`.
    async fn archive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Loop, LoopsError>;

    /// *Freeze loops* (LOOP-FR-63): pauses every active loop with cause `frozen`. Admin with a
    /// recent authentication.
    ///
    /// # Errors
    /// `Forbidden`, `StepUpRequired`.
    async fn freeze_all(&self, cx: &Ctx, input: FreezeLoops) -> Result<FreezeResult, LoopsError>;

    /// Resumes only the loops that a freeze paused. Admin with a recent authentication.
    ///
    /// # Errors
    /// `Forbidden`, `StepUpRequired`.
    async fn unfreeze_all(&self, cx: &Ctx) -> Result<FreezeResult, LoopsError>;

    /// The freeze of a move (OV4f, plan D2 step 3): pauses every active loop with cause `moving`.
    /// Running runs are not cancelled. Admin only (a system context passes; no step-up).
    ///
    /// # Errors
    /// `Forbidden`.
    async fn freeze_for_move(&self, cx: &Ctx) -> Result<FreezeResult, LoopsError>;

    /// Resumes only the loops that the freeze of a move paused (cause `moving`); a loop paused
    /// by a person or the engine stays paused. Admin only (a system context passes; no step-up).
    ///
    /// # Errors
    /// `Forbidden`.
    async fn unfreeze_after_move(&self, cx: &Ctx) -> Result<FreezeResult, LoopsError>;

    /// The templates with their availability.
    ///
    /// # Errors
    /// Only the common ones.
    async fn templates(&self, cx: &Ctx) -> Result<Vec<TemplateInfo>, LoopsError>;

    /// The next five fire instants of a cron pattern in a zone (LOOP-FR-10).
    ///
    /// # Errors
    /// `Invalid` for a bad pattern or zone.
    async fn preview_schedule(
        &self,
        cx: &Ctx,
        input: PreviewSchedule,
    ) -> Result<Vec<Timestamp>, LoopsError>;

    // ----- run side: declared now, implemented by the run engine ---------------------------

    /// The loop's outputs waiting for review (D16).
    ///
    /// # Errors
    /// `NotFound`; `NotImplemented` until the run engine exists.
    async fn list_reviews(&self, cx: &Ctx, key: &str) -> Result<Vec<ReviewItem>, LoopsError>;

    /// Starts a manual or test run.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `LoopNotActive`, `ClassUnavailable`; `NotImplemented` for now.
    async fn run(&self, cx: &Ctx, key: &str, input: RunLoop) -> Result<Run, LoopsError>;

    /// [`run`](Self::run) with a caller-chosen idempotency key (the agent tool `loops.run`): the
    /// same user repeating a request under the same key gets the run the first call admitted.
    ///
    /// # Errors
    /// As `run`.
    async fn run_with_key(
        &self,
        cx: &Ctx,
        key: &str,
        idempotency_key: &str,
        input: RunLoop,
    ) -> Result<Run, LoopsError>;

    /// Cancels a queued or running run.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`; `NotImplemented` for now.
    async fn cancel_run(&self, cx: &Ctx, key: &str, number: i64) -> Result<Run, LoopsError>;

    /// The run history of a loop.
    ///
    /// # Errors
    /// `NotFound`; `NotImplemented` for now.
    async fn list_runs(&self, cx: &Ctx, key: &str, query: ListRuns) -> Result<RunPage, LoopsError>;

    /// One run with its outputs.
    ///
    /// # Errors
    /// `NotFound`; `NotImplemented` for now.
    async fn get_run(&self, cx: &Ctx, key: &str, number: i64) -> Result<RunDetail, LoopsError>;

    /// A run's log after `after_seq`, at most `limit` entries (content, D15).
    ///
    /// # Errors
    /// `NotFound`; `NotImplemented` for now.
    async fn run_events(
        &self,
        cx: &Ctx,
        key: &str,
        number: i64,
        after_seq: Option<i64>,
        limit: Option<u32>,
    ) -> Result<Vec<RunLogEntry>, LoopsError>;

    /// A run agent reports its summary and result (own run only).
    ///
    /// # Errors
    /// `Forbidden`; `NotImplemented` for now.
    async fn report_run(&self, cx: &Ctx, run_ref: &str, input: ReportRun)
    -> Result<(), LoopsError>;

    /// The host reports how a sandbox run ended.
    ///
    /// # Errors
    /// `NotFound`; `NotImplemented` for now.
    async fn sandbox_finished(
        &self,
        cx: &Ctx,
        run_ref: &str,
        outcome: SandboxOutcome,
    ) -> Result<(), LoopsError>;
}
