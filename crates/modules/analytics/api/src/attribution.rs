//! Change attribution (ADR-0069, plan DT6 D2, D4, D7): the annotation registry's DTOs and the
//! in-process service, plus the readout and impact-query types so the contract lives in one
//! place. The readout engine and its API arrive with the later DT6 groups; only the shapes are
//! defined here.

use async_trait::async_trait;
use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::AnalyticsError;

/// The most entries in each list of an annotation's scope.
pub const MAX_SCOPE_ENTRIES: usize = 20;
/// The text shown for a change whose source the caller may not see.
pub const RESTRICTED_LABEL: &str = "Restricted change";
/// The graph namespace of annotation entities (`annotation:<id>`).
pub const ANNOTATION_NAMESPACE: &str = "annotation";

/// What kind of change an annotation marks.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationKind {
    /// A shipped release or app version.
    Release,
    /// An A/B test.
    Experiment,
    /// A feature flag change.
    Flag,
    /// A marketing campaign.
    Campaign,
    /// An incident or outage.
    Incident,
    /// A change to how data is collected.
    Data,
}

/// The order of the annotation list.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    Serialize,
    Deserialize,
    ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationOrder {
    /// Oldest first, by `(at, id)` (default).
    #[default]
    Asc,
    /// Newest first, by `(at, id)` descending.
    Desc,
}

impl AnnotationKind {
    /// The wire and database text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Experiment => "experiment",
            Self::Flag => "flag",
            Self::Campaign => "campaign",
            Self::Incident => "incident",
            Self::Data => "data",
        }
    }

    /// Parses the database text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "release" => Self::Release,
            "experiment" => Self::Experiment,
            "flag" => Self::Flag,
            "campaign" => Self::Campaign,
            "incident" => Self::Incident,
            "data" => Self::Data,
            _ => return None,
        })
    }
}

/// Who made the annotation.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationSource {
    /// An automatic source (app versions, done tasks, campaigns).
    Auto,
    /// A person (or, in DT6b, an agent through the MCP tool).
    Manual,
}

impl AnnotationSource {
    /// The wire and database text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
        }
    }

    /// Parses the database text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "auto" => Some(Self::Auto),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }
}

/// Which automatic source (or the manual path) produced the annotation.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationOrigin {
    /// A new app version reaching 5 % of a day's events.
    AppVersion,
    /// A done task.
    Task,
    /// A launched marketing task.
    Campaign,
    /// Entered by hand.
    Manual,
}

impl AnnotationOrigin {
    /// The wire and database text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AppVersion => "app_version",
            Self::Task => "task",
            Self::Campaign => "campaign",
            Self::Manual => "manual",
        }
    }

    /// Parses the database text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "app_version" => Self::AppVersion,
            "task" => Self::Task,
            "campaign" => Self::Campaign,
            "manual" => Self::Manual,
            _ => return None,
        })
    }
}

fn scope_list(entries: &[String], _ctx: &()) -> garde::Result {
    if entries.len() > MAX_SCOPE_ENTRIES {
        return Err(garde::Error::new(format!(
            "at most {MAX_SCOPE_ENTRIES} entries"
        )));
    }
    if entries
        .iter()
        .any(|e| e.trim().is_empty() || e.chars().count() > 200)
    {
        return Err(garde::Error::new("entries are 1 to 200 characters"));
    }
    Ok(())
}

/// What an annotation narrows its analysis to (plan D4a). Empty lists mean no narrowing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct AnnotationScope {
    /// Property slugs.
    #[serde(default)]
    #[garde(custom(scope_list))]
    pub properties: Vec<String>,
    /// Event names.
    #[serde(default)]
    #[garde(custom(scope_list))]
    pub events: Vec<String>,
    /// Path globs.
    #[serde(default)]
    #[garde(custom(scope_list))]
    pub paths: Vec<String>,
}

fn after_at(
    ends_at: &Option<Timestamp>,
    at: &Timestamp,
) -> impl FnOnce(&Option<Timestamp>, &()) -> garde::Result {
    let (ends, at) = (*ends_at, *at);
    move |_, _| match ends {
        Some(end) if end <= at => Err(garde::Error::new("`ends_at` must be after `at`")),
        _ => Ok(()),
    }
}

