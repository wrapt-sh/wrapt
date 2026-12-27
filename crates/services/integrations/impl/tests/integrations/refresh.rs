//! D12: token refresh, the token source and the proactive sweep.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use support::{MAYA, World, ZOE};
use wrapt_integrations::PutOptions;
use wrapt_integrations_api::sdk::{ConnectorError, CredentialKind};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

const APP: CredentialKind = CredentialKind::AppInstallation;

fn text(s: &SecretString) -> String {
    s.expose_secret().to_owned()
}

#[tokio::test]
async fn token_source_issues_the_first_token_and_reuses_it() {
    let w = World::new().await;
    let id = w.connect_github("7001").await;
    let ctx = w.svc.conn_ctx_by_id(id).await.unwrap().unwrap();
    let first = text(&ctx.tokens.access_token().await.unwrap());
    assert_eq!(first, "fake-token-1");
    assert_eq!(text(&ctx.tokens.access_token().await.unwrap()), first);
    assert_eq!(w.connectors.github.state().refreshes(), 1);
    assert_eq!(
        w.credentials(id).await,
        [("app_installation".to_owned(), 1, true)]
    );
}

#[tokio::test]
async fn token_source_refreshes_when_close_to_expiry() {
    let w = World::new().await;
    let id = w.connect_github("7001").await;
    let ctx = w.svc.conn_ctx_by_id(id).await.unwrap().unwrap();
    let first = text(&ctx.tokens.access_token().await.unwrap());
    w.advance(3600 - 61);
    assert_eq!(
        text(&ctx.tokens.access_token().await.unwrap()),
        first,
        "61 s left: still used"
    );
    w.advance(2);
    let second = text(&ctx.tokens.access_token().await.unwrap());
    assert_ne!(second, first);
    assert_eq!(second, "fake-token-2");
}

#[tokio::test]
async fn token_source_refreshes_when_rejected() {
    let w = World::new().await;
    let id = w.connect_github("7001").await;
    let ctx = w.svc.conn_ctx_by_id(id).await.unwrap().unwrap();
    let first = ctx.tokens.access_token().await.unwrap();
    ctx.tokens.rejected(&first).await;
    let second = ctx.tokens.access_token().await.unwrap();
    assert_ne!(text(&first), text(&second));
    assert_eq!(w.connectors.github.state().refreshes(), 2);
}

#[tokio::test]
async fn rejected_fresh_token_is_refreshed() {
    let w = World::new().await;
    let id = w.connect_github("7001").await;
    let first = w.svc.refresh_locked(id, APP, None).await.unwrap();
    assert_eq!(first.version, 1);
    // the token is brand new (an hour left), but the provider refused it
    let second = w.svc.refresh_locked(id, APP, Some(1)).await.unwrap();
    assert_eq!(second.version, 2);
    assert_eq!(text(&second.token), "fake-token-2");
    // refusing an older version does not refresh again: version 2 already replaced it
    let third = w.svc.refresh_locked(id, APP, Some(1)).await.unwrap();
    assert_eq!(third.version, 2);
    assert_eq!(w.connectors.github.state().refreshes(), 2);
    // without a rejection a fresh token is left alone
    let fourth = w.svc.refresh_locked(id, APP, None).await.unwrap();
    assert_eq!(fourth.version, 2);
    assert_eq!(w.connectors.github.state().refreshes(), 2);
}

#[tokio::test]
async fn concurrent_rejections_of_a_fresh_token_refresh_once() {
    let w = World::new().await;
    let id = w.connect_github("7001").await;
    let first = w.svc.refresh_locked(id, APP, None).await.unwrap();
    assert_eq!(first.version, 1);
    *w.connectors.github.state().refresh_delay.lock().unwrap() = Duration::from_millis(200);
    let mut tasks = Vec::new();
    for _ in 0..3 {
        let svc = w.svc.clone();
        tasks.push(tokio::spawn(async move {
            svc.refresh_locked(id, APP, Some(1)).await
        }));
    }
    let mut seen = Vec::new();
    for t in tasks {
        let token = t.await.unwrap().unwrap();
        seen.push((token.version, text(&token.token)));
    }
    assert_eq!(
        w.connectors.github.state().refreshes(),
        2,
        "one initial refresh, one for all three rejections"
    );
    assert!(
        seen.iter().all(|s| *s == (2, "fake-token-2".to_owned())),
        "{seen:?}"
    );
}

#[tokio::test]
async fn refresh_race_two_workers_one_rotation() {
    let w = World::new().await;
    let id = w.connect_github("7001").await;
    w.svc.refresh_locked(id, APP, None).await.unwrap();
    w.advance(3600 - 600); // ten minutes left: due
    *w.connectors.github.state().refresh_delay.lock().unwrap() = Duration::from_millis(200);
    let (a, b) = {
        let (s1, s2) = (w.svc.clone(), w.svc.clone());
        let t1 = tokio::spawn(async move { s1.refresh_locked(id, APP, None).await });
        let t2 = tokio::spawn(async move { s2.refresh_locked(id, APP, None).await });
        (t1.await.unwrap().unwrap(), t2.await.unwrap().unwrap())
    };
    assert_eq!(w.connectors.github.state().refreshes(), 2);
    assert_eq!((a.version, text(&a.token)), (2, "fake-token-2".to_owned()));
    assert_eq!((b.version, text(&b.token)), (2, "fake-token-2".to_owned()));
}

