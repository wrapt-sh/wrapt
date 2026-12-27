//! Revenue's metric definitions (plan DT7c J2, D19): the YAML documents, the idempotent ensure
//! that creates the missing drafts, and the after-publish step that runs it (best effort, behind
//! the ledger diff). The real catalog accepting each definition is the app test
//! `revenue_metrics`.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use wrapt_analytics_api::{MetricSource, MetricSpec};
use wrapt_core::Ctx;
use wrapt_revenue::{
    AfterPublish, AfterPublishAll, EnsureMetrics, Ensured, MetricCatalog, PublishTarget,
    RevenueDeps, ensure_revenue_metrics, revenue_metric_definitions,
};
use wrapt_revenue_api::{BuildKind, RevenueError};

use crate::support::World;

/// A catalog that remembers `(namespace, slug)` and can be told to fail or to be disabled.
#[derive(Default)]
struct Fake {
    seen: Mutex<BTreeSet<(String, String)>>,
    creates: Mutex<Vec<String>>,
    disabled: bool,
    broken: bool,
}

#[async_trait]
impl MetricCatalog for Fake {
    async fn ensure(&self, _cx: &Ctx, spec: &MetricSpec) -> Result<Ensured, String> {
        if self.broken {
            return Err("the catalog is down".to_owned());
        }
        if self.disabled {
            return Ok(Ensured::Disabled);
        }
        let key = (spec.namespace.clone(), spec.slug.clone());
        if self.seen.lock().unwrap().insert(key) {
            self.creates.lock().unwrap().push(spec.slug.clone());
            Ok(Ensured::Created(format!("MET-{}", spec.slug)))
        } else {
            Ok(Ensured::Existing)
        }
    }
}

fn target() -> PublishTarget {
    PublishTarget {
        id: uuid::Uuid::now_v7(),
        number: 7,
        database: "revenue_build_7".to_owned(),
        kind: BuildKind::Incremental,
        data_through: "2026-10-20T12:00:00Z".parse().unwrap(),
        started_at: "2026-10-20T12:00:00Z".parse().unwrap(),
    }
}

#[test]
fn the_definitions_are_revenue_drafts_in_the_demo_namespace() {
    let specs = revenue_metric_definitions().unwrap();
    let slugs: BTreeSet<_> = specs.iter().map(|s| s.slug.as_str()).collect();
    assert_eq!(
        slugs,
        BTreeSet::from([
            "arpa_converted",
            "net_new_mrr",
            "new_mrr",
            "paid_conversion"
        ])
    );
    for spec in &specs {
        assert_eq!(spec.source, MetricSource::Revenue, "{}", spec.slug);
        assert_eq!(spec.namespace, "demo", "{}", spec.slug);
        assert_eq!(spec.owner, None, "{}", spec.slug);
        assert!(spec.tags.iter().any(|t| t == "revenue"), "{}", spec.slug);
        assert!(!spec.slug.contains('.'), "{}", spec.slug);
    }
    // Review M8: the net movement is not MRR, and the description says so.
    let net = specs.iter().find(|s| s.slug == "net_new_mrr").unwrap();
    assert!(
        net.description.contains("net new MRR") && net.description.contains("not MRR"),
        "{}",
        net.description
    );
}

async fn set_namespace(w: &World, namespace: &str) {
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('revenue.metrics_namespace', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
        .bind(serde_json::json!(namespace))
        .bind(serde_json::json!({"type":"user","user_id":crate::support::user(1)}))
        .bind(w.clock_now())
        .execute(w.test.admin())
        .await
        .unwrap();
    w.deps.settings.load().await.unwrap();
}

#[tokio::test]
async fn ensure_creates_each_missing_metric_once() {
    let w = World::new().await;
    let cx = Ctx::system("revenue.metrics.tests", w.clock.clone());
    let catalog = Fake::default();
    let first = ensure_revenue_metrics(&catalog, &cx).await.unwrap();
    assert_eq!(first.created.len(), 4, "{first:?}");
    let second = ensure_revenue_metrics(&catalog, &cx).await.unwrap();
    assert!(second.created.is_empty(), "{second:?}");
    assert_eq!(second.existing.len(), 4);
    assert_eq!(catalog.creates.lock().unwrap().len(), 4);

    // The default run keeps the YAML's namespace `demo`.
    assert!(
        catalog
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|(n, _)| n == "demo")
    );

    // A switched-off Analytics creates nothing and is not an error.
    let off = Fake {
        disabled: true,
        ..Fake::default()
    };
    let report = ensure_revenue_metrics(&off, &cx).await.unwrap();
    assert!(report.created.is_empty() && report.existing.is_empty());
}