/// An annotation as the API shows it. A change whose source task the caller may not see comes
/// back restricted: label [`RESTRICTED_LABEL`], no ref, scope or source (OR-25).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Annotation {
    /// The annotation id (also the graph entity id of `annotation:<id>`).
    pub id: Uuid,
    /// The namespace; absent means every namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// The home project (ADR-0112); absent while project isolation is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::ProjectRef>,
    /// The kind of change.
    pub kind: AnnotationKind,
    /// When the change took effect.
    pub at: Timestamp,
    /// When it ended, for a change with a duration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<Timestamp>,
    /// What the change narrows to.
    pub scope: AnnotationScope,
    /// The task, test, flag, PR or version the change is tied to.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// A short description.
    pub label: String,
    /// Automatic or manual.
    pub source: AnnotationSource,
    /// The source that made it.
    pub origin: AnnotationOrigin,
    /// The source task's graph id; absent for a restricted change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_entity_id: Option<Uuid>,
    /// The person who made a manual annotation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<Uuid>,
    /// When it was made.
    pub created_at: Timestamp,
    /// When it was archived, if it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    /// True when the caller may not see the source task: the other fields are placeholders.
    pub restricted: bool,
}

/// `POST /analytics/annotations`: a manual annotation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct NewAnnotation {
    /// The kind of change.
    #[garde(skip)]
    pub kind: AnnotationKind,
    /// The namespace; absent means every namespace.
    #[serde(default)]
    #[garde(inner(length(chars, min = 1, max = 100)))]
    pub namespace: Option<String>,
    /// When the change took effect.
    #[garde(skip)]
    pub at: Timestamp,
    /// When it ended; must be after `at`.
    #[serde(default)]
    #[garde(custom(after_at(&self.ends_at, &self.at)))]
    pub ends_at: Option<Timestamp>,
    /// What the change narrows to.
    #[serde(default)]
    #[garde(dive)]
    pub scope: AnnotationScope,
    /// The task, test, flag, PR or version (at most 300 characters).
    #[serde(default, rename = "ref")]
    #[garde(inner(length(chars, min = 1, max = 300)))]
    pub reference: Option<String>,
    /// A short description (1 to 200 characters).
    #[garde(length(chars, min = 1, max = 200))]
    pub label: String,
}

/// An annotation made by an automatic source (plan D3). Inserted only when the dedupe key is
/// new, so every source is idempotent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, Validate)]
pub struct AutoAnnotation {
    /// `app_version:<ns>:<version>`, `task:<task id>` or `campaign:<task id>`.
    #[garde(length(chars, min = 1, max = 300))]
    pub dedupe_key: String,
    /// The kind of change.
    #[garde(skip)]
    pub kind: AnnotationKind,
    /// Which source made it (not [`AnnotationOrigin::Manual`]).
    #[garde(custom(not_manual))]
    pub origin: AnnotationOrigin,
    /// The namespace; absent means every namespace.
    #[garde(inner(length(chars, min = 1, max = 100)))]
    pub namespace: Option<String>,
    /// When the change took effect.
    #[garde(skip)]
    pub at: Timestamp,
    /// When it ended.
    #[garde(custom(after_at(&self.ends_at, &self.at)))]
    pub ends_at: Option<Timestamp>,
    /// What the change narrows to.
    #[garde(dive)]
    pub scope: AnnotationScope,
    /// The task key, version or similar.
    #[serde(rename = "ref")]
    #[garde(inner(length(chars, min = 1, max = 300)))]
    pub reference: Option<String>,
    /// A short description (1 to 200 characters).
    #[garde(length(chars, min = 1, max = 200))]
    pub label: String,
    /// The source task's graph id, when there is one.
    #[garde(skip)]
    pub source_entity_id: Option<Uuid>,
}

fn not_manual(origin: &AnnotationOrigin, _ctx: &()) -> garde::Result {
    if *origin == AnnotationOrigin::Manual {
        Err(garde::Error::new(
            "an automatic annotation has an automatic origin",
        ))
    } else {
        Ok(())
    }
}

