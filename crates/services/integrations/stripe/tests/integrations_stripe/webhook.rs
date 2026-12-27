//! Stripe webhook verification (DT7a D10, D11): signature vectors made with the official
//! library, property tests, the timestamp tolerance, secret rolls and the mapping from a Stripe
//! event to the SDK's `Delivery`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http::{HeaderMap, HeaderValue};
use proptest::prelude::*;
use secrecy::SecretString;
use serde_json::{Value, json};
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    CallGate, CallOutcome, ConnCtx, ConnectionInfo, ConnectorError, Delivery, Handled, RawRequest,
    StoredDelivery, TokenSource, Verified, VerifyError, WebhookSource,
};
use wrapt_integrations_stripe::{
    DEFAULT_TOLERANCE, IgnoreDeliveries, SignatureError, StripeWebhooks, sign, verify_signature,
};

const VECTORS: &str = include_str!("../../fixtures/signatures/vectors.json");

fn secret(s: &str) -> SecretString {
    SecretString::from(s.to_owned())
}

fn secrets(list: &[&str]) -> Vec<SecretString> {
    list.iter().map(|s| secret(s)).collect()
}

fn at(secs: i64) -> Timestamp {
    Timestamp::from_microsecond(secs * 1_000_000).unwrap()
}

fn tolerance() -> Duration {
    Duration::from_secs(300)
}

fn kind(r: &Result<i64, SignatureError>) -> &'static str {
    match r {
        Ok(_) => "ok",
        Err(SignatureError::BadSignature) => "bad_signature",
        Err(SignatureError::Malformed(_)) => "malformed",
    }
}

// ---------------------------------------------------------------------------------------------
// Vectors

