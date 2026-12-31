//! The service traits. Minimal in group A; later groups extend them.

use async_trait::async_trait;
use wrapt_core::{Ctx, Timestamp};

use crate::{
    AcceptSuggestion, BackfillSource, BuildList, BuildSummary, CashflowReport, ChurnReport,
    CohortMatrix, CohortQuery, ConfigQuery, CreateExclusion, CreateMrrOverride,
    CreatePriceOverride, CreateSegment, CreateSource, CustomerDetail, CustomerList, CustomerQuery,
    Exclusion, ExclusionList, ExclusionPatch, LinkCustomer, LinkResult, MeteredReport, Methodology,
    MethodologyChange, MovementList, MovementQuery, MovementSeries, MrrOverride, MrrOverrideList,
    MrrOverridePatch, MrrSeries, PauseSource, PriceOverride, PriceOverrideList, PriceOverridePatch,
    QueueBuild, ReadQuery, RecordMethodologyChange, ReplaySource, RevenueError, RevenueStatus,
    RevenueSummary, SeatSettings, SeatSettingsPatch, Segment, SegmentList, SegmentPatch,
    SourceList, SourceSummary, UnmappedList,
};

/// Reads. Every method needs `revenue:read` and `dc:revenue`; `Disabled` while the gate is off.
#[wrapt_core::contract]
#[async_trait]
pub trait RevenueService: Send + Sync {
    /// Sources, builds and checks. With isolation on the sources are those of `project` (slug or
    /// id; `all`, or none named, covers every project the caller reaches).
    ///
    /// # Errors
    /// `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`, and the project errors.
    async fn status(&self, cx: &Ctx, project: Option<&str>) -> Result<RevenueStatus, RevenueError>;
}

/// Sources, builds and settings (revenue admins: an org admin holding `dc:revenue`).
#[wrapt_core::contract]
#[async_trait]
pub trait RevenueAdmin: Send + Sync {
    /// Connects a source.
    ///
    /// # Errors
    /// `Forbidden`, `DataClassRequired`, `Invalid`, `Disabled`, `Unavailable`.
    async fn create_source(
        &self,
        cx: &Ctx,
        input: CreateSource,
    ) -> Result<SourceSummary, RevenueError>;

    /// Pauses a source.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn pause_source(
        &self,
        cx: &Ctx,
        key: &str,
        input: PauseSource,
    ) -> Result<SourceSummary, RevenueError>;

    /// Resumes a paused source (also one that needed new credentials).
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn resume_source(&self, cx: &Ctx, key: &str) -> Result<SourceSummary, RevenueError>;

    /// Asks the Stripe connector to read the event feed now ("pull now").
    ///
    /// # Errors
    /// `NotFound`, `SourcePaused`, `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn pull_source(&self, cx: &Ctx, key: &str) -> Result<SourceSummary, RevenueError>;

    /// Re-runs the backfill of a source: every object kind, or one. Starts at once.
    ///
    /// # Errors
    /// `NotFound`, `SourcePaused`, `Invalid`, `Forbidden`, `DataClassRequired`, `Disabled`,
    /// `Unavailable`.
    async fn backfill_source(
        &self,
        cx: &Ctx,
        key: &str,
        input: BackfillSource,
    ) -> Result<SourceSummary, RevenueError>;

    /// Rebuilds the raw tables from the archive for a window: re-merges the sealed personal fields
    /// where the customer's key exists, writes pseudonyms where it does not. Runs as a job.
    ///
    /// # Errors
    /// `NotFound`, `Invalid`, `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn replay_source(
        &self,
        cx: &Ctx,
        key: &str,
        input: ReplaySource,
    ) -> Result<SourceSummary, RevenueError>;

    /// Queues a build and starts it. The build is queued through the same path as the dirty-flag
    /// tick (plan D11).
    ///
    /// # Errors
    /// `BuildInFlight`, `RunnerUnavailable`, `Forbidden`, `DataClassRequired`, `Disabled`,
    /// `Unavailable`.
    async fn queue_build(&self, cx: &Ctx, input: QueueBuild) -> Result<BuildSummary, RevenueError>;

    /// The builds, newest first, at most `limit` (default 20, at most 100).
    ///
    /// # Errors
    /// `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn list_builds(&self, cx: &Ctx, limit: Option<u32>) -> Result<BuildList, RevenueError>;
}

