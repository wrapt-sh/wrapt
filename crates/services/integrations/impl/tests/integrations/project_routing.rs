//! PJ1b T8: an item bound to a provider resource is emitted once per project that binds it,
//! stamped with the project and a dedupe key suffixed by it; no binding, no router or an empty
//! answer (isolation off, an unbound repo) leaves the single unstamped event; Stripe is untouched.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use support::World;
use uuid::Uuid;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::events::{
    GITHUB_BRANCH_SYNCED, GithubBranchSyncedV1, GithubRepository, Origin,
};
use wrapt_integrations_api::sdk::{Handled, NormalizedItem};
use wrapt_projects_api::{ProjectId, ProjectsError, ResourceRouter};

/// A router over a list of `(kind, external id, project)`; counts its calls.
#[derive(Default)]
struct FakeRouter {
    bound: Mutex<Vec<(String, String, Uuid)>>,
    calls: Mutex<Vec<(String, String)>>,
    failing: Mutex<bool>,
}

impl FakeRouter {
    fn bind(&self, kind: &str, external_id: &str, project: Uuid) {
        self.bound
            .lock()
            .unwrap()
            .push((kind.to_owned(), external_id.to_owned(), project));
    }
}

#[async_trait]
impl ResourceRouter for FakeRouter {
    async fn projects_for(
        &self,
        kind: &str,
        external_id: &str,
    ) -> Result<Vec<ProjectId>, ProjectsError> {
        self.calls
            .lock()
            .unwrap()
            .push((kind.to_owned(), external_id.to_owned()));
        if *self.failing.lock().unwrap() {
            return Err(ProjectsError::Unavailable);
        }
        let mut ids: Vec<Uuid> = self
            .bound
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, e, _)| k == kind && e == external_id)
            .map(|(_, _, p)| *p)
            .collect();
        ids.sort();
        Ok(ids.into_iter().map(ProjectId::from_uuid).collect())
    }
}

fn branch(connection: ConnectionId, repo: &str) -> NormalizedItem {
    NormalizedItem::github_branch(
        GithubBranchSyncedV1 {
            connection_id: connection.as_uuid(),
            installation_id: 7001,
            repository: GithubRepository {
                id: 42,
                full_name: repo.to_owned(),
                default_branch: "main".to_owned(),
                private: false,
            },
            branch: "main".to_owned(),
            exists: true,
            head_sha: Some("abc123".to_owned()),
            action: None,
            origin: Origin::Webhook,
            delivery_id: Some("d".to_owned()),
            sender_login: None,
        },
        5,
    )
}

fn script(w: &World, item: NormalizedItem) {
    w.connectors
        .fake
        .state()
        .handle_script
        .lock()
        .unwrap()
        .push_back(Ok(Handled::Items(vec![item])));
}

async fn deliver(w: &World, token: &str, key: &str, item: NormalizedItem) {
    let delivery = w.receive(token, "acct-1", key, "r1").await;
    script(w, item);
    w.svc.process_delivery(delivery, 1, 10).await.unwrap();
}

async fn keys(w: &World) -> Vec<Option<String>> {
    sqlx::query_scalar("SELECT client_key FROM events.outbox WHERE type = $1 ORDER BY client_key")
        .bind(GITHUB_BRANCH_SYNCED)
        .fetch_all(w.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_shared_repo_is_emitted_once_per_bound_project_and_an_unrelated_project_gets_none() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    let router = Arc::new(FakeRouter::default());
    let (a, b, unrelated) = (
        Uuid::from_u128(0xa1),
        Uuid::from_u128(0xb2),
        Uuid::from_u128(0xc3),
    );
    router.bind("github_repo", "acme/web", a);
    router.bind("github_repo", "acme/web", b);
    router.bind("github_repo", "acme/docs", unrelated);
    w.svc.bind_resource_router(router.clone());

    let item = branch(id, "acme/web").with_binding("github_repo", "acme/web");
    deliver(&w, &token, "d-1", item).await;

    let events = w.emitted(GITHUB_BRANCH_SYNCED).await;
    assert_eq!(events.len(), 2, "one event per bound project");
    let mut stamped: Vec<String> = events
        .iter()
        .map(|e| e.2["project_id"].as_str().unwrap().to_owned())
        .collect();
    stamped.sort();
    assert_eq!(stamped, vec![a.to_string(), b.to_string()]);
    assert!(
        !stamped.contains(&unrelated.to_string()),
        "an unrelated project gets nothing"
    );
    assert_eq!(
        keys(&w).await,
        vec![
            Some(format!("github:42:branch:main@5:{a}")),
            Some(format!("github:42:branch:main@5:{b}")),
        ],
        "the dedupe key is suffixed by the project"
    );
}

#[tokio::test]
async fn no_binding_isolation_off_or_no_router_leave_the_single_event_unstamped() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;

    // No router bound at all: a binding is ignored.
    deliver(
        &w,
        &token,
        "d-1",
        branch(id, "acme/web").with_binding("github_repo", "acme/web"),
    )
    .await;
    // A router that answers nothing (isolation off, or nobody binds the repo).
    let router = Arc::new(FakeRouter::default());
    w.svc.bind_resource_router(router.clone());
    deliver(
        &w,
        &token,
        "d-2",
        branch(id, "acme/web").with_binding("github_repo", "acme/web"),
    )
    .await;
    // An item with no binding never asks the router.
    router.bind("github_repo", "acme/web", Uuid::from_u128(1));
    let before = router.calls.lock().unwrap().len();
    deliver(&w, &token, "d-3", branch(id, "acme/web")).await;
    assert_eq!(router.calls.lock().unwrap().len(), before);

    let events = w.emitted(GITHUB_BRANCH_SYNCED).await;
    assert_eq!(events.len(), 3, "one event each");
    for event in &events {
        assert!(event.2.get("project_id").is_none(), "{}", event.2);
    }
    assert_eq!(keys(&w).await, vec![None, None, None]);
}

#[tokio::test]
async fn a_router_failure_retries_the_delivery_instead_of_emitting_it_unstamped() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    let router = Arc::new(FakeRouter::default());
    *router.failing.lock().unwrap() = true;
    w.svc.bind_resource_router(router);
    let delivery = w.receive(&token, "acct-1", "d-1", "r1").await;
    script(
        &w,
        branch(id, "acme/web").with_binding("github_repo", "acme/web"),
    );
    assert!(w.svc.process_delivery(delivery, 1, 10).await.is_err());
    assert!(w.emitted(GITHUB_BRANCH_SYNCED).await.is_empty());
}
