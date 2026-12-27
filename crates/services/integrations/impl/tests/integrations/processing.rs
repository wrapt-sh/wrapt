//! D12: delivery processing: outcomes, the replay guard and the lifecycle of connections.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use std::time::Duration;

use serde_json::{Value, json};
use sqlx::Row;
use support::World;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::IntegrationsService as _;
use wrapt_integrations_api::dto::{ConnectionId, Status};
use wrapt_integrations_api::events::{
    GITHUB_BRANCH_SYNCED, GithubBranchSyncedV1, GithubRepository, Origin,
};
use wrapt_integrations_api::sdk::{ConnectorError, Handled, LifecycleChange, NormalizedItem};
use wrapt_jobs::{JobError, JobState};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

const SYNC: &str = "integrations.sync";

pub fn branch_item(connection: ConnectionId, branch: &str, version: i64) -> NormalizedItem {
    NormalizedItem::github_branch(
        GithubBranchSyncedV1 {
            connection_id: connection.as_uuid(),
            installation_id: 7001,
            repository: GithubRepository {
                id: 42,
                full_name: "acme/widgets".to_owned(),
                default_branch: "main".to_owned(),
                private: false,
            },
            branch: branch.to_owned(),
            exists: true,
            head_sha: Some("abc123".to_owned()),
            action: None,
            origin: Origin::Webhook,
            delivery_id: Some("d".to_owned()),
            sender_login: None,
        },
        version,
    )
}

fn script(w: &World, answer: Result<Handled, ConnectorError>) {
    w.connectors
        .fake
        .state()
        .handle_script
        .lock()
        .unwrap()
        .push_back(answer);
}

struct Hooked {
    w: World,
    id: ConnectionId,
    token: String,
}

async fn hooked() -> Hooked {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    Hooked { w, id, token }
}

impl Hooked {
    async fn receive(&self, key: &str, resource: &str) -> Uuid {
        self.w.receive(&self.token, "acct-1", key, resource).await
    }

    async fn process(&self, delivery: Uuid) -> Result<(), JobError> {
        self.w.svc.process_delivery(delivery, 1, 10).await
    }

    async fn item_events(&self) -> usize {
        self.w.emitted(GITHUB_BRANCH_SYNCED).await.len()
    }
}

#[tokio::test]
async fn items_emit_events_and_mark_processed() {
    let h = hooked().await;
    let delivery = h.receive("d-1", "r1").await;
    script(&h.w, Ok(Handled::Items(vec![branch_item(h.id, "main", 5)])));
    h.process(delivery).await.unwrap();
    assert_eq!(
        h.w.delivery_status("d-1").await,
        ("processed".to_owned(), None)
    );
    let events = h.w.emitted(GITHUB_BRANCH_SYNCED).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "github:42:branch:main");
    assert_eq!(events[0].1["branch"], "main");
    assert_eq!(events[0].2["visibility"], "org");
    let processed_at: Option<Timestamp> =
        sqlx::query_scalar("SELECT processed_at FROM integrations.webhook_delivery WHERE id = $1")
            .bind(delivery)
            .fetch_one(h.w.test.admin())
            .await
            .unwrap();
    assert_eq!(processed_at, Some(h.w.now()));
}

#[tokio::test]
async fn ignored_marks_ignored() {
    let h = hooked().await;
    let delivery = h.receive("d-1", "r1").await;
    script(&h.w, Ok(Handled::Ignored("unknown_repository")));
    h.process(delivery).await.unwrap();
    assert_eq!(
        h.w.delivery_status("d-1").await,
        ("ignored".to_owned(), Some("unknown_repository".to_owned()))
    );
    assert_eq!(h.item_events().await, 0);
}

#[tokio::test]
async fn inactive_connection_ignores() {
    let h = hooked().await;
    h.w.svc
        .set_status(&h.w.system(), h.id, Status::NeedsReauth, Some("expired"))
        .await
        .unwrap();
    let delivery = h.receive("d-1", "r1").await;
    script(&h.w, Ok(Handled::Items(vec![branch_item(h.id, "main", 5)])));
    h.process(delivery).await.unwrap();
    assert_eq!(
        h.w.delivery_status("d-1").await,
        ("ignored".to_owned(), Some("connection_inactive".to_owned()))
    );
    assert_eq!(h.item_events().await, 0);
}

#[tokio::test]
async fn rate_limited_snoozes_without_attempt() {
    let h = hooked().await;
    let delivery = h.receive("d-1", "r1").await;
    script(
        &h.w,
        Err(ConnectorError::RateLimited {
            retry_after: Duration::from_secs(30),
        }),
    );
    // even on the last attempt a snooze does not fail the delivery
    let error =
        h.w.svc
            .process_delivery(delivery, 10, 10)
            .await
            .unwrap_err();
    assert_eq!(error, JobError::Snooze(Duration::from_secs(30)));
    assert_eq!(h.w.delivery_status("d-1").await.0, "received");
}

