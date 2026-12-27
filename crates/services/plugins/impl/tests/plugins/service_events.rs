//! Plugin events (PL8 T6, D5): a plugin publishes an event of its own namespace through the one
//! core type, another plugin consumes it, and the rules around it hold: the approved list, the
//! namespace, core types, the token's projects, the 64 KiB cap, who may call, and a rolled back
//! event that is never delivered. Needs `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::service::{GADGET_UPDATED, ID, Sw, perms};
use uuid::Uuid;
use wrapt_plugins_api::{PluginServiceTier, PluginsError, PublishEventRequest};

const PUB: &str = "acme-pub";
const RUN_FINISHED: &str = "acme_pub.run.finished";
const PROJECT: Uuid = Uuid::from_u128(0x0192_eeee_0000_7000_8000_0000_0000_0001);

fn req(ty: &str, data: serde_json::Value) -> PublishEventRequest {
    PublishEventRequest {
        event_type: ty.to_owned(),
        subject: None,
        project: None,
        data,
    }
}

/// `acme-sync` consumes `acme_pub.run.finished`; `acme-pub` publishes it.
async fn world() -> (Sw, support::fake_service::FakeService) {
    let mut s = Sw::start(perms(&[RUN_FINISHED], &[])).await;
    let (publisher, _creds) = s
        .add_plugin(
            PUB,
            perms(&[], &[RUN_FINISHED, "acme_pub.run.started"]),
            vec![PROJECT],
        )
        .await;
    (s, publisher)
}

fn code(e: &PluginsError) -> String {
    match e {
        PluginsError::Invalid(fields) => fields[0].code.clone(),
        other => format!("{other:?}"),
    }
}

#[tokio::test]
async fn a_published_event_is_consumed_by_a_second_plugin_and_not_echoed_to_the_publisher() {
    let (s, publisher) = world().await;
    let cx = s.cx_of(PUB);
    let out =
        s.w.plugins
            .publish_event(&cx, PUB, req(RUN_FINISHED, json!({"run": 7})))
            .await
            .unwrap();
    s.drain().await;
    s.deliver().await;
    let hooks = s.svc.webhooks();
    assert_eq!(hooks.len(), 1, "the consumer is told once");
    let h = &hooks[0];
    assert_eq!(h.signature_valid, Some(true));
    assert_eq!(h.header("workplace-event-type"), Some(RUN_FINISHED));
    assert_eq!(
        h.header("workplace-event-id"),
        Some(out.event_id.to_string().as_str())
    );
    let body = h.json();
    assert_eq!(body["type"], RUN_FINISHED);
    assert_eq!(body["payload"]["data"]["run"], 7);
    assert_eq!(body["source_plugin"], PUB);
    // The core registered type carries it: the type is in the payload, nothing else is added.
    let stored: (String, serde_json::Value) =
        sqlx::query_as("SELECT type, payload FROM events.outbox WHERE id = $1")
            .bind(out.event_id)
            .fetch_one(s.w.test.admin())
            .await
            .unwrap();
    assert_eq!(stored.0, "plugins.plugin_event.published");
    assert_eq!(stored.1["type"], RUN_FINISHED);
    assert_eq!(stored.1["plugin"], PUB);
    // The publisher does not hear its own event, and an unrelated core type is not mistaken for it.
    assert!(publisher.webhooks().is_empty());
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    s.deliver().await;
    assert_eq!(
        s.svc.webhooks().len(),
        1,
        "acme-sync did not approve the gadget type"
    );
}

#[tokio::test]
async fn the_type_must_be_approved_in_the_plugins_own_namespace_and_never_a_core_type() {
    let (s, _publisher) = world().await;
    let cx = s.cx_of(PUB);
    let publish = |ty: &'static str| {
        let s = &s;
        let cx = cx.clone();
        async move {
            s.w.plugins
                .publish_event(&cx, PUB, req(ty, json!({})))
                .await
        }
    };
    // Another plugin's namespace.
    assert_eq!(
        code(&publish("acme_sync.run.finished").await.unwrap_err()),
        "not_in_namespace"
    );
    // A core event type, the core registered one included.
    assert_eq!(
        code(&publish(GADGET_UPDATED).await.unwrap_err()),
        "not_in_namespace"
    );
    assert_eq!(
        code(&publish("plugins.plugin_event.published").await.unwrap_err()),
        "not_in_namespace"
    );
    // In its own namespace but not in its approved events_publish.
    assert_eq!(
        code(&publish("acme_pub.run.cancelled").await.unwrap_err()),
        "not_approved"
    );
    // The approved ones go through.
    publish(RUN_FINISHED).await.unwrap();
    publish("acme_pub.run.started").await.unwrap();
    // Nothing was queued for the refused ones.
    s.drain().await;
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type = 'plugins.plugin_event.published'",
    )
    .fetch_one(s.w.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 2);
}

