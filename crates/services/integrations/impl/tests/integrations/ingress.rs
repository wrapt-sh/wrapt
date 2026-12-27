//! D11: the webhook ingress.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use secrecy::SecretString;
use serde_json::{Value, json};
use sqlx::Row;
use support::{World, config_with_key};
use wrapt_integrations::{Integrations, IntegrationsDeps, PutOptions, queue_spec};
use wrapt_integrations_api::sdk::CredentialKind;
use wrapt_jobs::Jobs;
use wrapt_testkit::jobs::jobs_of_kind;

const KIND: &str = "integrations.process_delivery";

#[tokio::test]
async fn valid_signature_is_202_and_enqueued() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    let (status, body) = w
        .post_signed(&token, "whs-acct-1", "d-1", "pr-7", json!({"n": 1}))
        .await;
    assert_eq!((status, body), (202, json!({"status": "accepted"})));
    assert_eq!(
        w.deliveries().await,
        [("d-1".to_owned(), "received".to_owned(), None)]
    );
    let delivery = w.delivery_id("d-1").await;
    let jobs = jobs_of_kind(&w.jobs, &w.db, KIND).await.unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].args, json!({"delivery_id": delivery}));
    assert_eq!(jobs[0].ordering_key.as_deref(), Some("fake:pr-7"));
    assert_eq!(jobs[0].max_attempts, 10);
    let row = sqlx::query(
        "SELECT connection_id, provider, event_type, resource_id, payload \
         FROM integrations.webhook_delivery WHERE id = $1",
    )
    .bind(delivery)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<uuid::Uuid, _>("connection_id"), id.as_uuid());
    assert_eq!(row.get::<String, _>("provider"), "fake");
    assert_eq!(row.get::<String, _>("resource_id"), "pr-7");
    assert_eq!(row.get::<Value, _>("payload"), json!({"n": 1}));
    let m = w.svc.ingress_metrics().snapshot();
    assert_eq!(m.deliveries[&("fake".to_owned(), "accepted".to_owned())], 1);
}

#[tokio::test]
async fn duplicate_delivery_is_200_and_not_reenqueued() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    let first = w
        .post_signed(&token, "whs-acct-1", "d-1", "r1", json!({}))
        .await;
    let second = w
        .post_signed(&token, "whs-acct-1", "d-1", "r1", json!({}))
        .await;
    assert_eq!(first.0, 202);
    assert_eq!((second.0, second.1), (200, json!({"status": "duplicate"})));
    assert_eq!(w.deliveries().await.len(), 1);
    assert_eq!(jobs_of_kind(&w.jobs, &w.db, KIND).await.unwrap().len(), 1);
    let m = w.svc.ingress_metrics().snapshot();
    assert_eq!(
        m.deliveries[&("fake".to_owned(), "duplicate".to_owned())],
        1
    );
}

#[tokio::test]
async fn bad_signature_is_401_counted_and_not_stored() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    let (status, body) = w
        .post_signed(&token, "wrong", "d-1", "r1", json!({"secret": "payload"}))
        .await;
    assert_eq!(status, 401);
    assert!(!body.to_string().contains("payload"));
    assert!(w.deliveries().await.is_empty());
    assert!(jobs_of_kind(&w.jobs, &w.db, KIND).await.unwrap().is_empty());
    let m = w.svc.ingress_metrics().snapshot();
    assert_eq!(m.verification_failures[&"fake".to_owned()], 1);
    // a request without the signature header is the same failure
    let (status, _) = w.post_raw("fake", &token, &[], b"{}".to_vec()).await;
    assert_eq!(status, 401);
    assert_eq!(
        w.svc.ingress_metrics().snapshot().verification_failures[&"fake".to_owned()],
        2
    );
}

async fn add_secret(w: &World, id: wrapt_integrations_api::dto::ConnectionId, s: &str, keep: bool) {
    let mut tx = w.tx().await;
    w.svc
        .credentials()
        .put_secret(
            &mut tx,
            id,
            CredentialKind::WebhookSecret,
            &SecretString::from(s.to_owned()),
            PutOptions {
                keep_previous_active: keep,
                ..PutOptions::default()
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn any_active_secret_verifies() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    add_secret(&w, id, "rotated", true).await;
    let old = w
        .post_signed(&token, "whs-acct-1", "d-1", "r1", json!({}))
        .await;
    let new = w
        .post_signed(&token, "rotated", "d-2", "r1", json!({}))
        .await;
    assert_eq!((old.0, new.0), (202, 202));
}

#[tokio::test]
async fn inactive_secret_does_not_verify() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    add_secret(&w, id, "rotated", false).await;
    let old = w
        .post_signed(&token, "whs-acct-1", "d-1", "r1", json!({}))
        .await;
    let new = w
        .post_signed(&token, "rotated", "d-2", "r1", json!({}))
        .await;
    assert_eq!((old.0, new.0), (401, 202));
}

#[tokio::test]
async fn oversize_body_is_413() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    let limit = 1024 * 1024;
    let headers = [
        ("x-fake-signature", "whs-acct-1"),
        ("x-fake-delivery", "d-big"),
    ];
    let (status, _) = w
        .post_raw("fake", &token, &headers, vec![b' '; limit + 1])
        .await;
    assert_eq!(status, 413);
    assert!(w.deliveries().await.is_empty());
    // exactly at the limit is read (and then fails as malformed JSON, not as too large)
    let (status, _) = w
        .post_raw("fake", &token, &headers, vec![b' '; limit])
        .await;
    assert_ne!(status, 413);
}

