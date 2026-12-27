//! Stripe webhooks (ADR-0074 section 5, ADR-0015 "Webhook ingress"): `Stripe-Signature`
//! verification and [`StripeWebhooks`], the SDK's [`WebhookSource`] for Stripe events.
//!
//! * [`verify_signature`] checks the header against **every** active secret and **every** `v1`
//!   signature, compares in constant time without an early exit (a secret roll keeps two secrets
//!   active, and Stripe signs with both for 24 hours), then checks the timestamp against a
//!   tolerance in both directions.
//! * [`StripeWebhooks`] parses a verified body into the SDK's [`Delivery`]. The ordering key is
//!   the customer: `resource_id` is `customer:<id>`, or `<object>:<id>` for events without one.
//!   Handling is delegated to a [`StripeDeliveryHandler`]; Revenue's (fetch on notify) is DT7c's.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_integrations_api::sdk::{
    ConnCtx, ConnectorError, Delivery, Handled, RawRequest, StoredDelivery, Verified, VerifyError,
    WebhookSource,
};

/// The default timestamp tolerance, the one Stripe's libraries use.
pub const DEFAULT_TOLERANCE: Duration = Duration::from_secs(300);

/// The header that carries the signature (lower case: `http` header names are).
const SIGNATURE_HEADER: &str = "stripe-signature";

/// Why a `Stripe-Signature` header is refused. Neither variant carries any request content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignatureError {
    /// The header is not `t=<seconds>,v1=<64 hex>[,v1=...][,v0=...]` (401 or 400 by the caller).
    #[error("malformed signature header: {0}")]
    Malformed(&'static str),
    /// No secret produces any of the signatures, the timestamp is outside the tolerance, or no
    /// secret is active.
    #[error("bad signature")]
    BadSignature,
}

type HmacSha256 = Hmac<Sha256>;

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

/// 64 lower-case hex characters to 32 bytes.
fn decode_signature(s: &str) -> Option<[u8; 32]> {
    let bytes = s.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0_u8; 32];
    let (pairs, _) = bytes.as_chunks::<2>();
    for (slot, pair) in out.iter_mut().zip(pairs) {
        *slot = hex_value(pair[0])? << 4 | hex_value(pair[1])?;
    }
    Some(out)
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

/// HMAC-SHA256 over `"{t}." || body`, keyed with the secret's bytes.
fn mac(secret: &[u8], t: i64, body: &[u8]) -> [u8; 32] {
    // HMAC accepts keys of any length: `new_from_slice` cannot fail.
    let Ok(mut mac) = HmacSha256::new_from_slice(secret) else {
        return [0; 32];
    };
    mac.update(t.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    mac.finalize().into_bytes().into()
}

/// Builds a `Stripe-Signature` header (`t=<t>,v1=<hex>`) for tests and the fake.
#[must_use]
pub fn sign(secret: &str, body: &[u8], t: i64) -> String {
    format!("t={t},v1={}", encode_hex(&mac(secret.as_bytes(), t, body)))
}

/// A parsed header.
struct ParsedHeader {
    t: i64,
    v1: Vec<[u8; 32]>,
}

fn parse_header(header: &str) -> Result<ParsedHeader, SignatureError> {
    let mut t = None;
    let mut v1 = Vec::new();
    for pair in header.split(',') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(SignatureError::Malformed("a pair without `=`"));
        };
        match key {
            "t" => {
                if t.is_some() {
                    return Err(SignatureError::Malformed("more than one `t`"));
                }
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(SignatureError::Malformed("`t` is not a number of seconds"));
                }
                t = Some(
                    value
                        .parse::<i64>()
                        .map_err(|_| SignatureError::Malformed("`t` is out of range"))?,
                );
            }
            "v1" => v1.push(decode_signature(value).ok_or(SignatureError::Malformed(
                "`v1` is not 64 lower-case hex characters",
            ))?),
            // `v0` (Stripe's test-mode legacy scheme) and any future scheme are ignored.
            _ => {}
        }
    }
    let t = t.ok_or(SignatureError::Malformed("no `t`"))?;
    if v1.is_empty() {
        return Err(SignatureError::Malformed("no `v1` signature"));
    }
    Ok(ParsedHeader { t, v1 })
}

/// Verifies a `Stripe-Signature` header and returns its timestamp (Unix seconds).
///
/// Every secret is compared with every `v1` signature and the results are accumulated with
/// `subtle`, so the time taken does not depend on which one matched. An empty secret is not
/// active (its signature would be trivially forgeable) and an empty list matches nothing. The
/// timestamp must be within `tolerance` of `now` in either direction.
///
/// # Errors
/// [`SignatureError::Malformed`] for a header that is not Stripe's format;
/// [`SignatureError::BadSignature`] for a mismatch, a timestamp outside the tolerance, or no
/// active secret.
pub fn verify_signature(
    header: &str,
    body: &[u8],
    secrets: &[SecretString],
    now: Timestamp,
    tolerance: Duration,
) -> Result<i64, SignatureError> {
    let parsed = parse_header(header)?;
    let mut matched = subtle::Choice::from(0);
    for secret in secrets {
        let key = secret.expose_secret().as_bytes();
        let usable = subtle::Choice::from(u8::from(!key.is_empty()));
        let expected = mac(key, parsed.t, body);
        for provided in &parsed.v1 {
            matched |= usable & expected.ct_eq(provided);
        }
    }
    if !bool::from(matched) {
        return Err(SignatureError::BadSignature);
    }
    let age = i128::from(now.as_jiff().as_second()) - i128::from(parsed.t);
    if age.unsigned_abs() > u128::from(tolerance.as_secs()) {
        return Err(SignatureError::BadSignature);
    }
    Ok(parsed.t)
}

