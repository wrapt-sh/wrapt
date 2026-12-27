//! Connecting and rediscovering a Granola workspace key (ADR-0047 section 2), and the descriptor.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::Rig;
use wrapt_integrations_api::dto::{AuthMode, ScopeKind, Status};
use wrapt_integrations_api::sdk::{Connector as _, ConnectorError};
use wrapt_integrations_granola::GranolaConnector;
use wrapt_integrations_granola::client::{GATE_KEY, PER_MINUTE};
use wrapt_integrations_granola::config::GranolaConfig;
use wrapt_integrations_granola::fake::ids;

fn is_bad_config(e: &ConnectorError) -> bool {
    matches!(e, ConnectorError::Permanent { code, .. } if code == "bad_config")
}

#[tokio::test]
async fn connect_discovers_the_workspace_and_the_folder() {
    let rig = Rig::new().await;
    let found = rig
        .connect(json!({"folder_id": ids::WRAPT_FOLDER}), &rig.key())
        .await
        .unwrap();
    assert_eq!(found.external_account_id, "workspace");
    assert_eq!(found.display_name, "Granola \u{b7} Wrapt");
    assert_eq!(
        found.metadata["folder"],
        json!({"id": ids::WRAPT_FOLDER, "name": "Wrapt"})
    );
    assert!(found.credentials.is_empty());
    // The key was sent through the gate under the workspace bucket.
    let admitted = rig.gate.admitted.lock().unwrap().clone();
    assert!(!admitted.is_empty());
    assert!(
        admitted
            .iter()
            .all(|(k, n)| k == GATE_KEY && *n == PER_MINUTE)
    );
}

#[tokio::test]
async fn connect_finds_a_subfolder_on_a_later_folder_page() {
    let rig = Rig::new().await;
    // The fixture has four folders; a subfolder is still one of them.
    let found = rig
        .connect(json!({"folder_id": ids::SUBFOLDER}), &rig.key())
        .await
        .unwrap();
    assert_eq!(found.display_name, "Granola \u{b7} Wrapt customers");
}

#[tokio::test]
async fn connect_without_a_folder_is_a_config_error() {
    let rig = Rig::new().await;
    let e = rig.connect(json!({}), &rig.key()).await.unwrap_err();
    assert!(is_bad_config(&e), "{e:?}");
    assert!(
        rig.fake.requests().is_empty(),
        "no call for a config that is wrong"
    );
}

#[tokio::test]
async fn connect_with_a_malformed_folder_is_a_config_error() {
    let rig = Rig::new().await;
    for bad in [
        "",
        "fol_short",
        "spa_hrnsroot000001",
        "fol_hrnsroot0000012",
        "fol_hrnsroot00000-",
        "hrnsroot000001",
    ] {
        let e = rig
            .connect(json!({"folder_id": bad}), &rig.key())
            .await
            .unwrap_err();
        assert!(is_bad_config(&e), "{bad}: {e:?}");
    }
    let e = rig
        .connect(json!({"folder_id": 7}), &rig.key())
        .await
        .unwrap_err();
    assert!(is_bad_config(&e), "{e:?}");
}

