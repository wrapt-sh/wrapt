//! The `StripeApi` implementation of the connector (DT7c C3, plan D4) against the fake.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::time::Duration;

use common::conn::{at, conn_ctx, settings, system_cx, world};
use serde_json::{Value, json};
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, ManualClock};
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::stripe::{
    RateProfile, StripeApiError, StripeListParams, StripeObjectKind,
};
use wrapt_integrations_stripe::Resource;
use wrapt_integrations_stripe::fake::{DEFAULT_KEY, FakeConfig, FakeStripe, Fault};

const NOW: i64 = 1_793_102_400;

struct Setup {
    fake: FakeStripe,
    w: common::conn::World,
    id: ConnectionId,
}

async fn setup(config: FakeConfig) -> Setup {
    let fake = FakeStripe::start(config).await;
    let w = world(settings(&fake.base_url()));
    let ctx = conn_ctx(fake.key(), at(NOW), w.gate.clone());
    let id = ctx.connection.id;
    w.host.add(ctx);
    Setup { fake, w, id }
}

async fn get_body(fake: &FakeStripe, path: &str) -> Vec<u8> {
    reqwest::Client::new()
        .get(format!("{}{path}", fake.base_url()))
        .bearer_auth(fake.key())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap()
        .to_vec()
}

#[tokio::test]
async fn retrieve_returns_the_bytes_of_the_fakes_body() {
    let s = setup(FakeConfig::default()).await;
    let api = s.w.connector.api();
    let id = s.fake.ids(Resource::Customers)[0].clone();
    let raw = api
        .retrieve(&system_cx(), s.id, StripeObjectKind::Customer, &id, &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        raw.bytes.as_ref(),
        get_body(&s.fake, &format!("/v1/customers/{id}")).await
    );
    assert_eq!(raw.id, id);
    assert_eq!(raw.object, "customer");
    assert_eq!(raw.api_version, "2024-11-20.acacia");
}

#[tokio::test]
async fn retrieve_of_a_missing_object_is_none() {
    let s = setup(FakeConfig::default()).await;
    let got =
        s.w.connector
            .api()
            .retrieve(
                &system_cx(),
                s.id,
                StripeObjectKind::Customer,
                "cus_DT7cNoSuch",
                &[],
            )
            .await
            .unwrap();
    assert!(got.is_none());
}

#[tokio::test]
async fn charges_are_retrieved_with_their_default_expansion() {
    let s = setup(FakeConfig::default()).await;
    let id = s.fake.ids(Resource::Charges)[0].clone();
    let raw =
        s.w.connector
            .api()
            .retrieve(
                &system_cx(),
                s.id,
                StripeObjectKind::Charge,
                &id,
                &["balance_transaction"],
            )
            .await
            .unwrap()
            .unwrap();
    let v: Value = serde_json::from_slice(&raw.bytes).unwrap();
    assert!(v["balance_transaction"].is_object() || v["balance_transaction"].is_null());
    let req = s
        .fake
        .requests()
        .into_iter()
        .find(|r| r.path == format!("/v1/charges/{id}"))
        .unwrap();
    assert!(
        req.query
            .contains(&("expand[]".to_owned(), "balance_transaction".to_owned()))
    );
}

#[tokio::test]
async fn list_pages_follow_starting_after() {
    let s = setup(FakeConfig::default()).await;
    let api = s.w.connector.api();
    let all = s.fake.ids(Resource::Customers);
    assert!(all.len() >= 3, "the fixtures have several customers");
    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let page = api
            .list_page(
                &system_cx(),
                s.id,
                StripeObjectKind::Customer,
                StripeListParams {
                    limit: Some(2),
                    starting_after: after.clone(),
                    ..StripeListParams::default()
                },
                RateProfile::Steady,
            )
            .await
            .unwrap();
        assert!(page.items.len() <= 2);
        seen.extend(page.items.iter().map(|i| i.id.clone()));
        after = page.items.last().map(|i| i.id.clone());
        if !page.has_more {
            break;
        }
    }
    assert_eq!(seen, all);
}

#[tokio::test]
async fn invoice_lines_continue_after_the_last_line() {
    let s = setup(FakeConfig::default()).await;
    let invoice = s.fake.ids(Resource::Invoices)[0].clone();
    let lines: Vec<Value> = (0..105)
        .map(|i| json!({"id": format!("il_DT7c{i:03}"), "object": "line_item", "amount": 100 + i}))
        .collect();
    s.fake.set_invoice_lines(&invoice, lines);
    let api = s.w.connector.api();
    let first = api
        .invoice_lines_page(&system_cx(), s.id, &invoice, None)
        .await
        .unwrap();
    assert_eq!(first.items.len(), 100);
    assert!(first.has_more);
    let second = api
        .invoice_lines_page(
            &system_cx(),
            s.id,
            &invoice,
            first.items.last().map(|i| i.id.as_str()),
        )
        .await
        .unwrap();
    assert_eq!(second.items.len(), 5);
    assert!(!second.has_more);
    assert_eq!(second.items[0].id, "il_DT7c100");
}

