//! The Stripe connector against the fake (DT7c C2, plan D4): descriptor, connect, rediscover,
//! live-key refusal, webhook forwarding and the `stripe_event` stream.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::collections::BTreeMap;

use bytes::Bytes;
use common::conn::{ACCOUNT, Seen, at, conn_ctx, settings, system_cx, world};
use http::{HeaderMap, HeaderValue};
use secrecy::SecretString;
use serde_json::{Value, json};
use wrapt_core::time::{Clock, SystemClock, Timestamp};
use wrapt_integrations_api::dto::{AuthMode, ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    Budget, ConnectCtx, ConnectInput, ConnectorError, Handled, RawRequest, StoredDelivery,
    SyncMode, Verified,
};
use wrapt_integrations_api::stripe::EventVia;
use wrapt_integrations_stripe::fake::{DEFAULT_KEY, FakeConfig, FakeStripe};
use wrapt_integrations_stripe::{Resource, sign};

const NOW: i64 = 1_793_102_400;

fn input(key: &str, config: &Value) -> ConnectInput {
    let mut secrets = BTreeMap::new();
    secrets.insert("api_key".to_owned(), SecretString::from(key.to_owned()));
    ConnectInput {
        config: config.as_object().unwrap().clone(),
        secrets,
    }
}

fn good_config() -> Value {
    json!({"source_key": "toucan", "label": "Toucan", "account_id": ACCOUNT})
}

async fn connect(
    w: &common::conn::World,
    input: &ConnectInput,
) -> Result<wrapt_integrations_api::sdk::Discovered, ConnectorError> {
    let cx = system_cx();
    let ctx = ConnectCtx {
        cx: &cx,
        scope_kind: ScopeKind::Org,
        gate: w.gate.clone(),
        now: at(NOW),
    };
    w.dynamic.connect().connect(&ctx, input).await
}

fn budget() -> Budget {
    Budget {
        deadline: at(NOW + 30),
        max_pages: 10,
        since: None,
    }
}

fn event(id: &str, created: i64, kind: &str, object: &Value) -> Value {
    json!({
        "id": id, "object": "event", "api_version": "2024-11-20.acacia", "created": created,
        "type": kind, "livemode": false, "pending_webhooks": 1,
        "request": {"id": null, "idempotency_key": null},
        "data": {"object": object}
    })
}

fn invoice_object(id: &str) -> Value {
    json!({"id": id, "object": "invoice", "customer": "cus_DT7cAcme01", "created": NOW})
}

#[test]
fn the_descriptor_declares_stripe() {
    let w = world(settings("http://127.0.0.1:9"));
    let d = w.dynamic.descriptor();
    assert_eq!(d.id, "stripe");
    assert_eq!(d.name, "Stripe");
    assert_eq!(d.auth_mode, AuthMode::ApiKey);
    assert_eq!(d.scope_kinds, vec![ScopeKind::Org]);
    assert_eq!(d.secret_names, ["api_key", "webhook_secret"]);
    assert_eq!(d.required_secrets, ["api_key"]);
    assert_eq!(d.streams, ["stripe_event"]);
    assert_eq!(d.max_body_bytes, 1024 * 1024);
    let props = &d.config_schema["properties"];
    for key in [
        "source_key",
        "label",
        "account_id",
        "api_version",
        "currency",
        "reporting_timezone",
        "seat_metadata_key",
        "workspace_metadata_key",
    ] {
        assert!(props.get(key).is_some(), "{key}");
    }
    assert_eq!(props["source_key"]["default"], "default");
    assert_eq!(props["label"]["default"], "Default");
    assert_eq!(props["api_version"]["default"], "2024-11-20.acacia");
    assert_eq!(d.config_schema["additionalProperties"], false);
    assert!(w.dynamic.webhooks().is_some());
    assert!(w.dynamic.sync().is_some());
}

#[tokio::test]
async fn connect_with_the_fake_key_discovers_the_account() {
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let w = world(settings(&fake.base_url()));
    let d = connect(&w, &input(fake.key(), &good_config()))
        .await
        .unwrap();
    assert_eq!(d.external_account_id, ACCOUNT);
    assert!(d.display_name.contains("Toucan"));
    assert_eq!(d.metadata["source_key"], "toucan");
    let reads: Vec<_> = fake
        .requests()
        .into_iter()
        .filter(|r| r.path == "/v1/customers")
        .collect();
    assert_eq!(reads.len(), 1);
    assert!(reads[0].authorized);
    assert!(
        reads[0]
            .query
            .contains(&("limit".to_owned(), "1".to_owned()))
    );
    assert_eq!(
        reads[0].stripe_version.as_deref(),
        Some("2024-11-20.acacia")
    );
}

