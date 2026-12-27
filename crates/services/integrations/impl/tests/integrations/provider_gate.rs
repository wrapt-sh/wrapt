//! The provider-availability gate (PL6-2, module author guide section 21): while the plugin that
//! owns a provider is not enabled, the catalog says "not configured" and connecting, reconnecting,
//! starting or finishing OAuth and ensuring the configured connection are refused; connections,
//! stored credentials and revocation stay available. The gate is asked on every call, so
//! enabling the plugin again restores everything without a restart.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use support::{MASTER_KEY, World, config_from};
use url::Url;
use wrapt_integrations::CallbackParams;
use wrapt_integrations_api::dto::{
    ConnectRequest, ReconnectRequest, ScopeKind, SecretValue, Status,
};
use wrapt_integrations_api::{IntegrationsError, IntegrationsService as _};

/// Binds a gate that answers no for `acme` and `oauthy` while the flag is false.
fn bind(w: &World) -> Arc<AtomicBool> {
    let on = Arc::new(AtomicBool::new(true));
    let flag = on.clone();
    w.svc.bind_provider_gate(Arc::new(move |provider| {
        !matches!(provider, "acme" | "oauthy") || flag.load(Ordering::SeqCst)
    }));
    on
}

fn acme_request() -> ConnectRequest {
    ConnectRequest {
        provider: "acme".to_owned(),
        scope_kind: ScopeKind::User,
        config: json!({"base_url": "https://acme.example/api"})
            .as_object()
            .cloned()
            .unwrap(),
        secrets: std::iter::once(("token".to_owned(), SecretValue::new("tok-1"))).collect(),
    }
}

#[tokio::test]
async fn an_unbound_gate_means_every_provider_is_available() {
    let w = World::new().await;
    assert!(w.svc.provider_configured("acme"));
    w.svc.connect(&w.member(), acme_request()).await.unwrap();
}

#[tokio::test]
async fn the_catalog_says_not_configured_and_enabling_restores_it() {
    let w = World::new().await;
    let on = bind(&w);
    let entry = |w: &World, id: &str| {
        w.svc
            .catalog_entries()
            .into_iter()
            .find(|e| e.descriptor.id == id)
            .unwrap()
            .configured
    };
    assert!(entry(&w, "acme"));
    on.store(false, Ordering::SeqCst);
    assert!(!entry(&w, "acme"));
    assert!(!w.svc.provider_configured("acme"));
    assert!(entry(&w, "fake"), "other providers are unaffected");
    on.store(true, Ordering::SeqCst);
    assert!(entry(&w, "acme"));
}

#[tokio::test]
async fn connect_and_reconnect_are_refused_while_off_and_work_again_on_enable() {
    let w = World::new().await;
    let on = bind(&w);
    let mine = w.svc.connect(&w.member(), acme_request()).await.unwrap();
    on.store(false, Ordering::SeqCst);
    assert_eq!(
        w.svc.connect(&w.admin(), acme_request()).await.unwrap_err(),
        IntegrationsError::ProviderNotConfigured
    );
    let reconnect = ReconnectRequest {
        config: None,
        secrets: std::iter::once(("token".to_owned(), SecretValue::new("tok-2"))).collect(),
    };
    assert_eq!(
        w.svc
            .reconnect(&w.member(), mine.id, reconnect)
            .await
            .unwrap_err(),
        IntegrationsError::ProviderNotConfigured
    );
    // Other providers still connect.
    w.connect("github", json!({"installation_id": "9"})).await;
    on.store(true, Ordering::SeqCst);
    w.svc.connect(&w.admin(), acme_request()).await.unwrap();
}

#[tokio::test]
async fn listing_reading_and_revoking_connections_keep_working_while_off() {
    let w = World::new().await;
    let on = bind(&w);
    let mine = w.svc.connect(&w.member(), acme_request()).await.unwrap();
    on.store(false, Ordering::SeqCst);
    let list = w.svc.list_connections(&w.member()).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(w.svc.get(&w.member(), mine.id).await.unwrap().id, mine.id);
    // Stored credentials stay readable (the privacy and export paths use them).
    let secrets = w
        .svc
        .active_secrets(
            mine.id,
            wrapt_integrations_api::sdk::CredentialKind::ApiKey,
            "test",
        )
        .await
        .unwrap();
    assert_eq!(secrets.len(), 1);
    w.svc.disconnect(&w.member(), mine.id).await.unwrap();
    assert_eq!(
        w.svc.get(&w.member(), mine.id).await.unwrap().status,
        Status::Revoked
    );
}

