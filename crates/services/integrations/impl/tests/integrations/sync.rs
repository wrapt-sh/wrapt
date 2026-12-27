//! D12: the sync handler (through the real worker), the reconcile schedule and the purge.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use std::time::Duration;

use secrecy::SecretString;
use serde_json::{Value, json};
use sqlx::Row;
use support::World;
use wrapt_core::time::Timestamp;
use wrapt_integrations::{PutOptions, SyncArgs};
use wrapt_integrations_api::IntegrationsService as _;
use wrapt_integrations_api::dto::{ConnectionId, Status};
use wrapt_integrations_api::events::{
    GITHUB_BRANCH_SYNCED, GithubBranchSyncedV1, GithubRepository, Origin,
};
use wrapt_integrations_api::sdk::{
    ConnectorError, CredentialKind, NormalizedItem, Rediscovered, SyncMode, SyncPage,
};
use wrapt_jobs::{JobDraft, JobState};
use wrapt_testkit::jobs::{DrainOptions, DrainReport, drain_until_idle, jobs_of_kind};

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

fn page(
    items: Vec<NormalizedItem>,
    cursor: Option<Value>,
    done: bool,
) -> Result<SyncPage, ConnectorError> {
    Ok(SyncPage {
        items,
        cursor,
        done,
    })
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

struct CursorRow {
    cursor: Option<Value>,
    status: String,
    mode: Option<String>,
    run_started_at: Option<Timestamp>,
    revision: i64,
    last_success_at: Option<Timestamp>,
    last_error: Option<String>,
    reconciled_at: Option<Timestamp>,
}

async fn cursor(w: &World, id: ConnectionId) -> CursorRow {
    let r = sqlx::query(
        "SELECT cursor, status, mode, run_started_at, revision, last_success_at, last_error, \
         reconciled_at FROM integrations.sync_cursor WHERE connection_id = $1 AND stream = 'items'",
    )
    .bind(id.as_uuid())
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    CursorRow {
        cursor: r.get("cursor"),
        status: r.get("status"),
        mode: r.get("mode"),
        run_started_at: r.get("run_started_at"),
        revision: r.get("revision"),
        last_success_at: r.get("last_success_at"),
        last_error: r.get("last_error"),
        reconciled_at: r.get("reconciled_at"),
    }
}

async fn enqueue_sync(w: &World, id: ConnectionId, mode: &str) {
    let mut tx = w.tx().await;
    w.jobs
        .enqueue(
            &mut tx,
            JobDraft::new(
                SYNC,
                &json!({"connection_id": id, "stream": "items", "mode": mode}),
            )
            .unique_key(&format!("sync:{id}:items")),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn continued_run_runs_every_page_in_one_job() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    push(&w, page(vec![item(id, "a")], Some(json!({"p": 1})), false));
    push(&w, page(vec![item(id, "b")], Some(json!({"p": 2})), false));
    push(&w, page(vec![item(id, "c")], None, true));
    let report = drain(&w).await;
    assert!(report.pending.is_empty(), "{report:?}");
    let calls = w.connectors.fake.state().sync_calls();
    let cursors: Vec<_> = calls.iter().map(|c| c.cursor.clone()).collect();
    assert_eq!(
        cursors,
        [None, Some(json!({"p": 1})), Some(json!({"p": 2}))]
    );
    assert!(
        calls
            .iter()
            .all(|c| c.mode == SyncMode::Backfill && c.max_pages == 20)
    );
    let jobs = jobs_of_kind(&w.jobs, &w.db, SYNC).await.unwrap();
    assert_eq!(jobs.len(), 1, "no continuation job");
    assert_eq!(jobs[0].state, JobState::Completed);
    assert_eq!(report.snoozed, 2, "{report:?}");
    assert!(
        jobs[0].attempt <= 1,
        "snoozes use no attempt: {}",
        jobs[0].attempt
    );
    assert_eq!(w.emitted(GITHUB_BRANCH_SYNCED).await.len(), 3);
    let c = cursor(&w, id).await;
    assert_eq!((c.status.as_str(), c.cursor), ("idle", None));
}

#[tokio::test]
async fn connection_info_carries_granted_scopes() {
    let w = World::new().await;
    let _ = w.connect_fake("acct-1").await;
    push(&w, page(vec![], None, true));
    let report = drain(&w).await;
    assert!(report.pending.is_empty(), "{report:?}");
    let calls = w.connectors.fake.state().sync_calls();
    assert_eq!(calls[0].granted_scopes, ["read".to_owned()]);
}

#[tokio::test]
async fn crash_after_commit_resumes_from_stored_cursor() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    push(&w, page(vec![item(id, "a")], Some(json!({"p": 1})), false));
    push(&w, Err(ConnectorError::Transient("503".to_owned())));
    push(&w, page(vec![item(id, "b")], None, true));
    let report = drain(&w).await;
    assert!(report.pending.is_empty(), "{report:?}");
    let cursors: Vec<_> = w
        .connectors
        .fake
        .state()
        .sync_calls()
        .iter()
        .map(|c| c.cursor.clone())
        .collect();
    assert_eq!(
        cursors,
        [None, Some(json!({"p": 1})), Some(json!({"p": 1}))]
    );
    // page 1 was committed once, page 2 once
    assert_eq!(w.emitted(GITHUB_BRANCH_SYNCED).await.len(), 2);
    let c = cursor(&w, id).await;
    assert_eq!((c.status.as_str(), c.last_error), ("idle", None));
}

#[tokio::test]
async fn cursor_cas_loses_race_cleanly() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    *w.connectors.fake.state().sync_delay.lock().unwrap() = Duration::from_millis(400);
    push(&w, page(vec![item(id, "a")], Some(json!({"p": 1})), false));
    let args = SyncArgs {
        connection_id: id.as_uuid(),
        stream: "items".to_owned(),
        mode: SyncMode::Backfill,
    };
    let run = tokio::spawn({
        let svc = w.svc.clone();
        async move { svc.run_sync(&args, 1, 10).await }
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    // another writer moves the cursor while the page is being fetched
    sqlx::query(
        "UPDATE integrations.sync_cursor SET revision = revision + 5 WHERE connection_id = $1",
    )
    .bind(id.as_uuid())
    .execute(w.test.admin())
    .await
    .unwrap();
    let before = cursor(&w, id).await;
    assert_eq!(run.await.unwrap(), Ok(()), "a lost race is not an error");
    let after = cursor(&w, id).await;
    assert_eq!(after.revision, before.revision);
    assert_eq!(after.cursor, None);
    assert!(w.emitted(GITHUB_BRANCH_SYNCED).await.is_empty());
}

#[tokio::test]
async fn completed_run_sets_last_success() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    push(&w, page(vec![item(id, "a")], None, true));
    let started = w.now();
    drain(&w).await;
    let c = cursor(&w, id).await;
    assert_eq!(c.status, "idle");
    assert_eq!(c.mode.as_deref(), Some("backfill"));
    assert_eq!(c.last_success_at, Some(started));
    assert_eq!(c.run_started_at, Some(started));
    assert_eq!(c.last_error, None);
    assert_eq!(
        c.reconciled_at, None,
        "only a reconcile moves the watermark"
    );
    assert_eq!(c.cursor, None);
}

#[tokio::test]
async fn paused_cursor_skips() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    w.svc
        .set_status(&w.system(), id, Status::Paused, Some("suspended"))
        .await
        .unwrap();
    push(&w, page(vec![item(id, "a")], None, true));
    let report = drain(&w).await;
    assert!(report.pending.is_empty(), "{report:?}");
    assert!(w.connectors.fake.state().sync_calls().is_empty());
    assert!(w.emitted(GITHUB_BRANCH_SYNCED).await.is_empty());
    assert_eq!(cursor(&w, id).await.status, "paused");
    // a paused cursor of an active connection also skips
    w.svc
        .set_status(&w.system(), id, Status::Active, None)
        .await
        .unwrap();
    sqlx::query("UPDATE integrations.sync_cursor SET status = 'paused' WHERE connection_id = $1")
        .bind(id.as_uuid())
        .execute(w.test.admin())
        .await
        .unwrap();
    enqueue_sync(&w, id, "reconcile").await;
    drain(&w).await;
    assert!(w.connectors.fake.state().sync_calls().is_empty());
}