#[tokio::test]
async fn a_rejected_key_is_an_invalid_grant() {
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let w = world(settings(&fake.base_url()));
    let err = connect(&w, &input("sk_test_wrong_key_0000", &good_config()))
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
    assert!(!err.to_string().contains("sk_test_wrong"));
}

#[tokio::test]
async fn a_live_key_is_refused_unless_the_server_allows_it() {
    let live = "sk_live_dt7c_fake_key_0001";
    let fake = FakeStripe::start(FakeConfig {
        key: live.to_owned(),
        ..FakeConfig::default()
    })
    .await;
    let w = world(settings(&fake.base_url()));
    let err = connect(&w, &input(live, &good_config())).await.unwrap_err();
    match err {
        ConnectorError::Permanent { code, message } => {
            assert_eq!(code, "live_key_refused");
            assert!(!message.contains(live));
        }
        other => panic!("{other:?}"),
    }
    assert!(
        fake.requests().is_empty(),
        "no request is sent with a live key"
    );
    let restricted = connect(&w, &input("rk_live_dt7c_fake_key_0002", &good_config()))
        .await
        .unwrap_err();
    assert!(matches!(
        restricted,
        ConnectorError::Permanent { ref code, .. } if code == "live_key_refused"
    ));

    let mut allowed = settings(&fake.base_url());
    allowed.allow_live = true;
    let w = world(allowed);
    let d = connect(&w, &input(live, &good_config())).await.unwrap();
    assert_eq!(d.external_account_id, ACCOUNT);
}

#[tokio::test]
async fn a_bad_config_is_a_permanent_bad_config() {
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let w = world(settings(&fake.base_url()));
    for config in [
        json!({"source_key": "Toucan", "account_id": ACCOUNT}),
        json!({"source_key": "t", "account_id": ACCOUNT}),
        json!({"source_key": "toucan"}),
        json!({"account_id": "cus_not_an_account"}),
        json!({"account_id": ACCOUNT, "surprise": 1}),
    ] {
        let err = connect(&w, &input(fake.key(), &config)).await.unwrap_err();
        assert!(
            matches!(err, ConnectorError::Permanent { ref code, .. } if code == "bad_config"),
            "{config}: {err:?}"
        );
    }
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn rediscover_repeats_the_read() {
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let w = world(settings(&fake.base_url()));
    let ctx = conn_ctx(fake.key(), at(NOW), w.gate.clone());
    let r = w.dynamic.connect().rediscover(&ctx).await.unwrap();
    assert_eq!(r.status, Status::Active);
    assert_eq!(
        fake.requests()
            .iter()
            .filter(|r| r.path == "/v1/customers")
            .count(),
        1
    );
    let bad = conn_ctx("sk_test_revoked_0000", at(NOW), w.gate.clone());
    let err = w.dynamic.connect().rediscover(&bad).await.unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)));
}

// ---------------------------------------------------------------------------------------------
// Webhooks

fn stored(payload: &Value, delivery: uuid::Uuid) -> StoredDelivery {
    StoredDelivery {
        id: delivery,
        provider: "stripe".to_owned(),
        connection_id: ConnectionId::new(),
        event_type: payload["type"].as_str().unwrap().to_owned(),
        dedupe_key: payload["id"].as_str().unwrap().to_owned(),
        resource_id: "customer:cus_DT7cAcme01".to_owned(),
        headers: json!({}),
        payload: payload.clone(),
    }
}

#[tokio::test]
async fn a_signed_webhook_body_reaches_stripe_events_once_via_webhook() {
    let w = world(settings("http://127.0.0.1:9"));
    let payload = event(
        "evt_DT7cPaid01",
        NOW - 60,
        "invoice.paid",
        &invoice_object("in_DT7cAcme01"),
    );
    let body = Bytes::from(serde_json::to_vec(&payload).unwrap());
    let secret = "whsec_dt7c_example";
    let mut headers = HeaderMap::new();
    let hooks = w.dynamic.webhooks().unwrap();
    // The signature is checked against the connector's clock (the system clock here).
    let now = SystemClock.now().as_jiff().as_second();
    let header = sign(secret, &body, now);
    headers.insert("stripe-signature", HeaderValue::from_str(&header).unwrap());
    let verified = hooks
        .verify(
            &RawRequest {
                headers,
                body: body.clone(),
            },
            &[SecretString::from(secret.to_owned())],
        )
        .unwrap();
    let Verified::Delivery(delivery) = verified else {
        panic!("a delivery");
    };
    assert_eq!(delivery.dedupe_key, "evt_DT7cPaid01"); // gitleaks:allow (a fictional event id)

    let delivery_id = uuid::Uuid::now_v7();
    let ctx = conn_ctx(DEFAULT_KEY, at(NOW), w.gate.clone());
    let handled = hooks
        .handle(&ctx, &stored(&delivery.payload, delivery_id))
        .await
        .unwrap();
    assert_eq!(handled, Handled::Ignored("forwarded"));

    let seen = w.events.seen();
    assert_eq!(seen.len(), 1);
    let Seen::Event(env, via) = &seen[0] else {
        panic!("an event");
    };
    assert_eq!(
        via,
        &EventVia::Webhook {
            delivery_id: delivery_id.to_string()
        }
    );
    assert_eq!(env.id, "evt_DT7cPaid01");
    assert_eq!(env.event_type, "invoice.paid");
    assert_eq!(env.created, at(NOW - 60));
    assert_eq!(env.object_type, "invoice");
    assert_eq!(env.object_id, "in_DT7cAcme01");
    assert_eq!(env.customer_id.as_deref(), Some("cus_DT7cAcme01"));
    let data: Value = serde_json::from_slice(&env.data_object).unwrap();
    assert_eq!(data, invoice_object("in_DT7cAcme01"));
    let raw: Value = serde_json::from_slice(&env.raw).unwrap();
    assert_eq!(raw, payload);
}

