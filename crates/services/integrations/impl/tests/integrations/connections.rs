//! D7, D8: connections and the status machine.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use serde_json::json;
use std::collections::BTreeMap;
use support::{IVY, MAYA, TOM, World, ZOE};
use uuid::Uuid;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_integrations_api::dto::{
    ConnectRequest, ReconnectRequest, ScopeKind, SecretValue, Status,
};
use wrapt_integrations_api::sdk::ConnectorError;
use wrapt_integrations_api::{IntegrationsError, IntegrationsService as _};
use wrapt_testkit::ctx_for;
use wrapt_testkit::jobs::jobs_of_kind;

fn request(provider: &str, scope: ScopeKind, config: serde_json::Value) -> ConnectRequest {
    ConnectRequest {
        provider: provider.to_owned(),
        scope_kind: scope,
        config: config.as_object().cloned().unwrap_or_default(),
        secrets: BTreeMap::from([("token".to_owned(), SecretValue::new("tok-1"))]),
    }
}

#[tokio::test]
async fn connect_upserts_and_emits_connected_and_status_changed() {
    let w = World::new().await;
    let conn = w
        .svc
        .connect(
            &w.admin(),
            request("fake", ScopeKind::Org, json!({"account_id": "acct-1"})),
        )
        .await
        .unwrap();
    assert_eq!(conn.status, Status::Active);
    assert_eq!(conn.provider, "fake");
    assert_eq!(conn.provider_name, "Fake fake");
    assert_eq!(conn.external_account_id, "acct-1");
    assert!(
        conn.webhook_path
            .as_deref()
            .unwrap()
            .starts_with("/v1/fake/")
    );
    assert_eq!(conn.streams.len(), 1);
    assert_eq!(conn.streams[0].stream, "items");

    let connected = w.emitted("integrations.connection.connected").await;
    assert_eq!(connected.len(), 1);
    assert_eq!(
        connected[0].0,
        format!("integrations:connection:{}", conn.id.as_uuid())
    );
    assert_eq!(connected[0].1["provider"], "fake");
    assert_eq!(connected[0].2["visibility"], "org");
    let changed = w.emitted("integrations.connection.status_changed").await;
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].1["from"], serde_json::Value::Null);
    assert_eq!(changed[0].1["to"], "active");

    // A backfill per stream is enqueued, unique per connection and stream.
    let syncs = jobs_of_kind(&w.jobs, &w.db, "integrations.sync")
        .await
        .unwrap();
    assert_eq!(syncs.len(), 1);
    assert_eq!(
        syncs[0].unique_key.as_deref(),
        Some(format!("sync:{}:items", conn.id.as_uuid()).as_str())
    );
    assert_eq!(syncs[0].args["mode"], "backfill");

    // The same account again is an upsert: one row, a second `connected`, no second status change.
    let again = w
        .svc
        .connect(
            &w.admin(),
            request("fake", ScopeKind::Org, json!({"account_id": "acct-1"})),
        )
        .await
        .unwrap();
    assert_eq!(again.id, conn.id);
    assert_eq!(w.svc.list_for(&w.admin()).await.unwrap().len(), 1);
    assert_eq!(
        w.emitted("integrations.connection.connected").await.len(),
        2
    );
    assert_eq!(
        w.emitted("integrations.connection.status_changed")
            .await
            .len(),
        1
    );
    // The token has two versions now; only the second is active.
    let creds = w.credentials(conn.id).await;
    assert!(creds.contains(&("api_key".to_owned(), 1, false)));
    assert!(creds.contains(&("api_key".to_owned(), 2, true)));
}

