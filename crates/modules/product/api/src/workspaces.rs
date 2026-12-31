//! Workspaces (DT6b I3, PRD-07 PA-FR-37 and PA-FR-38): the product's accounts with the CRM company
//! each is linked to, weekly active users, up to four account metrics and, for callers with
//! `dc:revenue`, MRR and plan. Names are shown, never raw ids (working rule 6).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use wrapt_core::{Ctx, Timestamp};

use crate::ProductError;

/// The most workspaces one page holds.
pub const WORKSPACES_MAX: u32 = 200;
/// The most account metrics a workspace row carries.
pub const WORKSPACE_METRICS_MAX: usize = 4;

/// The query string of `GET /product/workspaces`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListWorkspaces {
    /// Only this identity namespace (a product, for example `demo`).
    #[serde(default)]
    pub namespace: Option<String>,
    /// Matches a part of the workspace name or key, any case.
    #[serde(default)]
    pub q: Option<String>,
    /// Page size, 1 to 200 (default 50).
    #[serde(default)]
    pub limit: Option<u32>,
    /// The `next_cursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// The stage of the company's open deal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceStage {
    /// The stage key, for example `demo`.
    pub key: String,
    /// The label the CRM shows.
    pub label: String,
}

/// The CRM company chip of a workspace. Present only when the account is linked to a company the
/// caller may read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceCompany {
    /// The company key, `C-n`.
    pub key: String,
    /// The company name.
    pub name: String,
    /// The stage of its open deal, if it has one.
    pub stage: Option<WorkspaceStage>,
}

/// One account metric of a workspace (a column of the table).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceMetricValue {
    /// The column key.
    pub key: String,
    /// The value over the last seven days.
    pub value: f64,
}

/// MRR and plan, only for callers holding `dc:revenue`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceRevenue {
    /// Current MRR in minor units of `currency`.
    pub mrr_cents: i64,
    /// The currency.
    pub currency: String,
    /// The plan, when Revenue names one.
    pub plan: Option<String>,
    /// `paying`, `past_due` or `churned`.
    pub status: String,
}

/// A workspace: a product account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Workspace {
    /// The identity namespace.
    pub namespace: String,
    /// The account key (the route of its detail; show `name`).
    pub account_id: String,
    /// The name to show: the account's name, else its key.
    pub name: String,
    /// When the account was first seen.
    pub created_at: Timestamp,
    /// The CRM company chip.
    pub company: Option<WorkspaceCompany>,
    /// Distinct users with a core action in the last seven days.
    pub weekly_active_users: u64,
    /// The configured account metrics, in column order.
    pub metrics: Vec<WorkspaceMetricValue>,
    /// MRR and plan; absent without `dc:revenue` (and for accounts with no revenue).
    pub revenue: Option<WorkspaceRevenue>,
}

/// A column of the table: an account metric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceColumn {
    /// The key, matched by [`WorkspaceMetricValue::key`].
    pub key: String,
    /// The header, for example `Imports, 7d`.
    pub label: String,
}

/// A page of workspaces, most active first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceList {
    /// The page.
    pub items: Vec<Workspace>,
    /// The account metric columns.
    pub columns: Vec<WorkspaceColumn>,
    /// True when MRR and plan are part of the rows (the caller holds `dc:revenue`).
    pub revenue: bool,
    /// How many workspaces match.
    pub total: u64,
    /// The cursor of the next page; absent after the last.
    pub next_cursor: Option<String>,
}

/// Active users on one day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceDay {
    /// The UTC day, `YYYY-MM-DD`.
    pub date: String,
    /// Distinct users with a core action that day.
    pub active_users: u64,
}

/// A workspace with its last 28 days (the account drawer).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceDetail {
    /// The workspace as in the list.
    pub workspace: Workspace,
    /// The account metric columns.
    pub columns: Vec<WorkspaceColumn>,
    /// Daily active users, oldest first, 28 days up to today.
    pub activity: Vec<WorkspaceDay>,
}

/// Workspaces. Every method answers [`ProductError::Disabled`] while `product.enabled` is off for
/// the caller.
#[wrapt_core::contract]
#[async_trait]
pub trait ProductWorkspaces: Send + Sync {
    /// Workspaces (product accounts) with their CRM company, weekly active users, account metrics
    /// and, with `dc:revenue`, MRR and plan.
    ///
    /// # Errors
    /// Disabled, not found (guests), forbidden, validation (a bad cursor or limit),
    /// unavailable (no analytics store) or a store failure.
    async fn workspaces(
        &self,
        cx: &Ctx,
        query: ListWorkspaces,
    ) -> Result<WorkspaceList, ProductError>;

    /// One workspace with its last 28 days.
    ///
    /// # Errors
    /// As [`ProductWorkspaces::workspaces`], and not found for an unknown account.
    async fn workspace(
        &self,
        cx: &Ctx,
        namespace: &str,
        account_id: &str,
    ) -> Result<WorkspaceDetail, ProductError>;
}