/// `GET /analytics/annotations` filters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListAnnotations {
    /// One namespace; annotations of every namespace (null namespace) match too.
    #[serde(default)]
    pub namespace: Option<String>,
    /// Only annotations at or after this time.
    #[serde(default)]
    pub from: Option<Timestamp>,
    /// Only annotations before this time.
    #[serde(default)]
    pub to: Option<Timestamp>,
    /// One kind.
    #[serde(default)]
    pub kind: Option<AnnotationKind>,
    /// One ref, exactly.
    #[serde(default, rename = "ref")]
    pub reference: Option<String>,
    /// `asc` (default) or `desc`. A cursor belongs to the order that made it.
    #[serde(default)]
    pub order: Option<AnnotationOrder>,
    /// The cursor of the next page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Page size, 1 to 200 (default 50).
    #[serde(default)]
    pub limit: Option<u32>,
}

/// A page of annotations ordered by `(at, id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AnnotationList {
    /// The annotations.
    pub items: Vec<Annotation>,
    /// The cursor of the next page, absent on the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// The annotation registry for in-process use (plan D2).
#[wrapt_core::contract]
#[async_trait]
pub trait AnnotationService: Send + Sync {
    /// Lists annotations in `(at, id)` order; unarchived only.
    async fn list(
        &self,
        cx: &Ctx,
        filters: ListAnnotations,
    ) -> Result<AnnotationList, AnalyticsError>;
    /// Reads one annotation (an archived one too).
    async fn get(&self, cx: &Ctx, id: Uuid) -> Result<Annotation, AnalyticsError>;
    /// Makes a manual annotation. Guests are refused, and agents unless their grant holds
    /// `product:write` (the row names the accountable user).
    async fn create(&self, cx: &Ctx, command: NewAnnotation) -> Result<Annotation, AnalyticsError>;
    /// [`AnnotationService::create`] under an idempotency key (`product.create_annotation`,
    /// ADR-0012 "Request ledgers"). The actor, key, request hash and result are stored in the
    /// transaction that writes the annotation: the same request again returns the first
    /// annotation and writes nothing; the same key with a different request is a `Conflict`.
    async fn create_idempotent(
        &self,
        cx: &Ctx,
        command: NewAnnotation,
        idempotency_key: &str,
    ) -> Result<Annotation, AnalyticsError>;
    /// Archives a manual annotation (its creator or an administrator). Idempotent.
    async fn archive(&self, cx: &Ctx, id: Uuid) -> Result<Annotation, AnalyticsError>;
    /// Inserts an automatic annotation unless its dedupe key exists; `None` when it did. Only the
    /// system principal may call it.
    async fn insert_if_absent(
        &self,
        cx: &Ctx,
        annotation: AutoAnnotation,
    ) -> Result<Option<Annotation>, AnalyticsError>;
    /// Sets the graph title of every annotation bound to `source_entity_id` to match the
    /// source's CURRENT visibility (the placeholder while not every member may read it, the
    /// label otherwise). A module whose entity is the source of an annotation calls it after the
    /// entity's visibility or membership changes (Tasks' own changes arrive by event). Returns
    /// the number of annotations visited. Only the system principal may call it.
    async fn retitle_for_source(
        &self,
        cx: &Ctx,
        source_entity_id: Uuid,
    ) -> Result<u64, AnalyticsError>;
}

// ---- Readouts and the impact query (plan D4, D7); shapes only, implemented in later groups ----

/// The state of a readout.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ImpactStatus {
    /// Asked for, not computed yet.
    Pending,
    /// Computed; the post window is still open.
    Provisional,
    /// Frozen.
    Final,
    /// Too little data for numbers.
    InsufficientData,
    /// Other changes overlap the windows.
    Confounded,
}

/// A window of a readout and the metric's value over it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ImpactWindow {
    /// The first instant of the window.
    pub from: Timestamp,
    /// The end of the window.
    pub to: Timestamp,
    /// The metric over the window.
    pub value: f64,
}