#[tokio::test]
async fn connect_validates_input() {
    let w = World::new().await;
    let admin = w.admin();
    // unknown provider
    let err = w
        .svc
        .connect(&admin, request("nope", ScopeKind::Org, json!({})))
        .await
        .unwrap_err();
    assert_eq!(err, IntegrationsError::UnknownProvider);
    // config against the schema
    let err = w
        .svc
        .connect(
            &admin,
            request("fake", ScopeKind::Org, json!({"surprise": 1})),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, IntegrationsError::InvalidConfig(ref e) if !e.is_empty()),
        "{err:?}"
    );
    // a secret the descriptor does not know
    let mut req = request("fake", ScopeKind::Org, json!({}));
    req.secrets
        .insert("bogus".to_owned(), SecretValue::new("x"));
    assert!(matches!(
        w.svc.connect(&admin, req).await.unwrap_err(),
        IntegrationsError::InvalidConfig(_)
    ));
    // a missing required secret
    let mut req = request("fake", ScopeKind::Org, json!({}));
    req.secrets.clear();
    assert_eq!(
        w.svc.connect(&admin, req).await.unwrap_err(),
        IntegrationsError::MissingSecret("token".to_owned())
    );
    // a scope the connector does not offer
    assert_eq!(
        w.svc
            .connect(&w.member(), request("fake", ScopeKind::User, json!({})))
            .await
            .unwrap_err(),
        IntegrationsError::UnsupportedScope
    );
    // the provider refuses
    *w.connectors.fake.state().reject_connect.lock().unwrap() =
        Some(ConnectorError::InvalidGrant("bad token".to_owned()));
    assert_eq!(
        w.svc
            .connect(&admin, request("fake", ScopeKind::Org, json!({})))
            .await
            .unwrap_err(),
        IntegrationsError::ProviderRejected("bad token".to_owned())
    );
    // the provider is down
    *w.connectors.fake.state().reject_connect.lock().unwrap() =
        Some(ConnectorError::Transient("503".to_owned()));
    assert_eq!(
        w.svc
            .connect(&admin, request("fake", ScopeKind::Org, json!({})))
            .await
            .unwrap_err(),
        IntegrationsError::ProviderUnavailable
    );
    // nothing was stored by any of these
    assert!(w.svc.list_for(&admin).await.unwrap().is_empty());
}

#[tokio::test]
async fn connect_without_a_key_is_refused() {
    let w = World::with_config(serde_json::from_value(json!({})).unwrap()).await;
    assert_eq!(
        w.svc
            .connect(&w.admin(), request("fake", ScopeKind::Org, json!({})))
            .await
            .unwrap_err(),
        IntegrationsError::KeyMissing
    );
    let catalog = w.svc.catalog(&w.admin()).await.unwrap();
    assert!(catalog.iter().all(|c| !c.configured));
}

#[tokio::test]
async fn authorization_follows_the_roles() {
    let w = World::new().await;
    // members cannot make org connections; guests cannot do anything
    assert_eq!(
        w.svc
            .connect(&w.member(), request("fake", ScopeKind::Org, json!({})))
            .await
            .unwrap_err(),
        IntegrationsError::Forbidden
    );
    assert_eq!(
        w.svc.catalog(&w.guest()).await.unwrap_err(),
        IntegrationsError::Forbidden
    );
    assert_eq!(
        w.svc.list_for(&w.guest()).await.unwrap_err(),
        IntegrationsError::Forbidden
    );
    // an org connection is invisible to members
    let id = w.connect_fake("acct-1").await;
    assert!(w.svc.list_for(&w.member()).await.unwrap().is_empty());
    assert_eq!(
        w.svc.get(&w.member(), id).await.unwrap_err(),
        IntegrationsError::NotFound
    );
    assert_eq!(
        w.svc.disconnect(&w.member(), id).await.unwrap_err(),
        IntegrationsError::NotFound
    );
    // a user connection belongs to its owner: visible to them (no webhook path), mutable by them
    let mine = w
        .svc
        .connect(
            &w.member(),
            request("mine", ScopeKind::User, json!({"account_id": "tom"})),
        )
        .await
        .unwrap();
    assert_eq!(mine.owner.as_ref().unwrap().name, "Tom Becker");
    assert!(mine.webhook_path.is_none());
    assert_eq!(w.svc.list_for(&w.member()).await.unwrap().len(), 1);
    assert_eq!(
        w.svc.list_for(&w.admin()).await.unwrap().len(),
        2,
        "admins see all"
    );
    // another member does not see it
    let zoe_member = w.cx(ZOE, Role::Member);
    assert_eq!(
        w.svc.get(&zoe_member, mine.id).await.unwrap_err(),
        IntegrationsError::NotFound
    );
    // an admin sees it but cannot disconnect someone else's user connection
    assert_eq!(
        w.svc.disconnect(&w.admin(), mine.id).await.unwrap_err(),
        IntegrationsError::Forbidden
    );
    assert_eq!(
        w.svc.disconnect(&w.member(), mine.id).await.unwrap().status,
        Status::Revoked
    );
    let _ = (MAYA, TOM, IVY);
}