#[tokio::test]
async fn transient_retries_permanent_fails() {
    let h = hooked().await;
    let delivery = h.receive("d-1", "r1").await;
    script(&h.w, Err(ConnectorError::Transient("503".to_owned())));
    let error = h.w.svc.process_delivery(delivery, 3, 10).await.unwrap_err();
    assert!(matches!(error, JobError::Retryable(_)), "{error:?}");
    assert_eq!(h.w.delivery_status("d-1").await.0, "received");
    // the last attempt marks it failed
    script(&h.w, Err(ConnectorError::Transient("503".to_owned())));
    let error =
        h.w.svc
            .process_delivery(delivery, 10, 10)
            .await
            .unwrap_err();
    assert!(matches!(error, JobError::Retryable(_)), "{error:?}");
    assert_eq!(
        h.w.delivery_status("d-1").await,
        ("failed".to_owned(), Some("retries_exhausted".to_owned()))
    );
    // a permanent error fails at once with its code and is not retried
    let second = h.receive("d-2", "r1").await;
    script(
        &h.w,
        Err(ConnectorError::Permanent {
            code: "bad_config".to_owned(),
            message: "no".to_owned(),
        }),
    );
    let error = h.process(second).await.unwrap_err();
    assert!(
        matches!(
            error,
            JobError::Permanent {
                code: "bad_config",
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(
        h.w.delivery_status("d-2").await,
        ("failed".to_owned(), Some("bad_config".to_owned()))
    );
}

#[tokio::test]
async fn ordering_key_serialises_one_resource() {
    let h = hooked().await;
    h.receive("d-1", "pr-1").await;
    h.receive("d-2", "pr-1").await;
    h.receive("d-3", "pr-2").await;
    let mut keys: Vec<_> = jobs_of_kind(&h.w.jobs, &h.w.db, "integrations.process_delivery")
        .await
        .unwrap()
        .into_iter()
        .map(|j| j.ordering_key.unwrap())
        .collect();
    keys.sort();
    assert_eq!(keys, ["fake:pr-1", "fake:pr-1", "fake:pr-2"]);
    // through the worker every delivery is handled
    let report = drain_until_idle(&h.w.jobs, &h.w.db, DrainOptions::new())
        .await
        .unwrap();
    assert!(report.pending.is_empty(), "{report:?}");
    assert_eq!(h.w.connectors.fake.state().handles(), 3);
    assert!(h.w.deliveries().await.iter().all(|d| d.1 == "ignored"));
}

#[tokio::test]
async fn lifecycle_applies_status_and_metadata() {
    let h = hooked().await;
    let delivery = h.receive("d-1", "installation:1").await;
    script(
        &h.w,
        Ok(Handled::Lifecycle(vec![
            LifecycleChange::Status(Status::Paused, Some("suspended".to_owned())),
            LifecycleChange::Metadata(json!({"repositories": ["acme/widgets"]})),
        ])),
    );
    h.process(delivery).await.unwrap();
    assert_eq!(h.w.status_of(h.id).await, "paused");
    let row =
        sqlx::query("SELECT status_detail, metadata FROM integrations.connection WHERE id = $1")
            .bind(h.id.as_uuid())
            .fetch_one(h.w.test.admin())
            .await
            .unwrap();
    assert_eq!(
        row.get::<Option<String>, _>("status_detail").as_deref(),
        Some("suspended")
    );
    assert_eq!(
        row.get::<Value, _>("metadata"),
        json!({"repositories": ["acme/widgets"]})
    );
    assert_eq!(
        h.w.cursor_statuses(h.id).await,
        [("items".to_owned(), "paused".to_owned())]
    );
    let changes = h.w.emitted("integrations.connection.status_changed").await;
    assert_eq!(changes.last().unwrap().1["to"], "paused");
    assert_eq!(h.w.delivery_status("d-1").await.0, "processed");
}

#[tokio::test]
async fn backfill_lifecycle_stores_scope_in_cursor() {
    let h = hooked().await;
    // finish the connect-time backfill first
    drain_until_idle(&h.w.jobs, &h.w.db, DrainOptions::new())
        .await
        .unwrap();
    let delivery = h.receive("d-1", "installation:1").await;
    script(
        &h.w,
        Ok(Handled::Lifecycle(vec![LifecycleChange::Backfill {
            stream: "items".to_owned(),
            scope: json!({"repos": [42]}),
        }])),
    );
    h.process(delivery).await.unwrap();
    let cursor: Option<Value> =
        sqlx::query_scalar("SELECT cursor FROM integrations.sync_cursor WHERE connection_id = $1")
            .bind(h.id.as_uuid())
            .fetch_one(h.w.test.admin())
            .await
            .unwrap();
    assert_eq!(cursor, Some(json!({"repos": [42]})));
    let syncs = jobs_of_kind(&h.w.jobs, &h.w.db, SYNC).await.unwrap();
    assert!(
        syncs
            .iter()
            .any(|j| j.args["mode"] == "backfill" && j.state != JobState::Completed),
        "{syncs:?}"
    );
    let before = h.w.connectors.fake.state().sync_calls().len();
    drain_until_idle(&h.w.jobs, &h.w.db, DrainOptions::new())
        .await
        .unwrap();
    let calls = h.w.connectors.fake.state().sync_calls();
    assert_eq!(calls.len(), before + 1);
    assert_eq!(calls[before].cursor, Some(json!({"repos": [42]})));
}

// ---------------------------------------------------------------------------------------------
// Replay guard

#[tokio::test]
async fn reexecuting_a_processed_delivery_emits_nothing() {
    let h = hooked().await;
    let delivery = h.receive("d-1", "r1").await;
    script(&h.w, Ok(Handled::Items(vec![branch_item(h.id, "main", 5)])));
    h.process(delivery).await.unwrap();
    let outbox = h.w.outbox().await.len();
    script(&h.w, Ok(Handled::Items(vec![branch_item(h.id, "main", 6)])));
    h.process(delivery).await.unwrap();
    assert_eq!(h.w.outbox().await.len(), outbox);
    assert_eq!(h.w.connectors.fake.state().handles(), 1, "no second handle");
}

#[tokio::test]
async fn two_concurrent_executions_emit_once() {
    let h = hooked().await;
    let delivery = h.receive("d-1", "r1").await;
    *h.w.connectors.fake.state().handle_delay.lock().unwrap() = Duration::from_millis(300);
    for version in [5, 6] {
        script(
            &h.w,
            Ok(Handled::Items(vec![branch_item(h.id, "main", version)])),
        );
    }
    let a = tokio::spawn({
        let svc = h.w.svc.clone();
        async move { svc.process_delivery(delivery, 1, 10).await }
    });
    let b = tokio::spawn({
        let svc = h.w.svc.clone();
        async move { svc.process_delivery(delivery, 1, 10).await }
    });
    a.await.unwrap().unwrap();
    b.await.unwrap().unwrap();
    assert_eq!(
        h.w.connectors.fake.state().handles(),
        2,
        "both reached the handler"
    );
    assert_eq!(h.item_events().await, 1, "one commit won");
    assert_eq!(h.w.delivery_status("d-1").await.0, "processed");
}

// ---------------------------------------------------------------------------------------------
// Lifecycle of connections

#[tokio::test]
async fn suspend_then_unsuspend_via_ingress_and_processing_reactivates() {
    let h = hooked().await;
    drain_until_idle(&h.w.jobs, &h.w.db, DrainOptions::new())
        .await
        .unwrap();
    script(
        &h.w,
        Ok(Handled::Lifecycle(vec![LifecycleChange::Status(
            Status::Paused,
            Some("suspended".to_owned()),
        )])),
    );
    let (status, _) =
        h.w.post_event(
            &h.token,
            "whs-acct-1",
            "installation.suspend",
            "d-1",
            "installation:1",
            json!({}),
        )
        .await;
    assert_eq!(status, 202);
    drain_until_idle(&h.w.jobs, &h.w.db, DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(h.w.status_of(h.id).await, "paused");
    assert_eq!(h.w.cursor_statuses(h.id).await[0].1, "paused");

    script(
        &h.w,
        Ok(Handled::Lifecycle(vec![LifecycleChange::Status(
            Status::Active,
            None,
        )])),
    );
    let (status, _) =
        h.w.post_event(
            &h.token,
            "whs-acct-1",
            "installation.unsuspend",
            "d-2",
            "installation:1",
            json!({}),
        )
        .await;
    assert_eq!(status, 202);
    drain_until_idle(&h.w.jobs, &h.w.db, DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(h.w.status_of(h.id).await, "active");
    assert_eq!(h.w.cursor_statuses(h.id).await[0].1, "idle");
    assert_eq!(h.w.delivery_status("d-2").await.0, "processed");
}

#[tokio::test]
async fn items_for_paused_connection_are_ignored() {
    let h = hooked().await;
    h.w.svc
        .set_status(&h.w.system(), h.id, Status::Paused, Some("suspended"))
        .await
        .unwrap();
    let delivery = h.receive("d-1", "r1").await;
    script(&h.w, Ok(Handled::Items(vec![branch_item(h.id, "main", 5)])));
    h.process(delivery).await.unwrap();
    assert_eq!(
        h.w.delivery_status("d-1").await,
        ("ignored".to_owned(), Some("connection_inactive".to_owned()))
    );
    assert_eq!(h.item_events().await, 0);
}

#[tokio::test]
async fn revoked_connection_is_never_reactivated() {
    let h = hooked().await;
    let delivery = h.receive("d-1", "installation:1").await;
    h.w.svc.disconnect(&h.w.admin(), h.id).await.unwrap();
    assert_eq!(h.w.status_of(h.id).await, "revoked");
    script(
        &h.w,
        Ok(Handled::Lifecycle(vec![LifecycleChange::Status(
            Status::Active,
            None,
        )])),
    );
    h.process(delivery).await.unwrap();
    assert_eq!(h.w.status_of(h.id).await, "revoked");
    assert_eq!(
        h.w.delivery_status("d-1").await,
        ("ignored".to_owned(), Some("connection_revoked".to_owned()))
    );
    assert_eq!(
        h.w.connectors.fake.state().handles(),
        0,
        "never even handled"
    );
}