#[test]
fn every_vector_has_its_expected_outcome() {
    let file: Value = serde_json::from_str(VECTORS).unwrap();
    let vectors = file["vectors"].as_array().unwrap();
    assert!(vectors.len() >= 20, "the vector file is unexpectedly short");
    assert_eq!(file["tolerance_secs"], 300);
    for v in vectors {
        let name = v["name"].as_str().unwrap();
        let list: Vec<SecretString> = v["secrets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| secret(s.as_str().unwrap()))
            .collect();
        let result = verify_signature(
            v["header"].as_str().unwrap(),
            v["body"].as_str().unwrap().as_bytes(),
            &list,
            at(v["now"].as_i64().unwrap()),
            tolerance(),
        );
        assert_eq!(
            kind(&result),
            v["expected"].as_str().unwrap(),
            "vector {name:?}"
        );
    }
}

#[test]
fn vectors_cover_the_required_cases() {
    let file: Value = serde_json::from_str(VECTORS).unwrap();
    let names: Vec<&str> = file["vectors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    for needle in [
        "valid single secret",
        "roll: signed by the old secret",
        "roll: signed by the new secret",
        "several v1",
        "v0 only",
        "tampered body",
        "wrong secret",
        "expired",
        "future",
        "no t",
        "two t",
        "non-hex v1",
        "too short",
        "empty header",
    ] {
        assert!(
            names.iter().any(|n| n.contains(needle)),
            "no vector for {needle:?}"
        );
    }
}

#[test]
fn a_verified_signature_returns_its_timestamp() {
    let body = b"{}";
    let header = sign("whsec_x", body, 1_700_000_000);
    let t = verify_signature(
        &header,
        body,
        &secrets(&["whsec_x"]),
        at(1_700_000_000),
        tolerance(),
    );
    assert_eq!(t, Ok(1_700_000_000));
}

// ---------------------------------------------------------------------------------------------
// Tolerance, secrets

#[test]
fn tolerance_is_checked_in_both_directions() {
    let body = b"{\"a\":1}";
    let s = secrets(&["whsec_tol"]);
    let now = 1_700_000_000;
    for (offset, expected) in [
        (-300, "ok"),
        (-301, "bad_signature"),
        (0, "ok"),
        (300, "ok"),
        (301, "bad_signature"),
        (-3600, "bad_signature"),
        (3600, "bad_signature"),
    ] {
        let header = sign("whsec_tol", body, now + offset);
        let r = verify_signature(&header, body, &s, at(now), tolerance());
        assert_eq!(kind(&r), expected, "offset {offset}");
    }
}

#[test]
fn the_clock_moves_the_window() {
    let body = b"{}";
    let s = secrets(&["whsec_clock"]);
    let clock = ManualClock::new(at(1_700_000_000));
    let header = sign("whsec_clock", body, 1_700_000_000);
    assert!(verify_signature(&header, body, &s, clock.now(), tolerance()).is_ok());
    clock.advance(jiff::SignedDuration::from_secs(301));
    assert_eq!(
        verify_signature(&header, body, &s, clock.now(), tolerance()),
        Err(SignatureError::BadSignature)
    );
}

#[test]
fn an_empty_secret_list_is_a_bad_signature() {
    let header = sign("whsec_a", b"{}", 1_700_000_000);
    assert_eq!(
        verify_signature(&header, b"{}", &[], at(1_700_000_000), tolerance()),
        Err(SignatureError::BadSignature)
    );
}

#[test]
fn an_empty_secret_never_verifies_a_signature_by_a_real_one() {
    let header = sign("whsec_real", b"{}", 1_700_000_000);
    let s = secrets(&[""]);
    assert_eq!(
        verify_signature(&header, b"{}", &s, at(1_700_000_000), tolerance()),
        Err(SignatureError::BadSignature)
    );
}

#[test]
fn a_roll_verifies_with_either_secret_and_with_two_signatures() {
    let body = b"{\"roll\":true}";
    let t = 1_700_000_000;
    let old = "whsec_old";
    let new = "whsec_new";
    let both = secrets(&[old, new]);
    let now = at(t);
    // The delivery was signed by only one of them.
    assert!(verify_signature(&sign(old, body, t), body, &both, now, tolerance()).is_ok());
    assert!(verify_signature(&sign(new, body, t), body, &both, now, tolerance()).is_ok());
    // Stripe signs with both during a roll: two `v1` in one header.
    let sig_old = sign(old, body, t).split_once(",v1=").unwrap().1.to_owned();
    let sig_new = sign(new, body, t).split_once(",v1=").unwrap().1.to_owned();
    let header = format!("t={t},v1={sig_old},v1={sig_new}");
    for only in [&secrets(&[old]), &secrets(&[new]), &both] {
        assert!(verify_signature(&header, body, only, now, tolerance()).is_ok());
    }
    assert_eq!(
        verify_signature(&header, body, &secrets(&["whsec_other"]), now, tolerance()),
        Err(SignatureError::BadSignature)
    );
}

#[test]
fn v0_signatures_are_ignored_beside_a_valid_v1() {
    let body = b"{}";
    let t = 1_700_000_000;
    let v1 = sign("whsec_v0", body, t)
        .split_once(",v1=")
        .unwrap()
        .1
        .to_owned();
    let header = format!("t={t},v0={},v1={v1}", "a".repeat(64));
    assert!(verify_signature(&header, body, &secrets(&["whsec_v0"]), at(t), tolerance()).is_ok());
}

// ---------------------------------------------------------------------------------------------
// Properties

fn arb_secret() -> impl Strategy<Value = String> {
    "whsec_[A-Za-z0-9]{8,40}"
}

proptest! {
    #[test]
    fn any_body_and_secret_set_containing_the_signer_verifies(
        body in proptest::collection::vec(any::<u8>(), 0..256),
        others in proptest::collection::vec(arb_secret(), 0..3),
        signer in arb_secret(),
        position in 0usize..4,
        t in 1_000_000_000i64..2_000_000_000,
    ) {
        let header = sign(&signer, &body, t);
        let mut all = others;
        let at_pos = position.min(all.len());
        all.insert(at_pos, signer);
        let list: Vec<SecretString> = all.iter().map(|s| secret(s)).collect();
        prop_assert_eq!(verify_signature(&header, &body, &list, at(t), tolerance()), Ok(t));
        // Secret order does not matter.
        let reversed: Vec<SecretString> = all.iter().rev().map(|s| secret(s)).collect();
        prop_assert_eq!(verify_signature(&header, &body, &reversed, at(t), tolerance()), Ok(t));
    }

    #[test]
    fn any_flipped_body_byte_fails(
        body in proptest::collection::vec(any::<u8>(), 1..256),
        index in any::<prop::sample::Index>(),
        mask in 1u8..=255,
        signer in arb_secret(),
    ) {
        let t = 1_700_000_000;
        let header = sign(&signer, &body, t);
        let mut tampered = body.clone();
        let i = index.index(body.len());
        tampered[i] ^= mask;
        let r = verify_signature(&header, &tampered, &[secret(&signer)], at(t), tolerance());
        prop_assert_eq!(r, Err(SignatureError::BadSignature));
    }

    #[test]
    fn any_changed_signature_character_fails(
        body in proptest::collection::vec(any::<u8>(), 0..64),
        index in 0usize..64,
        signer in arb_secret(),
    ) {
        let t = 1_700_000_000;
        let header = sign(&signer, &body, t);
        let (head, sig) = header.split_once("v1=").unwrap();
        let mut chars: Vec<char> = sig.chars().collect();
        chars[index] = if chars[index] == '0' { '1' } else { '0' };
        let changed = format!("{head}v1={}", chars.into_iter().collect::<String>());
        let r = verify_signature(&changed, &body, &[secret(&signer)], at(t), tolerance());
        prop_assert_eq!(r, Err(SignatureError::BadSignature));
    }

    #[test]
    fn arbitrary_headers_never_panic(header in ".{0,200}", body in proptest::collection::vec(any::<u8>(), 0..16)) {
        let _ = verify_signature(&header, &body, &[secret("whsec_p")], at(1_700_000_000), tolerance());
    }
}

// ---------------------------------------------------------------------------------------------
// StripeWebhooks::verify

const T: i64 = 1_700_000_000;
const SECRET: &str = "whsec_DT7aFixtureSecretA0000000000000000";
/// The fixture event id (a constant: a `dedupe_key = "evt_…"` literal looks like a secret to gitleaks).
const EVENT_ID: &str = "evt_DT7aFixture0001";

fn webhooks() -> (StripeWebhooks, Arc<ManualClock>) {
    let clock = Arc::new(ManualClock::new(at(T)));
    (
        StripeWebhooks::new(clock.clone(), Arc::new(IgnoreDeliveries)),
        clock,
    )
}

fn request(body: &str, header: Option<&str>) -> RawRequest {
    let mut headers = HeaderMap::new();
    if let Some(h) = header {
        headers.insert("stripe-signature", HeaderValue::from_str(h).unwrap());
    }
    RawRequest {
        headers,
        body: Bytes::from(body.to_owned()),
    }
}

fn signed_request(body: &Value) -> RawRequest {
    let body = body.to_string();
    let header = sign(SECRET, body.as_bytes(), T);
    request(&body, Some(&header))
}

fn delivery(body: &Value) -> Delivery {
    let (hooks, _) = webhooks();
    match hooks
        .verify(&signed_request(body), &[secret(SECRET)])
        .unwrap()
    {
        Verified::Delivery(d) => d,
        Verified::Handshake(_) => panic!("Stripe has no handshake"),
    }
}

fn verify_err(body: &Value) -> VerifyError {
    let (hooks, _) = webhooks();
    hooks
        .verify(&signed_request(body), &[secret(SECRET)])
        .unwrap_err()
}

fn event(kind: &str, object: &Value) -> Value {
    json!({"id": EVENT_ID, "object": "event", "type": kind, "created": T,
           "livemode": false, "data": {"object": object}})
}

#[test]
fn a_customer_event_is_ordered_by_the_customer() {
    let obj = json!({"id": "cus_DT7aFixture0001", "object": "customer", "email": "jane.roe@acme.example"});
    let body = event("customer.updated", &obj);
    let d = delivery(&body);
    assert_eq!(d.dedupe_key, EVENT_ID);
    assert_eq!(d.event_type, "customer.updated");
    assert_eq!(d.resource_id, "customer:cus_DT7aFixture0001");
    assert_eq!(d.account_id, None);
    assert!(
        d.headers.is_empty(),
        "no header is kept, the signature least of all"
    );
    assert_eq!(d.payload, body);
}

#[test]
fn an_invoice_event_is_ordered_by_its_customer_string() {
    let obj =
        json!({"id": "in_DT7aFixture0001", "object": "invoice", "customer": "cus_DT7aFixture0002"});
    let d = delivery(&event("invoice.paid", &obj));
    assert_eq!(d.event_type, "invoice.paid");
    assert_eq!(d.resource_id, "customer:cus_DT7aFixture0002");
}

#[test]
fn an_expanded_customer_object_gives_its_id() {
    let obj = json!({"id": "sub_DT7aFixture0001", "object": "subscription",
                     "customer": {"id": "cus_DT7aFixture0003", "object": "customer"}});
    let d = delivery(&event("customer.subscription.updated", &obj));
    assert_eq!(d.resource_id, "customer:cus_DT7aFixture0003");
}

#[test]
fn an_event_without_a_customer_uses_the_object_and_its_id() {
    let obj = json!({"id": "prod_DT7aFixture0001", "object": "product"});
    let d = delivery(&event("product.updated", &obj));
    assert_eq!(d.resource_id, "product:prod_DT7aFixture0001");
    // A null customer is no customer.
    let obj = json!({"id": "ch_DT7aFixture0001", "object": "charge", "customer": null});
    assert_eq!(
        delivery(&event("charge.failed", &obj)).resource_id,
        "charge:ch_DT7aFixture0001"
    );
}

#[test]
fn a_connect_event_carries_its_account() {
    let mut body = event(
        "customer.created",
        &json!({"id": "cus_DT7aFixture0004", "object": "customer"}),
    );
    body["account"] = json!("acct_DT7aFixture0001");
    let d = delivery(&body);
    assert_eq!(d.account_id.as_deref(), Some("acct_DT7aFixture0001"));
}

#[test]
fn a_request_without_the_header_is_refused() {
    let (hooks, _) = webhooks();
    let err = hooks
        .verify(&request("{}", None), &[secret(SECRET)])
        .unwrap_err();
    assert_eq!(err, VerifyError::MissingHeader("stripe-signature"));
}

#[test]
fn a_bad_signature_is_refused_before_the_body_is_read() {
    let (hooks, _) = webhooks();
    let body = event(
        "customer.created",
        &json!({"id": "cus_1", "object": "customer"}),
    )
    .to_string();
    let header = sign("whsec_other", body.as_bytes(), T);
    let err = hooks
        .verify(&request(&body, Some(&header)), &[secret(SECRET)])
        .unwrap_err();
    assert_eq!(err, VerifyError::BadSignature);
    // Not even JSON: still a bad signature, not a malformed body.
    let err = hooks
        .verify(&request("not json", Some(&header)), &[secret(SECRET)])
        .unwrap_err();
    assert_eq!(err, VerifyError::BadSignature);
}

#[test]
fn a_malformed_header_is_malformed() {
    let (hooks, _) = webhooks();
    let err = hooks
        .verify(&request("{}", Some("v1=abc")), &[secret(SECRET)])
        .unwrap_err();
    assert!(matches!(err, VerifyError::Malformed(_)), "{err:?}");
}

#[test]
fn the_injected_clock_and_tolerance_decide() {
    let (hooks, clock) = webhooks();
    let req = signed_request(&event(
        "customer.created",
        &json!({"id": "cus_1", "object": "customer"}),
    ));
    assert!(hooks.verify(&req, &[secret(SECRET)]).is_ok());
    clock.advance(jiff::SignedDuration::from_secs(301));
    assert_eq!(
        hooks.verify(&req, &[secret(SECRET)]).unwrap_err(),
        VerifyError::BadSignature
    );
    let wide = StripeWebhooks::new(clock.clone(), Arc::new(IgnoreDeliveries))
        .with_tolerance(Duration::from_secs(600));
    assert!(wide.verify(&req, &[secret(SECRET)]).is_ok());
    assert_eq!(DEFAULT_TOLERANCE, Duration::from_secs(300));
}

#[test]
fn a_signed_body_that_is_not_json_is_malformed() {
    let (hooks, _) = webhooks();
    let body = "this is not json";
    let req = request(body, Some(&sign(SECRET, body.as_bytes(), T)));
    assert!(matches!(
        hooks.verify(&req, &[secret(SECRET)]).unwrap_err(),
        VerifyError::Malformed(_)
    ));
}

#[test]
fn a_signed_body_that_is_not_an_event_is_malformed() {
    let good = event(
        "customer.created",
        &json!({"id": "cus_1", "object": "customer"}),
    );
    let mut not_event = good.clone();
    not_event["object"] = json!("customer");
    let mut bad_id = good.clone();
    bad_id["id"] = json!("cus_DT7aFixture0001");
    let mut no_id = good.clone();
    no_id.as_object_mut().unwrap().remove("id");
    let mut no_type = good.clone();
    no_type.as_object_mut().unwrap().remove("type");
    let mut type_not_string = good.clone();
    type_not_string["type"] = json!(7);
    let mut no_data = good.clone();
    no_data.as_object_mut().unwrap().remove("data");
    let mut no_object = good.clone();
    no_object["data"] = json!({});
    let mut object_not_map = good.clone();
    object_not_map["data"] = json!({"object": "cus_1"});
    for (name, body) in [
        ("object is not event", not_event),
        ("id is not evt_", bad_id),
        ("no id", no_id),
        ("no type", no_type),
        ("type is not a string", type_not_string),
        ("no data", no_data),
        ("no data.object", no_object),
        ("data.object is not an object", object_not_map),
        ("body is an array", json!([1, 2])),
    ] {
        assert!(
            matches!(verify_err(&body), VerifyError::Malformed(_)),
            "{name}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// handle

struct NoTokens;

#[async_trait]
impl TokenSource for NoTokens {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Err(ConnectorError::NotFound)
    }
    async fn rejected(&self, _used: &SecretString) {}
}

struct OpenGate;

#[async_trait]
impl CallGate for OpenGate {
    async fn admit(&self, _key: &str, _per_minute: u32) -> Result<(), ConnectorError> {
        Ok(())
    }
    async fn record(&self, _outcome: CallOutcome) {}
}

fn conn_ctx() -> ConnCtx {
    ConnCtx {
        connection: ConnectionInfo {
            id: ConnectionId::new(),
            provider: "stripe".to_owned(),
            scope_kind: ScopeKind::Org,
            external_account_id: "acct_DT7aFixture0001".to_owned(),
            owner_user_id: None,
            status: Status::Active,
            config: json!({}),
            metadata: json!({}),
            granted_scopes: vec![],
        },
        tokens: Arc::new(NoTokens),
        gate: Arc::new(OpenGate),
        now: at(T),
    }
}

#[tokio::test]
async fn handle_with_the_default_handler_ignores() {
    let (hooks, _) = webhooks();
    let stored = StoredDelivery {
        id: uuid::Uuid::now_v7(),
        provider: "stripe".to_owned(),
        connection_id: ConnectionId::new(),
        event_type: "customer.created".to_owned(),
        dedupe_key: EVENT_ID.to_owned(),
        resource_id: "customer:cus_DT7aFixture0001".to_owned(),
        headers: json!({}),
        payload: json!({}),
    };
    let handled = hooks.handle(&conn_ctx(), &stored).await.unwrap();
    assert_eq!(handled, Handled::Ignored("no_handler"));
}
