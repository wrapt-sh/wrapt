//! App JWT and webhook verification (D15, D17).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use hmac::{Hmac, Mac};
use http::{HeaderMap, HeaderValue};
use secrecy::SecretString;
use serde_json::{Value, json};
use sha2::Sha256;
use support::{APP_ID, Fixture, TestKey, start_time};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, ResponseTemplate};
use wrapt_integrations_api::domain::RevokeReason;
use wrapt_integrations_api::sdk::TrackedTokenState;
use wrapt_integrations_api::sdk::{Connector as _, RawRequest, Verified, VerifyError};
use wrapt_integrations_api::sdk::{
    Handled, Host as _, LifecycleChange, NewTrackedToken, StoredDelivery,
};
use wrapt_integrations_github::jwt::AppKey;
use wrapt_integrations_github::webhook::signature_header;

fn secret(s: &str) -> SecretString {
    SecretString::from(s.to_owned())
}

fn sign(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256={hex}")
}

fn request(secret: &str, event: &str, delivery: &str, body: &Value) -> RawRequest {
    let raw = serde_json::to_vec(body).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-hub-signature-256",
        HeaderValue::from_str(&sign(secret, &raw)).unwrap(),
    );
    headers.insert("x-github-event", HeaderValue::from_str(event).unwrap());
    headers.insert(
        "x-github-delivery",
        HeaderValue::from_str(delivery).unwrap(),
    );
    RawRequest {
        headers,
        body: Bytes::from(raw),
    }
}

#[test]
fn app_jwt_is_rs256_iss_app_id_exp_within_ten_minutes() {
    let key = TestKey::generate();
    let now = start_time();
    for pem in [key.pkcs8_pem(), key.pkcs1_pem()] {
        let app_key = AppKey::from_pem(&pem).expect("PEM parses");
        let jwt = app_key.app_jwt(APP_ID, now).expect("signs");
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header, json!({"alg": "RS256", "typ": "JWT"}));
        let claims: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["iss"], json!(APP_ID));
        let now_s = now.as_jiff().as_second();
        let iat = claims["iat"].as_i64().unwrap();
        let exp = claims["exp"].as_i64().unwrap();
        assert!(iat <= now_s, "iat is not in the future");
        assert!(exp > now_s && exp <= now_s + 600, "exp within ten minutes");
        assert!(exp - iat <= 600);
        let signature = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key.public_der())
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .expect("the signature verifies with the public key");
    }
}

#[test]
fn garbage_pem_is_rejected() {
    assert!(AppKey::from_pem("not a key").is_err());
    assert!(
        AppKey::from_pem("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n").is_err()
    );
}

#[test]
fn signature_vector_from_github_docs() {
    assert_eq!(
        signature_header(b"It's a Secret to Everybody", b"Hello, World!"),
        "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17"
    );
}

#[tokio::test]
async fn signature_vector_passes_verify_before_the_body_is_parsed() {
    // The docs vector's body is not JSON: a valid signature gets past the signature check and
    // fails as malformed, never as a bad signature.
    let f = Fixture::new().await;
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-hub-signature-256",
        HeaderValue::from_static(
            "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17",
        ),
    );
    headers.insert("x-github-event", HeaderValue::from_static("ping"));
    headers.insert("x-github-delivery", HeaderValue::from_static("d-1"));
    let req = RawRequest {
        headers,
        body: Bytes::from_static(b"Hello, World!"),
    };
    let hooks = f.connector.webhooks().unwrap();
    let got = hooks.verify(&req, &[secret("It's a Secret to Everybody")]);
    assert!(matches!(got, Err(VerifyError::Malformed(_))), "{got:?}");
}

#[tokio::test]
async fn wrong_signature_fails() {
    let f = Fixture::new().await;
    let hooks = f.connector.webhooks().unwrap();
    let body = json!({"action": "opened", "number": 1, "repository": {"id": 11}});
    let req = request("right-secret", "pull_request", "d-1", &body);
    assert_eq!(
        hooks.verify(&req, &[secret("other-secret")]),
        Err(VerifyError::BadSignature)
    );
    assert_eq!(hooks.verify(&req, &[]), Err(VerifyError::BadSignature));
    // Any one active secret may match (rotation).
    assert!(
        hooks
            .verify(&req, &[secret("other-secret"), secret("right-secret")])
            .is_ok()
    );
    // A signature without the prefix or of the wrong length fails cleanly.
    let mut bad = req.clone();
    bad.headers.insert(
        "x-hub-signature-256",
        HeaderValue::from_static("sha256=abcd"),
    );
    assert_eq!(
        hooks.verify(&bad, &[secret("right-secret")]),
        Err(VerifyError::BadSignature)
    );
    bad.headers.remove("x-hub-signature-256");
    assert!(matches!(
        hooks.verify(&bad, &[secret("right-secret")]),
        Err(VerifyError::MissingHeader(_))
    ));
}

