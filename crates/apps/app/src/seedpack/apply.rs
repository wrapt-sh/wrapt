//! Applies a parsed [`Pack`] through the Analytics and Product service traits (no other door).
//!
//! The apply is idempotent: a metric exists by (namespace, slug), an insight by (project,
//! namespace, kind, name, not archived) and a dashboard by slug (the dashboard's graph key is
//! unique in the workspace, so a slug used in another project counts). An existing thing is
//! left alone and reported, and a dashboard is never edited (no card is appended). Checks only an
//! owning service can make (the registry, owners, a namespace that belongs to another project)
//! cannot run without writing, so the apply stops at the first such error and reports what it
//! created before it; a repeat apply after the fix creates only the rest. The CRM files go to the
//! CRM as one call and one transaction: a refusal there creates none of their items.

use std::collections::BTreeMap;

use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, CatalogService, CreateMetric, ListMetrics};
use wrapt_core::{Ctx, ErrorCode, FieldError, HasErrorCode};
use wrapt_crm_api::{CrmError, CrmService};
use wrapt_product_api::{
    CreateDashboard, CreateInsight, DashboardCard, ListInsights, ProductError, ProductService,
};

use super::pack::{Card, Pack, crm_pointer};

/// What one section of a pack did.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SectionReport {
    /// `metrics`, `pipelines`, `fields`, `insights` or `dashboards`.
    pub section: &'static str,
    /// What this apply created.
    pub created: Vec<String>,
    /// What was already there and was left alone.
    pub existing: Vec<String>,
    /// Why the section was not applied (its module is not enabled), when it was not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
}

impl SectionReport {
    fn new(section: &'static str) -> Self {
        Self {
            section,
            created: Vec::new(),
            existing: Vec::new(),
            skipped: None,
        }
    }

    fn skipped(section: &'static str, reason: &str) -> Self {
        Self {
            skipped: Some(reason.to_owned()),
            ..Self::new(section)
        }
    }
}

/// An apply that stopped: what was done before it, and why it stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The sections done so far, the failing one last with what it created before the error.
    pub sections: Vec<SectionReport>,
    /// The error's code.
    pub code: ErrorCode,
    /// A message safe to show (empty for a server error).
    pub detail: String,
    /// Field problems, with pointers into the pack's files.
    pub errors: Vec<FieldError>,
}

const ANALYTICS_OFF: &str = "the analytics module is not enabled";
const PRODUCT_OFF: &str = "the product analytics module is not enabled";
const CRM_OFF: &str = "the crm module is not enabled";
const NEEDS_METRICS: &str = "the dashboards name metrics and the analytics module is not enabled";

fn failure<E: HasErrorCode + std::fmt::Display>(
    sections: Vec<SectionReport>,
    pointer: &str,
    error: &E,
    fields: Vec<FieldError>,
) -> Failure {
    let code = error.error_code();
    let errors = if fields.is_empty() {
        vec![FieldError::new(
            pointer,
            "apply_failed",
            if code.status() >= 500 {
                "the owning service could not apply this item".to_owned()
            } else {
                error.to_string()
            },
        )]
    } else {
        fields
            .into_iter()
            .map(|f| FieldError::new(format!("{pointer}{}", f.pointer), f.code, f.message))
            .collect()
    };
    Failure {
        sections,
        code,
        detail: if code.status() >= 500 {
            String::new()
        } else {
            error.to_string()
        },
        errors,
    }
}

fn analytics_failure(done: Vec<SectionReport>, pointer: &str, e: &AnalyticsError) -> Failure {
    let fields = match e {
        AnalyticsError::Invalid(f) => f.clone(),
        _ => Vec::new(),
    };
    failure(done, pointer, e, fields)
}

fn product_failure(done: Vec<SectionReport>, pointer: &str, e: &ProductError) -> Failure {
    let fields = match e {
        ProductError::Validation(f) => f.clone(),
        _ => Vec::new(),
    };
    failure(done, pointer, e, fields)
}

/// The key of the metric `namespace/slug`, `None` when the catalog has none.
async fn metric_key(
    catalog: &dyn CatalogService,
    cx: &Ctx,
    namespace: &str,
    slug: &str,
) -> Result<Option<String>, AnalyticsError> {
    // `q` is a substring search over several fields: follow the pages to the exact slug.
    let mut cursor = None;
    loop {
        let list = catalog
            .list(
                cx,
                ListMetrics {
                    q: Some(slug.to_owned()),
                    namespace: Some(namespace.to_owned()),
                    cursor: cursor.take(),
                    limit: Some(100),
                    ..ListMetrics::default()
                },
            )
            .await?;
        if let Some(found) = list
            .items
            .into_iter()
            .find(|m| m.slug == slug && m.namespace == namespace)
        {
            return Ok(Some(found.key));
        }
        match list.next_cursor {
            Some(next) => cursor = Some(next),
            None => return Ok(None),
        }
    }
}

