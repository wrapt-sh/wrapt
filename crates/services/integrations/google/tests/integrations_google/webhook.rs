//! Push deliveries: verification of the channel token and the mapping of resource states
//! (plan D11).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue};
use secrecy::SecretString;
use serde_json::json;
use support::World;
use uuid::Uuid;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::sdk::{
    Delivery, Handled, LifecycleChange, RawRequest, StoredDelivery, Verified, VerifyError,
};

fn secret(s: &str) -> SecretString {
    SecretString::from(s)
}

fn request(headers: &[(&str, &str)]) -> RawRequest {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        map.insert(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
    }
    RawRequest {
        headers: map,
        body: Bytes::new(),
    }
}

fn push(token: Option<&str>, state: &str, message: &str) -> RawRequest {
    let mut headers = vec![
        ("X-Goog-Channel-ID", "chan-1"),
        ("X-Goog-Resource-State", state),
        ("X-Goog-Message-Number", message),
        ("X-Goog-Resource-ID", "res-9"),
    ];
    if let Some(token) = token {
        headers.push(("X-Goog-Channel-Token", token));
    }
    request(&headers)
}

fn verify(req: &RawRequest, secrets: &[SecretString]) -> Result<Verified, VerifyError> {
    let connector = wrapt_integrations_google::unconfigured();
    let _ = connector; // the stand-in has no webhooks; the configured connector does
    let settings = wrapt_integrations_google::GoogleSettings::new("c.example", secret("s"));
    let google = wrapt_integrations_google::GoogleConnector::new(settings).unwrap();
    let dynamic = google.connector();
    dynamic.webhooks().unwrap().verify(req, secrets)
}

fn delivery(verified: Verified) -> Delivery {
    match verified {
        Verified::Delivery(d) => d,
        other @ Verified::Handshake(_) => panic!("expected a delivery, got {other:?}"),
    }
}

#[test]
fn a_valid_token_yields_a_delivery() {
    let d = delivery(verify(&push(Some("tok-1"), "exists", "42"), &[secret("tok-1")]).unwrap());
    assert_eq!(d.dedupe_key, "chan-1:42");
    assert_eq!(d.event_type, "calendar.exists");
    assert_eq!(d.resource_id, "res-9");
    assert_eq!(d.account_id, None);
    assert_eq!(d.payload, json!({}));
    assert_eq!(
        d.headers.get("x-goog-channel-id").map(String::as_str),
        Some("chan-1")
    );
    assert_eq!(
        d.headers.get("x-goog-resource-state").map(String::as_str),
        Some("exists")
    );
    assert_eq!(
        d.headers.get("x-goog-message-number").map(String::as_str),
        Some("42")
    );
    assert_eq!(
        d.headers.get("x-goog-resource-id").map(String::as_str),
        Some("res-9")
    );
    assert!(
        !d.headers.keys().any(|k| k.contains("token")) && !d.headers.values().any(|v| v == "tok-1"),
        "the token never reaches the stored headers"
    );
}

#[test]
fn the_resource_id_falls_back_to_the_channel_id() {
    let req = request(&[
        ("X-Goog-Channel-ID", "chan-1"),
        ("X-Goog-Resource-State", "sync"),
        ("X-Goog-Message-Number", "1"),
        ("X-Goog-Channel-Token", "tok-1"),
    ]);
    let d = delivery(verify(&req, &[secret("tok-1")]).unwrap());
    assert_eq!(d.resource_id, "chan-1");
    assert_eq!(d.event_type, "calendar.sync");
}

#[test]
fn a_wrong_or_missing_token_is_a_bad_signature() {
    assert_eq!(
        verify(&push(Some("nope"), "exists", "1"), &[secret("tok-1")]).unwrap_err(),
        VerifyError::BadSignature
    );
    assert_eq!(
        verify(&push(None, "exists", "1"), &[secret("tok-1")]).unwrap_err(),
        VerifyError::BadSignature
    );
    assert_eq!(
        verify(&push(Some("tok-1"), "exists", "1"), &[]).unwrap_err(),
        VerifyError::BadSignature
    );
    assert_eq!(
        verify(
            &push(Some("tok-1-longer"), "exists", "1"),
            &[secret("tok-1")]
        )
        .unwrap_err(),
        VerifyError::BadSignature
    );
}

#[test]
fn missing_headers_are_malformed() {
    for missing in [
        "X-Goog-Channel-ID",
        "X-Goog-Resource-State",
        "X-Goog-Message-Number",
    ] {
        let mut headers = vec![
            ("X-Goog-Channel-ID", "chan-1"),
            ("X-Goog-Resource-State", "exists"),
            ("X-Goog-Message-Number", "1"),
            ("X-Goog-Channel-Token", "tok-1"),
        ];
        headers.retain(|(name, _)| *name != missing);
        let error = verify(&request(&headers), &[secret("tok-1")]).unwrap_err();
        assert!(
            matches!(error, VerifyError::Malformed(_)),
            "{missing}: {error:?}"
        );
    }
}

#[test]
fn either_of_two_active_secrets_matches() {
    let secrets = [secret("old-secret"), secret("new-secret")];
    assert!(verify(&push(Some("old-secret"), "exists", "1"), &secrets).is_ok());
    assert!(verify(&push(Some("new-secret"), "exists", "2"), &secrets).is_ok());
    assert_eq!(
        verify(&push(Some("third"), "exists", "3"), &secrets).unwrap_err(),
        VerifyError::BadSignature
    );
}

fn stored(event_type: &str) -> StoredDelivery {
    StoredDelivery {
        id: Uuid::nil(),
        provider: "google".to_owned(),
        connection_id: ConnectionId::new(),
        event_type: event_type.to_owned(),
        dedupe_key: "chan-1:1".to_owned(),
        resource_id: "res-9".to_owned(),
        headers: json!({}),
        payload: json!({}),
    }
}

#[tokio::test]
async fn handle_maps_sync_exists_and_not_exists() {
    let world = World::new().await;
    let connector = world.dyn_connector();
    let source = connector.webhooks().unwrap();
    let cx = world.conn_ctx();
    assert_eq!(
        source.handle(&cx, &stored("calendar.sync")).await.unwrap(),
        Handled::Ignored("sync")
    );
    for state in ["calendar.exists", "calendar.not_exists"] {
        assert_eq!(
            source.handle(&cx, &stored(state)).await.unwrap(),
            Handled::Lifecycle(vec![LifecycleChange::Sync {
                stream: "google_calendar_event".to_owned()
            }])
        );
    }
    assert_eq!(
        source
            .handle(&cx, &stored("calendar.surprise"))
            .await
            .unwrap(),
        Handled::Ignored("unsupported_state")
    );
    assert_eq!(
        source.handle(&cx, &stored("other")).await.unwrap(),
        Handled::Ignored("unsupported_state")
    );
}
