//! Revenue's metric definitions in the Analytics catalog (plan DT7c J2, D19). Revenue owns the
//! YAML (`metrics/revenue.yaml`, drafts in the neutral namespace `demo`); Analytics owns
//! validation and storage. The module reaches the catalog only through [`MetricCatalog`], which every
//! [`CatalogService`] satisfies, so no implementation crate of Analytics is used.
//!
//! The ensure is idempotent: a metric that exists (same namespace and slug) is left alone, whatever
//! its state. It runs from the development seeder and after each successful publish
//! ([`EnsureMetrics`]: the composition root has no other startup hook). The development seeder
//! uses the YAML's namespace; the after-publish step uses the admin setting
//! `revenue.metrics_namespace` and creates nothing while it is empty.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_analytics_api::{AnalyticsError, CatalogService, CreateMetric, ListMetrics, MetricSpec};
use wrapt_core::Ctx;
use wrapt_revenue_api::RevenueError;

use crate::RevenueDeps;
use crate::publish::PublishTarget;
use crate::settings::METRICS_NAMESPACE;
use crate::workflow::AfterPublish;

const REVENUE_YAML: &str = include_str!("../metrics/revenue.yaml");

/// The definitions of `metrics/revenue.yaml`.
///
/// # Errors
/// A document does not parse as a [`MetricSpec`].
pub fn revenue_metric_definitions() -> Result<Vec<MetricSpec>, String> {
    revenue_metric_definitions_in(None)
}

/// The definitions of `metrics/revenue.yaml`, with `namespace` overriding the YAML's when given.
///
/// # Errors
/// A document does not parse as a [`MetricSpec`].
pub fn revenue_metric_definitions_in(namespace: Option<&str>) -> Result<Vec<MetricSpec>, String> {
    REVENUE_YAML
        .split("\n---")
        .map(str::trim)
        .filter(|document| !document.is_empty())
        .map(|document| {
            let mut spec =
                MetricSpec::from_yaml(document).map_err(|e| format!("revenue.yaml: {e}"))?;
            if let Some(namespace) = namespace {
                namespace.clone_into(&mut spec.namespace);
            }
            Ok(spec)
        })
        .collect()
}

/// What ensuring one definition did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ensured {
    /// Created as a draft; the key.
    Created(String),
    /// The namespace already has the slug.
    Existing,
    /// Analytics is switched off.
    Disabled,
}

/// The slice of the Analytics catalog the ensure needs.
#[async_trait]
pub trait MetricCatalog: Send + Sync {
    /// Creates `spec` unless its namespace already has the slug.
    ///
    /// # Errors
    /// Any failure other than "disabled" or "already there".
    async fn ensure(&self, cx: &Ctx, spec: &MetricSpec) -> Result<Ensured, String>;
}

#[async_trait]
impl<T: CatalogService> MetricCatalog for T {
    async fn ensure(&self, cx: &Ctx, spec: &MetricSpec) -> Result<Ensured, String> {
        let listed = CatalogService::list(
            self,
            cx,
            ListMetrics {
                q: Some(spec.slug.clone()),
                namespace: Some(spec.namespace.clone()),
                limit: Some(100),
                ..ListMetrics::default()
            },
        )
        .await;
        match listed {
            Ok(list) if list.items.iter().any(|m| m.slug == spec.slug) => {
                return Ok(Ensured::Existing);
            }
            Ok(_) => {}
            Err(AnalyticsError::Disabled) => return Ok(Ensured::Disabled),
            Err(e) => return Err(format!("listing metrics: {e}")),
        }
        match CatalogService::create(
            self,
            cx,
            CreateMetric {
                spec: Some(spec.clone()),
                yaml: None,
            },
        )
        .await
        {
            Ok(view) => Ok(Ensured::Created(view.key)),
            // Another run created it between the listing and the insert.
            Err(AnalyticsError::Conflict(_)) => Ok(Ensured::Existing),
            Err(AnalyticsError::Disabled) => Ok(Ensured::Disabled),
            Err(e) => Err(format!("creating `{}`: {e:?}", spec.slug)),
        }
    }
}

/// What an ensure run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnsureReport {
    /// Keys of the metrics created.
    pub created: Vec<String>,
    /// Slugs that were already there.
    pub existing: Vec<String>,
}

/// Creates the revenue metrics that are missing, in the YAML's namespace (`demo`).
///
/// # Errors
/// A definition that does not parse, or a catalog failure.
pub async fn ensure_revenue_metrics(
    catalog: &dyn MetricCatalog,
    cx: &Ctx,
) -> Result<EnsureReport, String> {
    ensure_revenue_metrics_in(catalog, cx, None).await
}

/// Creates the revenue metrics that are missing, in `namespace` when given (else the YAML's).
///
/// # Errors
/// A definition that does not parse, or a catalog failure.
pub async fn ensure_revenue_metrics_in(
    catalog: &dyn MetricCatalog,
    cx: &Ctx,
    namespace: Option<&str>,
) -> Result<EnsureReport, String> {
    let mut report = EnsureReport::default();
    for spec in revenue_metric_definitions_in(namespace)? {
        match catalog.ensure(cx, &spec).await? {
            Ensured::Created(key) => report.created.push(key),
            Ensured::Existing => report.existing.push(spec.slug),
            Ensured::Disabled => return Ok(report),
        }
    }
    Ok(report)
}

/// The [`AfterPublish`] step that ensures the metrics. Best effort: a failure is logged and the
/// next publish tries again, so it never makes the build's after-publish work retry.
pub struct EnsureMetrics {
    catalog: Arc<dyn MetricCatalog>,
}

impl EnsureMetrics {
    /// A step over `catalog`.
    #[must_use]
    pub fn new(catalog: Arc<dyn MetricCatalog>) -> Self {
        Self { catalog }
    }
}

#[async_trait]
impl AfterPublish for EnsureMetrics {
    async fn run(&self, deps: &RevenueDeps, _build: &PublishTarget) -> Result<(), RevenueError> {
        // Empty (the default): this instance has not chosen a namespace, so nothing is created.
        let cx = Ctx::system("revenue.metrics", deps.clock.clone());
        let namespace = deps.settings.get(&METRICS_NAMESPACE).clone();
        if namespace.is_empty() {
            return Ok(());
        }
        match ensure_revenue_metrics_in(self.catalog.as_ref(), &cx, Some(&namespace)).await {
            Ok(report) if !report.created.is_empty() => {
                tracing::info!(created = ?report.created, "revenue metrics created as drafts");
            }
            Ok(_) => {}
            Err(failure) => {
                tracing::warn!(%failure, "the revenue metrics could not be ensured");
            }
        }
        Ok(())
    }
}

/// Several [`AfterPublish`] steps in order; the first failure stops the rest and is returned (the
/// step retries as a whole).
pub struct AfterPublishAll {
    steps: Vec<Arc<dyn AfterPublish>>,
}

impl AfterPublishAll {
    /// The steps, in order.
    #[must_use]
    pub fn new(steps: Vec<Arc<dyn AfterPublish>>) -> Self {
        Self { steps }
    }
}

#[async_trait]
impl AfterPublish for AfterPublishAll {
    async fn run(&self, deps: &RevenueDeps, build: &PublishTarget) -> Result<(), RevenueError> {
        for step in &self.steps {
            step.run(deps, build).await?;
        }
        Ok(())
    }
}
