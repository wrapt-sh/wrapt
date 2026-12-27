//! The product analytics contract (DT6, PRD-07, ADR-0002): the module id, the dashboard and saved
//! insight DTOs, the error type and the service trait other crates and the REST adapter use
//! without the database or HTTP stack. The module registers no events (plan DT6 D9).
#![warn(missing_docs)]

mod dashboard;
mod error;
mod insight;
mod service;
mod workspaces;

pub use dashboard::{
    CreateDashboard, Dashboard, DashboardCard, DashboardList, MAX_CARDS, ProjectRef,
    UpdateDashboard,
};
pub use error::ProductError;
pub use insight::{
    CreateInsight, InsightKind, InsightList, ListInsights, SavedInsight, UpdateInsight,
};
pub use service::ProductService;
pub use workspaces::{
    ListWorkspaces, ProductWorkspaces, WORKSPACE_METRICS_MAX, WORKSPACES_MAX, Workspace,
    WorkspaceColumn, WorkspaceCompany, WorkspaceDay, WorkspaceDetail, WorkspaceList,
    WorkspaceMetricValue, WorkspaceRevenue, WorkspaceStage,
};

/// The module id, the scope module (`product:read`, `product:write`) and the graph module.
pub const MODULE: &str = "product";

/// The external graph namespace of dashboards: each is the entity `dashboard:<slug>`.
pub const DASHBOARD_NAMESPACE: &str = "dashboard";
