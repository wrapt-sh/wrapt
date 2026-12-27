#![allow(clippy::unwrap_used)]
use crate::common;

use common::browser::{claims, key, sign};
use common::*;
use jsonwebtoken::EncodingKey;
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;
use wrapt_console_api::{TicketKind, dto::*};
use wrapt_gateway::{
    core::{CoreClient, CoreError, PreviewTouch},
    tickets::TicketVerifier,
};

#[tokio::test]
async fn core_posts_bearer_and_fresh_uuidv7_keys_for_every_route() {
    let core = FakeCore::start().await;
    let dir = tempfile::tempdir().unwrap();
    let client = CoreClient::new(&settings(&core, dir.path())).unwrap();
    client
        .access(&AccessCheckRequest { checks: vec![] })
        .await
        .unwrap();
    client
        .register_tunnel(&TunnelRegisterRequest {
            sandbox_id: "th-1".into(),
            thread_key: "TH-1".into(),
            machine_id: "machine-1".into(),
        })
        .await
        .unwrap();
    let id = Uuid::now_v7();
    client
        .register_recording(&RecordingRegister {
            recording_id: id,
            thread_key: "TH-1".into(),
            sandbox_id: "th-1".into(),
            machine_id: "machine-1".into(),
            window: "shell".into(),
            pane: "%1".into(),
            seq: 0,
            started_at: wrapt_gateway::now(),
            ended_at: wrapt_gateway::now(),
            bytes: 5,
            sha256: "00".repeat(32),
        })
        .await
        .unwrap();
    client
        .complete_recording(
            id,
            0,
            &RecordingComplete {
                staging_key: STAGING_OBJECT.into(),
            },
        )
        .await
        .unwrap();
    client.session(&serde_json::from_value(json!({"event":"opened", "kind":"console", "thread_key":"TH-1", "user_id":"00000000-0000-0000-0000-000000000001", "started_at":"2026-10-25T00:00:00Z"})).unwrap()).await.unwrap();
    client
        .report_ports(&PortsReport {
            thread_key: "TH-1".into(),
            sandbox_id: "th-1".into(),
            machine_id: "machine-1".into(),
            ports: vec![],
        })
        .await
        .unwrap();
    client
        .touch_previews(&[PreviewTouch {
            thread_key: "TH-1".into(),
            machine_id: "machine-1".into(),
            port: 3000,
        }])
        .await
        .unwrap();
    client.consume_ticket(Uuid::now_v7()).await.unwrap();
    client.ssh_ca().await.unwrap();
    client.jwks().await.unwrap();
    let seen = core.requests("");
    let mut keys = HashSet::new();
    for request in &seen {
        assert_eq!(request.headers["authorization"], format!("Bearer {TOKEN}"));
        if request.method == "POST" {
            let key =
                Uuid::parse_str(request.headers["idempotency-key"].to_str().unwrap()).unwrap();
            assert_eq!(key.get_version_num(), 7);
            assert!(keys.insert(key));
        }
    }
    assert_eq!(keys.len(), 8);
    assert!(!format!("{client:?}").contains(TOKEN));
}

#[tokio::test]
async fn core_status_codes_are_typed_and_only_200_succeeds() {
    let core = FakeCore::start().await;
    let dir = tempfile::tempdir().unwrap();
    let client = CoreClient::new(&settings(&core, dir.path())).unwrap();
    for (status, expected) in [
        (403, CoreError::Forbidden),
        (404, CoreError::NotFound),
        (409, CoreError::Conflict),
        (410, CoreError::Expired),
        (503, CoreError::Unavailable),
        (418, CoreError::Other(418)),
        (201, CoreError::Other(201)),
    ] {
        core.status("/api/internal/console/access", status);
        assert_eq!(
            client
                .access(&AccessCheckRequest { checks: vec![] })
                .await
                .unwrap_err(),
            expected
        );
    }
    core.down();
    assert_eq!(client.ssh_ca().await.unwrap_err(), CoreError::Unavailable);
}

#[tokio::test]
async fn tickets_verify_signature_audience_kind_expiry_and_single_consumption() {
    let core = FakeCore::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (key, jwk) = key("current");
    *core.state.jwks.lock().unwrap() = json!({"keys":[jwk]});
    let verifier = TicketVerifier::new(CoreClient::new(&settings(&core, dir.path())).unwrap());
    let good = claims();
    let ticket = sign(&key, "current", &good);
    let verified = verifier.verify(&ticket, TicketKind::Console).await.unwrap();
    assert_eq!(verified.claims.thr, "TH-1");
    assert_eq!(
        verified.sub.to_string(),
        "00000000-0000-0000-0000-000000000001"
    );
    assert!(verifier.verify(&ticket, TicketKind::Console).await.is_err());
    for (field, value) in [
        ("aud", json!("another-gateway")),
        ("knd", json!("ssh")),
        ("exp", json!(wrapt_gateway::now().as_second() - 6)),
    ] {
        let mut bad = claims();
        bad[field] = value;
        assert!(
            verifier
                .verify(&sign(&key, "current", &bad), TicketKind::Console)
                .await
                .is_err()
        );
    }
    let (other, _) = key_for_other();
    assert!(
        verifier
            .verify(&sign(&other, "current", &claims()), TicketKind::Console)
            .await
            .is_err()
    );
    assert_eq!(
        core.requests(":consume").len(),
        2,
        "invalid tickets never reach consume"
    );
}
fn key_for_other() -> (EncodingKey, Value) {
    key("other")
}

#[tokio::test]
async fn core_request_timeout_is_ten_seconds() {
    let core = FakeCore::start().await;
    core.state
        .hangs
        .lock()
        .unwrap()
        .insert("/api/internal/console/access".into());
    let dir = tempfile::tempdir().unwrap();
    let client = CoreClient::new(&settings(&core, dir.path())).unwrap();
    let request =
        tokio::spawn(async move { client.access(&AccessCheckRequest { checks: vec![] }).await });
    poll(|| !core.requests("/access").is_empty()).await;
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    tokio::time::resume();
    assert_eq!(request.await.unwrap().unwrap_err(), CoreError::Unavailable);
}

#[tokio::test(start_paused = true)]
async fn unknown_kid_refetch_is_shared_and_limited_to_once_per_30_seconds() {
    // Keep the real HTTP setup outside the paused part: only the cache interval is advanced.
    tokio::time::resume();
    let core = FakeCore::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (key, jwk) = key("current");
    *core.state.jwks.lock().unwrap() = json!({"keys":[jwk]});
    let verifier = TicketVerifier::new(CoreClient::new(&settings(&core, dir.path())).unwrap());
    verifier
        .verify(&sign(&key, "current", &claims()), TicketKind::Console)
        .await
        .unwrap();
    for _ in 0..5 {
        assert!(
            verifier
                .verify(&sign(&key, "missing", &claims()), TicketKind::Console)
                .await
                .is_err()
        );
    }
    assert_eq!(core.requests("/jwks").len(), 2);
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    tokio::time::resume();
    assert!(
        verifier
            .verify(&sign(&key, "missing", &claims()), TicketKind::Console)
            .await
            .is_err()
    );
    assert_eq!(core.requests("/jwks").len(), 3);
}