/// The published build, for other modules (C3: the Analytics watermark).
#[wrapt_core::contract]
#[async_trait]
pub trait RevenueBuilds: Send + Sync {
    /// `data_through` of the published build, `None` before the first publish.
    ///
    /// # Errors
    /// `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn data_through(&self, cx: &Ctx) -> Result<Option<Timestamp>, RevenueError>;
}

/// The Unmapped queue (`revenue:write`) and manual links (revenue admin, people only: agents
/// propose through `revenue.propose_change`, never write directly).
#[wrapt_core::contract]
#[async_trait]
pub trait RevenueMapping: Send + Sync {
    /// Customers without an account or a company, largest MRR first, with their open candidates.
    ///
    /// # Errors
    /// `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn unmapped(&self, cx: &Ctx, limit: Option<u32>) -> Result<UnmappedList, RevenueError>;

    /// Sets the manual account and/or company of a customer; the rest follows the precedence.
    ///
    /// # Errors
    /// `NotFound` (source or customer), `Invalid` (nothing to set, an account that is not
    /// `namespace:id`, an unknown company key), `Forbidden` (also for agents), `DataClassRequired`,
    /// `Disabled`, `CrmUnavailable` (a `company_key` was given while the CRM is switched off:
    /// 503 `crm_unavailable`; an `account_ref` alone still works), `Unavailable`.
    async fn link_customer(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
        input: LinkCustomer,
    ) -> Result<LinkResult, RevenueError>;

    /// Removes the manual parts of the link; the automatic methods derive it again.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden` (also for agents), `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn unlink_customer(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
    ) -> Result<LinkResult, RevenueError>;

    /// Applies an open suggestion as a manual link.
    ///
    /// # Errors
    /// `NotFound` (customer, or no such open suggestion), `Forbidden` (also for agents),
    /// `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn accept_suggestion(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
        input: AcceptSuggestion,
    ) -> Result<LinkResult, RevenueError>;
}

/// The figures of the screens and the agent tools (plan D17). Every method needs `revenue:read` and
/// `dc:revenue`; `NotPublished` until the first build is published, `CurrenciesDiffer` for
/// `source=all` over sources in different currencies, `NotFound` for an unknown source.
#[wrapt_core::contract]
#[async_trait]
pub trait RevenueReads: Send + Sync {
    /// The Overview: tiles, series, top wins and the cash summary.
    ///
    /// # Errors
    /// `NotFound`, `Invalid`, `CurrenciesDiffer`, `NotPublished`, `Forbidden`,
    /// `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn summary(&self, cx: &Ctx, q: &ReadQuery) -> Result<RevenueSummary, RevenueError>;

    /// MRR per bucket.
    ///
    /// # Errors
    /// As [`summary`](Self::summary).
    async fn mrr_series(&self, cx: &Ctx, q: &ReadQuery) -> Result<MrrSeries, RevenueError>;

    /// Movements per bucket by type, with the net.
    ///
    /// # Errors
    /// As [`summary`](Self::summary).
    async fn movement_series(
        &self,
        cx: &Ctx,
        q: &ReadQuery,
    ) -> Result<MovementSeries, RevenueError>;

    /// The largest movements of the period by absolute change.
    ///
    /// # Errors
    /// As [`summary`](Self::summary).
    async fn largest_movements(
        &self,
        cx: &Ctx,
        q: &MovementQuery,
    ) -> Result<MovementList, RevenueError>;

    /// Every underlying movement, newest first.
    ///
    /// # Errors
    /// As [`summary`](Self::summary).
    async fn activities(&self, cx: &Ctx, q: &MovementQuery) -> Result<MovementList, RevenueError>;

    /// Retention by first-payment cohort.
    ///
    /// # Errors
    /// As [`summary`](Self::summary).
    async fn cohorts(&self, cx: &Ctx, q: &CohortQuery) -> Result<CohortMatrix, RevenueError>;

    /// A page of customers with the seats summary.
    ///
    /// # Errors
    /// As [`summary`](Self::summary).
    async fn customers(&self, cx: &Ctx, q: &CustomerQuery) -> Result<CustomerList, RevenueError>;

    /// One customer.
    ///
    /// # Errors
    /// As [`summary`](Self::summary); `NotFound` for an unknown customer.
    async fn customer(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
    ) -> Result<CustomerDetail, RevenueError>;

