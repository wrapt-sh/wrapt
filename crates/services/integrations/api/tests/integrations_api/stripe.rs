//! The Stripe domain traits' DTOs and null objects (DT7c C1, plan D4).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::ConnectionInfo;
use wrapt_integrations_api::stripe::{
    EventVia, NoStripeApi, NoStripeEvents, RateProfile, StripeApiError, StripeEventEnvelope,
    StripeListParams, StripeObjectKind, StripePage, StripeRaw,
};
use wrapt_integrations_api::{IntegrationsError, StripeApi, StripeEvents};

/// Runs a future that never waits (the null objects answer at once); the API crate has no async
/// runtime (ADR-0002).
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let mut cx = Context::from_waker(Waker::noop());
    let mut future = std::pin::pin!(future);
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("a null object does not wait"),
    }
}

fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(v: &T) {
    let text = serde_json::to_string(v).unwrap();
    let back: T = serde_json::from_str(&text).unwrap();
    assert_eq!(&back, v, "{text}");
}

fn at(secs: i64) -> Timestamp {
    Timestamp::from_microsecond(secs * 1_000_000).unwrap()
}

fn raw() -> StripeRaw {
    StripeRaw {
        bytes: Bytes::from_static(b" {\"id\":\"cus_DT7cAcme01\",\"object\":\"customer\"}\n"),
        id: "cus_DT7cAcme01".to_owned(),
        object: "customer".to_owned(),
        fetched_at: at(1_793_102_400),
        api_version: "2024-11-20.acacia".to_owned(),
        request_id: Some("req_DT7c01".to_owned()),
    }
}

fn envelope() -> StripeEventEnvelope {
    StripeEventEnvelope {
        id: "evt_DT7cInvoicePaid01".to_owned(),
        event_type: "invoice.paid".to_owned(),
        created: at(1_793_102_000),
        object_type: "invoice".to_owned(),
        object_id: "in_DT7cAcme01".to_owned(),
        customer_id: Some("cus_DT7cAcme01".to_owned()),
        data_object: Bytes::from_static(b"{\"id\":\"in_DT7cAcme01\"}"),
        raw: Bytes::from_static(b"{\"id\":\"evt_DT7cInvoicePaid01\"}"),
    }
}

fn connection() -> ConnectionInfo {
    ConnectionInfo {
        id: ConnectionId::new(),
        provider: "stripe".to_owned(),
        scope_kind: ScopeKind::Org,
        external_account_id: "acct_DT7cAcme0001".to_owned(),
        owner_user_id: None,
        status: Status::Active,
        config: json!({}),
        metadata: json!({}),
        granted_scopes: vec![],
    }
}

fn cx() -> Ctx {
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(at(1_793_102_400)));
    Ctx::system("test", clock)
}

#[test]
fn dtos_round_trip_through_serde() {
    round_trip(&raw());
    round_trip(&envelope());
    round_trip(&StripePage {
        items: vec![raw()],
        has_more: true,
    });
    round_trip(&EventVia::Webhook {
        delivery_id: "0192f7a0-0000-7000-8000-000000000001".to_owned(),
    });
    round_trip(&EventVia::GapFill);
    round_trip(&StripeListParams {
        limit: Some(50),
        starting_after: Some("cus_DT7cAcme01".to_owned()),
        created_gte: Some(10),
        created_lt: Some(20),
        extra: vec![("status".to_owned(), "all".to_owned())],
    });
    for kind in StripeObjectKind::ALL {
        round_trip(&kind);
        assert_eq!(StripeObjectKind::parse(kind.as_str()), Some(kind));
    }
    round_trip(&RateProfile::Backfill);
    round_trip(&RateProfile::Steady);
}

#[test]
fn raw_bytes_survive_the_wire_exactly() {
    let original = raw();
    let back: StripeRaw = serde_json::from_str(&serde_json::to_string(&original).unwrap()).unwrap();
    assert_eq!(back.bytes, original.bytes);
}

#[test]
fn kinds_use_stripes_object_names() {
    assert_eq!(StripeObjectKind::Customer.as_str(), "customer");
    assert_eq!(
        StripeObjectKind::CheckoutSession.as_str(),
        "checkout.session"
    );
    assert_eq!(StripeObjectKind::CreditNote.as_str(), "credit_note");
    assert_eq!(StripeObjectKind::parse("nonsense"), None);
}

#[test]
fn null_stripe_api_is_unavailable() {
    block_on(null_stripe_api());
}

async fn null_stripe_api() {
    let api = NoStripeApi;
    let id = ConnectionId::new();
    assert_eq!(
        api.retrieve(&cx(), id, StripeObjectKind::Customer, "cus_1", &[])
            .await
            .unwrap_err(),
        StripeApiError::Unavailable
    );
    assert_eq!(
        api.list_page(
            &cx(),
            id,
            StripeObjectKind::Invoice,
            StripeListParams::default(),
            RateProfile::Steady
        )
        .await
        .unwrap_err(),
        StripeApiError::Unavailable
    );
    assert_eq!(
        api.invoice_lines_page(&cx(), id, "in_1", None)
            .await
            .unwrap_err(),
        StripeApiError::Unavailable
    );
    assert_eq!(
        api.subscription_items_page(&cx(), id, "sub_1", None)
            .await
            .unwrap_err(),
        StripeApiError::Unavailable
    );
    assert_eq!(
        api.refunds_for_charge_page(&cx(), id, "ch_1", None)
            .await
            .unwrap_err(),
        StripeApiError::Unavailable
    );
}

#[test]
fn null_stripe_events_is_unavailable() {
    block_on(null_stripe_events());
}

async fn null_stripe_events() {
    let events = NoStripeEvents;
    assert_eq!(
        events
            .event(&cx(), &connection(), envelope(), EventVia::GapFill)
            .await
            .unwrap_err(),
        IntegrationsError::Unavailable
    );
    assert_eq!(
        events
            .gap_exceeded(&cx(), &connection(), at(1))
            .await
            .unwrap_err(),
        IntegrationsError::Unavailable
    );
}

#[test]
fn api_errors_carry_no_provider_text() {
    let rate = StripeApiError::RateLimited {
        retry_after: Duration::from_secs(3),
    };
    assert!(rate.to_string().contains("3s"));
    let perm = StripeApiError::Permanent {
        code: "resource_missing".to_owned(),
    };
    assert_eq!(perm.to_string(), "permanent failure `resource_missing`");
}
