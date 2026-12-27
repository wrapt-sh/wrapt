//! The product service: the kill switch, authorization and the shared helpers; the dashboard and
//! insight methods live in their own files.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_analytics_api::{AccountDirectory, CatalogService, QueryService};
use wrapt_authz::{Action, AuthzError, Resource, Visibility, require};
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_db::{Db, Tx};
use wrapt_graph::Graph;
use wrapt_plugins_api::Optional;
use wrapt_product_api::{
    CreateDashboard, CreateInsight, Dashboard, DashboardList, InsightList, ListInsights,
    ProductError, ProductService, SavedInsight, UpdateDashboard, UpdateInsight,
};
use wrapt_settings::Settings;

use crate::{ENABLED, SCHEMA};

/// The handles the product service needs.
#[derive(Clone)]
pub struct ProductDeps {
    /// The application pool.
    pub db: Db,
    /// The runtime settings (`product.enabled`).
    pub settings: Settings,
    /// The graph handle: dashboards are external entities.
    pub graph: Graph,
    /// The in-process catalog read of the analytics module (metric keys).
    pub catalog: Arc<dyn CatalogService>,
    /// The C3 query layer: weekly active users and account metrics (DT6b I3).
    pub query: Arc<dyn QueryService>,
    /// The identity graph's accounts and their revenue (DT6b I3).
    pub accounts: Arc<dyn AccountDirectory>,
    /// The write side of the daily account usage events (DT6b I3).
    pub usage: Arc<dyn wrapt_analytics_api::UsagePublisher>,
    /// The CRM's company names and stages for the company chips (DT6b I3).
    /// Optional (PL7): `None` from [`Optional::get`] while the CRM plugin is not enabled; the
    /// chips are then absent and the tables still read.
    pub companies: Optional<dyn wrapt_crm_api::CompanyDirectory>,
    /// The project registry's directory (ADR-0112): creates resolve their project and responses
    /// name it. `None` stores every row with no project (the previous behaviour).
    pub projects: Option<Arc<dyn wrapt_projects_api::ProjectDirectory>>,
    /// The analytics property directory: a dashboard or insight must read a namespace of its own
    /// project (decision 12). `None` skips the check.
    pub properties: Option<Arc<dyn wrapt_analytics_api::PropertyDirectory>>,
    /// The jobs registry, bound after composition: the plugin purge cancels the module's queued
    /// jobs through it.
    pub jobs: wrapt_jobs::LateJobs,
}

/// The product service.
#[derive(Clone)]
pub struct Service {
    pub(crate) deps: ProductDeps,
    pub(crate) activity: crate::activity::Activity,
}

/// The service over the platform handles.
#[must_use]
pub fn service(deps: ProductDeps) -> Service {
    Service {
        activity: crate::activity::Activity::new(deps.query.clone()),
        deps,
    }
}

pub(crate) fn unavailable(error: impl std::fmt::Display) -> ProductError {
    tracing::error!(error = %error, "product store error");
    ProductError::Internal
}

impl Service {
    pub(crate) fn enabled(&self, cx: &Ctx) -> Result<(), ProductError> {
        if self.deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(ProductError::Disabled)
        }
    }

    /// The kill switch, then the caller's right to `action` on the (organisation-wide) product
    /// resources. A caller that cannot read gets `NotFound`; an agent principal cannot write
    /// (DT6a) and gets `AgentWriteUnavailable`.
    pub(crate) fn gate(&self, cx: &Ctx, action: Action) -> Result<(), ProductError> {
        self.enabled(cx)?;
        let p = cx.principal();
        let resource = Resource {
            id: Uuid::nil(),
            module: wrapt_product_api::MODULE,
            visibility: Visibility::Org,
            acl_principals: &[],
            data_class: None,
        };
        require(p, Action::Read, &resource).map_err(denied)?;
        if action == Action::Read {
            return Ok(());
        }
        if !p.is_system()
            && (p.agent.is_some() || p.kind == PrincipalKind::Agent || p.plugin_id.is_some())
        {
            return Err(ProductError::AgentWriteUnavailable);
        }
        require(p, action, &resource).map_err(denied)
    }

    /// Edits and archives belong to the owner or an administrator.
    pub(crate) fn owner_or_admin(&self, cx: &Ctx, owner: Uuid) -> Result<(), ProductError> {
        let p = cx.principal();
        if p.is_system() || p.role == Role::Admin || cx.actor().user_id().as_uuid() == owner {
            Ok(())
        } else {
            Err(ProductError::Forbidden)
        }
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, ProductError> {
        Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)
    }

    /// [`Self::begin`] for a write: reads the purge fence `FOR SHARE` and refuses (`Disabled`)
    /// while a plugin purge has set it.
    pub(crate) async fn begin_write(&self, cx: &Ctx) -> Result<Tx, ProductError> {
        let mut tx = self.begin(cx).await?;
        crate::fence::ensure_open(&mut tx).await?;
        Ok(tx)
    }
}

fn denied(error: AuthzError) -> ProductError {
    match error {
        AuthzError::NotFound => ProductError::NotFound,
        AuthzError::Forbidden(_) => ProductError::Forbidden,
        other => unavailable(other),
    }
}