#[tokio::test]
async fn a_pending_admin_is_narrowed_to_their_own_user_connections() {
    let w = World::new().await;
    // The first-run gate (ADR-0109 §4) treats a pending admin as a member here.
    let pending = ctx_for(
        Principal::new(MAYA, Role::Admin, PrincipalKind::Session).with_onboarding_pending(true),
        w.clock.clone(),
    );
    let org = w.connect_fake("acct-1").await;
    let toms = w
        .svc
        .connect(
            &w.member(),
            request("mine", ScopeKind::User, json!({"account_id": "tom"})),
        )
        .await
        .unwrap();
    // The list holds only their own user connections: none yet, then the one they make.
    assert!(w.svc.list_for(&pending).await.unwrap().is_empty());
    assert_eq!(
        w.svc
            .connect(&pending, request("fake", ScopeKind::Org, json!({})))
            .await
            .unwrap_err(),
        IntegrationsError::Forbidden,
        "no org connection"
    );
    let own = w
        .svc
        .connect(
            &pending,
            request("mine", ScopeKind::User, json!({"account_id": "maya"})),
        )
        .await
        .unwrap();
    let listed = w.svc.list_for(&pending).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, own.id);
    // Foreign connections, org and user, can be neither disconnected nor reconnected.
    for foreign in [org, toms.id] {
        assert_eq!(
            w.svc.disconnect(&pending, foreign).await.unwrap_err(),
            IntegrationsError::Forbidden
        );
        assert_eq!(
            w.svc
                .reconnect(&pending, foreign, ReconnectRequest::default())
                .await
                .unwrap_err(),
            IntegrationsError::Forbidden
        );
    }
    // Their own can be.
    assert_eq!(
        w.svc.disconnect(&pending, own.id).await.unwrap().status,
        Status::Revoked
    );
    // A settled admin is unaffected.
    assert_eq!(w.svc.list_for(&w.admin()).await.unwrap().len(), 3);
}

#[tokio::test]
async fn reconnect_reactivates() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    w.svc
        .set_status(&w.system(), id, Status::NeedsReauth, Some("token expired"))
        .await
        .unwrap();
    assert_eq!(w.status_of(id).await, "needs_reauth");
    assert_eq!(
        w.cursor_statuses(id).await,
        [("items".to_owned(), "paused".to_owned())]
    );

    let req = ReconnectRequest {
        config: None,
        secrets: BTreeMap::from([("token".to_owned(), SecretValue::new("tok-2"))]),
    };
    let conn = w.svc.reconnect(&w.admin(), id, req).await.unwrap();
    assert_eq!(conn.status, Status::Active);
    assert_eq!(
        w.cursor_statuses(id).await,
        [("items".to_owned(), "idle".to_owned())]
    );
    let creds = w.credentials(id).await;
    assert!(creds.contains(&("api_key".to_owned(), 2, true)));
    assert!(creds.contains(&("api_key".to_owned(), 1, false)));
    let changed = w.emitted("integrations.connection.status_changed").await;
    let last = changed.last().unwrap();
    assert_eq!(
        (last.1["from"].as_str(), last.1["to"].as_str()),
        (Some("needs_reauth"), Some("active"))
    );
    // a backfill is enqueued again (deduplicated by its unique key while pending)
    assert_eq!(
        jobs_of_kind(&w.jobs, &w.db, "integrations.sync")
            .await
            .unwrap()
            .len(),
        1
    );
    // reconnecting without secrets revalidates with the stored token
    let again = w
        .svc
        .reconnect(&w.admin(), id, ReconnectRequest::default())
        .await
        .unwrap();
    assert_eq!(again.status, Status::Active);
    assert_eq!(
        w.credentials(id).await.len(),
        2,
        "no new version was written"
    );
}