    /// Cash flow.
    ///
    /// # Errors
    /// As [`summary`](Self::summary).
    async fn cashflow(&self, cx: &Ctx, q: &ReadQuery) -> Result<CashflowReport, RevenueError>;

    /// Churn.
    ///
    /// # Errors
    /// As [`summary`](Self::summary).
    async fn churn(&self, cx: &Ctx, q: &ReadQuery) -> Result<ChurnReport, RevenueError>;

    /// Metered revenue by day and plan.
    ///
    /// # Errors
    /// As [`summary`](Self::summary).
    async fn metered(&self, cx: &Ctx, q: &ReadQuery) -> Result<MeteredReport, RevenueError>;
}

/// Settings, overrides, exclusions, segments and the methodology (plan D17). Reads need
/// `revenue:read`; segments need `revenue:write`; seat settings, price and MRR overrides and
/// exclusions need the revenue admin capability (an org admin holding `dc:revenue`, people only,
/// agents propose); the methodology changes and the source list need `revenue:admin`. Every write is audited, and the four dictionary-backed tables push to
/// `revenue_dict` and mark the environment dirty in the same transaction.
///
/// `expected` is the version of `If-Match`; a mismatch is `VersionConflict`.
#[wrapt_core::contract]
#[async_trait]
pub trait RevenueConfig: Send + Sync {
    /// The sources with their status fields (admin), of `project` while isolation is on (`all`
    /// covers every project the caller reaches).
    ///
    /// # Errors
    /// `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`, and the project errors.
    async fn list_sources(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<SourceList, RevenueError>;

    /// The seat settings of a source.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn seat_settings(&self, cx: &Ctx, source: &str) -> Result<SeatSettings, RevenueError>;

    /// Merge-patches the seat settings. `expected` is required.
    ///
    /// # Errors
    /// `PreconditionRequired`, `VersionConflict`, `NotFound`, `Invalid`, `Forbidden`,
    /// `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn patch_seat_settings(
        &self,
        cx: &Ctx,
        source: &str,
        patch: SeatSettingsPatch,
        expected: Option<i64>,
    ) -> Result<SeatSettings, RevenueError>;

