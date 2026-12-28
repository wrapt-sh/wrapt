//! Read models. Money is `bigint` minor units plus a currency; names, never raw ids, are what
//! screens show (working rule 6).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::Timestamp;

use crate::BuildKind;
use uuid::Uuid;

/// State of a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    /// Syncing.
    Active,
    /// Paused by an admin or after repeated failures.
    Paused,
    /// Stripe refused the credentials; paused.
    InvalidCredentials,
}

impl SourceState {
    /// The state of a stored value.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "active" => Some(Self::Active),
            "paused" => Some(Self::Paused),
            "invalid_credentials" => Some(Self::InvalidCredentials),
            _ => None,
        }
    }

    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::InvalidCredentials => "invalid_credentials",
        }
    }
}

/// Status of a build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BuildStatus {
    /// Waiting for the runner.
    Queued,
    /// `dbt run` is executing.
    Running,
    /// Tests are executing.
    Testing,
    /// The publish steps are running.
    Publishing,
    /// Published (it is, or was, the current build).
    Published,
    /// Failed; the previous build stays current.
    Failed,
    /// Cancelled.
    Cancelled,
}

impl BuildStatus {
    /// The status of a stored value.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "testing" => Some(Self::Testing),
            "publishing" => Some(Self::Publishing),
            "published" => Some(Self::Published),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Testing => "testing",
            Self::Publishing => "publishing",
            Self::Published => "published",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// The project a source belongs to (ADR-0112): id, slug and name. Shown only while projects are
/// isolated; while isolation is off the field is absent and nothing else changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = RevenueProjectRef)]
pub struct ProjectRef {
    /// The project's id.
    pub id: Uuid,
    /// The project's slug.
    pub slug: String,
    /// The project's name.
    pub name: String,
}

/// One connected Stripe account, as the status shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SourceSummary {
    /// Row id.
    pub id: Uuid,
    /// Short key (`quince`).
    pub key: String,
    /// The home project (ADR-0112); absent while project isolation is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectRef>,
    /// The home project's id for in-process callers; never serialized, so the API does not
    /// change while project isolation is off. `None` for a source with no project.
    #[serde(skip)]
    pub project_id: Option<Uuid>,
    /// Label.
    pub label: String,
    /// Stripe account id (secondary detail).
    pub stripe_account_id: String,
    /// Reporting currency (ISO 4217, lower case as Stripe sends it).
    pub currency: String,
    /// State.
    pub status: SourceState,
    /// Why it is paused.
    pub pause_reason: Option<String>,
    /// Failures since the last success.
    pub consecutive_failures: i32,
    /// Last webhook received.
    pub last_webhook_at: Option<Timestamp>,
    /// Last Stripe event processed.
    pub last_event_at: Option<Timestamp>,
    /// Last gap-fill pull.
    pub last_pull_at: Option<Timestamp>,
    /// Last finished backfill.
    pub last_backfill_at: Option<Timestamp>,
}

/// One build, as the status shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BuildSummary {
    /// Row id.
    pub id: Uuid,
    /// Monotonic number.
    pub number: i64,
    /// Kind.
    pub kind: BuildKind,
    /// Status.
    pub status: BuildStatus,
    /// Whether this build is the published one.
    pub is_current: bool,
    /// Raw data up to this instant is in the build.
    pub data_through: Option<Timestamp>,
    /// Passed tests.
    pub tests_passed: Option<i32>,
    /// Failed tests.
    pub tests_failed: Option<i32>,
    /// Error code of a failure.
    pub error_code: Option<String>,
    /// When it started.
    pub started_at: Option<Timestamp>,
    /// When it finished.
    pub finished_at: Option<Timestamp>,
}

/// The failure that started the current "checks failing" state (REV-FR-08).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BuildFailure {
    /// The failed build's number.
    pub number: i64,
    /// `runner_unavailable`, `dbt_run_failed`, `tests_failed`, `publish_failed` or `timeout`.
    pub error_code: String,
    /// A short summary, never customer data.
    pub error_summary: Option<String>,
    /// When it failed.
    pub failed_at: Option<Timestamp>,
}

/// `GET /api/v1/revenue/builds`: the newest builds first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BuildList {
    /// The builds, newest first.
    pub items: Vec<BuildSummary>,
}

/// How far one group of an import's objects is. Stripe does not say how many objects an account
/// has, so the progress is counted in months of history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = RevenueImportPart)]
pub struct ImportPart {
    /// Objects read so far.
    pub read: i64,
    /// Months of history read, over the group's object kinds.
    pub months_done: i64,
    /// Months of history to read, over the group's object kinds.
    pub months: i64,
}

/// A running import of one source's Stripe history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = RevenueImportProgress)]
pub struct ImportProgress {
    /// The source.
    pub source_id: Uuid,
    /// Whether this is the source's first import: there are no numbers of it yet.
    pub first: bool,
    /// When it starts, if it still waits (an import nobody asked for starts in the night).
    pub starts_at: Option<Timestamp>,
    /// Whether the months to read are known already.
    pub planned: bool,
    /// Customers, products, prices and subscriptions.
    pub customers: ImportPart,
    /// Invoices, charges, refunds, credit notes, balance transactions and checkout sessions.
    pub payments: ImportPart,
}

/// `GET /api/v1/revenue/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RevenueStatus {
    /// Connected sources.
    pub sources: Vec<SourceSummary>,
    /// The published build.
    pub current_build: Option<BuildSummary>,
    /// The build in flight, if any.
    pub in_flight_build: Option<BuildSummary>,
    /// `data_through` of the published build.
    pub data_through: Option<Timestamp>,
    /// Set since when the checks fail (REV-FR-08), `None` when they pass.
    pub checks_failing_since: Option<Timestamp>,
    /// The latest failed build while the checks fail, `None` when they pass.
    pub last_failure: Option<BuildFailure>,
    /// Whether a dbt runner is configured.
    pub runner_configured: bool,
    /// The imports under way, in the order of `sources`; empty when none runs.
    #[serde(default)]
    pub imports: Vec<ImportProgress>,
}