#[tokio::test]
async fn oauth_start_and_callback_are_refused_while_off() {
    let w = World::with_oauth().await;
    let on = bind(&w);
    let tom = w.member();
    let started = w
        .svc
        .oauth_start(&tom, "oauthy", ScopeKind::User, None)
        .await
        .unwrap();
    let state = Url::parse(&started.authorize_url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    on.store(false, Ordering::SeqCst);
    assert_eq!(
        w.svc
            .oauth_start(&tom, "oauthy", ScopeKind::User, None)
            .await
            .unwrap_err(),
        IntegrationsError::ProviderNotConfigured
    );
    let failure = w
        .svc
        .oauth_complete(
            &tom,
            CallbackParams {
                state: Some(state),
                code: Some("code-1".to_owned()),
                error: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.reason, "provider_not_configured");
    assert!(w.svc.list_connections(&tom).await.unwrap().is_empty());
}

#[tokio::test]
async fn ensure_configured_skips_a_gated_provider_with_a_log_and_connects_on_enable() {
    let config = config_from(json!({
        "local_master_key": MASTER_KEY,
        "acme": {"base_url": "https://acme.example/api", "product_id": "prod-1",
                  "environment_id": "env-1", "token": "tok-1"}
    }));
    let w = World::with_config(config).await;
    let on = bind(&w);
    on.store(false, Ordering::SeqCst);
    let report = w.svc.ensure_configured(&w.system()).await.unwrap();
    assert!(report.connected.is_empty(), "{report:?}");
    assert_eq!(report.skipped, ["acme: plugin not enabled"]);
    assert!(w.svc.list_for(&w.admin()).await.unwrap().is_empty());
    on.store(true, Ordering::SeqCst);
    let report = w.svc.ensure_configured(&w.system()).await.unwrap();
    assert_eq!(report.connected, ["acme"]);
}

#[tokio::test]
async fn reconcile_makes_no_request_and_changes_nothing_while_the_provider_is_gated() {
    let w = World::new().await;
    let id = w.connect_fake("acct-a").await;
    let seen = w.connectors.fake.state().rediscovers();
    *w.connectors.fake.state().rediscover.lock().unwrap() = Err(
        wrapt_integrations_api::sdk::ConnectorError::InvalidGrant("lost".to_owned()),
    );
    let on = Arc::new(AtomicBool::new(false));
    let flag = on.clone();
    w.svc.bind_provider_gate(Arc::new(move |provider| {
        provider != "fake" || flag.load(Ordering::SeqCst)
    }));
    w.svc.run_reconcile().await.unwrap();
    assert_eq!(w.connectors.fake.state().rediscovers(), seen, "no request");
    assert_eq!(w.status_of(id).await, "active", "no status change");
    on.store(true, Ordering::SeqCst);
    w.svc.run_reconcile().await.unwrap();
    assert_eq!(w.connectors.fake.state().rediscovers(), seen + 1);
    assert_eq!(w.status_of(id).await, "needs_reauth");
}

#[tokio::test]
async fn the_startup_ensure_loop_keeps_waiting_while_gated_and_connects_on_enable() {
    let config = config_from(json!({
        "local_master_key": MASTER_KEY,
        "acme": {"base_url": "https://acme.example/api", "product_id": "prod-1",
                  "environment_id": "env-1", "token": "tok-1"}
    }));
    let w = World::with_config(config).await;
    let on = bind(&w);
    on.store(false, Ordering::SeqCst);
    let cancel = Arc::new(tokio::sync::Notify::new());
    let svc = w.svc.clone();
    let stop = cancel.clone();
    let task = tokio::spawn(async move {
        svc.ensure_until_settled(
            async move { stop.notified().await },
            std::time::Duration::from_millis(50),
        )
        .await;
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!task.is_finished(), "the loop must keep waiting");
    assert!(w.svc.list_for(&w.admin()).await.unwrap().is_empty());
    on.store(true, Ordering::SeqCst);
    let mut connected = false;
    for _ in 0..100 {
        if !w.svc.list_for(&w.admin()).await.unwrap().is_empty() {
            connected = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(connected, "the connection appears without a manual ensure");
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("the loop ends once nothing is deferred")
        .unwrap();
}
