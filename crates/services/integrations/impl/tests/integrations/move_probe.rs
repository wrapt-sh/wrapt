//! The move's key probes (OV4f plan D5): one sealed row of each store is opened with the key the
//! instance runs with. Needs `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;

use secrecy::SecretString;
use serde_json::json;
use support::{World, config_from};
use wrapt_core::KeyProbe;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::sdk::NewTrackedToken;

/// Base64 of 32 bytes that are not the test master key.
const OTHER_KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";

fn failed(probe: &KeyProbe, store: &str) {
    match probe {
        KeyProbe::Failed(reason) => assert!(reason.contains(store), "{reason}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_credential_probe_opens_a_row_the_module_wrote_and_fails_on_another_key() {
    let w = World::new().await;
    let svc = &w.svc;
    assert_eq!(
        svc.probe_credentials(&w.system()).await.unwrap(),
        KeyProbe::Empty
    );
    w.connect_fake("acct-1").await;
    assert_eq!(
        svc.probe_credentials(&w.system()).await.unwrap(),
        KeyProbe::Ok
    );

    let other = w.restart(config_from(json!({ "local_master_key": OTHER_KEY })));
    failed(
        &other.probe_credentials(&w.system()).await.unwrap(),
        "integrations.credential",
    );
    // No master key configured at all, with a row in the store: it blocks, with its own wording.
    let none = w.restart(config_from(json!({})));
    match none.probe_credentials(&w.system()).await.unwrap() {
        KeyProbe::Failed(reason) => assert!(reason.contains("no key is configured"), "{reason}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_issued_token_probe_opens_a_revocable_token() {
    let w = World::new().await;
    assert_eq!(
        w.svc.probe_issued_tokens(&w.system()).await.unwrap(),
        KeyProbe::Empty
    );
    let conn = w.connect_fake("acct-2").await;
    let now = w.now();
    w.svc
        .host()
        .record_tracked_token(
            &w.system(),
            "fake",
            NewTrackedToken {
                connection: conn,
                holder: "thread".to_owned(),
                account: "4242".to_owned(),
                resources: vec!["acme-example/api".to_owned()],
                permissions: BTreeMap::new(),
                restricted: true,
                expires_at: Timestamp::from_jiff(
                    now.as_jiff()
                        .checked_add(jiff::SignedDuration::from_secs(3600))
                        .unwrap(),
                ),
                token: SecretString::from("ghs_example".to_owned()),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        w.svc.probe_issued_tokens(&w.system()).await.unwrap(),
        KeyProbe::Ok
    );
    let other = w.restart(config_from(json!({ "local_master_key": OTHER_KEY })));
    failed(
        &other.probe_issued_tokens(&w.system()).await.unwrap(),
        "integrations.issued_token",
    );
}