#[tokio::test]
async fn the_project_must_be_one_the_token_holds() {
    let (s, _publisher) = world().await;
    let cx = s.cx_of(PUB);
    let mut ok = req(RUN_FINISHED, json!({}));
    ok.project = Some(PROJECT);
    let out = s.w.plugins.publish_event(&cx, PUB, ok).await.unwrap();
    let acl: serde_json::Value = sqlx::query_scalar("SELECT acl FROM events.outbox WHERE id = $1")
        .bind(out.event_id)
        .fetch_one(s.w.test.admin())
        .await
        .unwrap();
    assert_eq!(acl["project_id"], PROJECT.to_string());
    let mut other = req(RUN_FINISHED, json!({}));
    other.project = Some(Uuid::from_u128(0x0192_eeee_0000_7000_8000_0000_0000_0002));
    let e =
        s.w.plugins
            .publish_event(&cx, PUB, other)
            .await
            .unwrap_err();
    assert_eq!(code(&e), "not_held");
}

#[tokio::test]
async fn the_payload_is_a_json_object_of_at_most_64_kib() {
    let (s, _publisher) = world().await;
    let cx = s.cx_of(PUB);
    let big = json!({"blob": "x".repeat(65 * 1024)});
    let e =
        s.w.plugins
            .publish_event(&cx, PUB, req(RUN_FINISHED, big))
            .await
            .unwrap_err();
    assert_eq!(code(&e), "too_large");
    let e =
        s.w.plugins
            .publish_event(&cx, PUB, req(RUN_FINISHED, json!([1, 2])))
            .await
            .unwrap_err();
    assert_eq!(code(&e), "not_object");
    // Just under the cap is accepted or refused cleanly by the envelope limit, never a 500.
    let near = json!({"blob": "x".repeat(60 * 1024)});
    s.w.plugins
        .publish_event(&cx, PUB, req(RUN_FINISHED, near))
        .await
        .unwrap();
    let mut long_subject = req(RUN_FINISHED, json!({}));
    long_subject.subject = Some("s".repeat(201));
    let e =
        s.w.plugins
            .publish_event(&cx, PUB, long_subject)
            .await
            .unwrap_err();
    assert_eq!(code(&e), "too_long");
}

#[tokio::test]
async fn only_the_plugins_own_token_or_an_admin_may_publish() {
    let (s, _publisher) = world().await;
    // Another plugin's token, a member, an agent and a guest are refused.
    for cx in [s.cx_of(ID), s.w.member(), s.w.agent(), s.w.guest()] {
        let e =
            s.w.plugins
                .publish_event(&cx, PUB, req(RUN_FINISHED, json!({})))
                .await
                .unwrap_err();
        assert_eq!(e, PluginsError::Forbidden);
    }
    // An admin may (plan D10).
    s.w.plugins
        .publish_event(&s.w.admin(), PUB, req(RUN_FINISHED, json!({})))
        .await
        .unwrap();
    // A plugin that is not enabled cannot publish.
    use wrapt_plugins_api::PluginsService as _;
    s.w.plugins.disable(&s.w.admin(), PUB).await.unwrap();
    let e =
        s.w.plugins
            .publish_event(&s.cx_of(PUB), PUB, req(RUN_FINISHED, json!({})))
            .await
            .unwrap_err();
    assert!(
        matches!(e, PluginsError::InvalidState("not_enabled")),
        "{e:?}"
    );
    let e =
        s.w.plugins
            .publish_event(&s.w.admin(), "no-such-plugin", req(RUN_FINISHED, json!({})))
            .await
            .unwrap_err();
    assert_eq!(e, PluginsError::NotFound);
}

#[tokio::test]
async fn a_plugin_event_in_a_rolled_back_transaction_is_never_delivered() {
    let (s, _publisher) = world().await;
    let mut tx = s.begin().await;
    s.w.plugins
        .publish_event_in(&s.cx_of(PUB), &mut tx, PUB, req(RUN_FINISHED, json!({})))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    s.drain().await;
    assert!(s.deliveries(None).await.is_empty());
    assert!(s.svc.webhooks().is_empty());
}