#[tokio::test]
async fn reconnect_to_another_account_is_refused() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    let req = ReconnectRequest {
        config: Some(
            json!({"account_id": "acct-2"})
                .as_object()
                .cloned()
                .unwrap(),
        ),
        secrets: BTreeMap::new(),
    };
    assert!(matches!(
        w.svc.reconnect(&w.admin(), id, req).await.unwrap_err(),
        IntegrationsError::ProviderRejected(_)
    ));
}

#[tokio::test]
async fn disconnect_revokes_deactivates_pauses() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    let conn = w.svc.disconnect(&w.admin(), id).await.unwrap();
    assert_eq!(conn.status, Status::Revoked);
    assert_eq!(conn.status_detail.as_deref(), Some("disconnected"));
    assert!(w.credentials(id).await.iter().all(|(_, _, active)| !active));
    assert_eq!(
        w.cursor_statuses(id).await,
        [("items".to_owned(), "paused".to_owned())]
    );
    assert_eq!(w.emitted("integrations.connection.revoked").await.len(), 1);
    let changed = w.emitted("integrations.connection.status_changed").await;
    assert_eq!(changed.last().unwrap().1["to"], "revoked");
    // idempotent: nothing more is emitted
    let events_before = w.outbox().await.len();
    w.svc.disconnect(&w.admin(), id).await.unwrap();
    assert_eq!(w.outbox().await.len(), events_before);
    // a missing connection
    assert_eq!(
        w.svc
            .disconnect(
                &w.admin(),
                wrapt_integrations_api::ConnectionId::from_uuid(Uuid::now_v7())
            )
            .await
            .unwrap_err(),
        IntegrationsError::NotFound
    );
}

#[tokio::test]
async fn needs_reauth_emits_reauth_required_with_admin_recipients() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    w.svc
        .set_status(&w.system(), id, Status::NeedsReauth, Some("grant revoked"))
        .await
        .unwrap();
    let reauth = w.emitted("integrations.connection.reauth_required").await;
    assert_eq!(reauth.len(), 1);
    let mut recipients: Vec<String> = reauth[0].1["recipients"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    recipients.sort();
    let mut want = vec![MAYA.as_uuid().to_string(), ZOE.as_uuid().to_string()];
    want.sort();
    assert_eq!(
        recipients, want,
        "active admins only: not the member, not the suspended admin"
    );
    assert_eq!(reauth[0].1["display_name"], "Fake fake");
    // the status change carries the detail
    let changed = w.emitted("integrations.connection.status_changed").await;
    assert_eq!(changed.last().unwrap().1["detail"], "grant revoked");
    // the same status again emits nothing
    let before = w.outbox().await.len();
    w.svc
        .set_status(&w.system(), id, Status::NeedsReauth, Some("grant revoked"))
        .await
        .unwrap();
    assert_eq!(w.outbox().await.len(), before);
}

