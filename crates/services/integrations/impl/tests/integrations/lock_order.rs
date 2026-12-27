//! P7: the connection row is locked before any sync cursor row (lock order), so a sync that
//! waits for the connection holds no cursor lock, and sync and delivery never deadlock.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use std::time::Duration;

use serde_json::json;
use support::World;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::events::{
    GITHUB_BRANCH_SYNCED, GithubBranchSyncedV1, GithubRepository, Origin,
};
use wrapt_integrations_api::sdk::{
    ConnectorError, Handled, LifecycleChange, NormalizedItem, SyncPage,
};
use wrapt_jobs::JobDraft;
use wrapt_testkit::jobs::{DrainOptions, DrainReport, drain_until_idle};

const SYNC: &str = "integrations.sync";

fn item(connection: ConnectionId, branch: &str) -> NormalizedItem {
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
            origin: Origin::Backfill,
            delivery_id: None,
            sender_login: None,
        },
        10,
    )
}

fn push(w: &World, p: Result<SyncPage, ConnectorError>) {
    w.connectors
        .fake
        .state()
        .sync_pages
        .lock()
        .unwrap()
        .push_back(p);
}

async fn drain(w: &World) -> DrainReport {
    drain_until_idle(
        &w.jobs,
        &w.db,
        DrainOptions::new().with_clock(w.clock.clone()),
    )
    .await
    .unwrap()
}

/// Waits (bounded) until a backend other than ours is blocked on a heavyweight lock.
async fn wait_for_lock_wait(w: &World, ours: i32) {
    for _ in 0..400 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock' AND pid <> $1",
        )
        .bind(ours)
        .fetch_one(w.test.admin())
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no backend ever waited for the connection row lock");
}

/// Holds the connection row, waits until the work under test blocks on it, checks that the
/// cursor row is still free (`FOR UPDATE NOWAIT` succeeds), then releases the connection.
async fn hold_connection_and_probe_cursor(w: &World, id: ConnectionId, stream: &str) {
    let mut blocker = w.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM integrations.connection WHERE id = $1 FOR NO KEY UPDATE")
        .bind(id.as_uuid())
        .execute(&mut *blocker)
        .await
        .unwrap();
    let ours: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *blocker)
        .await
        .unwrap();
    let probe = async {
        wait_for_lock_wait(w, ours).await;
        let free = sqlx::query(
            "SELECT 1 FROM integrations.sync_cursor \
             WHERE connection_id = $1 AND stream = $2 FOR UPDATE NOWAIT",
        )
        .bind(id.as_uuid())
        .bind(stream)
        .fetch_optional(w.test.admin())
        .await;
        assert!(
            matches!(free, Ok(Some(_))),
            "the sync holds the cursor row while it waits for the connection row: {free:?}"
        );
    };
    probe.await;
    blocker.commit().await.unwrap();
}

#[tokio::test]
async fn page_commit_takes_the_connection_before_the_cursor() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    push(
        &w,
        Ok(SyncPage {
            items: vec![item(id, "a")],
            cursor: None,
            done: true,
        }),
    );
    let ((), report) = tokio::join!(hold_connection_and_probe_cursor(&w, id, "items"), async {
        // The sync starts at once; its page commit blocks on the held connection row.
        drain(&w).await
    });
    assert!(report.pending.is_empty(), "{report:?}");
    let status: String = sqlx::query_scalar(
        "SELECT status FROM integrations.sync_cursor WHERE connection_id = $1 AND stream = 'items'",
    )
    .bind(id.as_uuid())
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_ne!(status, "running", "the run finished");
    assert_eq!(w.emitted(GITHUB_BRANCH_SYNCED).await.len(), 1);
}

#[tokio::test]
async fn lost_grant_error_takes_the_connection_before_the_cursor() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    push(&w, Err(ConnectorError::InvalidGrant("lost".to_owned())));
    let ((), report) = tokio::join!(hold_connection_and_probe_cursor(&w, id, "items"), async {
        drain(&w).await
    });
    assert!(report.pending.is_empty(), "{report:?}");
    let status: String =
        sqlx::query_scalar("SELECT status FROM integrations.connection WHERE id = $1")
            .bind(id.as_uuid())
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(status, "needs_reauth");
}

#[tokio::test]
async fn sync_and_backfill_delivery_do_not_deadlock() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    drain(&w).await; // the connect-time backfill
    *w.connectors.fake.state().sync_delay.lock().unwrap() = Duration::from_millis(20);
    for n in 0..6 {
        push(
            &w,
            Ok(SyncPage {
                items: vec![item(id, &format!("b{n}"))],
                cursor: Some(json!({"n": n})),
                done: false,
            }),
        );
        push(
            &w,
            Ok(SyncPage {
                items: vec![],
                cursor: None,
                done: true,
            }),
        );
        let delivery = w.receive(&token, "acct-1", &format!("d-{n}"), "r1").await;
        w.connectors
            .fake
            .state()
            .handle_script
            .lock()
            .unwrap()
            .push_back(Ok(Handled::Lifecycle(vec![LifecycleChange::Backfill {
                stream: "items".to_owned(),
                scope: json!({"repos": [n]}),
            }])));
        let mut tx = w.tx().await;
        w.jobs
            .enqueue(
                &mut tx,
                JobDraft::new(
                    SYNC,
                    &json!({"connection_id": id, "stream": "items", "mode": "incremental"}),
                )
                .unique_key(&format!("sync:{id}:items:{n}")),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let (processed, _) = tokio::join!(w.svc.process_delivery(delivery, 1, 10), drain(&w));
        assert!(processed.is_ok(), "{processed:?}");
        // Whatever the interleaving, every pending run finishes without a deadlock.
        let report = drain(&w).await;
        assert!(report.pending.is_empty(), "{report:?}");
        let deadlocks: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM integrations.webhook_delivery \
             WHERE dedupe_key = $1 AND status = 'failed' AND detail ILIKE '%deadlock%'",
        )
        .bind(format!("d-{n}"))
        .fetch_one(w.test.admin())
        .await
        .unwrap();
        assert_eq!(deadlocks, 0);
    }
}