#[tokio::test]
async fn connect_validates_the_day_ranges() {
    let rig = Rig::new().await;
    for config in [
        json!({"folder_id": ids::WRAPT_FOLDER, "backfill_days": 0}),
        json!({"folder_id": ids::WRAPT_FOLDER, "backfill_days": 3651}),
        json!({"folder_id": ids::WRAPT_FOLDER, "reconcile_lookback_days": 0}),
        json!({"folder_id": ids::WRAPT_FOLDER, "reconcile_lookback_days": 91}),
        json!({"folder_id": ids::WRAPT_FOLDER, "backfill_days": "ninety"}),
    ] {
        let e = rig.connect(config.clone(), &rig.key()).await.unwrap_err();
        assert!(is_bad_config(&e), "{config}: {e:?}");
    }
    rig.connect(
        json!({"folder_id": ids::WRAPT_FOLDER, "backfill_days": 3650, "reconcile_lookback_days": 90}),
        &rig.key(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn config_defaults_and_case_insensitive_folder_prefix() {
    let config = GranolaConfig::parse(&json!({"folder_id": "Fol_hrnsroot000001"})).unwrap();
    assert_eq!(config.folder_id, "Fol_hrnsroot000001");
    assert_eq!(config.backfill_days, 90);
    assert_eq!(config.reconcile_lookback_days, 30);
}

#[tokio::test]
async fn connect_with_an_unknown_folder_is_folder_not_found() {
    let rig = Rig::new().await;
    let e = rig
        .connect(json!({"folder_id": "fol_doesnotexist01"}), &rig.key())
        .await
        .unwrap_err();
    assert!(
        matches!(&e, ConnectorError::Permanent { code, .. } if code == "folder_not_found"),
        "{e:?}"
    );
}

#[tokio::test]
async fn connect_with_a_bad_key_is_invalid_grant() {
    let rig = Rig::new().await;
    let e = rig
        .connect(
            json!({"folder_id": ids::WRAPT_FOLDER}),
            "grn_not_the_key_example",
        )
        .await
        .unwrap_err();
    assert!(matches!(e, ConnectorError::InvalidGrant(_)), "{e:?}");
}

#[tokio::test]
async fn rediscover_with_a_revoked_key_is_invalid_grant() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    rig.fake.revoke_key();
    let e = rig.connector.connect().rediscover(&conn).await.unwrap_err();
    assert!(matches!(e, ConnectorError::InvalidGrant(_)), "{e:?}");
}

#[tokio::test]
async fn rediscover_keeps_an_active_connection_and_refreshes_the_metadata() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    let out = rig.connector.connect().rediscover(&conn).await.unwrap();
    assert_eq!(out.status, Status::Active);
    assert_eq!(out.detail, None);
    assert_eq!(
        out.metadata["folder"],
        json!({"id": ids::WRAPT_FOLDER, "name": "Wrapt"})
    );
}

#[tokio::test]
async fn rediscover_after_the_folder_disappears_reports_an_error_status() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    rig.fake.remove_folder(ids::WRAPT_FOLDER);
    let out = rig.connector.connect().rediscover(&conn).await.unwrap();
    assert_eq!(out.status, Status::Error);
    assert_eq!(out.detail.as_deref(), Some("folder_not_found"));
}

#[tokio::test]
async fn rediscover_surfaces_an_outage_as_an_error() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    rig.fake.fail_next(1, 503);
    let e = rig.connector.connect().rediscover(&conn).await.unwrap_err();
    assert!(matches!(e, ConnectorError::Transient(_)), "{e:?}");
}

#[tokio::test]
async fn the_descriptor_declares_an_org_api_key_connector_with_two_streams() {
    let rig = Rig::new().await;
    let d = rig.connector.descriptor();
    assert_eq!(d.id, "granola");
    assert_eq!(d.name, "Granola");
    assert_eq!(d.mark.as_deref(), Some("Gr"));
    assert_eq!(d.logo, None);
    assert_eq!(d.auth_mode, AuthMode::ApiKey);
    assert_eq!(d.scope_kinds, vec![ScopeKind::Org]);
    assert_eq!(d.secret_names, vec!["api_key".to_owned()]);
    assert_eq!(d.required_secrets, vec!["api_key".to_owned()]);
    assert_eq!(
        d.streams,
        vec!["granola_note".to_owned(), "granola_note_changes".to_owned()]
    );
    assert!(rig.connector.webhooks().is_none());
    assert!(rig.connector.sync().is_some());
    let schema = &d.config_schema;
    assert_eq!(schema["required"], json!(["folder_id"]));
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(
        schema["properties"]["folder_id"]["pattern"],
        json!("^[Ff][Oo][Ll]_[A-Za-z0-9]{14}$")
    );
    assert_eq!(schema["properties"]["backfill_days"]["minimum"], json!(1));
    assert_eq!(
        schema["properties"]["backfill_days"]["maximum"],
        json!(3650)
    );
    assert_eq!(schema["properties"]["backfill_days"]["default"], json!(90));
    assert_eq!(
        schema["properties"]["reconcile_lookback_days"]["maximum"],
        json!(90)
    );
    assert_eq!(
        schema["properties"]["reconcile_lookback_days"]["default"],
        json!(30)
    );
}

#[test]
fn the_base_url_must_be_https_or_loopback_http() {
    let url = |s: &str| url::Url::parse(s).unwrap();
    assert!(GranolaConnector::new(url("https://public-api.granola.ai")).is_some());
    assert!(GranolaConnector::new(url("http://127.0.0.1:9")).is_some());
    assert!(GranolaConnector::new(url("http://localhost:9")).is_some());
    assert!(GranolaConnector::new(url("http://public-api.granola.ai")).is_none());
    assert!(GranolaConnector::new(url("ftp://127.0.0.1")).is_none());
}