#[tokio::test]
async fn user_connection_recipients_is_owner() {
    let w = World::new().await;
    let conn = w
        .svc
        .connect(
            &w.member(),
            request("mine", ScopeKind::User, json!({"account_id": "tom"})),
        )
        .await
        .unwrap();
    w.svc
        .set_status(&w.system(), conn.id, Status::NeedsReauth, None)
        .await
        .unwrap();
    let reauth = w.emitted("integrations.connection.reauth_required").await;
    assert_eq!(
        reauth[0].1["recipients"],
        json!([TOM.as_uuid().to_string()])
    );
    // events about a user connection are restricted to the owner
    assert_eq!(reauth[0].2["visibility"], "restricted");
    assert_eq!(
        reauth[0].2["principals"],
        json!([TOM.as_uuid().to_string()])
    );
}

#[tokio::test]
async fn status_transitions_pause_and_resume_cursors() {
    let w = World::new().await;
    let id = w.connect_github("7001").await;
    let idle = |s: &str| {
        vec![
            ("github_branch".to_owned(), s.to_owned()),
            ("github_pull_request".to_owned(), s.to_owned()),
        ]
    };
    assert_eq!(w.cursor_statuses(id).await, idle("idle"));
    // a running cursor is paused too
    sqlx::query("UPDATE integrations.sync_cursor SET status = 'running' WHERE connection_id = $1 AND stream = 'github_branch'")
        .bind(id.as_uuid())
        .execute(w.test.admin())
        .await
        .unwrap();
    for to in [Status::Paused, Status::Error, Status::NeedsReauth] {
        w.svc
            .set_status(&w.system(), id, to, Some("why"))
            .await
            .unwrap();
        assert_eq!(w.cursor_statuses(id).await, idle("paused"), "{to}");
        w.svc
            .set_status(&w.system(), id, Status::Active, None)
            .await
            .unwrap();
        assert_eq!(
            w.cursor_statuses(id).await,
            idle("idle"),
            "resumed from {to}"
        );
    }
}

