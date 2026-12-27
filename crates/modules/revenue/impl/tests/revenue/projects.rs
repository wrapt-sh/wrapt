//! Projects in Revenue (ADR-0112, PJ7 T5 and T6) against a real Postgres: Stripe deliveries routed
//! by the account's binding (refused with a retryable error, retried, recorded), events stamped with the source's project,
//! the first-project backfill with its binding check, the readiness report and the guard on
//! `stripe_account` bindings. No ClickHouse needed.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_integrations_api::StripeEvents;
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ProjectId, ProjectsError, ResourceRouter};
use wrapt_revenue_api::{PauseSource, RevenueAdmin};

use crate::fetch::{connect, event_of, info, invoice, webhook};
use crate::support::{World, admin};

const ACCOUNT: &str = "acct_DT7cToucan01";

/// A router with a scripted answer.
#[derive(Clone)]
struct Router(Arc<Mutex<Result<Vec<Uuid>, ()>>>);

impl Router {
    fn new(answer: Result<Vec<Uuid>, ()>) -> Self {
        Self(Arc::new(Mutex::new(answer)))
    }

    fn set(&self, answer: Result<Vec<Uuid>, ()>) {
        *self.0.lock().unwrap() = answer;
    }
}

#[async_trait]
impl ResourceRouter for Router {
    async fn projects_for(
        &self,
        kind: &str,
        external_id: &str,
    ) -> Result<Vec<ProjectId>, ProjectsError> {
        assert_eq!((kind, external_id), ("stripe_account", ACCOUNT));
        match &*self.0.lock().unwrap() {
            Ok(ids) => Ok(ids.iter().copied().map(ProjectId::from_uuid).collect()),
            Err(()) => Err(ProjectsError::Unavailable),
        }
    }
}

async fn project(w: &World, slug: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(slug)
        .execute(w.test.admin())
        .await
        .unwrap();
    id
}

async fn set_project(w: &World, project: Option<Uuid>) {
    if project.is_none() {
        // Pre-contract shape (PJ8b made the column NOT NULL): the backfill job still serves it.
        sqlx::query("ALTER TABLE revenue.source ALTER COLUMN project_id DROP NOT NULL")
            .execute(w.test.admin())
            .await
            .unwrap();
    }
    sqlx::query("UPDATE revenue.source SET project_id = $1")
        .bind(project)
        .execute(w.test.admin())
        .await
        .unwrap();
}