/// Another change that overlaps a readout's windows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Confounder {
    /// The other annotation.
    pub annotation_id: Uuid,
    /// Its kind.
    pub kind: AnnotationKind,
    /// Its label ([`RESTRICTED_LABEL`] when restricted).
    pub label: String,
    /// Its ref.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// Whether the caller may not see its source.
    pub restricted: bool,
}

/// An observational pre/post estimate of a change's effect on a metric (ADR-0069 §2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ImpactReadout {
    /// The annotation.
    pub annotation_id: Uuid,
    /// The metric key (`MET-n`).
    pub metric_key: String,
    /// The certified version the readout used.
    pub metric_version: u32,
    /// Always `pre/post (observational)`.
    pub method: String,
    /// The state.
    pub status: ImpactStatus,
    /// Post minus pre; absent without numbers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<f64>,
    /// The lower end of the 95 % bootstrap interval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_low: Option<f64>,
    /// The upper end of the 95 % bootstrap interval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_high: Option<f64>,
    /// The trend-adjusted estimate, when eight pre weeks exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trend_estimate: Option<f64>,
    /// Whether the trend-adjusted estimate has the other sign.
    pub trend_disagrees: bool,
    /// True when the 95 % interval includes 0: no clear change (false without numbers).
    #[serde(default)]
    pub no_clear_change: bool,
    /// Buckets with data in the pre window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n_pre: Option<u32>,
    /// Buckets with data in the post window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n_post: Option<u32>,
    /// The pre window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre: Option<ImpactWindow>,
    /// The post window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<ImpactWindow>,
    /// Overlapping changes.
    pub confounders: Vec<Confounder>,
    /// `confounded`, `traffic_mix_changed:<dim>`, `trend_disagrees`, `worth_ab_test`.
    pub flags: Vec<String>,
    /// The traffic-mix dimensions that were checked.
    pub checked_dimensions: Vec<String>,
    /// How far the data was complete when computed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_through: Option<Timestamp>,
    /// When it was computed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computed_at: Option<Timestamp>,
    /// When it froze (or will).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_at: Option<Timestamp>,
}

/// `POST /analytics/impact:query` (plan D7): one of two shapes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum ImpactQuery {
    /// One annotation's readouts (default metrics when `metric_keys` is absent).
    ByAnnotation {
        /// The annotation.
        annotation_id: Uuid,
        /// The metrics; at most 20.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metric_keys: Option<Vec<String>>,
    },
    /// "What moved": every visible annotation in the range with this metric's readout.
    WhatMoved {
        /// The metric key.
        metric_key: String,
        /// One namespace.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        namespace: Option<String>,
        /// The start of the range.
        from: Timestamp,
        /// The end of the range.
        to: Timestamp,
    },
}

/// A change the caller may not see, in a "what moved" answer: no readouts, no detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RestrictedChange {
    /// The annotation.
    pub annotation_id: Uuid,
    /// Its kind.
    pub kind: AnnotationKind,
    /// When it took effect.
    pub at: Timestamp,
    /// Always [`RESTRICTED_LABEL`].
    pub label: String,
    /// Always true.
    pub restricted: bool,
}

/// The answer of `impact:query`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ImpactResponse {
    /// The readouts, ranked for "what moved". Metrics the caller may not read are left out.
    pub items: Vec<ImpactReadout>,
    /// Changes in the range whose source the caller may not see: placeholders without readouts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restricted: Vec<RestrictedChange>,
}

/// The readout service for in-process use (plan DT6 D5, D7): what `impact:query` and the agent
/// tool `product.impact` call. Every answer applies the caller's metric read check.
#[wrapt_core::contract]
#[async_trait]
pub trait ImpactService: Send + Sync {
    /// Answers one of the two query shapes.
    ///
    /// # Errors
    /// Disabled, `readouts_disabled`, forbidden (a metric asked for by key that the caller may
    /// not read), not found, `metric_not_certified`, invalid input or a store failure.
    async fn query(&self, cx: &Ctx, query: ImpactQuery) -> Result<ImpactResponse, AnalyticsError>;
}
