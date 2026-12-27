//! SV3b D10: the resting cursor of a finished run, and D8: a sync `InvalidGrant` needs reauth.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use secrecy::SecretString;
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use support::{MAYA, TOM, World};
use wrapt_integrations::{PutOptions, SyncArgs};
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::sdk::{ConnectorError, CredentialKind, SyncMode, SyncPage};
use wrapt_jobs::JobDraft;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

fn push(w: &World, p: Result<SyncPage, ConnectorError>) {
    w.connectors
        .fake
        .state()
        .sync_pages
        .lock()
        .unwrap()
        .push_back(p);
}

fn done(cursor: Option<Value>) -> Result<SyncPage, ConnectorError> {
    Ok(SyncPage {
        items: vec![],
        cursor,
        done: true,
    })
}

async fn drain(w: &World) {
    drain_until_idle(
        &w.jobs,
        &w.db,
        DrainOptions::new().with_clock(w.clock.clone()),
    )
    .await
    .unwrap();
}

async fn cursor(w: &World, id: ConnectionId) -> (Option<Value>, String) {
    let r = sqlx::query(
        "SELECT cursor, status FROM integrations.sync_cursor \
         WHERE connection_id = $1 AND stream = 'items'",
    )
    .bind(id.as_uuid())
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    (r.get("cursor"), r.get("status"))
}

async fn enqueue_sync(w: &World, id: ConnectionId, mode: &str) {
    let mut tx = w.tx().await;
    w.jobs
        .enqueue(
            &mut tx,
            JobDraft::new(
                "integrations.sync",
                &json!({"connection_id": id, "stream": "items", "mode": mode}),
            )
            .unique_key(&format!("sync:{id}:items")),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

fn args(id: ConnectionId) -> SyncArgs {
    SyncArgs {
        connection_id: id.as_uuid(),
        stream: "items".to_owned(),
        mode: SyncMode::Backfill,
    }
}

#[tokio::test]
async fn done_page_cursor_is_kept_as_resting_state_and_handed_to_next_run() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    push(&w, done(Some(json!({"sync_token": "t1"}))));
    drain(&w).await;
    assert_eq!(
        cursor(&w, id).await,
        (Some(json!({"sync_token": "t1"})), "idle".to_owned())
    );
    push(&w, done(Some(json!({"sync_token": "t2"}))));
    enqueue_sync(&w, id, "incremental").await;
    drain(&w).await;
    let calls = w.connectors.fake.state().sync_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].cursor, None);
    assert_eq!(calls[1].cursor, Some(json!({"sync_token": "t1"})));
    assert_eq!(cursor(&w, id).await.0, Some(json!({"sync_token": "t2"})));
}

#[tokio::test]
async fn done_page_without_cursor_clears_as_before() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    push(&w, done(Some(json!({"sync_token": "t1"}))));
    drain(&w).await;
    push(&w, done(None));
    enqueue_sync(&w, id, "incremental").await;
    drain(&w).await;
    assert_eq!(cursor(&w, id).await, (None, "idle".to_owned()));
}

#[tokio::test]
async fn failed_run_restores_the_resting_cursor() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    push(&w, done(Some(json!({"sync_token": "t1"}))));
    drain(&w).await;
    push(
        &w,
        Err(ConnectorError::Permanent {
            code: "bad_config".to_owned(),
            message: "x".to_owned(),
        }),
    );
    enqueue_sync(&w, id, "incremental").await;
    drain(&w).await;
    assert_eq!(
        cursor(&w, id).await,
        (Some(json!({"sync_token": "t1"})), "error".to_owned())
    );
}

#[tokio::test]
async fn failed_run_drops_the_mid_run_cursor() {
    // A GitHub-shaped page cursor: a run that dies at repo 3, page 5 must not resume there.
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    push(
        &w,
        Ok(SyncPage {
            items: vec![],
            cursor: Some(json!({"repos": [1, 2, 3], "index": 3, "page": 5, "since": 100})),
            done: false,
        }),
    );
    let first = w.svc.run_sync(&args(id), 1, 10).await;
    assert!(first.is_err(), "snooze: {first:?}");
    push(
        &w,
        Err(ConnectorError::Permanent {
            code: "bad_config".to_owned(),
            message: "x".to_owned(),
        }),
    );
    let _ = w.svc.run_sync(&args(id), 1, 10).await;
    assert_eq!(cursor(&w, id).await, (None, "error".to_owned()));
    // the next run starts from the beginning
    push(&w, done(None));
    w.svc.run_sync(&args(id), 1, 10).await.unwrap();
    let calls = w.connectors.fake.state().sync_calls();
    assert_eq!(calls.last().unwrap().cursor, None);
}