/// Handles a stored Stripe delivery. Revenue's implementation (fetch the changed objects from
/// Stripe, DT7c) is injected into [`StripeWebhooks`].
#[async_trait]
pub trait StripeDeliveryHandler: Send + Sync {
    /// Turns a stored delivery into items and lifecycle changes.
    ///
    /// # Errors
    /// As any connector call.
    async fn handle(&self, cx: &ConnCtx, d: &StoredDelivery) -> Result<Handled, ConnectorError>;
}

/// The handler that does nothing: every delivery is `Ignored("no_handler")`.
#[derive(Debug, Clone, Copy, Default)]
pub struct IgnoreDeliveries;

#[async_trait]
impl StripeDeliveryHandler for IgnoreDeliveries {
    async fn handle(&self, _cx: &ConnCtx, _d: &StoredDelivery) -> Result<Handled, ConnectorError> {
        Ok(Handled::Ignored("no_handler"))
    }
}

/// Stripe events as the SDK's [`WebhookSource`].
#[derive(Clone)]
pub struct StripeWebhooks {
    clock: Arc<dyn Clock>,
    tolerance: Duration,
    handler: Arc<dyn StripeDeliveryHandler>,
}

impl fmt::Debug for StripeWebhooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StripeWebhooks")
            .field("tolerance", &self.tolerance)
            .finish_non_exhaustive()
    }
}

impl StripeWebhooks {
    /// Verifies against `clock` with the default 300 s tolerance and hands stored deliveries to
    /// `handler`.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>, handler: Arc<dyn StripeDeliveryHandler>) -> Self {
        Self {
            clock,
            tolerance: DEFAULT_TOLERANCE,
            handler,
        }
    }

    /// Replaces the timestamp tolerance.
    #[must_use]
    pub fn with_tolerance(mut self, tolerance: Duration) -> Self {
        self.tolerance = tolerance;
        self
    }
}

fn malformed(what: &str) -> VerifyError {
    VerifyError::Malformed(what.to_owned())
}

fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// The second part of the ordering key `(stripe, customer)` (ADR-0074 section 5).
fn resource_id(object: &Value) -> Result<String, VerifyError> {
    let kind = non_empty_str(object.get("object"));
    let id = non_empty_str(object.get("id"));
    if kind == Some("customer")
        && let Some(id) = id
    {
        return Ok(format!("customer:{id}"));
    }
    match object.get("customer") {
        Some(Value::String(s)) if !s.is_empty() => return Ok(format!("customer:{s}")),
        Some(Value::Object(c)) => {
            if let Some(id) = non_empty_str(c.get("id")) {
                return Ok(format!("customer:{id}"));
            }
        }
        _ => {}
    }
    match (kind, id) {
        (Some(kind), Some(id)) => Ok(format!("{kind}:{id}")),
        _ => Err(malformed("`data.object` has no `object` and `id`")),
    }
}

#[async_trait]
impl WebhookSource for StripeWebhooks {
    fn verify(&self, req: &RawRequest, secrets: &[SecretString]) -> Result<Verified, VerifyError> {
        let header = req
            .headers
            .get(SIGNATURE_HEADER)
            .ok_or(VerifyError::MissingHeader(SIGNATURE_HEADER))?
            .to_str()
            .map_err(|_| malformed("the signature header is not text"))?;
        verify_signature(header, &req.body, secrets, self.clock.now(), self.tolerance).map_err(
            |e| match e {
                SignatureError::BadSignature => VerifyError::BadSignature,
                SignatureError::Malformed(why) => {
                    VerifyError::Malformed(format!("signature header: {why}"))
                }
            },
        )?;
        let payload: Value =
            serde_json::from_slice(&req.body).map_err(|_| malformed("the body is not JSON"))?;
        if payload.get("object").and_then(Value::as_str) != Some("event") {
            return Err(malformed("the body is not a Stripe event"));
        }
        let dedupe_key = non_empty_str(payload.get("id"))
            .filter(|id| id.starts_with("evt_"))
            .ok_or_else(|| malformed("the event id is missing or is not `evt_...`"))?
            .to_owned();
        let event_type = non_empty_str(payload.get("type"))
            .ok_or_else(|| malformed("the event has no `type`"))?
            .to_owned();
        let object = payload
            .pointer("/data/object")
            .filter(|o| o.is_object())
            .ok_or_else(|| malformed("the event has no `data.object`"))?;
        let resource_id = resource_id(object)?;
        let account_id = non_empty_str(payload.get("account")).map(str::to_owned);
        Ok(Verified::Delivery(Delivery {
            dedupe_key,
            event_type,
            resource_id,
            account_id,
            headers: BTreeMap::new(),
            payload,
        }))
    }

    async fn handle(&self, cx: &ConnCtx, d: &StoredDelivery) -> Result<Handled, ConnectorError> {
        self.handler.handle(cx, d).await
    }
}