#[tokio::test]
async fn a_customer_event_names_the_customer_by_its_own_id() {
    let w = world(settings("http://127.0.0.1:9"));
    let payload = event(
        "evt_DT7cCust01",
        NOW,
        "customer.updated",
        &json!({"id": "cus_DT7cAcme01", "object": "customer"}),
    );
    let ctx = conn_ctx(DEFAULT_KEY, at(NOW), w.gate.clone());
    let hooks = w.dynamic.webhooks().unwrap();
    hooks
        .handle(&ctx, &stored(&payload, uuid::Uuid::now_v7()))
        .await
        .unwrap();
    let Seen::Event(env, _) = &w.events.seen()[0] else {
        panic!()
    };
    assert_eq!(env.customer_id.as_deref(), Some("cus_DT7cAcme01"));
}

#[tokio::test]
async fn a_failing_events_receiver_makes_the_delivery_retry() {
    let w = world(settings("http://127.0.0.1:9"));
    w.events.fail_from(0);
    let payload = event(
        "evt_DT7cPaid02",
        NOW,
        "invoice.paid",
        &invoice_object("in_DT7cAcme02"),
    );
    let ctx = conn_ctx(DEFAULT_KEY, at(NOW), w.gate.clone());
    let err = w
        .dynamic
        .webhooks()
        .unwrap()
        .handle(&ctx, &stored(&payload, uuid::Uuid::now_v7()))
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::Transient(_)), "{err:?}");
}

// ---------------------------------------------------------------------------------------------
// The stripe_event stream

fn cursor_since(c: &Option<Value>) -> i64 {
    c.as_ref().unwrap()["since"].as_i64().unwrap()
}

#[test]
fn only_the_event_stream_is_polled_hourly() {
    let w = world(settings("http://127.0.0.1:9"));
    let sync = w.dynamic.sync().unwrap();
    assert_eq!(
        sync.poll_every("stripe_event"),
        Some(std::time::Duration::from_secs(3600))
    );
    assert_eq!(sync.poll_every("other"), None);
}

#[tokio::test]
async fn backfill_seeds_the_cursor_at_now_minus_300_and_is_done() {
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let w = world(settings(&fake.base_url()));
    let ctx = conn_ctx(fake.key(), at(NOW), w.gate.clone());
    let page = w
        .dynamic
        .sync()
        .unwrap()
        .sync(&ctx, "stripe_event", SyncMode::Backfill, None, budget())
        .await
        .unwrap();
    assert!(page.done);
    assert!(page.items.is_empty());
    assert_eq!(cursor_since(&page.cursor), NOW - 300);
    assert!(fake.requests().is_empty(), "a backfill reads nothing");
    assert!(w.events.seen().is_empty());
}

#[tokio::test]
async fn an_unknown_stream_is_refused() {
    let w = world(settings("http://127.0.0.1:9"));
    let ctx = conn_ctx(DEFAULT_KEY, at(NOW), w.gate.clone());
    let err = w
        .dynamic
        .sync()
        .unwrap()
        .sync(&ctx, "nope", SyncMode::Incremental, None, budget())
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::Permanent { .. }));
}

async fn scripted() -> (FakeStripe, common::conn::World) {
    let fake = FakeStripe::start(FakeConfig {
        fixtures: false,
        ..FakeConfig::default()
    })
    .await;
    // Five events; newest first in Stripe's order: e5 .. e1. e0 is older than the window.
    for (i, created) in [
        (0, NOW - 4000),
        (1, NOW - 900),
        (2, NOW - 800),
        (3, NOW - 700),
        (4, NOW - 600),
        (5, NOW - 500),
    ] {
        fake.insert(
            Resource::Events,
            event(
                &format!("evt_DT7cScript{i:02}"),
                created,
                "invoice.paid",
                &invoice_object(&format!("in_DT7cScript{i:02}")),
            ),
        );
    }
    // A type the stream does not ask for.
    fake.insert(
        Resource::Events,
        event(
            "evt_DT7cOther01",
            NOW - 450,
            "payout.paid",
            &json!({"id": "po_1", "object": "payout"}),
        ),
    );
    let mut s = settings(&fake.base_url());
    s.page_size = 2;
    (fake, world(s))
}

