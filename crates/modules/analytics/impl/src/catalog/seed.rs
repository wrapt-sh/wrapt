//! The initial metric definitions of PRD-07 PA-FR-25, loaded by the development seed (DT4b B7).
//!
//! The demo pack's `analytics/metrics.yaml` (`seed-packs/demo/`, namespace `demo`) holds drafts: a
//! person confirms them before anything is certified. MRR and paid conversion belong to Revenue
//! (DT7c) and are not here. The file is several YAML documents separated by `---`, each parsed with the catalog's own [`MetricSpec::from_yaml`].

use wrapt_analytics_api::{AnalyticsError, CatalogService, CreateMetric, ListMetrics, MetricSpec};
use wrapt_core::Ctx;

use crate::Service;

/// The definitions file, the demo pack's catalog.
pub const INITIAL_YAML: &str =
    include_str!("../../../../../../seed-packs/demo/analytics/metrics.yaml");

/// What a seed run did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SeedReport {
    /// Keys of the metrics created by this run.
    pub created: Vec<String>,
    /// Slugs that already existed and were left alone.
    pub existing: Vec<String>,
}

/// Every definition of the demo pack's catalog, in file order.
///
/// # Errors
/// The YAML of a document does not parse as a [`MetricSpec`].
pub fn initial_definitions() -> Result<Vec<MetricSpec>, String> {
    INITIAL_YAML
        .split("\n---")
        .map(str::trim)
        .filter(|document| !document.is_empty())
        .map(|document| MetricSpec::from_yaml(document).map_err(|e| format!("metrics.yaml: {e}")))
        .collect()
}

/// Creates the initial drafts that are missing. A metric that exists (same namespace and slug)
/// is left alone, whatever its state, so a second run changes nothing. Does nothing while the
/// module is switched off.
///
/// # Errors
/// A definition that does not parse or validate, or a store failure.
pub async fn seed_initial_catalog(service: &Service, cx: &Ctx) -> Result<SeedReport, String> {
    let mut report = SeedReport::default();
    for spec in initial_definitions()? {
        let found = match CatalogService::list(
            service,
            cx,
            ListMetrics {
                q: Some(spec.slug.clone()),
                namespace: Some(spec.namespace.clone()),
                limit: Some(100),
                ..ListMetrics::default()
            },
        )
        .await
        {
            Ok(list) => list.items.iter().any(|m| m.slug == spec.slug),
            Err(AnalyticsError::Disabled) => return Ok(report),
            Err(e) => return Err(format!("listing metrics: {e}")),
        };
        if found {
            report.existing.push(spec.slug);
            continue;
        }
        let slug = spec.slug.clone();
        match CatalogService::create(
            service,
            cx,
            CreateMetric {
                spec: Some(spec),
                yaml: None,
            },
        )
        .await
        {
            Ok(view) => report.created.push(view.key),
            // Another run created it between the listing and the insert.
            Err(AnalyticsError::Conflict(_)) => report.existing.push(slug),
            Err(e) => return Err(format!("creating `{slug}`: {e:?}")),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use wrapt_analytics_api::{MetricSource, MetricType};

    use super::*;
    use crate::catalog::validate;
    use crate::compile::metric::{MetricInput, compile_metric};
    use crate::compile::sql::Dbs;

    #[test]
    fn the_file_holds_pa_fr_25s_product_and_web_metrics() {
        let specs = initial_definitions().unwrap();
        let slugs: BTreeSet<_> = specs.iter().map(|s| s.slug.as_str()).collect();
        assert_eq!(
            slugs,
            BTreeSet::from([
                "activation_7d",
                "app_installs_per_quickstart_visitor",
                "item_completion_rate",
                "items_created_per_week",
                "signup_rate",
                "signups",
                "two_member_workspaces_d14",
                "visitors",
                "weekly_active_workspaces",
            ])
        );
        assert!(
            specs.iter().all(|s| s.source != MetricSource::Revenue),
            "revenue metrics stay with DT7c"
        );
        let web: Vec<_> = specs
            .iter()
            .filter(|s| s.source == MetricSource::Web)
            .map(|s| s.slug.as_str())
            .collect();
        assert_eq!(
            web,
            [
                "visitors",
                "signups",
                "signup_rate",
                "app_installs_per_quickstart_visitor"
            ]
        );
    }

    #[test]
    fn every_definition_is_neutral_described_and_unique_in_the_demo_namespace() {
        let specs = initial_definitions().unwrap();
        let mut seen = BTreeSet::new();
        for spec in &specs {
            assert!(seen.insert((&spec.namespace, &spec.slug)), "{}", spec.slug);
            assert_eq!(spec.namespace, "demo", "{}", spec.slug);
            // No owner: the catalog assigns the caller, so the pack applies on any instance.
            assert_eq!(spec.owner, None, "{}", spec.slug);
            assert!(!spec.description.is_empty(), "{}", spec.slug);
        }
    }

    #[test]
    fn every_definition_validates_and_compiles() {
        let dbs = Dbs::new("t1_analytics", "t1_dim").unwrap();
        for spec in initial_definitions().unwrap() {
            validate::validate(&spec).unwrap_or_else(|e| panic!("{}: {e:?}", spec.slug));
            let segments: Vec<String> = Vec::new();
            let compiled = compile_metric(&MetricInput {
                spec: &spec,
                dbs: &dbs,
                property_ids: vec![7],
                property_slugs: BTreeMap::new(),
                segments: &segments,
                filters: &[],
                grain: spec.grain,
                timezone: "UTC",
                from: "2026-09-07T00:00:00Z".parse().unwrap(),
                to: "2026-10-05T00:00:00Z".parse().unwrap(),
            })
            .unwrap_or_else(|e| panic!("{}: {e:?}", spec.slug));
            assert!(!compiled.compiled.sql.is_empty(), "{}", spec.slug);
        }
    }

    #[test]
    fn the_definitions_survive_a_yaml_round_trip() {
        for spec in initial_definitions().unwrap() {
            let yaml = spec.to_yaml().unwrap();
            assert_eq!(MetricSpec::from_yaml(&yaml).unwrap(), spec, "{}", spec.slug);
            assert_ne!(spec.metric_type, MetricType::Quantile);
        }
    }
}