#[tokio::test]
async fn proactive_sweep_enqueues_expiring_only() {
    let w = World::new().await;
    let soon = w.connect_fake("soon").await;
    let later = w.connect_fake("later").await;
    let never = w.connect_fake("never").await;
    let now = w.now();
    let creds = w.svc.credentials();
    for (id, secs) in [(soon, 600), (later, 7200)] {
        let mut tx = w.tx().await;
        creds
            .put_secret(
                &mut tx,
                id,
                CredentialKind::ApiKey,
                &SecretString::from("expiring".to_owned()),
                PutOptions {
                    access_expires_at: Some(wrapt_integrations::testing::in_secs(now, secs)),
                    ..PutOptions::default()
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let _ = never;
    assert_eq!(w.svc.refresh_sweep().await.unwrap(), 1);
    let queued = jobs_of_kind(&w.jobs, &w.db, "integrations.refresh")
        .await
        .unwrap();
    assert_eq!(queued.len(), 1);
    let credential_id: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM integrations.credential WHERE connection_id = $1 AND active",
    )
    .bind(soon.as_uuid())
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(queued[0].args["credential_id"], credential_id.to_string());
    // running it again does not queue a second job
    w.svc.refresh_sweep().await.unwrap();
    assert_eq!(
        jobs_of_kind(&w.jobs, &w.db, "integrations.refresh")
            .await
            .unwrap()
            .len(),
        1
    );
    // the job renews the series
    let report = drain_until_idle(&w.jobs, &w.db, DrainOptions::new())
        .await
        .unwrap();
    assert!(report.completed >= 1, "{report:?}");
    assert_eq!(w.connectors.fake.state().refreshes(), 1);
    let rows = w.credentials(soon).await;
    assert!(rows.contains(&("api_key".to_owned(), 3, true)), "{rows:?}");
}

#[tokio::test]
async fn invalid_grant_sets_needs_reauth() {
    let w = World::new().await;
    let id = w.connect_github("7001").await;
    w.connectors
        .github
        .state()
        .refresh_script
        .lock()
        .unwrap()
        .push_back(Err(ConnectorError::InvalidGrant(
            "grant revoked".to_owned(),
        )));
    let ctx = w.svc.conn_ctx_by_id(id).await.unwrap().unwrap();
    let err = ctx.tokens.access_token().await.unwrap_err();
    assert_eq!(
        err,
        ConnectorError::InvalidGrant("grant revoked".to_owned())
    );
    assert_eq!(w.status_of(id).await, "needs_reauth");
    let reauth = w.emitted("integrations.connection.reauth_required").await;
    assert_eq!(reauth.len(), 1);
    let mut recipients: Vec<&str> = reauth[0].1["recipients"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    recipients.sort_unstable();
    let mut want = [MAYA.as_uuid().to_string(), ZOE.as_uuid().to_string()];
    want.sort();
    assert_eq!(
        recipients,
        want.iter().map(String::as_str).collect::<Vec<_>>()
    );
    // a connection that needs re-authentication does not call the provider again
    let refreshes = w.connectors.github.state().refreshes();
    assert!(ctx.tokens.access_token().await.is_err());
    assert_eq!(w.connectors.github.state().refreshes(), refreshes);
}

#[tokio::test]
async fn revoked_by_the_provider_sets_revoked() {
    let w = World::new().await;
    let id = w.connect_github("7001").await;
    w.connectors
        .github
        .state()
        .refresh_script
        .lock()
        .unwrap()
        .push_back(Err(ConnectorError::Revoked(
            "installation deleted".to_owned(),
        )));
    let err = w.svc.refresh_locked(id, APP, None).await.unwrap_err();
    assert!(matches!(err, ConnectorError::Revoked(_)));
    assert_eq!(w.status_of(id).await, "revoked");
    assert_eq!(w.emitted("integrations.connection.revoked").await.len(), 1);
}

#[tokio::test]
async fn transient_refresh_failures_change_nothing() {
    let w = World::new().await;
    let id = w.connect_github("7001").await;
    w.connectors
        .github
        .state()
        .refresh_script
        .lock()
        .unwrap()
        .push_back(Err(ConnectorError::Transient("503".to_owned())));
    assert!(matches!(
        w.svc.refresh_locked(id, APP, None).await.unwrap_err(),
        ConnectorError::Transient(_)
    ));
    assert_eq!(w.status_of(id).await, "active");
    assert!(w.credentials(id).await.is_empty());
}

#[tokio::test]
async fn refresh_rechecks_the_status_under_the_lock() {
    // A disconnect commits between the refresh's first status read and its lock acquisition
    //: nothing may be minted or stored for the revoked connection.
    let w = World::new().await;
    let id = w.connect_github("7001").await;
    let mut disconnect = w.test.admin().begin().await.unwrap();
    sqlx::query("UPDATE integrations.connection SET status = 'revoked' WHERE id = $1")
        .bind(id.as_uuid())
        .execute(&mut *disconnect)
        .await
        .unwrap();
    let svc = w.svc.clone();
    // The refresh reads `active` (the revoke is uncommitted), then waits for the row lock.
    let refresh = tokio::spawn(async move { svc.refresh_locked(id, APP, None).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    disconnect.commit().await.unwrap();
    let result = refresh.await.unwrap();
    assert!(
        matches!(result, Err(ConnectorError::Revoked(_))),
        "a revoked connection gets no token: {:?}",
        result.map(|t| t.version)
    );
    assert_eq!(w.connectors.github.state().refreshes(), 0);
    assert!(w.credentials(id).await.is_empty());
}