#[tokio::test]
async fn unknown_token_is_404() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    let headers = [("x-fake-signature", "whs-acct-1")];
    let unknown_token = w.post_raw("fake", "nope", &headers, b"{}".to_vec()).await;
    let unknown_provider = w.post_raw("nobody", &token, &headers, b"{}".to_vec()).await;
    // a token of another provider
    let other = w.connect_github("7001").await;
    let other_token = w.webhook_token(other).await;
    let wrong_provider = w
        .post_raw("fake", &other_token, &headers, b"{}".to_vec())
        .await;
    assert_eq!(unknown_token.0, 404);
    assert_eq!(unknown_provider, unknown_token);
    assert_eq!(wrong_provider, unknown_token);
    assert!(w.deliveries().await.is_empty());
}

#[tokio::test]
async fn handshake_replies_without_storing() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    let (status, body) = w
        .post_raw(
            "fake",
            &token,
            &[("x-fake-signature", "whs-acct-1"), ("x-fake-event", "ping")],
            b"{}".to_vec(),
        )
        .await;
    assert_eq!((status, body), (200, b"pong".to_vec()));
    assert!(w.deliveries().await.is_empty());
    assert!(jobs_of_kind(&w.jobs, &w.db, KIND).await.unwrap().is_empty());
}

#[tokio::test]
async fn persist_and_enqueue_are_atomic() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    // The same service over a jobs registry that does not know the delivery job: the enqueue
    // fails after the row was inserted.
    let svc = Integrations::new(
        IntegrationsDeps {
            db: w.db.clone(),
            clock: w.clock.clone(),
            events: w.events.clone(),
            identity: w.identity.clone(),
        },
        config_with_key(),
        w.connectors.all(),
    )
    .unwrap();
    let jobs = Jobs::builder(w.clock.clone())
        .queue(queue_spec())
        .build()
        .unwrap();
    svc.bind_jobs(&jobs);
    let router = wrapt_integrations::ingress::router(svc);
    use tower::ServiceExt as _;
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/v1/fake/{token}"))
        .header("x-fake-signature", "whs-acct-1")
        .header("x-fake-delivery", "d-1")
        .body(axum::body::Body::from("{}"))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert!(response.status().is_server_error(), "{}", response.status());
    assert!(w.deliveries().await.is_empty(), "no row without its job");
}

#[tokio::test]
async fn signature_headers_are_not_stored() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    let (status, _) = w
        .post_raw(
            "fake",
            &token,
            &[
                ("x-fake-signature", "whs-acct-1"),
                ("x-hub-signature-256", "sha256=abc"),
                ("authorization", "Bearer abc"),
                ("x-fake-delivery", "d-1"),
                ("x-fake-event", "fake.event"),
            ],
            b"{}".to_vec(),
        )
        .await;
    assert_eq!(status, 202);
    let headers: Value = sqlx::query_scalar(
        "SELECT headers FROM integrations.webhook_delivery WHERE dedupe_key = 'd-1'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    let text = headers.to_string();
    assert!(
        !text.contains("signature") && !text.contains("whs-acct-1"),
        "{text}"
    );
    assert!(
        !text.contains("authorization") && !text.contains("Bearer"),
        "{text}"
    );
    assert_eq!(headers["x-fake-event"], "fake.event");
    assert_eq!(headers["x-fake-delivery"], "d-1");
}

#[tokio::test]
async fn account_id_routes_to_that_connection() {
    let w = World::new().await;
    let a = w.connect_hooked("acct-a").await;
    let b = w.connect_hooked("acct-b").await;
    let token_a = w.webhook_token(a).await;
    let (status, _) = w
        .post_signed(
            &token_a,
            "whs-acct-a",
            "d-1",
            "r1",
            json!({"account": "acct-b"}),
        )
        .await;
    assert_eq!(status, 202);
    let routed: uuid::Uuid = sqlx::query_scalar(
        "SELECT connection_id FROM integrations.webhook_delivery WHERE dedupe_key = 'd-1'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(routed, b.as_uuid());
    // an unknown account is not routed to the token's connection
    let (status, body) = w
        .post_signed(
            &token_a,
            "whs-acct-a",
            "d-2",
            "r1",
            json!({"account": "nobody"}),
        )
        .await;
    assert_eq!((status, body), (200, json!({"status": "ignored"})));
    // nor is an account whose connection is revoked
    sqlx::query("UPDATE integrations.connection SET status = 'revoked' WHERE id = $1")
        .bind(b.as_uuid())
        .execute(w.test.admin())
        .await
        .unwrap();
    let (status, body) = w
        .post_signed(
            &token_a,
            "whs-acct-a",
            "d-3",
            "r1",
            json!({"account": "acct-b"}),
        )
        .await;
    assert_eq!((status, body), (200, json!({"status": "ignored"})));
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM integrations.webhook_delivery WHERE dedupe_key IN ('d-2', 'd-3')",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(stored, 0);
}