/// Which modules a pack's sections need are enabled (the plugin gate, PL7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Enabled {
    /// The Analytics module (metrics).
    pub analytics: bool,
    /// The Product module (insights and dashboards).
    pub product: bool,
    /// The CRM module (pipelines and fields).
    pub crm: bool,
}

/// Applies `pack`. `cx` decides the project the insights and dashboards land in (its principal is
/// narrowed to it while isolation is on); `workspace_cx` is the caller's own context, for what the
/// workspace shares: the metric catalog and the lookup of a dashboard slug.
///
/// # Errors
/// [`Failure`] at the first item an owning service refuses, with the partial report.
#[allow(clippy::too_many_arguments)]
pub async fn apply(
    pack: &Pack,
    catalog: &dyn CatalogService,
    product: &dyn ProductService,
    crm: &dyn CrmService,
    enabled: Enabled,
    cx: &Ctx,
    workspace_cx: &Ctx,
) -> Result<Vec<SectionReport>, Failure> {
    let mut done: Vec<SectionReport> = Vec::new();

    // Metrics. `None` keys: the section was skipped, so dashboards cannot resolve metric cards.
    let mut keys: Option<BTreeMap<(String, String), String>> = Some(BTreeMap::new());
    if let Some(items) = &pack.metrics {
        let mut report = SectionReport::new("metrics");
        let mut found = BTreeMap::new();
        if !enabled.analytics {
            report = SectionReport::skipped("metrics", ANALYTICS_OFF);
            keys = None;
        }
        let run: &[super::pack::MetricItem] = if enabled.analytics { items } else { &[] };
        for item in run {
            let spec = &item.spec;
            let label = format!("{}/{}", spec.namespace, spec.slug);
            let existing =
                match metric_key(catalog, workspace_cx, &spec.namespace, &spec.slug).await {
                    Ok(key) => key,
                    Err(AnalyticsError::Disabled) => {
                        report = SectionReport::skipped("metrics", ANALYTICS_OFF);
                        found.clear();
                        keys = None;
                        break;
                    }
                    Err(e) => {
                        done.push(report);
                        return Err(analytics_failure(done, &item.pointer, &e));
                    }
                };
            if let Some(key) = existing {
                report.existing.push(label);
                found.insert((spec.namespace.clone(), spec.slug.clone()), key);
                continue;
            }
            match catalog
                .create(
                    workspace_cx,
                    CreateMetric {
                        spec: Some(spec.clone()),
                        yaml: None,
                    },
                )
                .await
            {
                Ok(view) => {
                    report.created.push(label);
                    found.insert((spec.namespace.clone(), spec.slug.clone()), view.key);
                }
                Err(AnalyticsError::Disabled) => {
                    report = SectionReport::skipped("metrics", ANALYTICS_OFF);
                    found.clear();
                    keys = None;
                    break;
                }
                // Another apply created it between the lookup and the insert.
                Err(AnalyticsError::Conflict(_)) => {
                    match metric_key(catalog, workspace_cx, &spec.namespace, &spec.slug).await {
                        Ok(Some(key)) => {
                            report.existing.push(label);
                            found.insert((spec.namespace.clone(), spec.slug.clone()), key);
                        }
                        Ok(None) => {
                            done.push(report);
                            return Err(analytics_failure(
                                done,
                                &item.pointer,
                                &AnalyticsError::Conflict("the metric conflicts".to_owned()),
                            ));
                        }
                        Err(e) => {
                            done.push(report);
                            return Err(analytics_failure(done, &item.pointer, &e));
                        }
                    }
                }
                Err(e) => {
                    done.push(report);
                    return Err(analytics_failure(done, &item.pointer, &e));
                }
            }
        }
        if let Some(map) = keys.as_mut() {
            *map = found;
        }
        done.push(report);
    }

    // CRM pipelines and fields: one transaction in the CRM, so a refusal creates nothing here.
    if pack.crm.any() {
        let outcome = if enabled.crm {
            crm.apply_seed(cx, pack.crm.seed.clone()).await.map(Some)
        } else {
            Ok(None)
        };
        let sections: [(&'static str, bool); 2] = [
            ("pipelines", pack.crm.has_pipelines),
            ("fields", pack.crm.has_fields),
        ];
        match outcome {
            Ok(Some(report)) => {
                for (name, given) in sections {
                    if !given {
                        continue;
                    }
                    let part = if name == "pipelines" {
                        &report.pipelines
                    } else {
                        &report.fields
                    };
                    let mut r = SectionReport::new(name);
                    r.created.clone_from(&part.created);
                    r.existing.clone_from(&part.existing);
                    done.push(r);
                }
            }
            Ok(None) | Err(CrmError::Disabled) => {
                for (name, given) in sections {
                    if given {
                        done.push(SectionReport::skipped(name, CRM_OFF));
                    }
                }
            }
            Err(e) => {
                let fields = match &e {
                    CrmError::Invalid(f) => f
                        .iter()
                        .map(|f| {
                            FieldError::new(
                                crm_pointer(&pack.crm, &f.pointer),
                                f.code.clone(),
                                f.message.clone(),
                            )
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                let pointer = if fields.is_empty() { "/files" } else { "" };
                return Err(failure(done, pointer, &e, fields));
            }
        }
    }

    if pack.insights.is_none() && pack.dashboards.is_none() {
        return Ok(done);
    }
    let ready = if enabled.product {
        product.ensure_enabled(cx).await
    } else {
        Err(ProductError::Disabled)
    };
    match ready {
        Ok(()) => {}
        Err(ProductError::Disabled | ProductError::AnalyticsUnavailable) => {
            if pack.insights.is_some() {
                done.push(SectionReport::skipped("insights", PRODUCT_OFF));
            }
            if pack.dashboards.is_some() {
                done.push(SectionReport::skipped("dashboards", PRODUCT_OFF));
            }
            return Ok(done);
        }
        Err(e) => {
            let pointer = "/files";
            return Err(product_failure(done, pointer, &e));
        }
    }

    // Insights.
    let mut insight_ids: Vec<Uuid> = Vec::new();
    if let Some(items) = &pack.insights {
        let mut report = SectionReport::new("insights");
        for item in items {
            let label = format!("{}/{}", item.namespace, item.name);
            let listed = match product
                .list_insights(
                    cx,
                    ListInsights {
                        kind: Some(item.kind),
                        archived: false,
                    },
                )
                .await
            {
                Ok(list) => list,
                Err(e) => {
                    done.push(report);
                    return Err(product_failure(done, &item.pointer, &e));
                }
            };
            if let Some(found) = listed
                .items
                .into_iter()
                .find(|i| i.name == item.name && i.namespace == item.namespace)
            {
                report.existing.push(label);
                insight_ids.push(found.id);
                continue;
            }
            match product
                .create_insight(
                    cx,
                    CreateInsight {
                        name: item.name.clone(),
                        kind: item.kind,
                        query: item.query.clone(),
                        namespace: item.namespace.clone(),
                    },
                )
                .await
            {
                Ok(made) => {
                    report.created.push(label);
                    insight_ids.push(made.id);
                }
                Err(e) => {
                    done.push(report);
                    return Err(product_failure(done, &item.pointer, &e));
                }
            }
        }
        done.push(report);
    }

    // Dashboards.
    if let Some(items) = &pack.dashboards {
        let needs_metrics = items
            .iter()
            .any(|d| d.cards.iter().any(|c| matches!(c, Card::Metric { .. })));
        if needs_metrics && keys.is_none() {
            done.push(SectionReport::skipped("dashboards", NEEDS_METRICS));
            return Ok(done);
        }
        let keys = keys.unwrap_or_default();
        let mut report = SectionReport::new("dashboards");
        for item in items {
            // A dashboard's slug is the graph key `dashboard:<slug>`, unique in the workspace: it is
            // looked up with the workspace-wide context, so one that lives in another project counts
            // as existing (a second one cannot be created).
            match product.get_dashboard(workspace_cx, &item.slug).await {
                Ok(_) => {
                    report.existing.push(item.slug.clone());
                    continue;
                }
                Err(ProductError::NotFound) => {}
                Err(e) => {
                    done.push(report);
                    return Err(product_failure(done, &item.pointer, &e));
                }
            }
            let mut cards = Vec::new();
            for card in &item.cards {
                match card {
                    Card::Metric { namespace, slug } => {
                        if let Some(key) = keys.get(&(namespace.clone(), slug.clone())) {
                            cards.push(DashboardCard::Metric {
                                metric_key: key.clone(),
                            });
                        }
                    }
                    Card::Insight(index) => {
                        if let Some(id) = insight_ids.get(*index) {
                            cards.push(DashboardCard::Insight { insight_id: *id });
                        }
                    }
                }
            }
            match product
                .create_dashboard(
                    cx,
                    CreateDashboard {
                        slug: Some(item.slug.clone()),
                        name: item.name.clone(),
                        description: item.description.clone(),
                        notes_md: String::new(),
                        namespace: item.namespace.clone(),
                        cards,
                    },
                )
                .await
            {
                Ok(_) => report.created.push(item.slug.clone()),
                // Another apply created it in the meantime.
                Err(ProductError::Conflict(_)) => report.existing.push(item.slug.clone()),
                Err(e) => {
                    done.push(report);
                    return Err(product_failure(done, &item.pointer, &e));
                }
            }
        }
        done.push(report);
    }
    Ok(done)
}