#[tokio::test]
async fn failed_run_restores_the_starting_cursor() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    sqlx::query(
        "UPDATE integrations.sync_cursor SET cursor = '{\"since\": 1700000000}' \
         WHERE connection_id = $1",
    )
    .bind(id.as_uuid())
    .execute(w.test.admin())
    .await
    .unwrap();
    push(
        &w,
        Err(ConnectorError::Permanent {
            code: "bad_config".to_owned(),
            message: "detail".to_owned(),
        }),
    );
    drain(&w).await;
    let c = cursor(&w, id).await;
    assert_eq!(c.status, "error");
    assert_eq!(c.cursor, Some(json!({"since": 1_700_000_000})));
}

#[tokio::test]
async fn permanent_error_marks_the_cursor_with_the_code_only() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    push(
        &w,
        Err(ConnectorError::Permanent {
            code: "bad_config".to_owned(),
            message: "secret detail".to_owned(),
        }),
    );
    let report = drain(&w).await;
    assert_eq!(report.discarded, 1, "{report:?}");
    let c = cursor(&w, id).await;
    assert_eq!(c.status, "error");
    assert_eq!(c.last_error.as_deref(), Some("bad_config"));
}

#[tokio::test]
async fn reconcile_window_starts_at_previous_run_start() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    drain(&w).await; // the connect-time backfill: one empty page
    w.advance(3600);
    // run 1: two pages, so it ends after the clock moved
    push(&w, page(vec![item(id, "a")], Some(json!({"p": 1})), false));
    push(&w, page(vec![], None, true));
    let started = w.now();
    enqueue_sync(&w, id, "reconcile").await;
    drain(&w).await;
    let c = cursor(&w, id).await;
    assert_eq!(c.run_started_at, Some(started));
    assert_eq!(
        c.reconciled_at,
        Some(started),
        "the watermark is the start, not the end"
    );
    assert!(c.last_success_at.unwrap() > started);
    let calls = w.connectors.fake.state().sync_calls();
    let first = &calls[1];
    assert_eq!(first.mode, SyncMode::Reconcile);
    let week = jiff::SignedDuration::from_secs(7 * 24 * 3600);
    assert_eq!(
        first.since.unwrap().as_jiff(),
        started.as_jiff().checked_sub(week).unwrap(),
        "first run: seven days back"
    );
    assert_eq!(
        calls[2].since, first.since,
        "a continuation keeps the window"
    );
    // run 2 starts at run 1's start
    w.advance(3600);
    enqueue_sync(&w, id, "reconcile").await;
    drain(&w).await;
    let calls = w.connectors.fake.state().sync_calls();
    assert_eq!(calls.last().unwrap().since, Some(started));
}

