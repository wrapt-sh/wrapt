//! D7: connections the configuration declares.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use serde_json::json;
use support::{MASTER_KEY, World, config_from};
use wrapt_integrations_api::dto::Status;

fn config(acme_token: &str) -> serde_json::Value {
    json!({
        "local_master_key": MASTER_KEY,
        "github": {"app_id": "1", "private_key_path": "/k.pem", "installation_id": "7001",
                   "webhook_secret": "whsec-1"},
        "acme": {"base_url": "https://acme.example/api", "product_id": "prod-1",
                  "environment_id": "env-1", "token": acme_token}
    })
}

async fn versions(w: &World, provider: &str, kind: &str) -> Vec<(i32, bool)> {
    sqlx::query_as(
        "SELECT cr.version, cr.active FROM integrations.credential cr \
         JOIN integrations.connection c ON c.id = cr.connection_id \
         WHERE c.provider = $1 AND cr.kind = $2 ORDER BY cr.version",
    )
    .bind(provider)
    .bind(kind)
    .fetch_all(w.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn ensure_configured_is_idempotent() {
    let w = World::with_config(config_from(config("tok-1"))).await;
    let cx = w.system();
    let first = w.svc.ensure_configured(&cx).await.unwrap();
    assert_eq!(first.connected, ["github", "acme"]);
    assert!(first.reconnected.is_empty() && first.rotated.is_empty());
    let second = w.svc.ensure_configured(&cx).await.unwrap();
    assert_eq!(second, wrapt_integrations::EnsureReport::default());

    let conns = w.svc.list_for(&w.admin()).await.unwrap();
    assert_eq!(conns.len(), 2);
    assert!(conns.iter().all(|c| c.status == Status::Active));
    assert_eq!(versions(&w, "github", "webhook_secret").await, [(1, true)]);
    assert_eq!(versions(&w, "acme", "api_key").await, [(1, true)]);
    assert_eq!(
        w.emitted("integrations.connection.connected").await.len(),
        2
    );
    // the connect input was the documented one
    assert_eq!(w.connectors.github.state().connects(), 1);
    assert_eq!(
        *w.connectors
            .github
            .state()
            .last_connect_secrets
            .lock()
            .unwrap(),
        ["webhook_secret"]
    );
    assert_eq!(
        *w.connectors
            .acme
            .state()
            .last_connect_secrets
            .lock()
            .unwrap(),
        ["token"]
    );
    let acme = conns.iter().find(|c| c.provider == "acme").unwrap();
    assert_eq!(acme.external_account_id, "prod-1");
    let github = conns.iter().find(|c| c.provider == "github").unwrap();
    assert_eq!(github.external_account_id, "7001");
    // D2: declared connections say so, and show their non-secret settings only
    assert!(acme.configured_by_environment && github.configured_by_environment);
    assert_eq!(
        serde_json::Value::Object(acme.config.clone()),
        json!({"base_url": "https://acme.example/api", "product_id": "prod-1",
               "environment_id": "env-1"})
    );
    assert_eq!(
        serde_json::Value::Object(github.config.clone()),
        json!({"installation_id": "7001"})
    );
    let body = serde_json::to_string(&conns).unwrap();
    assert!(
        !body.contains("tok-1") && !body.contains("whsec-1"),
        "{body}"
    );
}

#[tokio::test]
async fn only_the_declared_account_is_configured_by_environment() {
    let w = World::with_config(config_from(config("tok-1"))).await;
    w.svc.ensure_configured(&w.system()).await.unwrap();
    // a second account of a declared provider, connected by hand
    let other = w.connect_github("7002").await;
    let by_hand = w
        .connect(
            "acme",
            json!({"base_url": "https://acme.example/api", "product_id": "prod-2"}),
        )
        .await;
    let conns = w.svc.list_for(&w.admin()).await.unwrap();
    let flag = |id| {
        conns
            .iter()
            .find(|c| c.id == id)
            .unwrap()
            .configured_by_environment
    };
    assert!(!flag(other) && !flag(by_hand));
    assert_eq!(
        conns.iter().filter(|c| c.configured_by_environment).count(),
        2
    );
    let one = w.svc.get(&w.admin(), other).await.unwrap();
    assert!(!one.configured_by_environment);
    assert_eq!(
        serde_json::Value::Object(one.config),
        json!({"installation_id": "7002"})
    );
}

#[tokio::test]
async fn ensure_configured_rotates_changed_secret_only() {
    let w = World::with_config(config_from(config("tok-1"))).await;
    let cx = w.system();
    w.svc.ensure_configured(&cx).await.unwrap();
    // a restart with a new Acme token and the same GitHub settings
    let restarted = w.restart(config_from(config("tok-2")));
    let report = restarted.ensure_configured(&cx).await.unwrap();
    assert_eq!(report.rotated, ["acme/token"]);
    assert!(report.connected.is_empty() && report.reconnected.is_empty());
    assert_eq!(
        versions(&w, "acme", "api_key").await,
        [(1, false), (2, true)]
    );
    assert_eq!(
        versions(&w, "github", "webhook_secret").await,
        [(1, true)],
        "unchanged: no new version"
    );
    // and it is stable afterwards
    let again = restarted.ensure_configured(&cx).await.unwrap();
    assert_eq!(again, wrapt_integrations::EnsureReport::default());
}

#[tokio::test]
async fn ensure_configured_reconnects_a_connection_that_is_not_active() {
    let w = World::with_config(config_from(config("tok-1"))).await;
    let cx = w.system();
    w.svc.ensure_configured(&cx).await.unwrap();
    let github = w
        .svc
        .list_for(&w.admin())
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.provider == "github")
        .unwrap();
    w.svc
        .set_status(&cx, github.id, Status::NeedsReauth, Some("x"))
        .await
        .unwrap();
    let report = w.svc.ensure_configured(&cx).await.unwrap();
    assert_eq!(report.reconnected, ["github"]);
    assert_eq!(w.status_of(github.id).await, "active");
    assert_eq!(
        versions(&w, "github", "webhook_secret").await,
        [(1, true)],
        "same secret: not rotated"
    );
}

#[tokio::test]
async fn ensure_configured_without_a_key_does_nothing() {
    let mut value = config("tok-1");
    value.as_object_mut().unwrap().remove("local_master_key");
    let w = World::with_config(config_from(value)).await;
    let report = w.svc.ensure_configured(&w.system()).await.unwrap();
    assert!(report.connected.is_empty());
    assert_eq!(report.skipped.len(), 2);
    assert!(w.svc.list_for(&w.admin()).await.unwrap().is_empty());
}

#[tokio::test]
async fn ensure_configured_without_declarations_does_nothing() {
    let w = World::new().await;
    assert_eq!(
        w.svc.ensure_configured(&w.system()).await.unwrap(),
        wrapt_integrations::EnsureReport::default()
    );
}

#[tokio::test]
async fn ensure_configured_reports_a_failing_provider_but_tries_the_others() {
    let w = World::with_config(config_from(config("tok-1"))).await;
    *w.connectors.github.state().reject_connect.lock().unwrap() = Some(
        wrapt_integrations_api::sdk::ConnectorError::Transient("503".to_owned()),
    );
    let err = w.svc.ensure_configured(&w.system()).await.unwrap_err();
    assert_eq!(
        err,
        wrapt_integrations_api::IntegrationsError::ProviderUnavailable
    );
    let conns = w.svc.list_for(&w.admin()).await.unwrap();
    assert_eq!(conns.len(), 1, "Acme was still connected");
    // the retry fixes it
    let report = w.svc.ensure_configured(&w.system()).await.unwrap();
    assert_eq!(report.connected, ["github"]);
}

/// OS7d-1: a provider-keyed `[integrations.<provider>]` entry is declared like `acme` is; with
/// no connector for it, it is skipped and named, and the other connections are still made.
#[tokio::test]
async fn a_provider_keyed_entry_is_declared_and_skipped_without_a_connector() {
    let mut cfg = config("tok-1");
    cfg["acme-errors"] = json!({"base_url": "https://errors.example/api", "product_id": "prod-9",
                                "token": "tok-9"});
    let w = World::with_config(config_from(cfg)).await;
    let report = w.svc.ensure_configured(&w.system()).await.unwrap();
    assert_eq!(report.connected, ["github", "acme"]);
    assert_eq!(report.skipped, ["acme-errors: no connector"]);
    let conns = w.svc.list_for(&w.admin()).await.unwrap();
    assert!(conns.iter().all(|c| c.provider != "acme-errors"));
}

fn granola_config(key: &str) -> serde_json::Value {
    json!({
        "local_master_key": MASTER_KEY,
        "granola": {"api_key": key, "folder_id": "fol_AAAAAAAAAAAAAA"}
    })
}

#[tokio::test]
async fn granola_config_declares_org_connection() {
    let w = World::with_config(config_from(granola_config("gk-1"))).await;
    let cx = w.system();
    let first = w.svc.ensure_configured(&cx).await.unwrap();
    assert_eq!(first.connected, ["granola"]);
    let conns = w.svc.list_for(&w.admin()).await.unwrap();
    assert_eq!(conns.len(), 1);
    let granola = &conns[0];
    assert_eq!(granola.provider, "granola");
    assert_eq!(granola.external_account_id, "workspace");
    assert_eq!(
        granola.scope_kind,
        wrapt_integrations_api::dto::ScopeKind::Org
    );
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT config FROM integrations.connection WHERE id = $1")
            .bind(granola.id.as_uuid())
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, json!({"folder_id": "fol_AAAAAAAAAAAAAA"}));
    assert_eq!(
        *w.connectors
            .granola
            .state()
            .last_connect_secrets
            .lock()
            .unwrap(),
        ["api_key"]
    );
    assert_eq!(versions(&w, "granola", "api_key").await, [(1, true)]);
    // the same key again: nothing new
    let again = w.restart(config_from(granola_config("gk-1")));
    assert_eq!(
        again.ensure_configured(&cx).await.unwrap(),
        wrapt_integrations::EnsureReport::default()
    );
    assert_eq!(versions(&w, "granola", "api_key").await, [(1, true)]);
    // a changed key: one new version
    let rotated = w.restart(config_from(granola_config("gk-2")));
    let report = rotated.ensure_configured(&cx).await.unwrap();
    assert_eq!(report.rotated, ["granola/api_key"]);
    assert_eq!(
        versions(&w, "granola", "api_key").await,
        [(1, false), (2, true)]
    );
}