#[tokio::test]
async fn subscription_items_and_refunds_are_listed_under_their_parent() {
    let s = setup(FakeConfig::default()).await;
    let api = s.w.connector.api();
    let sub = s.fake.ids(Resource::Subscriptions)[0].clone();
    let items = api
        .subscription_items_page(&system_cx(), s.id, &sub, None)
        .await
        .unwrap();
    for item in &items.items {
        let v: Value = serde_json::from_slice(&item.bytes).unwrap();
        assert_eq!(v["subscription"], sub.as_str());
    }
    let charge = s.fake.ids(Resource::Charges)[0].clone();
    let refunds = api
        .refunds_for_charge_page(&system_cx(), s.id, &charge, None)
        .await
        .unwrap();
    for r in &refunds.items {
        let v: Value = serde_json::from_slice(&r.bytes).unwrap();
        assert_eq!(v["charge"], charge.as_str());
    }
}

#[tokio::test]
async fn rate_limits_surface_as_rate_limited_with_retry_after() {
    let s = setup(FakeConfig::default()).await;
    s.fake.inject(
        "/v1/customers",
        vec![Fault::RateLimited {
            reason: "global-rate".to_owned(),
            retry_after: Duration::from_secs(7),
        }],
    );
    let err =
        s.w.connector
            .api()
            .list_page(
                &system_cx(),
                s.id,
                StripeObjectKind::Customer,
                StripeListParams::default(),
                RateProfile::Steady,
            )
            .await
            .unwrap_err();
    assert_eq!(
        err,
        StripeApiError::RateLimited {
            retry_after: Duration::from_secs(7)
        }
    );
}

#[tokio::test]
async fn a_rejected_key_is_invalid_grant_and_errors_carry_no_provider_text() {
    let s = setup(FakeConfig::default()).await;
    let bad = conn_ctx("sk_test_revoked_0000", at(NOW), s.w.gate.clone());
    let bad_id = bad.connection.id;
    s.w.host.add(bad);
    let err =
        s.w.connector
            .api()
            .retrieve(
                &system_cx(),
                bad_id,
                StripeObjectKind::Customer,
                "cus_1",
                &[],
            )
            .await
            .unwrap_err();
    assert_eq!(err, StripeApiError::InvalidGrant);

    // The fake answers `resource_missing` with a message that names the id it was given.
    let err =
        s.w.connector
            .api()
            .list_page(
                &system_cx(),
                s.id,
                StripeObjectKind::Customer,
                StripeListParams {
                    starting_after: Some("cus_DT7cMessageEcho".to_owned()),
                    ..StripeListParams::default()
                },
                RateProfile::Steady,
            )
            .await
            .unwrap_err();
    let text = format!("{err} {err:?}");
    assert!(!text.contains("No such"), "{text}");
    assert!(!text.contains("MessageEcho"), "{text}");
    assert!(
        matches!(err, StripeApiError::Permanent { ref code, .. } if code == "resource_missing"),
        "{err:?}"
    );
    assert!(!text.contains(DEFAULT_KEY));
}

#[tokio::test]
async fn an_unknown_connection_is_unavailable_and_users_are_forbidden() {
    let s = setup(FakeConfig::default()).await;
    let api = s.w.connector.api();
    assert_eq!(
        api.retrieve(
            &system_cx(),
            ConnectionId::new(),
            StripeObjectKind::Customer,
            "cus_1",
            &[]
        )
        .await
        .unwrap_err(),
        StripeApiError::Unavailable
    );
    let clock: std::sync::Arc<dyn Clock> = std::sync::Arc::new(ManualClock::new(at(NOW)));
    let actor = Actor::User {
        user_id: UserId::new(),
    };
    let principal = Principal::new(actor.user_id(), Role::Admin, PrincipalKind::Session);
    let user: Ctx = Ctx::builder(actor, principal, clock).build().unwrap();
    assert_eq!(
        api.retrieve(&user, s.id, StripeObjectKind::Customer, "cus_1", &[])
            .await
            .unwrap_err(),
        StripeApiError::Forbidden
    );
}

#[tokio::test]
async fn one_limiter_serves_every_call_of_a_connection() {
    let s = setup(FakeConfig::default()).await;
    let api = s.w.connector.api();
    for _ in 0..3 {
        api.retrieve(
            &system_cx(),
            s.id,
            StripeObjectKind::Customer,
            &s.fake.ids(Resource::Customers)[0],
            &[],
        )
        .await
        .unwrap();
    }
    let keys: std::collections::BTreeSet<String> =
        s.w.gate
            .granted()
            .into_iter()
            .map(|a| a.key.rsplit_once(":s").unwrap().0.to_owned())
            .collect();
    assert_eq!(keys, ["stripe:toucan".to_owned()].into());
    assert_eq!(s.w.gate.granted().len(), 3);
}