#[tokio::test]
async fn the_after_publish_step_never_fails_the_build_and_runs_after_the_ledger() {
    let w = World::new().await;
    // A broken catalog is logged and the step answers Ok: the ledger diff is not retried for it.
    let broken: Arc<dyn MetricCatalog> = Arc::new(Fake {
        broken: true,
        ..Fake::default()
    });
    EnsureMetrics::new(broken)
        .run(&w.deps, &target())
        .await
        .unwrap();

    // The setting is empty by default: the step creates nothing.
    let fake = Arc::new(Fake::default());
    EnsureMetrics::new(fake.clone())
        .run(&w.deps, &target())
        .await
        .unwrap();
    assert!(fake.creates.lock().unwrap().is_empty());

    // A company that sets its namespace (`toucan` here, a test value) gets the four drafts in it.
    set_namespace(&w, "toucan").await;
    EnsureMetrics::new(fake.clone())
        .run(&w.deps, &target())
        .await
        .unwrap();
    assert_eq!(fake.creates.lock().unwrap().len(), 4);
    {
        let seen = fake.seen.lock().unwrap();
        assert!(
            seen.iter().all(|(namespace, _)| namespace == "toucan"),
            "{seen:?}"
        );
    }

    // The composite runs its steps in order and stops at the first failure.
    let log: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    struct Step(&'static str, Arc<Mutex<Vec<&'static str>>>, bool);
    #[async_trait]
    impl AfterPublish for Step {
        async fn run(&self, _: &RevenueDeps, _: &PublishTarget) -> Result<(), RevenueError> {
            self.1.lock().unwrap().push(self.0);
            if self.2 {
                Err(RevenueError::Unavailable)
            } else {
                Ok(())
            }
        }
    }
    let ok = AfterPublishAll::new(vec![
        Arc::new(Step("ledger", log.clone(), false)),
        Arc::new(Step("metrics", log.clone(), false)),
    ]);
    ok.run(&w.deps, &target()).await.unwrap();
    assert_eq!(*log.lock().unwrap(), ["ledger", "metrics"]);
    log.lock().unwrap().clear();
    let failing = AfterPublishAll::new(vec![
        Arc::new(Step("ledger", log.clone(), true)),
        Arc::new(Step("metrics", log.clone(), false)),
    ]);
    assert!(failing.run(&w.deps, &target()).await.is_err());
    assert_eq!(*log.lock().unwrap(), ["ledger"]);
}

async fn stored_namespace(w: &World) -> Option<String> {
    sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT value FROM settings.value WHERE key = 'revenue.metrics_namespace'",
    )
    .fetch_optional(w.test.admin())
    .await
    .unwrap()
    .and_then(|v| v.as_str().map(str::to_owned))
}

fn fake_holding(namespace: &str) -> Arc<Fake> {
    let fake = Fake::default();
    for spec in revenue_metric_definitions().unwrap() {
        fake.seen
            .lock()
            .unwrap()
            .insert((namespace.to_owned(), spec.slug));
    }
    Arc::new(fake)
}

#[tokio::test]
async fn a_publish_never_sets_the_namespace() {
    let w = World::new().await;
    // The demo pack holds the drafts; the setting stays the administrator's choice.
    let fake = fake_holding("demo");
    EnsureMetrics::new(fake)
        .run(&w.deps, &target())
        .await
        .unwrap();
    assert_eq!(stored_namespace(&w).await, None);
    assert_eq!(w.deps.settings.get(&wrapt_revenue::METRICS_NAMESPACE), "");
}

/// An administrator who set the namespace and then emptied it disabled the metrics.
#[tokio::test]
async fn an_emptied_namespace_creates_nothing() {
    let w = World::new().await;
    set_namespace(&w, "acme").await;
    set_namespace(&w, "").await;
    let fake = Arc::new(Fake::default());
    EnsureMetrics::new(fake.clone())
        .run(&w.deps, &target())
        .await
        .unwrap();
    assert_eq!(stored_namespace(&w).await.as_deref(), Some(""));
    assert!(fake.creates.lock().unwrap().is_empty());
}
