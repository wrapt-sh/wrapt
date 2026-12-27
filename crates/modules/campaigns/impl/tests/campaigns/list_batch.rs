//! The list builds a page of views with a bounded number of cross-service calls: the metric
//! catalog and the project registry are asked once per distinct key, not once per campaign.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use serde_json::json;
use wrapt_campaigns::ports::{MetricCatalog, MetricInfo, PortError};
use wrapt_campaigns_api::SetGoal;
use wrapt_core::Ctx;
use wrapt_core::query::QueryRequest;
use wrapt_http::query::QueryResult;
use wrapt_projects_api::{ProjectDirectory, ProjectsError, ResolvedProject};

use crate::support::{Fx, cmd, member};

struct CountingCatalog(Arc<dyn MetricCatalog>, Arc<AtomicUsize>);

#[async_trait]
impl MetricCatalog for CountingCatalog {
    async fn metric(&self, cx: &Ctx, key: &str) -> Result<Option<MetricInfo>, PortError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.metric(cx, key).await
    }
}

struct CountingProjects(Arc<dyn ProjectDirectory>, Arc<AtomicUsize>);

#[async_trait]
impl ProjectDirectory for CountingProjects {
    async fn find(&self, key: &str) -> Result<Option<ResolvedProject>, ProjectsError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.find(key).await
    }
}

fn goal() -> SetGoal {
    cmd(json!({"metric_key": "MET-1", "target": 10.0, "due_date": "2026-12-20"}))
}

/// Lists everything with `n` campaigns present; returns (metric calls, project calls, names).
async fn calls_for(n: usize) -> (usize, usize, Vec<String>) {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    for i in 0..n {
        let c = fx.draft(&owner, &format!("Batch {i}")).await;
        fx.service
            .set_goal(&cx, &c.key, goal(), None)
            .await
            .unwrap();
    }
    let metrics = Arc::new(AtomicUsize::new(0));
    let projects = Arc::new(AtomicUsize::new(0));
    let mut deps = fx.deps.clone();
    deps.metrics = Arc::new(CountingCatalog(deps.metrics.clone(), metrics.clone()));
    deps.projects = deps
        .projects
        .clone()
        .map(|p| Arc::new(CountingProjects(p, projects.clone())) as Arc<dyn ProjectDirectory>);
    let request: QueryRequest = serde_json::from_value(json!({})).unwrap();
    let QueryResult::Page(page) = wrapt_campaigns::list(deps, &cx, request).await.unwrap() else {
        panic!("a flat page")
    };
    assert_eq!(page.items.len(), n);
    assert!(page.items.iter().all(|c| c.goal.is_some()));
    let names = page.items.iter().map(|c| c.owner.name.clone()).collect();
    (
        metrics.load(Ordering::SeqCst),
        projects.load(Ordering::SeqCst),
        names,
    )
}

#[tokio::test]
async fn a_page_of_five_asks_the_catalog_and_the_registry_as_often_as_a_page_of_one() {
    let (m1, p1, _) = calls_for(1).await;
    let (m5, p5, names) = calls_for(5).await;
    assert_eq!(m1, m5, "metric lookups must not grow with the page");
    assert_eq!(p1, p5, "registry lookups must not grow with the page");
    assert!(names.iter().all(|n| !n.is_empty() && n != "Unknown user"));
}

#[tokio::test]
async fn a_grouped_page_gives_every_item_its_own_owner_and_goal() {
    let fx = Fx::new().await;
    let (a, b) = (member(1), member(2));
    let with_goal = fx.draft(&a, "Has goal").await;
    let without = fx.draft(&b, "No goal").await;
    fx.service
        .set_goal(&fx.cx(a.clone()), &with_goal.key, goal(), None)
        .await
        .unwrap();
    let request: QueryRequest =
        serde_json::from_value(json!({"group_by": {"field": "status"}})).unwrap();
    let QueryResult::Grouped(g) = wrapt_campaigns::list(fx.deps.clone(), &fx.cx(a), request)
        .await
        .unwrap()
    else {
        panic!("grouped")
    };
    let items: Vec<_> = g.groups.iter().flat_map(|g| g.items.iter()).collect();
    assert_eq!(items.len(), 2);
    for item in items {
        let (owner, has_goal) = if item.key == with_goal.key {
            (&with_goal.owner, true)
        } else {
            assert_eq!(item.key, without.key);
            (&without.owner, false)
        };
        assert_eq!(item.owner.id, owner.id);
        assert_eq!(item.goal.is_some(), has_goal, "{}", item.key);
    }
}
