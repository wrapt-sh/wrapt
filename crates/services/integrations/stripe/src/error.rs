//! Errors (DT7a D6) with content-free diagnostics.
//!
//! Stripe's `error.message` is free text that can echo submitted values (personal data,
//! ADR-0019), and the core stores connector error messages in job errors, so it is **never
//! kept**. An error carries only the HTTP status and a few fields that are checked against a
//! strict alphabet before they are kept: `type`, `code`, `decline_code`, `param` and Stripe's
//! `Request-Id`. A value that does not match is dropped. No error, log or metric contains the
//! key, a response body or Stripe's message (ADR-0018).

use std::fmt;
use std::time::Duration;

use serde_json::Value;
use wrapt_integrations_api::sdk::ConnectorError;

/// The longest `type`, `code`, `decline_code` and rate-limit reason kept.
const TOKEN_MAX: usize = 64;
/// The longest `param` kept.
const PARAM_MAX: usize = 128;
/// The longest suffix of a `Request-Id` kept.
const REQUEST_ID_MAX: usize = 64;

/// `^[a-z0-9_]{1,64}$`
fn is_token(s: &str) -> bool {
    (1..=TOKEN_MAX).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// `^[a-z0-9_-]{1,64}$`: `Stripe-Rate-Limited-Reason` values such as `global-rate` carry hyphens.
fn is_reason(s: &str) -> bool {
    (1..=TOKEN_MAX).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

/// `^[A-Za-z0-9_\[\]\.]{1,128}$`
fn is_param(s: &str) -> bool {
    (1..=PARAM_MAX).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'[' | b']' | b'.'))
}