#[tokio::test]
async fn ping_is_handshake() {
    let f = Fixture::new().await;
    let hooks = f.connector.webhooks().unwrap();
    let req = request(
        "s3cret",
        "ping",
        "d-ping",
        &json!({"zen": "Keep it logically awesome.", "hook_id": 7}),
    );
    match hooks.verify(&req, &[secret("s3cret")]).unwrap() {
        Verified::Handshake(reply) => {
            assert_eq!(reply.status, 200);
            assert_eq!(reply.content_type, "application/json");
        }
        Verified::Delivery(d) => panic!("a ping is not a delivery: {d:?}"),
    }
}

#[tokio::test]
async fn delivery_guid_is_dedupe_key() {
    let f = Fixture::new().await;
    let hooks = f.connector.webhooks().unwrap();
    let body = json!({
        "action": "opened",
        "number": 7,
        "pull_request": {"number": 7},
        "repository": {"id": 11, "full_name": "acme-example/api"},
        "installation": {"id": 9001},
    });
    let Verified::Delivery(d) = hooks
        .verify(
            &request("s3cret", "pull_request", "guid-123", &body),
            &[secret("s3cret")],
        )
        .unwrap()
    else {
        panic!("expected a delivery");
    };
    assert_eq!(d.dedupe_key, "guid-123");
    assert_eq!(d.event_type, "pull_request.opened");
    assert_eq!(d.resource_id, "11:pr:7");
    assert_eq!(d.account_id.as_deref(), Some("9001"));
    assert_eq!(d.payload, body);
    assert!(
        d.headers.keys().all(|k| !k.contains("signature")),
        "the signature is never kept: {:?}",
        d.headers
    );

    let branch = json!({
        "ref": "feature-x", "ref_type": "branch",
        "repository": {"id": 11, "full_name": "acme-example/api"},
        "installation": {"id": 9001},
    });
    let Verified::Delivery(b) = hooks
        .verify(
            &request("s3cret", "create", "guid-124", &branch),
            &[secret("s3cret")],
        )
        .unwrap()
    else {
        panic!("expected a delivery");
    };
    assert_eq!(b.event_type, "create");
    assert_eq!(b.resource_id, "11:branch:feature-x");

    let installation = json!({"action": "deleted", "installation": {"id": 9001}});
    let Verified::Delivery(i) = hooks
        .verify(
            &request("s3cret", "installation", "guid-125", &installation),
            &[secret("s3cret")],
        )
        .unwrap()
    else {
        panic!("expected a delivery");
    };
    assert_eq!(i.event_type, "installation.deleted");
    assert_eq!(i.resource_id, "installation:9001");
    assert_eq!(i.account_id.as_deref(), Some("9001"));
}

fn stored(f: &Fixture, event: &str, payload: Value) -> StoredDelivery {
    StoredDelivery {
        id: uuid::Uuid::now_v7(),
        provider: "github".to_owned(),
        connection_id: f.conn_id,
        event_type: event.to_owned(),
        dedupe_key: "dlv-repo".to_owned(),
        resource_id: "11:repository".to_owned(),
        headers: json!({}),
        payload,
    }
}

fn repository_event(action: &str, installation: u64) -> Value {
    json!({
        "action": action,
        "repository": {"id": 11, "full_name": "acme-example/api", "private": false},
        "installation": {"id": installation},
    })
}

async fn seed(
    f: &Fixture,
    holder: &str,
    resource: &str,
    restricted: bool,
    token: &str,
) -> uuid::Uuid {
    f.host
        .record_tracked_token(
            &f.system_cx(),
            "github",
            NewTrackedToken {
                connection: f.conn_id,
                holder: holder.to_owned(),
                account: "9001".to_owned(),
                resources: vec![resource.to_owned()],
                permissions: std::collections::BTreeMap::new(),
                restricted,
                expires_at: "2026-10-26T10:00:00Z".parse().unwrap(),
                token: SecretString::from(token.to_owned()),
            },
        )
        .await
        .unwrap()
}

fn state_of(f: &Fixture, id: uuid::Uuid) -> TrackedTokenState {
    f.host
        .store
        .lock()
        .unwrap()
        .rows
        .iter()
        .find(|r| r.row.id == id)
        .unwrap()
        .row
        .state
}