#[tokio::test]
async fn failed_run_restores_the_resting_cursor_after_pages() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    push(&w, done(Some(json!({"sync_token": "t1"}))));
    drain(&w).await;
    push(
        &w,
        Ok(SyncPage {
            items: vec![],
            cursor: Some(json!({"page": 2})),
            done: false,
        }),
    );
    let first = w.svc.run_sync(&args(id), 1, 10).await;
    assert!(first.is_err(), "snooze: {first:?}");
    push(
        &w,
        Err(ConnectorError::Permanent {
            code: "bad_config".to_owned(),
            message: "x".to_owned(),
        }),
    );
    let _ = w.svc.run_sync(&args(id), 1, 10).await;
    assert_eq!(
        cursor(&w, id).await,
        (Some(json!({"sync_token": "t1"})), "error".to_owned())
    );
    // the connector sees only its own cursor, never the bookkeeping
    let calls = w.connectors.fake.state().sync_calls();
    assert_eq!(calls[1].cursor, Some(json!({"sync_token": "t1"})));
    assert_eq!(calls[2].cursor, Some(json!({"page": 2})));
}

#[tokio::test]
async fn pending_backfill_after_done_still_runs() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    push(
        &w,
        Ok(SyncPage {
            items: vec![],
            cursor: Some(json!({"p": 1})),
            done: false,
        }),
    );
    let first = w.svc.run_sync(&args(id), 1, 10).await;
    assert!(first.is_err(), "snooze: {first:?}");
    // a backfill requested while the run is under way waits beside the connector's cursor
    sqlx::query(
        "UPDATE integrations.sync_cursor SET cursor = cursor || '{\"pending\": {\"repos\": [42]}}'::jsonb \
         WHERE connection_id = $1",
    )
    .bind(id.as_uuid())
    .execute(w.test.admin())
    .await
    .unwrap();
    push(&w, done(Some(json!({"sync_token": "t1"}))));
    let second = w.svc.run_sync(&args(id), 1, 10).await;
    assert!(second.is_err(), "the pending backfill follows: {second:?}");
    // the backfill scope replaced the resting cursor and is handed to the next call
    push(&w, done(None));
    w.svc.run_sync(&args(id), 1, 10).await.unwrap();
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
        [None, Some(json!({"p": 1})), Some(json!({"repos": [42]}))]
    );
    assert_eq!(cursor(&w, id).await, (None, "idle".to_owned()));
}

// ---------------------------------------------------------------------------------------------
// D8: permission loss during a sync

async fn connect_user(w: &World) -> ConnectionId {
    use wrapt_integrations_api::IntegrationsService as _;
    use wrapt_integrations_api::dto::{ConnectRequest, ScopeKind};
    let req = ConnectRequest {
        provider: "mine".to_owned(),
        scope_kind: ScopeKind::User,
        config: json!({"account_id": "tom"}).as_object().cloned().unwrap(),
        secrets: std::collections::BTreeMap::from([(
            "token".to_owned(),
            wrapt_integrations_api::dto::SecretValue::new("tok-1"),
        )]),
    };
    w.svc.connect(&w.member(), req).await.unwrap().id
}

fn push_mine(w: &World, p: Result<SyncPage, ConnectorError>) {
    w.connectors
        .user_scoped
        .state()
        .sync_pages
        .lock()
        .unwrap()
        .push_back(p);
}