fn zoom_config(secret: &str) -> serde_json::Value {
    json!({
        "local_master_key": MASTER_KEY,
        "zoom": {"account_id": "acct-1", "client_id": "cid-1", "client_secret": secret}
    })
}

#[tokio::test]
async fn declared_org_connection_from_configuration() {
    let w = World::with_config(config_from(zoom_config("zs-1"))).await;
    let cx = w.system();
    let first = w.svc.ensure_configured(&cx).await.unwrap();
    assert_eq!(first.connected, ["zoom"]);
    let conns = w.svc.list_for(&w.admin()).await.unwrap();
    assert_eq!(conns.len(), 1);
    let zoom = &conns[0];
    assert_eq!(zoom.provider, "zoom");
    assert_eq!(zoom.external_account_id, "acct-1");
    assert_eq!(zoom.scope_kind, wrapt_integrations_api::dto::ScopeKind::Org);
    assert!(zoom.configured_by_environment);
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT config FROM integrations.connection WHERE id = $1")
            .bind(zoom.id.as_uuid())
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, json!({"account_id": "acct-1"}));
    // The client secret is a server secret: no connection credential holds it.
    assert!(
        w.connectors
            .zoom
            .state()
            .last_connect_secrets
            .lock()
            .unwrap()
            .is_empty()
    );
    // The same configuration again changes nothing; so does a rotated client secret (it lives in
    // the server's configuration, not in the connection).
    for secret in ["zs-1", "zs-2"] {
        let again = w.restart(config_from(zoom_config(secret)));
        assert_eq!(
            again.ensure_configured(&cx).await.unwrap(),
            wrapt_integrations::EnsureReport::default()
        );
    }
    // Without the full set nothing is declared.
    let partial = w.restart(config_from(json!({
        "local_master_key": MASTER_KEY,
        "zoom": {"account_id": "acct-1", "client_id": "cid-1"}
    })));
    assert_eq!(
        partial.ensure_configured(&cx).await.unwrap(),
        wrapt_integrations::EnsureReport::default()
    );
}