/// `^req_[A-Za-z0-9]{1,64}$`
fn is_request_id(s: &str) -> bool {
    s.strip_prefix("req_").is_some_and(|rest| {
        (1..=REQUEST_ID_MAX).contains(&rest.len())
            && rest.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

/// Stripe key and secret prefixes. The alphabets above would let such a value through, so it is
/// refused by its prefix: a key echoed into a field is dropped, not kept.
fn looks_secret(s: &str) -> bool {
    const PREFIXES: [&str; 6] = ["sk_", "rk_", "pk_", "ek_", "whsec_", "client_secret"];
    let lower = s.to_ascii_lowercase();
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn keep(value: Option<&str>, valid: fn(&str) -> bool) -> Option<String> {
    value
        .filter(|v| valid(v) && !looks_secret(v))
        .map(str::to_owned)
}

/// A `Stripe-Rate-Limited-Reason` value kept only when it matches `^[a-z0-9_-]{1,64}$`.
pub(crate) fn valid_reason(reason: Option<&str>) -> Option<String> {
    keep(reason, is_reason)
}

/// A `Request-Id` kept only when it matches `^req_[A-Za-z0-9]{1,64}$`.
pub(crate) fn valid_request_id(id: Option<&str>) -> Option<String> {
    keep(id, is_request_id)
}

/// What is known about a failed call, and nothing else: every field is validated.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diagnostic {
    /// The HTTP status, when the call got an answer.
    pub status: Option<u16>,
    /// Stripe's `error.type` (`invalid_request_error`, `card_error`, ...).
    pub error_type: Option<String>,
    /// Stripe's `error.code` (`resource_missing`, `rate_limit`, ...).
    pub code: Option<String>,
    /// Stripe's `error.decline_code`.
    pub decline_code: Option<String>,
    /// Stripe's `error.param` (the name of the parameter at fault, never its value).
    pub param: Option<String>,
    /// The `Request-Id` response header, which Stripe's support asks for.
    pub request_id: Option<String>,
}

impl Diagnostic {
    /// A diagnostic with a status and, when it is well formed, the `Request-Id`.
    #[must_use]
    pub fn new(status: u16, request_id: Option<&str>) -> Self {
        Self {
            status: Some(status),
            request_id: keep(request_id, is_request_id),
            ..Self::default()
        }
    }

    /// A diagnostic for a request refused before it was sent: `code` is one of the crate's own
    /// static codes.
    #[must_use]
    pub fn local(code: &'static str) -> Self {
        Self {
            code: Some(code.to_owned()),
            ..Self::default()
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        let mut part = |f: &mut fmt::Formatter<'_>, name: &str, value: &dyn fmt::Display| {
            let sep = if first { "" } else { ", " };
            first = false;
            write!(f, "{sep}{name} {value}")
        };
        if let Some(s) = self.status {
            part(f, "status", &s)?;
        }
        if let Some(v) = &self.error_type {
            part(f, "type", v)?;
        }
        if let Some(v) = &self.code {
            part(f, "code", v)?;
        }
        if let Some(v) = &self.decline_code {
            part(f, "decline_code", v)?;
        }
        if let Some(v) = &self.param {
            part(f, "param", v)?;
        }
        if let Some(v) = &self.request_id {
            part(f, "request", v)?;
        }
        if first {
            f.write_str("no details")?;
        }
        Ok(())
    }
}

/// Reads Stripe's error body (`{"error": {"type", "code", "decline_code", "param", "message"}}`)
/// into a [`Diagnostic`]. The `message` is dropped; every other field is kept only when it
/// matches its alphabet; a body that is not that JSON gives a diagnostic with the status only.
#[must_use]
pub fn parse_error_body(status: u16, request_id: Option<&str>, body: &[u8]) -> Diagnostic {
    let mut d = Diagnostic::new(status, request_id);
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(body) else {
        return d;
    };
    let Some(Value::Object(error)) = root.get("error") else {
        return d;
    };
    let field = |name: &str| error.get(name).and_then(Value::as_str);
    d.error_type = keep(field("type"), is_token);
    d.code = keep(field("code"), is_token);
    d.decline_code = keep(field("decline_code"), is_token);
    d.param = keep(field("param"), is_param);
    d
}

/// What can go wrong calling Stripe.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StripeError {
    /// 401: the key is wrong or revoked.
    #[error("stripe rejected the API key ({0})")]
    Unauthorized(Diagnostic),
    /// 403: the restricted key lacks a permission.
    #[error("stripe refused the request: the key lacks a permission ({0})")]
    Forbidden(Diagnostic),
    /// 404 outside `retrieve` (which answers `None`).
    #[error("stripe has no such resource ({0})")]
    NotFound(Diagnostic),
    /// 429 after the in-process retries, or the gate's wait exceeds `max_wait`.
    #[error("stripe rate limit; retry after {retry_after:?}{}", reason_suffix(.reason))]
    RateLimited {
        /// How long to wait.
        retry_after: Duration,
        /// `Stripe-Rate-Limited-Reason`, when well formed.
        reason: Option<String>,
        /// The answer, when there was one.
        diagnostic: Diagnostic,
    },
    /// 5xx, 409 lock timeouts, timeouts and connection errors after the retries. The text is
    /// the kind of failure (`timeout`, `connect`, `http_503`), never a URL or a body.
    #[error("transient stripe failure: {0}")]
    Transient(String),
    /// Any other 4xx (400, 402, idempotency errors) and local validation.
    #[error("stripe request refused ({0})")]
    InvalidRequest(Diagnostic),
    /// A 2xx body that is not the expected JSON. The text names what was expected.
    #[error("unexpected stripe response: {0}")]
    BadResponse(&'static str),
    /// The gate refused the call (the breaker is open, or its own limit).
    #[error(transparent)]
    Gate(ConnectorError),
}

impl From<crate::config::ConfigError> for StripeError {
    /// A refused configuration is a local `invalid_config` (the message never has the key).
    fn from(_: crate::config::ConfigError) -> Self {
        Self::invalid_local("invalid_config")
    }
}

fn reason_suffix(reason: &Option<String>) -> String {
    reason
        .as_ref()
        .map_or_else(String::new, |r| format!(" (reason {r})"))
}

impl StripeError {
    /// A request refused before it was sent, with one of the crate's static codes.
    #[must_use]
    pub fn invalid_local(code: &'static str) -> Self {
        Self::InvalidRequest(Diagnostic::local(code))
    }

    /// A rate limit with a validated reason.
    #[must_use]
    pub fn rate_limited(
        retry_after: Duration,
        reason: Option<&str>,
        diagnostic: Diagnostic,
    ) -> Self {
        Self::RateLimited {
            retry_after,
            reason: valid_reason(reason),
            diagnostic,
        }
    }

    /// Classifies a non-2xx answer by its status (D6); `diagnostic` comes from
    /// [`parse_error_body`].
    #[must_use]
    pub fn from_status(status: u16, diagnostic: Diagnostic) -> Self {
        match status {
            401 => Self::Unauthorized(diagnostic),
            403 => Self::Forbidden(diagnostic),
            404 => Self::NotFound(diagnostic),
            429 => Self::rate_limited(Duration::ZERO, None, diagnostic),
            409 | 500..=599 => Self::Transient(format!("http_{status}")),
            _ => Self::InvalidRequest(diagnostic),
        }
    }
}

impl From<StripeError> for ConnectorError {
    fn from(e: StripeError) -> Self {
        let message = e.to_string();
        match e {
            StripeError::Unauthorized(_) | StripeError::Forbidden(_) => Self::InvalidGrant(message),
            StripeError::NotFound(_) => Self::NotFound,
            StripeError::RateLimited { retry_after, .. } => Self::RateLimited { retry_after },
            StripeError::Transient(kind) => Self::Transient(kind),
            StripeError::InvalidRequest(d) => Self::Permanent {
                code: d
                    .code
                    .or_else(|| d.status.map(|s| format!("http_{s}")))
                    .unwrap_or_else(|| "invalid_request".to_owned()),
                message,
            },
            StripeError::BadResponse(_) => Self::Permanent {
                code: "bad_response".to_owned(),
                message,
            },
            StripeError::Gate(inner) => inner,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMAIL: &str = "jane.roe@acme.example";
    const KEY: &str = "sk_test_dt7a_fake_key_0001";

    fn body(error: &Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({ "error": error })).unwrap()
    }

    /// Every text an error can show, converted or not.
    fn texts(e: &StripeError) -> Vec<String> {
        let c = ConnectorError::from(e.clone());
        vec![
            e.to_string(),
            format!("{e:?}"),
            c.to_string(),
            format!("{c:?}"),
        ]
    }

    fn assert_clean(e: &StripeError) {
        for t in texts(e) {
            for forbidden in [
                EMAIL,
                KEY,
                "Your card",
                "No such customer",
                "DT7aSecretMessage",
            ] {
                assert!(!t.contains(forbidden), "{forbidden:?} leaked in {t:?}");
            }
        }
    }

    #[test]
    fn the_body_parser_keeps_valid_fields_and_never_the_message() {
        let raw = body(&serde_json::json!({
            "type": "invalid_request_error",
            "code": "resource_missing",
            "decline_code": "insufficient_funds",
            "param": "line_items[0][price]",
            "message": format!("No such customer: '{EMAIL}' DT7aSecretMessage {KEY}"),
        }));
        let d = parse_error_body(404, Some("req_DT7aFixture0001"), &raw);
        assert_eq!(d.status, Some(404));
        assert_eq!(d.error_type.as_deref(), Some("invalid_request_error"));
        assert_eq!(d.code.as_deref(), Some("resource_missing"));
        assert_eq!(d.decline_code.as_deref(), Some("insufficient_funds"));
        assert_eq!(d.param.as_deref(), Some("line_items[0][price]"));
        assert_eq!(d.request_id.as_deref(), Some("req_DT7aFixture0001"));
        let shown = format!("{d} {d:?}");
        assert!(
            !shown.contains(EMAIL) && !shown.contains(KEY) && !shown.contains("DT7aSecretMessage")
        );
    }

    #[test]
    fn invalid_fields_are_dropped() {
        let raw = body(&serde_json::json!({
            "type": "Card Error",
            "code": EMAIL,
            "decline_code": "x".repeat(65),
            "param": format!("email={EMAIL}"),
        }));
        let d = parse_error_body(400, Some(&format!("req_{EMAIL}")), &raw);
        assert_eq!(
            d,
            Diagnostic {
                status: Some(400),
                ..Diagnostic::default()
            }
        );
        // Non-strings, empty strings and a request id of the wrong shape are dropped too.
        let raw = body(&serde_json::json!({"type": 5, "code": "", "param": null}));
        assert_eq!(parse_error_body(400, Some("req_"), &raw).request_id, None);
        assert_eq!(parse_error_body(400, Some("abc"), &raw).request_id, None);
        assert_eq!(
            parse_error_body(400, Some(&format!("req_{}", "a".repeat(65))), &raw).request_id,
            None
        );
        assert_eq!(
            parse_error_body(400, Some(&format!("req_{}", "a".repeat(64))), &raw)
                .request_id
                .map(|r| r.len()),
            Some(68)
        );
    }

    #[test]
    fn a_body_that_is_not_stripes_gives_the_status_only() {
        for raw in [
            &b"<html>502 Bad Gateway</html>"[..],
            b"",
            b"[]",
            b"{\"error\":\"x\"}",
            b"{}",
        ] {
            let d = parse_error_body(502, None, raw);
            assert_eq!(d.status, Some(502));
            assert_eq!(d.error_type, None);
            assert_eq!(d.code, None);
        }
    }

    #[test]
    fn statuses_map_to_the_d6_variants_and_connector_errors() {
        let d = |s| Diagnostic::new(s, Some("req_a1"));
        type Check = fn(&ConnectorError) -> bool;
        let cases: Vec<(u16, Check)> = vec![
            (401, |c| matches!(c, ConnectorError::InvalidGrant(_))),
            (403, |c| matches!(c, ConnectorError::InvalidGrant(_))),
            (404, |c| matches!(c, ConnectorError::NotFound)),
            (429, |c| matches!(c, ConnectorError::RateLimited { .. })),
            (409, |c| matches!(c, ConnectorError::Transient(_))),
            (500, |c| matches!(c, ConnectorError::Transient(_))),
            (503, |c| matches!(c, ConnectorError::Transient(_))),
            (
                400,
                |c| matches!(c, ConnectorError::Permanent { code, .. } if code == "http_400"),
            ),
            (
                402,
                |c| matches!(c, ConnectorError::Permanent { code, .. } if code == "http_402"),
            ),
        ];
        for (status, check) in cases {
            let e = StripeError::from_status(status, d(status));
            assert!(check(&ConnectorError::from(e.clone())), "{status}: {e:?}");
        }
        assert!(matches!(
            StripeError::from_status(401, d(401)),
            StripeError::Unauthorized(_)
        ));
        assert!(matches!(
            StripeError::from_status(403, d(403)),
            StripeError::Forbidden(_)
        ));
        assert!(matches!(
            StripeError::from_status(404, d(404)),
            StripeError::NotFound(_)
        ));
        assert!(matches!(
            StripeError::from_status(429, d(429)),
            StripeError::RateLimited { .. }
        ));
        assert!(
            matches!(StripeError::from_status(409, d(409)), StripeError::Transient(t) if t == "http_409")
        );
        assert!(matches!(
            StripeError::from_status(418, d(418)),
            StripeError::InvalidRequest(_)
        ));
    }

    #[test]
    fn each_variant_converts_as_documented() {
        let rl = StripeError::rate_limited(
            Duration::from_secs(7),
            Some("secondary_rate_limit"),
            Diagnostic::new(429, None),
        );
        assert_eq!(
            ConnectorError::from(rl),
            ConnectorError::RateLimited {
                retry_after: Duration::from_secs(7)
            }
        );
        assert_eq!(
            ConnectorError::from(StripeError::Transient("timeout".into())),
            ConnectorError::Transient("timeout".into())
        );
        let invalid = StripeError::InvalidRequest(Diagnostic {
            status: Some(400),
            code: Some("parameter_invalid_integer".into()),
            ..Diagnostic::default()
        });
        assert!(matches!(
            ConnectorError::from(invalid),
            ConnectorError::Permanent { code, .. } if code == "parameter_invalid_integer"
        ));
        assert!(matches!(
            ConnectorError::from(StripeError::invalid_local("too_many_types")),
            ConnectorError::Permanent { code, .. } if code == "too_many_types"
        ));
        assert!(matches!(
            ConnectorError::from(StripeError::InvalidRequest(Diagnostic::default())),
            ConnectorError::Permanent { code, .. } if code == "invalid_request"
        ));
        assert!(matches!(
            ConnectorError::from(StripeError::BadResponse("a list page")),
            ConnectorError::Permanent { code, .. } if code == "bad_response"
        ));
        let until = wrapt_core::time::Timestamp::from_microsecond(1_700_000_000_000_000).unwrap();
        let open = ConnectorError::Unavailable { until };
        assert_eq!(ConnectorError::from(StripeError::Gate(open.clone())), open);
    }

    #[test]
    fn no_diagnostic_leaks_message_text_a_key_or_an_email() {
        let raw = body(&serde_json::json!({
            "type": "card_error",
            "code": "card_declined",
            "decline_code": EMAIL,
            "param": KEY,
            "message": format!("Your card was declined for {EMAIL}; No such customer; DT7aSecretMessage; {KEY}"),
        }));
        let diag = parse_error_body(402, Some("req_DT7aFixture0002"), &raw);
        for status in [400_u16, 401, 402, 403, 404, 409, 429, 500, 502] {
            let e = StripeError::from_status(status, diag.clone());
            assert_clean(&e);
        }
        assert_clean(&StripeError::rate_limited(
            Duration::from_secs(1),
            Some(EMAIL),
            diag.clone(),
        ));
        assert_clean(&StripeError::InvalidRequest(diag));
        let rl = StripeError::rate_limited(
            Duration::from_secs(1),
            Some("Bad Reason!"),
            Diagnostic::default(),
        );
        assert!(matches!(rl, StripeError::RateLimited { reason: None, .. }));
    }

    #[test]
    fn rate_limit_reasons_may_carry_hyphens() {
        for ok in ["global-rate", "endpoint-concurrency", "resource_specific"] {
            let e = StripeError::rate_limited(Duration::ZERO, Some(ok), Diagnostic::default());
            assert!(matches!(e, StripeError::RateLimited { reason: Some(r), .. } if r == ok));
        }
        for bad in ["Global-Rate", "a b", "", "-".repeat(65).as_str()] {
            let e = StripeError::rate_limited(Duration::ZERO, Some(bad), Diagnostic::default());
            assert!(
                matches!(e, StripeError::RateLimited { reason: None, .. }),
                "{bad}"
            );
        }
    }

    #[test]
    fn display_names_the_diagnostic_fields() {
        let e = StripeError::from_status(
            404,
            parse_error_body(
                404,
                Some("req_DT7aFixture0003"),
                &body(&serde_json::json!({"code": "resource_missing", "param": "id"})),
            ),
        );
        let s = e.to_string();
        assert!(
            s.contains("status 404") && s.contains("code resource_missing"),
            "{s}"
        );
        assert!(
            s.contains("param id") && s.contains("request req_DT7aFixture0003"),
            "{s}"
        );
    }
}