async fn recorded(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM revenue.stripe_event")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

async fn deliver_with(w: &World, router: Option<Router>, id: &str) -> Result<(), ()> {
    let mut deps = w.deps.clone();
    deps.router = router.map(|r| Arc::new(r) as Arc<dyn ResourceRouter>);
    let event = event_of(w, id, "invoice.created", &invoice("in_DT7cRoute", 1));
    let object = &event["data"]["object"];
    let envelope = wrapt_integrations_api::stripe::StripeEventEnvelope {
        id: id.to_owned(),
        event_type: "invoice.created".to_owned(),
        created: w.clock_now(),
        object_type: "invoice".to_owned(),
        object_id: object["id"].as_str().unwrap().to_owned(),
        customer_id: object["customer"].as_str().map(str::to_owned),
        data_object: bytes::Bytes::from(serde_json::to_vec(object).unwrap()),
        raw: bytes::Bytes::from(serde_json::to_vec(&event).unwrap()),
    };
    wrapt_revenue::RevenueStripeEvents::new(deps)
        .event(&w.system_cx(), &info(), envelope, webhook(id))
        .await
        .map_err(|_| ())
}

#[tokio::test]
async fn a_delivery_with_no_router_no_binding_or_the_same_project_is_recorded() {
    let w = World::new().await;
    connect(&w).await;
    let home = project(&w, "alpha").await;
    set_project(&w, Some(home)).await;
    deliver_with(&w, None, "evt_none").await.unwrap();
    // Unbound (or isolation off: the router answers nothing).
    deliver_with(&w, Some(Router::new(Ok(vec![]))), "evt_unbound")
        .await
        .unwrap();
    // The binding and the source agree.
    deliver_with(&w, Some(Router::new(Ok(vec![home]))), "evt_same")
        .await
        .unwrap();
    assert_eq!(recorded(&w).await, 3);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_delivery_for_a_binding_of_another_project_is_refused_until_the_binding_agrees() {
    let w = World::new().await;
    connect(&w).await;
    let home = project(&w, "alpha").await;
    let other = project(&w, "beta").await;
    set_project(&w, Some(home)).await;
    let router = Router::new(Ok(vec![other]));
    // A retryable failure, not a success: the connector keeps the delivery and does not advance
    // its gap-fill cursor past it.
    assert!(
        deliver_with(&w, Some(router.clone()), "evt_other")
            .await
            .is_err(),
        "a mismatch fails the delivery so it is retried"
    );
    assert_eq!(recorded(&w).await, 0, "nothing is recorded or fetched");
    let fetches: i64 = sqlx::query_scalar("SELECT count(*) FROM revenue.fetch_request")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(fetches, 0);
    // The binding is corrected: the same delivery, retried, is recorded.
    router.set(Ok(vec![home]));
    deliver_with(&w, Some(router), "evt_other").await.unwrap();
    assert_eq!(recorded(&w).await, 1);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_router_failure_fails_the_delivery_so_it_is_retried() {
    let w = World::new().await;
    connect(&w).await;
    let router = Router::new(Err(()));
    assert!(
        deliver_with(&w, Some(router.clone()), "evt_retry")
            .await
            .is_err()
    );
    assert_eq!(recorded(&w).await, 0);
    // The retry, once the registry answers, goes through.
    router.set(Ok(vec![]));
    deliver_with(&w, Some(router), "evt_retry").await.unwrap();
    assert_eq!(recorded(&w).await, 1);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn events_carry_the_source_project_in_their_snapshot() {
    let w = World::new().await;
    connect(&w).await;
    let home = project(&w, "alpha").await;
    set_project(&w, Some(home)).await;
    let key: String = sqlx::query_scalar("SELECT key FROM revenue.source")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    wrapt_revenue::service(w.deps.clone())
        .pause_source(&w.cx(admin(&[Revenue])), &key, PauseSource { reason: None })
        .await
        .unwrap();
    let acl: Vec<Value> = sqlx::query_scalar(
        "SELECT acl::jsonb FROM events.outbox WHERE type = 'revenue.source.paused'",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(acl.len(), 1);
    assert_eq!(acl[0]["project_id"], json!(home.to_string()), "{acl:?}");
    // A source with no project leaves its events unstamped, as before.
    set_project(&w, None).await;
    wrapt_revenue::service(w.deps.clone())
        .resume_source(&w.cx(admin(&[Revenue])), &key)
        .await
        .unwrap();
    let acl: Vec<Value> = sqlx::query_scalar(
        "SELECT acl::jsonb FROM events.outbox WHERE type = 'revenue.source.resumed'",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert!(
        acl[0].get("project_id").is_none_or(Value::is_null),
        "{acl:?}"
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_backfill_is_idempotent_reports_bindings_and_gates_readiness() {
    let w = World::new().await;
    connect(&w).await;
    // A source from before projects (pre-contract shape: `set_project` drops the NOT NULL of PJ8b).
    set_project(&w, None).await;
    let adoption = wrapt_revenue::adoption(w.late.clone());
    assert!(!adoption.project_adopted().await.unwrap());
    assert_eq!(adoption.count_unscoped().await.unwrap(), 1);

    let other = project(&w, "beta").await;
    let mut deps = w.deps.clone();
    deps.router = Some(Arc::new(Router::new(Ok(vec![other]))));
    let cx = w.system_cx();
    let report = wrapt_revenue::run_project_backfill(&deps, &cx)
        .await
        .unwrap();
    // The legacy source takes the first project; its account is bound elsewhere: reported, not moved.
    assert_eq!((report.sources, report.binding_conflicts), (1, 1));
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM revenue.source")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(project, Some(DEFAULT_PROJECT_ID));
    let again = wrapt_revenue::run_project_backfill(&deps, &cx)
        .await
        .unwrap();
    assert_eq!(again.sources, 0);
    assert!(adoption.project_adopted().await.unwrap());
    assert_eq!(adoption.count_unscoped().await.unwrap(), 0);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_binding_guard_refuses_unbinding_and_rebinding_while_a_source_exists() {
    let w = World::new().await;
    connect(&w).await;
    let home = project(&w, "alpha").await;
    let other = project(&w, "beta").await;
    set_project(&w, Some(home)).await;
    let guard = wrapt_revenue::binding_guard(w.late.clone());
    assert_eq!(guard.kind(), "stripe_account");
    // The source's own project may keep the binding but not drop it.
    assert!(guard.blocks_unbind(home, ACCOUNT).await.unwrap().is_some());
    assert!(guard.blocks_bind(home, ACCOUNT).await.unwrap().is_none());
    // Another project may not take the account over, and has no binding to drop.
    assert!(guard.blocks_bind(other, ACCOUNT).await.unwrap().is_some());
    assert!(guard.blocks_unbind(other, ACCOUNT).await.unwrap().is_none());
    // An account with no source is free.
    assert!(
        guard
            .blocks_unbind(home, "acct_Free")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        guard
            .blocks_bind(other, "acct_Free")
            .await
            .unwrap()
            .is_none()
    );
    // A source of the first project (a null project no longer exists since PJ8b).
    set_project(&w, Some(DEFAULT_PROJECT_ID)).await;
    assert!(
        guard
            .blocks_unbind(DEFAULT_PROJECT_ID, ACCOUNT)
            .await
            .unwrap()
            .is_some()
    );
    assert!(guard.blocks_bind(home, ACCOUNT).await.unwrap().is_some());
    w.test.close().await.unwrap();
}

async fn queued_source_project_pushes(w: &World) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE kind = 'revenue.dict_push' AND unique_key = 'dict_push:source_project'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn creating_a_source_and_backfilling_its_project_queue_the_source_project_push() {
    let w = World::new().await;
    connect(&w).await;
    assert_eq!(
        queued_source_project_pushes(&w).await,
        1,
        "the create path enqueues the push"
    );
    sqlx::query("DELETE FROM jobs.job WHERE kind = 'revenue.dict_push'")
        .execute(w.test.admin())
        .await
        .unwrap();
    set_project(&w, None).await;
    sqlx::query("UPDATE revenue.source SET project_id = NULL")
        .execute(w.test.admin())
        .await
        .unwrap();
    wrapt_revenue::run_project_backfill(&w.deps, &w.system_cx())
        .await
        .unwrap();
    assert_eq!(
        queued_source_project_pushes(&w).await,
        1,
        "a backfilled batch enqueues the push"
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_source_made_with_no_project_directory_carries_the_first_project() {
    let w = World::new().await;
    connect(&w).await;
    let stored: Vec<Option<Uuid>> = sqlx::query_scalar("SELECT project_id FROM revenue.source")
        .fetch_all(w.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, vec![Some(DEFAULT_PROJECT_ID)]);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_demo_seed_source_carries_the_first_project() {
    let w = World::new().await;
    let id = wrapt_revenue::ensure_demo_source(&w.deps).await.unwrap();
    let stored: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM revenue.source WHERE id = $1")
            .bind(id)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, Some(DEFAULT_PROJECT_ID));
    // A second run keeps the one source and its project (ON CONFLICT (key)).
    assert_eq!(
        wrapt_revenue::ensure_demo_source(&w.deps).await.unwrap(),
        id
    );
    w.test.close().await.unwrap();
}

// ------------------------------------------------- FU2: the destination a proposal declares

/// Projects FU2: a Revenue proposal lands in the project of the source it names, authorized like a
/// direct write; a caller with isolation off, or an unknown source, leaves the choice to the shell.
#[tokio::test]
async fn a_revenue_proposal_declares_its_sources_project() {
    use wrapt_core::principal::ProjectSet;
    use wrapt_shell_api::{ProposalClass, ProposalId, ProposalState, ProposalView};
    let w = World::new().await;
    connect(&w).await;
    let home = project(&w, "alpha").await;
    set_project(&w, Some(home)).await;
    let key: String = sqlx::query_scalar("SELECT key FROM revenue.source")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    let cx = w.cx(admin(&[Revenue]).with_projects(ProjectSet::List(vec![home])));
    let view = |kind: &str, payload: Value| ProposalView {
        id: ProposalId::new(),
        key: "PC-7".parse().unwrap(),
        kind: kind.to_owned(),
        class: ProposalClass::EntityCreate,
        state: ProposalState::Pending,
        target: None,
        base_version: None,
        payload,
        edits: None,
        validated: None,
        applied: None,
        proposer: cx.actor().clone(),
        created_by: cx.actor().user_id(),
    };
    let mapping = |source: &str| {
        view(
            "revenue.mapping",
            json!({"kind": "mapping", "source": source, "customer_id": "cus_X1",
                   "company_key": "C-1", "account_ref": "quince:ws_1", "evidence": "Same billing domain"}),
        )
    };
    let handlers = wrapt_revenue::apply_handlers(&w.late);
    let h = |kind: &str| handlers.iter().find(|h| h.kind() == kind).unwrap();
    let mapping_handler = h("revenue.mapping");
    assert_eq!(
        mapping_handler
            .destination_project(&cx, &mapping(&key))
            .await
            .unwrap(),
        Some(home)
    );
    let over = view(
        "revenue.mrr_override",
        json!({"kind": "mrr_override", "source": key, "subscription_id": "sub_X1",
               "mrr_cents": 1000, "currency": "USD", "effective_from": "2026-11-01T00:00:00Z",
               "reason": "Invoiced by hand", "evidence": "Invoice INV-1 (fictional)"}),
    );
    assert_eq!(
        h("revenue.mrr_override")
            .destination_project(&cx, &over)
            .await
            .unwrap(),
        Some(home)
    );
    // a proposer who does not reach the source's project gets the same refusal as a direct write
    let outsider = w.cx(admin(&[Revenue]).with_projects(ProjectSet::List(vec![Uuid::now_v7()])));
    assert!(
        mapping_handler
            .destination_project(&outsider, &mapping(&key))
            .await
            .is_err()
    );
    // isolation off: the shell decides
    let off = w.cx(admin(&[Revenue]));
    assert_eq!(
        mapping_handler
            .destination_project(&off, &mapping(&key))
            .await
            .unwrap(),
        None
    );
}