    /// The price overrides.
    ///
    /// # Errors
    /// `NotFound` (unknown source), `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn list_price_overrides(
        &self,
        cx: &Ctx,
        q: &ConfigQuery,
    ) -> Result<PriceOverrideList, RevenueError>;

    /// One price override.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn price_override(&self, cx: &Ctx, id: uuid::Uuid)
    -> Result<PriceOverride, RevenueError>;

    /// Creates a price override; one live override per (source, price).
    ///
    /// # Errors
    /// `OverlappingOverride` (a live one exists), `NotFound`, `Invalid`, `Forbidden`,
    /// `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn create_price_override(
        &self,
        cx: &Ctx,
        input: CreatePriceOverride,
    ) -> Result<PriceOverride, RevenueError>;

    /// Merge-patches a price override.
    ///
    /// # Errors
    /// `VersionConflict`, `NotFound`, `Invalid`, `Forbidden`, `DataClassRequired`, `Disabled`,
    /// `Unavailable`.
    async fn patch_price_override(
        &self,
        cx: &Ctx,
        id: uuid::Uuid,
        patch: PriceOverridePatch,
        expected: Option<i64>,
    ) -> Result<PriceOverride, RevenueError>;

    /// Soft-deletes a price override.
    ///
    /// # Errors
    /// `VersionConflict`, `NotFound`, `Forbidden`, `DataClassRequired`, `Disabled`,
    /// `Unavailable`.
    async fn delete_price_override(
        &self,
        cx: &Ctx,
        id: uuid::Uuid,
        expected: Option<i64>,
    ) -> Result<(), RevenueError>;

    /// The MRR overrides.
    ///
    /// # Errors
    /// `NotFound` (unknown source), `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn list_mrr_overrides(
        &self,
        cx: &Ctx,
        q: &ConfigQuery,
    ) -> Result<MrrOverrideList, RevenueError>;

    /// One MRR override.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn mrr_override(&self, cx: &Ctx, id: uuid::Uuid) -> Result<MrrOverride, RevenueError>;

    /// Creates an MRR override. Live ranges of one subscription must not overlap.
    ///
    /// # Errors
    /// `OverlappingOverride`, `Invalid` (also a subscription Stripe never reported),
    /// `NotFound` (source), `Forbidden` (also for agents), `DataClassRequired`, `Disabled`,
    /// `Unavailable`.
    async fn create_mrr_override(
        &self,
        cx: &Ctx,
        input: CreateMrrOverride,
    ) -> Result<MrrOverride, RevenueError>;

    /// Merge-patches an MRR override (the new range must not overlap another live one).
    ///
    /// # Errors
    /// As [`create_mrr_override`](Self::create_mrr_override); `VersionConflict`, `NotFound`.
    async fn patch_mrr_override(
        &self,
        cx: &Ctx,
        id: uuid::Uuid,
        patch: MrrOverridePatch,
        expected: Option<i64>,
    ) -> Result<MrrOverride, RevenueError>;

    /// Soft-deletes an MRR override; the build restores the computed MRR.
    ///
    /// # Errors
    /// `VersionConflict`, `NotFound`, `Forbidden` (also for agents), `DataClassRequired`,
    /// `Disabled`, `Unavailable`.
    async fn delete_mrr_override(
        &self,
        cx: &Ctx,
        id: uuid::Uuid,
        expected: Option<i64>,
    ) -> Result<(), RevenueError>;

    /// The exclusions.
    ///
    /// # Errors
    /// `NotFound` (unknown source), `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn list_exclusions(
        &self,
        cx: &Ctx,
        q: &ConfigQuery,
    ) -> Result<ExclusionList, RevenueError>;

    /// Creates an exclusion; one live row per (source, pattern).
    ///
    /// # Errors
    /// `AlreadyExists`, `NotFound`, `Invalid`, `Forbidden`, `DataClassRequired`, `Disabled`,
    /// `Unavailable`.
    async fn create_exclusion(
        &self,
        cx: &Ctx,
        input: CreateExclusion,
    ) -> Result<Exclusion, RevenueError>;

    /// Merge-patches an exclusion.
    ///
    /// # Errors
    /// `AlreadyExists`, `VersionConflict`, `NotFound`, `Invalid`, `Forbidden`,
    /// `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn patch_exclusion(
        &self,
        cx: &Ctx,
        id: uuid::Uuid,
        patch: ExclusionPatch,
        expected: Option<i64>,
    ) -> Result<Exclusion, RevenueError>;

    /// Soft-deletes an exclusion.
    ///
    /// # Errors
    /// `VersionConflict`, `NotFound`, `Forbidden`, `DataClassRequired`, `Disabled`,
    /// `Unavailable`.
    async fn delete_exclusion(
        &self,
        cx: &Ctx,
        id: uuid::Uuid,
        expected: Option<i64>,
    ) -> Result<(), RevenueError>;

    /// The saved segments.
    ///
    /// # Errors
    /// `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn list_segments(&self, cx: &Ctx) -> Result<SegmentList, RevenueError>;

    /// Creates a segment owned by the caller.
    ///
    /// # Errors
    /// `Invalid`, `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn create_segment(&self, cx: &Ctx, input: CreateSegment)
    -> Result<Segment, RevenueError>;

    /// Merge-patches a segment (its creator or an admin).
    ///
    /// # Errors
    /// `VersionConflict`, `NotFound`, `Invalid`, `Forbidden`, `DataClassRequired`, `Disabled`,
    /// `Unavailable`.
    async fn patch_segment(
        &self,
        cx: &Ctx,
        id: uuid::Uuid,
        patch: SegmentPatch,
        expected: Option<i64>,
    ) -> Result<Segment, RevenueError>;

    /// Soft-deletes a segment (its creator or an admin).
    ///
    /// # Errors
    /// `VersionConflict`, `NotFound`, `Forbidden`, `DataClassRequired`, `Disabled`,
    /// `Unavailable`.
    async fn delete_segment(
        &self,
        cx: &Ctx,
        id: uuid::Uuid,
        expected: Option<i64>,
    ) -> Result<(), RevenueError>;

    /// The dbt variables, the critical tests and the recorded changes.
    ///
    /// # Errors
    /// `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn methodology(&self, cx: &Ctx) -> Result<Methodology, RevenueError>;

    /// Records a methodology change and raises `revenue.methodology.changed` (admin).
    ///
    /// # Errors
    /// `Invalid`, `Forbidden`, `DataClassRequired`, `Disabled`, `Unavailable`.
    async fn record_methodology_change(
        &self,
        cx: &Ctx,
        input: RecordMethodologyChange,
    ) -> Result<MethodologyChange, RevenueError>;
}