#[tokio::test]
async fn set_status_in_emits_inside_the_transaction() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    let mut tx = w.tx().await;
    let change = w
        .svc
        .set_status_in(&mut tx, id, Status::Revoked, Some("gone"), &[])
        .await
        .unwrap();
    assert!(change.changed);
    wrapt_testkit::assert_emitted!(tx, "integrations.connection.status_changed");
    wrapt_testkit::assert_emitted!(tx, "integrations.connection.revoked");
    tx.rollback().await.unwrap();
    assert_eq!(
        w.status_of(id).await,
        "active",
        "rolled back with its events"
    );
    assert!(
        w.emitted("integrations.connection.revoked")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn catalog_lists_providers_with_the_configured_flag() {
    let w = World::new().await;
    let catalog = w.svc.catalog(&w.member()).await.unwrap();
    let ids: Vec<&str> = catalog.iter().map(|c| c.descriptor.id.as_str()).collect();
    assert_eq!(ids, ["fake", "github", "acme", "granola", "zoom", "mine"]);
    let flag = |id: &str| {
        catalog
            .iter()
            .find(|c| c.descriptor.id == id)
            .unwrap()
            .configured
    };
    assert!(flag("fake"));
    assert!(!flag("github"), "GitHub needs the App's settings");
    assert!(
        flag("granola"),
        "Granola needs no server secret: the key is the connection's"
    );
    assert!(!flag("zoom"), "Zoom needs the app's three credentials");
    let with_github = World::with_config(support::config_from(json!({
        "local_master_key": support::MASTER_KEY,
        "github": {"app_id": "1", "private_key_path": "/k.pem"}
    })))
    .await;
    let catalog = with_github
        .svc
        .catalog(&with_github.member())
        .await
        .unwrap();
    assert!(
        catalog
            .iter()
            .find(|c| c.descriptor.id == "github")
            .unwrap()
            .configured
    );
}

#[tokio::test]
async fn granola_is_configured_with_or_without_a_server_key() {
    let w = World::with_config(support::config_from(json!({
        "local_master_key": support::MASTER_KEY,
        "granola": {"api_key": "grn_example_key", "folder_id": "fol_hrnsroot000001"}
    })))
    .await;
    assert!(w.svc.provider_configured("granola"));
    let bare = World::with_config(support::config_from(json!({
        "local_master_key": support::MASTER_KEY
    })))
    .await;
    assert!(bare.svc.provider_configured("granola"));
    assert!(!w.svc.provider_configured("github"));
}

#[tokio::test]
async fn host_finds_connections_and_updates_metadata() {
    use wrapt_integrations_api::sdk::ConnSelector;
    let w = World::new().await;
    let host = w.svc.host();
    let cx = w.system();
    assert!(
        host.conn_ctx(&cx, "fake", ConnSelector::FirstActive)
            .await
            .unwrap()
            .is_none()
    );
    let id = w.connect_fake("acct-1").await;
    let by_first = host
        .conn_ctx(&cx, "fake", ConnSelector::FirstActive)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_first.connection.id, id);
    let by_account = host
        .conn_ctx(
            &cx,
            "fake",
            ConnSelector::ExternalAccount("acct-1".to_owned()),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_account.connection.external_account_id, "acct-1");
    assert!(
        host.conn_ctx(&cx, "fake", ConnSelector::ExternalAccount("zzz".to_owned()))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(host.active_connections(&cx, "fake").await.unwrap().len(), 1);
    host.update_metadata(&cx, id, json!({"repositories": ["acme/web"]}))
        .await
        .unwrap();
    let by_id = host
        .conn_ctx(&cx, "fake", ConnSelector::Id(id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_id.connection.metadata["repositories"][0], "acme/web");
    // revoked connections are not served
    w.svc.disconnect(&w.admin(), id).await.unwrap();
    assert!(
        host.conn_ctx(&cx, "fake", ConnSelector::Id(id))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        host.active_connections(&cx, "fake")
            .await
            .unwrap()
            .is_empty()
    );
    // a dropped service answers Unavailable
    let weak_host = w.svc.host();
    drop(w);
    assert!(
        weak_host
            .conn_ctx(&cx, "fake", ConnSelector::FirstActive)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn zoom_is_configured_only_with_all_three_app_credentials() {
    let full = World::with_config(support::config_from(json!({
        "local_master_key": support::MASTER_KEY,
        "zoom": {"account_id": "acct-1", "client_id": "cid-1", "client_secret": "sec-1"}
    })))
    .await;
    assert!(full.svc.provider_configured("zoom"));
    let partial = World::with_config(support::config_from(json!({
        "local_master_key": support::MASTER_KEY,
        "zoom": {"account_id": "acct-1"}
    })))
    .await;
    assert!(!partial.svc.provider_configured("zoom"));
}

#[tokio::test]
async fn github_user_is_configured_only_with_the_app_and_both_client_values() {
    let gh = |extra: serde_json::Value| {
        let mut g = json!({"app_id": "1", "private_key_path": "k"});
        g.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        support::config_from(json!({"local_master_key": support::MASTER_KEY, "github": g}))
    };
    let full = World::with_config(gh(json!({"client_id": "cid", "client_secret": "sec"}))).await;
    assert!(full.svc.provider_configured("github_user"));
    assert!(full.svc.provider_configured("github"));
    for extra in [
        json!({}),
        json!({"client_id": "cid"}),
        json!({"client_secret": "sec"}),
    ] {
        let w = World::with_config(gh(extra)).await;
        assert!(!w.svc.provider_configured("github_user"));
    }
    let no_app = World::with_config(support::config_from(json!({
        "local_master_key": support::MASTER_KEY
    })))
    .await;
    assert!(!no_app.svc.provider_configured("github_user"));
    let no_key = World::with_config(support::config_from(json!({
        "github": {"app_id": "1", "private_key_path": "k", "client_id": "c", "client_secret": "s"}
    })))
    .await;
    assert!(!no_key.svc.provider_configured("github_user"));
}