#[tokio::test]
async fn repository_publicized_refreshes_the_list_and_revokes_covering_restricted_tokens() {
    let f = Fixture::new().await;
    let covered = seed(&f, "TH-1", "acme-example/api", true, "ghs_fictional_r").await;
    let other_repo = seed(&f, "TH-2", "acme-example/web", true, "ghs_fictional_w").await;
    let unrestricted = seed(&f, "TH-3", "acme-example/api", false, "ghs_fictional_u").await;
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 2,
            "repositories": [
                {"id": 11, "full_name": "acme-example/api", "private": false, "default_branch": "main"},
                {"id": 12, "full_name": "acme-example/web", "private": true, "default_branch": "main"},
            ],
        })))
        .mount(&f.server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/installation/token"))
        .and(header("authorization", "Bearer ghs_fictional_r"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&f.server)
        .await;

    let d = stored(
        &f,
        "repository.publicized",
        repository_event("publicized", 9001),
    );
    let handled = f
        .connector
        .webhooks()
        .unwrap()
        .handle(&f.conn_ctx(), &d)
        .await
        .unwrap();
    let Handled::Lifecycle(changes) = handled else {
        panic!("lifecycle: {handled:?}");
    };
    let [LifecycleChange::Metadata(meta)] = changes.as_slice() else {
        panic!("metadata only: {changes:?}");
    };
    assert_eq!(meta["repositories"][0]["private"], json!(false));
    assert_eq!(state_of(&f, covered), TrackedTokenState::Revoked);
    assert_eq!(state_of(&f, other_repo), TrackedTokenState::Live);
    assert_eq!(state_of(&f, unrestricted), TrackedTokenState::Live);
    assert_eq!(
        f.host.store.lock().unwrap().rows[0].row.revoke_reason,
        Some(RevokeReason::RepositoryPublic)
    );
}

#[tokio::test]
async fn repository_events_of_another_installation_or_other_actions_are_ignored() {
    let f = Fixture::new().await;
    let covered = seed(&f, "TH-1", "acme-example/api", true, "ghs_fictional_r").await;
    let hooks = f.connector.webhooks().unwrap();

    let other = stored(
        &f,
        "repository.publicized",
        repository_event("publicized", 777),
    );
    assert_eq!(
        hooks.handle(&f.conn_ctx(), &other).await.unwrap(),
        Handled::Ignored("other_installation")
    );
    let private = stored(
        &f,
        "repository.privatized",
        repository_event("privatized", 9001),
    );
    assert!(matches!(
        hooks.handle(&f.conn_ctx(), &private).await.unwrap(),
        Handled::Ignored(_)
    ));
    assert_eq!(state_of(&f, covered), TrackedTokenState::Live);
    assert!(f.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn repository_publicized_under_a_new_name_revokes_tokens_recorded_under_the_old_one() {
    let f = Fixture::new().await;
    let renamed = seed(&f, "TH-1", "acme-example/old-name", true, "ghs_fictional_r").await;
    let other = seed(&f, "TH-2", "acme-example/web", true, "ghs_fictional_w").await;
    let unrestricted = seed(
        &f,
        "TH-3",
        "acme-example/old-name",
        false,
        "ghs_fictional_u",
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 2,
            "repositories": [
                {"id": 11, "full_name": "acme-example/new-name", "private": false, "default_branch": "main"},
                {"id": 12, "full_name": "acme-example/web", "private": true, "default_branch": "main"},
            ],
        })))
        .mount(&f.server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/installation/token"))
        .and(header("authorization", "Bearer ghs_fictional_r"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&f.server)
        .await;
    let mut payload = repository_event("publicized", 9001);
    payload["repository"]["full_name"] = json!("acme-example/new-name");
    let d = stored(&f, "repository.publicized", payload);
    f.connector
        .webhooks()
        .unwrap()
        .handle(&f.conn_ctx(), &d)
        .await
        .unwrap();
    assert_eq!(state_of(&f, renamed), TrackedTokenState::Revoked);
    assert_eq!(state_of(&f, other), TrackedTokenState::Live);
    assert_eq!(state_of(&f, unrestricted), TrackedTokenState::Live);
}

#[tokio::test]
async fn check_suite_delivery_is_keyed_by_the_commit() {
    let f = Fixture::new().await;
    let hooks = f.connector.webhooks().unwrap();
    let body = json!({
        "action": "completed",
        "check_suite": {"id": 4401, "head_sha": "9fceb02d0ae598e95dc970b74767f19372d61af8",
                        "status": "completed", "conclusion": "failure"},
        "repository": {"id": 11, "full_name": "acme-example/api"},
        "installation": {"id": 9001},
        "sender": {"login": "tom-example"},
    });
    let Verified::Delivery(d) = hooks
        .verify(
            &request("s3cret", "check_suite", "guid-cs", &body),
            &[secret("s3cret")],
        )
        .unwrap()
    else {
        panic!("expected a delivery");
    };
    assert_eq!(d.event_type, "check_suite.completed");
    assert_eq!(
        d.resource_id,
        "11:sha:9fceb02d0ae598e95dc970b74767f19372d61af8"
    );
    assert_eq!(d.account_id.as_deref(), Some("9001"));
}

#[tokio::test]
async fn check_suite_without_a_head_sha_or_repository_is_malformed() {
    let f = Fixture::new().await;
    let hooks = f.connector.webhooks().unwrap();
    for body in [
        json!({"action": "completed", "check_suite": {"id": 4401},
               "repository": {"id": 11}, "installation": {"id": 9001}}),
        json!({"action": "completed", "check_suite": {"id": 4401, "head_sha": "abc"},
               "installation": {"id": 9001}}),
    ] {
        let got = hooks.verify(
            &request("s3cret", "check_suite", "guid-bad", &body),
            &[secret("s3cret")],
        );
        assert!(matches!(got, Err(VerifyError::Malformed(_))), "{got:?}");
    }
}