#[tokio::test]
async fn sync_invalid_grant_moves_connection_to_needs_reauth() {
    let w = World::new().await;
    let id = connect_user(&w).await;
    drain(&w).await; // the connect-time backfill
    push_mine(
        &w,
        Err(ConnectorError::InvalidGrant(
            "calendar_access_lost".to_owned(),
        )),
    );
    enqueue_sync(&w, id, "incremental").await;
    drain(&w).await;
    let r = sqlx::query("SELECT status, status_detail FROM integrations.connection WHERE id = $1")
        .bind(id.as_uuid())
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(r.get::<String, _>("status"), "needs_reauth");
    assert_eq!(
        r.get::<Option<String>, _>("status_detail").as_deref(),
        Some("calendar_access_lost")
    );
    assert_eq!(
        w.cursor_statuses(id).await,
        [("items".to_owned(), "paused".to_owned())]
    );
    let reauth = w.emitted("integrations.connection.reauth_required").await;
    assert_eq!(reauth.len(), 1);
    assert_eq!(
        reauth[0].1["recipients"],
        json!([TOM.as_uuid().to_string()])
    );
    assert_ne!(
        reauth[0].1["recipients"],
        json!([MAYA.as_uuid().to_string()])
    );
    // a second failure changes nothing, so it emits nothing
    w.svc
        .run_sync(
            &SyncArgs {
                connection_id: id.as_uuid(),
                stream: "items".to_owned(),
                mode: SyncMode::Incremental,
            },
            1,
            10,
        )
        .await
        .unwrap();
    assert_eq!(
        w.emitted("integrations.connection.reauth_required")
            .await
            .len(),
        1
    );
}

/// Stores a new `oauth_refresh` version for the connection (a reconnect does the same).
async fn put_refresh(w: &World, id: ConnectionId, token: &str) {
    let mut tx = w.tx().await;
    w.svc
        .credentials()
        .put_secret(
            &mut tx,
            id,
            CredentialKind::OauthRefresh,
            &SecretString::from(token.to_owned()),
            PutOptions::default(),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// The same generation of the refresh credential: the lost grant still needs reauth.
#[tokio::test]
async fn sync_invalid_grant_with_unchanged_refresh_credential_needs_reauth() {
    let w = World::new().await;
    let id = connect_user(&w).await;
    drain(&w).await;
    put_refresh(&w, id, "rt-1").await;
    push_mine(
        &w,
        Err(ConnectorError::InvalidGrant("grant_lost".to_owned())),
    );
    w.svc.run_sync(&args(id), 1, 10).await.unwrap_err();
    assert_eq!(w.status_of(id).await, "needs_reauth");
    assert_eq!(
        w.emitted("integrations.connection.reauth_required")
            .await
            .len(),
        1
    );
}

/// A reconnect stored a new refresh credential while the run's request was in flight: its late
/// `InvalidGrant` belongs to the old grant and must not pause the new one.
#[tokio::test]
async fn sync_invalid_grant_after_reconnect_keeps_the_new_grant_active() {
    let w = World::new().await;
    let id = connect_user(&w).await;
    drain(&w).await;
    put_refresh(&w, id, "rt-1").await;
    push_mine(
        &w,
        Err(ConnectorError::InvalidGrant("grant_lost".to_owned())),
    );
    let (svc, db) = (w.svc.clone(), w.db.clone());
    let hook: wrapt_integrations::testing::ExchangeHook = Arc::new(move || {
        let (svc, db) = (svc.clone(), db.clone());
        Box::pin(async move {
            let cx = svc.system_cx();
            let mut tx = wrapt_db::Tx::begin(&db, wrapt_integrations::SCHEMA, &cx)
                .await
                .unwrap();
            svc.credentials()
                .put_secret(
                    &mut tx,
                    id,
                    CredentialKind::OauthRefresh,
                    &SecretString::from("rt-2".to_owned()),
                    PutOptions::default(),
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
        })
    });
    *w.connectors.user_scoped.state().on_sync.lock().unwrap() = Some(hook);
    w.svc.run_sync(&args(id), 1, 10).await.unwrap_err();
    assert_eq!(w.status_of(id).await, "active", "the new grant stays");
    assert!(
        w.emitted("integrations.connection.reauth_required")
            .await
            .is_empty()
    );
    // The run did fail: the cursor says so (the stream is not paused).
    let (_, status) = cursor(&w, id).await;
    assert_ne!(status, "paused");
}

#[tokio::test]
async fn sync_transient_error_keeps_status() {
    let w = World::new().await;
    let id = connect_user(&w).await;
    drain(&w).await;
    push_mine(&w, Err(ConnectorError::Transient("503".to_owned())));
    let result = w
        .svc
        .run_sync(
            &SyncArgs {
                connection_id: id.as_uuid(),
                stream: "items".to_owned(),
                mode: SyncMode::Incremental,
            },
            10,
            10,
        )
        .await;
    assert!(result.is_err());
    assert_eq!(w.status_of(id).await, "active");
    assert!(
        w.emitted("integrations.connection.reauth_required")
            .await
            .is_empty()
    );
}