#[tokio::test]
async fn incremental_forwards_events_page_by_page_and_commits_the_cursor_per_page() {
    let (fake, w) = scripted().await;
    let sync = w.dynamic.sync().unwrap();
    let since = NOW - 1000;
    let ctx = conn_ctx(fake.key(), at(NOW), w.gate.clone());

    // Window: created >= since - 300 = NOW - 1300: events 1..=5 (e0 is older), pages of two.
    let p1 = sync
        .sync(
            &ctx,
            "stripe_event",
            SyncMode::Incremental,
            Some(json!({"since": since})),
            budget(),
        )
        .await
        .unwrap();
    assert!(!p1.done);
    assert_eq!(
        w.events.event_ids(),
        ["evt_DT7cScript05", "evt_DT7cScript04"]
    );
    let list = fake
        .requests()
        .into_iter()
        .find(|r| r.path == "/v1/events")
        .unwrap();
    assert!(
        list.query
            .contains(&("created[gte]".to_owned(), (since - 300).to_string()))
    );
    assert!(list.query.contains(&("limit".to_owned(), "2".to_owned())));
    assert!(
        list.query
            .iter()
            .any(|(k, v)| k == "types[]" && v == "invoice.*")
    );
    assert!(list.query.len() <= 14, "at most 20 types: {:?}", list.query);

    let p2 = sync
        .sync(
            &ctx,
            "stripe_event",
            SyncMode::Incremental,
            p1.cursor.clone(),
            budget(),
        )
        .await
        .unwrap();
    assert!(!p2.done);
    assert_ne!(p1.cursor, p2.cursor, "the cursor moves with each page");
    assert_eq!(
        w.events.event_ids()[2..],
        ["evt_DT7cScript03", "evt_DT7cScript02"]
    );

    let p3 = sync
        .sync(
            &ctx,
            "stripe_event",
            SyncMode::Incremental,
            p2.cursor.clone(),
            budget(),
        )
        .await
        .unwrap();
    assert!(p3.done);
    assert_eq!(w.events.event_ids()[4..], ["evt_DT7cScript01"]);
    // The resting cursor is the run's start; the next run reads from there minus 300.
    assert_eq!(cursor_since(&p3.cursor), NOW);
    for s in w.events.seen() {
        let Seen::Event(_, via) = s else { panic!() };
        assert_eq!(via, EventVia::GapFill);
    }
    assert!(!w.events.event_ids().contains(&"evt_DT7cOther01".to_owned()));
}

#[tokio::test]
async fn a_failed_forward_leaves_the_cursor_where_it_was() {
    let (fake, w) = scripted().await;
    w.events.fail_from(1);
    let ctx = conn_ctx(fake.key(), at(NOW), w.gate.clone());
    let err = w
        .dynamic
        .sync()
        .unwrap()
        .sync(
            &ctx,
            "stripe_event",
            SyncMode::Incremental,
            Some(json!({"since": NOW - 1000})),
            budget(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::Transient(_)), "{err:?}");
    assert_eq!(w.events.event_ids(), ["evt_DT7cScript05"]);
}

#[tokio::test]
async fn a_cursor_older_than_30_days_calls_gap_exceeded() {
    let (fake, w) = scripted().await;
    let ctx = conn_ctx(fake.key(), at(NOW), w.gate.clone());
    let old = NOW - 31 * 86_400;
    w.dynamic
        .sync()
        .unwrap()
        .sync(
            &ctx,
            "stripe_event",
            SyncMode::Incremental,
            Some(json!({"since": old})),
            budget(),
        )
        .await
        .unwrap();
    let gaps: Vec<Timestamp> = w
        .events
        .seen()
        .into_iter()
        .filter_map(|s| match s {
            Seen::Gap(t) => Some(t),
            Seen::Event(..) => None,
        })
        .collect();
    assert_eq!(gaps, [at(old)]);

    // 29 days is within the retention.
    let (fake, w) = scripted().await;
    let ctx = conn_ctx(fake.key(), at(NOW), w.gate.clone());
    w.dynamic
        .sync()
        .unwrap()
        .sync(
            &ctx,
            "stripe_event",
            SyncMode::Incremental,
            Some(json!({"since": NOW - 29 * 86_400})),
            budget(),
        )
        .await
        .unwrap();
    assert!(w.events.seen().iter().all(|s| matches!(s, Seen::Event(..))));
}