#[tokio::test]
async fn reconcile_schedule_rediscovers_non_revoked_and_enqueues_active_streams() {
    let w = World::new().await;
    let a = w.connect_fake("acct-a").await;
    let b = w.connect_github("7001").await;
    let gone = w.connect_fake("acct-gone").await;
    let paused = w.connect_fake("acct-paused").await;
    w.svc.disconnect(&w.admin(), gone).await.unwrap();
    w.svc
        .set_status(&w.system(), paused, Status::Paused, Some("suspended"))
        .await
        .unwrap();
    drain(&w).await; // connect-time backfills
    *w.connectors.github.state().rediscover.lock().unwrap() = Ok(Rediscovered {
        status: Status::Active,
        detail: None,
        metadata: json!({"repositories": ["acme/widgets"]}),
    });
    w.svc.run_reconcile().await.unwrap();
    assert_eq!(
        w.connectors.fake.state().rediscovers(),
        2,
        "a and paused, not the revoked one"
    );
    assert_eq!(w.connectors.github.state().rediscovers(), 1);
    // the metadata was replaced; the paused connection recovered; the revoked one stayed
    let metadata: Value =
        sqlx::query_scalar("SELECT metadata FROM integrations.connection WHERE id = $1")
            .bind(b.as_uuid())
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(metadata, json!({"repositories": ["acme/widgets"]}));
    assert_eq!(w.status_of(paused).await, "active");
    assert_eq!(w.status_of(gone).await, "revoked");
    // a reconcile per active connection x stream: a x1, b x2, paused x1
    let syncs: Vec<_> = jobs_of_kind(&w.jobs, &w.db, SYNC)
        .await
        .unwrap()
        .into_iter()
        .filter(|j| j.args["mode"] == "reconcile")
        .collect();
    assert_eq!(syncs.len(), 4, "{syncs:?}");
    let mut streams: Vec<_> = syncs
        .iter()
        .map(|j| {
            (
                j.args["connection_id"].as_str().unwrap().to_owned(),
                j.args["stream"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    streams.sort();
    let mut want = vec![
        (a.to_string(), "items".to_owned()),
        (b.to_string(), "github_pull_request".to_owned()),
        (b.to_string(), "github_branch".to_owned()),
        (paused.to_string(), "items".to_owned()),
    ];
    want.sort();
    assert_eq!(streams, want);
}

/// A stream a connector declares after a connection was made (GitHub's `github_check_suite`,
/// threads-composer TC9b) has no cursor row, so neither sync nor reconcile would ever run it. The
/// reconcile schedule creates the row and backfills that stream; the other streams reconcile.
#[tokio::test]
async fn reconcile_creates_the_cursor_of_a_stream_declared_later_and_backfills_it() {
    let w = World::new().await;
    let id = w.connect_github("7001").await;
    drain(&w).await; // connect-time backfills
    // As if `github_branch` were declared only after this connection was made.
    sqlx::query(
        "DELETE FROM integrations.sync_cursor WHERE connection_id = $1 AND stream = 'github_branch'",
    )
    .bind(id.as_uuid())
    .execute(w.test.admin())
    .await
    .unwrap();
    *w.connectors.github.state().rediscover.lock().unwrap() = Ok(Rediscovered {
        status: Status::Active,
        detail: None,
        metadata: json!({"repositories": ["acme/widgets"]}),
    });

    w.svc.run_reconcile().await.unwrap();

    let streams: Vec<String> = sqlx::query_scalar(
        "SELECT stream FROM integrations.sync_cursor WHERE connection_id = $1 ORDER BY stream",
    )
    .bind(id.as_uuid())
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(streams, ["github_branch", "github_pull_request"]);
    let mut modes: Vec<(String, String)> = jobs_of_kind(&w.jobs, &w.db, SYNC)
        .await
        .unwrap()
        .into_iter()
        .filter(|j| j.state != JobState::Completed)
        .map(|j| {
            (
                j.args["stream"].as_str().unwrap().to_owned(),
                j.args["mode"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    modes.sort();
    assert_eq!(
        modes,
        [
            ("github_branch".to_owned(), "backfill".to_owned()),
            ("github_pull_request".to_owned(), "reconcile".to_owned()),
        ]
    );

    // The next reconcile finds the cursor and reconciles that stream too.
    drain(&w).await;
    w.svc.run_reconcile().await.unwrap();
    let mut modes: Vec<(String, String)> = jobs_of_kind(&w.jobs, &w.db, SYNC)
        .await
        .unwrap()
        .into_iter()
        .filter(|j| j.state != JobState::Completed)
        .map(|j| {
            (
                j.args["stream"].as_str().unwrap().to_owned(),
                j.args["mode"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    modes.sort();
    assert_eq!(
        modes,
        [
            ("github_branch".to_owned(), "reconcile".to_owned()),
            ("github_pull_request".to_owned(), "reconcile".to_owned()),
        ]
    );
}

#[tokio::test]
async fn purge_deletes_deliveries_after_30_days() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    w.receive(&token, "acct-1", "old", "r1").await;
    w.receive(&token, "acct-1", "recent", "r1").await;
    // an inactive credential version past its retention goes too
    let mut tx = w.tx().await;
    for s in ["v1", "v2"] {
        w.svc
            .credentials()
            .put_secret(
                &mut tx,
                id,
                CredentialKind::WebhookSecret,
                &SecretString::from(s.to_owned()),
                PutOptions::default(),
            )
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    w.advance(8 * 24 * 3600);
    sqlx::query("UPDATE integrations.webhook_delivery SET received_at = $2 WHERE dedupe_key = $1")
        .bind("old")
        .bind(Timestamp::from_jiff(
            w.now()
                .as_jiff()
                .checked_sub(jiff::SignedDuration::from_secs(31 * 24 * 3600))
                .unwrap(),
        ))
        .execute(w.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE integrations.webhook_delivery SET received_at = $2 WHERE dedupe_key = $1")
        .bind("recent")
        .bind(Timestamp::from_jiff(
            w.now()
                .as_jiff()
                .checked_sub(jiff::SignedDuration::from_secs(29 * 24 * 3600))
                .unwrap(),
        ))
        .execute(w.test.admin())
        .await
        .unwrap();
    w.svc.run_purge().await.unwrap();
    let keys: Vec<String> = w.deliveries().await.into_iter().map(|d| d.0).collect();
    assert_eq!(keys, ["recent"]);
    let versions: Vec<i32> = w
        .credentials(id)
        .await
        .into_iter()
        .filter(|c| c.0 == "webhook_secret")
        .map(|c| c.1)
        .collect();
    assert_eq!(versions, [3,]);
}