/// Maps a unique violation to a conflict naming the rule; anything else is a store failure.
pub(crate) fn write_error(error: sqlx::Error) -> ProductError {
    if let sqlx::Error::Database(db) = &error
        && db.code().as_deref() == Some("23505")
    {
        return ProductError::Conflict("slug_in_use".to_owned());
    }
    unavailable(error)
}

/// Checks the caller's `If-Match` against the locked row's version.
pub(crate) fn check_version(
    expected: Option<Version>,
    current: Version,
) -> Result<(), ProductError> {
    match expected {
        Some(e) if e != current => Err(ProductError::PreconditionFailed { current }),
        _ => Ok(()),
    }
}

pub(crate) fn invalid(errors: Vec<FieldError>) -> ProductError {
    ProductError::Validation(errors)
}

pub(crate) fn invalid_at(pointer: &str, code: &str, message: &str) -> ProductError {
    ProductError::Validation(vec![FieldError::new(pointer, code, message)])
}

impl Service {
    /// [`list_dashboards`](ProductService::list_dashboards) in the project the `project`
    /// parameter names (`all` for every project the caller reaches). While isolation is off the
    /// parameter is ignored and the legacy query runs.
    ///
    /// # Errors
    /// As the trait method, plus `ProjectRequired`, `NotFound` and `ProjectModuleDisabled`.
    pub async fn list_dashboards_in(
        &self,
        cx: &Ctx,
        archived: bool,
        project: Option<&str>,
    ) -> Result<DashboardList, ProductError> {
        self.list_dashboards_impl(cx, archived, project).await
    }

    /// [`create_dashboard`](ProductService::create_dashboard) in the project the `project`
    /// parameter names (the caller's only project, or the first one while isolation is off, when
    /// absent).
    ///
    /// # Errors
    /// As the trait method, plus `ProjectRequired`, `NotFound`, `ProjectModuleDisabled` and
    /// `ProjectArchived`.
    pub async fn create_dashboard_in(
        &self,
        cx: &Ctx,
        body: CreateDashboard,
        project: Option<&str>,
    ) -> Result<Dashboard, ProductError> {
        self.create_dashboard_impl(cx, body, project).await
    }

    /// [`list_insights`](ProductService::list_insights) in the project the `project` parameter
    /// names.
    ///
    /// # Errors
    /// As [`Self::list_dashboards_in`].
    pub async fn list_insights_in(
        &self,
        cx: &Ctx,
        filter: ListInsights,
        project: Option<&str>,
    ) -> Result<InsightList, ProductError> {
        self.list_insights_impl(cx, filter, project).await
    }

    /// [`create_insight`](ProductService::create_insight) in the project the `project`
    /// parameter names.
    ///
    /// # Errors
    /// As [`Self::create_dashboard_in`].
    pub async fn create_insight_in(
        &self,
        cx: &Ctx,
        body: CreateInsight,
        project: Option<&str>,
    ) -> Result<SavedInsight, ProductError> {
        self.create_insight_impl(cx, body, project).await
    }
}

#[async_trait]
impl ProductService for Service {
    async fn ensure_enabled(&self, cx: &Ctx) -> Result<(), ProductError> {
        self.enabled(cx)
    }

    async fn list_dashboards(
        &self,
        cx: &Ctx,
        archived: bool,
    ) -> Result<DashboardList, ProductError> {
        self.list_dashboards_impl(cx, archived, None).await
    }

    async fn create_dashboard(
        &self,
        cx: &Ctx,
        body: CreateDashboard,
    ) -> Result<Dashboard, ProductError> {
        self.create_dashboard_impl(cx, body, None).await
    }

    async fn get_dashboard(&self, cx: &Ctx, slug: &str) -> Result<Dashboard, ProductError> {
        self.get_dashboard_impl(cx, slug).await
    }

    async fn update_dashboard(
        &self,
        cx: &Ctx,
        slug: &str,
        patch: UpdateDashboard,
        expected: Option<Version>,
    ) -> Result<Dashboard, ProductError> {
        self.update_dashboard_impl(cx, slug, patch, expected).await
    }

    async fn archive_dashboard(
        &self,
        cx: &Ctx,
        slug: &str,
        expected: Option<Version>,
    ) -> Result<Dashboard, ProductError> {
        self.archive_dashboard_impl(cx, slug, expected).await
    }

    async fn list_insights(
        &self,
        cx: &Ctx,
        filter: ListInsights,
    ) -> Result<InsightList, ProductError> {
        self.list_insights_impl(cx, filter, None).await
    }

    async fn create_insight(
        &self,
        cx: &Ctx,
        body: CreateInsight,
    ) -> Result<SavedInsight, ProductError> {
        self.create_insight_impl(cx, body, None).await
    }

    async fn get_insight(&self, cx: &Ctx, id: Uuid) -> Result<SavedInsight, ProductError> {
        self.get_insight_impl(cx, id).await
    }

    async fn update_insight(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: UpdateInsight,
        expected: Option<Version>,
    ) -> Result<SavedInsight, ProductError> {
        self.update_insight_impl(cx, id, patch, expected).await
    }

    async fn archive_insight(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<Version>,
    ) -> Result<SavedInsight, ProductError> {
        self.archive_insight_impl(cx, id, expected).await
    }
}
