//! [`HttpConfig`]: the values the layer stack reads (plan D6).
//!
//! Loaded by the composition root (KR10) with `wrapt-config`; every field has the default the
//! plan names except `app_origin`, which has none.

use garde::Validate;
use serde::{Deserialize, Serialize};
use wrapt_core::auth::Listener;

use crate::ratelimit::RateLimitConfig;

/// The default request body limit: 1 MiB.
pub const DEFAULT_BODY_LIMIT_BYTES: usize = 1024 * 1024;
/// The default handler timeout: 10 seconds.
pub const DEFAULT_HANDLER_TIMEOUT_MS: u64 = 10_000;
/// Responses of at least this many bytes are compressed when the client accepts it.
pub const DEFAULT_COMPRESSION_MIN_BYTES: u16 = 1024;

const fn default_body_limit() -> usize {
    DEFAULT_BODY_LIMIT_BYTES
}

const fn default_timeout() -> u64 {
    DEFAULT_HANDLER_TIMEOUT_MS
}

const fn default_compression_min() -> u16 {
    DEFAULT_COMPRESSION_MIN_BYTES
}

const fn default_listener() -> Listener {
    Listener::Public
}

/// Settings of the HTTP layer stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct HttpConfig {
    /// The app origin (`scheme://host[:port]`, no path): the only `Origin` a cookie session may
    /// send on unsafe requests (ADR-0009).
    #[garde(custom(valid_origin))]
    pub app_origin: String,
    /// The listener the router serves; it reaches the authenticator with every request.
    #[serde(default = "default_listener", with = "listener_serde")]
    #[garde(skip)]
    pub listener: Listener,
    /// The largest request body in bytes (default 1 MiB).
    #[serde(default = "default_body_limit")]
    #[garde(range(min = 1))]
    pub body_limit_bytes: usize,
    /// The handler timeout in milliseconds (default 10 000); exceeding it is a 503 problem.
    #[serde(default = "default_timeout")]
    #[garde(range(min = 1))]
    pub handler_timeout_ms: u64,
    /// Responses smaller than this many bytes are never compressed (default 1024).
    #[serde(default = "default_compression_min")]
    #[garde(skip)]
    pub compression_min_bytes: u16,
    /// Send `Strict-Transport-Security`. Off by default: the Mac development stack serves HTTP.
    #[serde(default)]
    #[garde(skip)]
    pub hsts: bool,
    /// The rate limits (ADR-0004's table by default).
    #[serde(default)]
    #[garde(dive)]
    pub rate_limits: RateLimitConfig,
    /// Trusted proxies in front of the listener: the client address is the entry that many
    /// places from the right of `X-Forwarded-For`. 0 (the default) uses the socket address.
    #[serde(default)]
    #[garde(skip)]
    pub trusted_proxy_hops: u8,
}

impl HttpConfig {
    /// A configuration for `app_origin` with every default.
    #[must_use]
    pub fn new(app_origin: impl Into<String>) -> Self {
        Self {
            app_origin: app_origin.into(),
            listener: default_listener(),
            body_limit_bytes: DEFAULT_BODY_LIMIT_BYTES,
            handler_timeout_ms: DEFAULT_HANDLER_TIMEOUT_MS,
            compression_min_bytes: DEFAULT_COMPRESSION_MIN_BYTES,
            hsts: false,
            rate_limits: RateLimitConfig::default(),
            trusted_proxy_hops: 0,
        }
    }
}

/// `scheme://host[:port]` with an `http` or `https` scheme and nothing after the authority.
fn valid_origin(value: &str, _ctx: &()) -> garde::Result {
    let rest = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
        .ok_or_else(|| garde::Error::new("must start with http:// or https://"))?;
    let (host, port) = if let Some(bracketed) = rest.strip_prefix('[') {
        match bracketed.split_once(']') {
            Some((addr, tail)) if addr.parse::<std::net::Ipv6Addr>().is_ok() => {
                match tail.strip_prefix(':') {
                    Some(port) => (addr, Some(port)),
                    None if tail.is_empty() => (addr, None),
                    None => return Err(origin_error()),
                }
            }
            _ => return Err(origin_error()),
        }
    } else {
        match rest.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (rest, None),
        }
    };
    let host_ok = !host.is_empty()
        && (rest.starts_with('[')
            || host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')));
    let port_ok = port.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    if host_ok && port_ok {
        Ok(())
    } else {
        Err(origin_error())
    }
}

fn origin_error() -> garde::Error {
    garde::Error::new("must be scheme://host[:port] without a path, query or credentials")
}

/// `Listener` has no serde impls in core; configuration spells it `public` or `sandbox`.
mod listener_serde {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    use wrapt_core::auth::Listener;

    pub fn serialize<S: Serializer>(value: &Listener, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(match value {
            Listener::Public => "public",
            Listener::Sandbox => "sandbox",
        })
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Listener, D::Error> {
        match String::deserialize(d)?.as_str() {
            "public" => Ok(Listener::Public),
            "sandbox" => Ok(Listener::Sandbox),
            other => Err(D::Error::custom(format!(
                "unknown listener {other:?}, expected `public` or `sandbox`"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use serde_json::json;

    #[test]
    fn defaults_match_the_plan() {
        let c = HttpConfig::new("https://wrapt.example");
        assert_eq!(c.body_limit_bytes, 1_048_576);
        assert_eq!(c.handler_timeout_ms, 10_000);
        assert_eq!(c.compression_min_bytes, 1024);
        assert!(!c.hsts);
        assert_eq!(c.trusted_proxy_hops, 0);
        assert_eq!(c.listener, Listener::Public);
        assert!(c.validate().is_ok());
    }

    #[test]
    fn deserialising_only_the_origin_fills_the_defaults() {
        let c: HttpConfig =
            serde_json::from_value(json!({"app_origin": "https://wrapt.example"})).unwrap();
        assert_eq!(c, HttpConfig::new("https://wrapt.example"));
    }

    #[test]
    fn every_field_can_be_set() {
        let c: HttpConfig = serde_json::from_value(json!({
            "app_origin": "http://localhost:5173",
            "listener": "sandbox",
            "body_limit_bytes": 2048,
            "handler_timeout_ms": 50,
            "compression_min_bytes": 10,
            "hsts": true,
            "trusted_proxy_hops": 2,
        }))
        .unwrap();
        assert_eq!(c.trusted_proxy_hops, 2);
        assert_eq!(c.listener, Listener::Sandbox);
        assert_eq!(c.body_limit_bytes, 2048);
        assert_eq!(c.handler_timeout_ms, 50);
        assert_eq!(c.compression_min_bytes, 10);
        assert!(c.hsts);
        assert!(c.validate().is_ok());
    }

    #[test]
    fn unknown_keys_and_unknown_listeners_are_rejected() {
        let unknown = serde_json::from_value::<HttpConfig>(
            json!({"app_origin": "https://wrapt.example", "bodylimit": 1}),
        );
        assert!(unknown.is_err());
        let listener = serde_json::from_value::<HttpConfig>(
            json!({"app_origin": "https://wrapt.example", "listener": "internal"}),
        );
        assert!(listener.is_err());
        assert!(serde_json::from_value::<HttpConfig>(json!({})).is_err());
    }

    #[rstest]
    #[case("https://wrapt.example")]
    #[case("http://localhost:5173")]
    #[case("https://wrapt.example:8443")]
    #[case("http://127.0.0.1:8080")]
    #[case("https://[::1]")]
    #[case("http://[::1]:5173")]
    #[case("https://[2001:db8::1]:8443")]
    fn good_origins(#[case] origin: &str) {
        assert!(HttpConfig::new(origin).validate().is_ok(), "{origin}");
    }

    #[rstest]
    #[case("wrapt.example")]
    #[case("https://wrapt.example/")]
    #[case("https://wrapt.example/app")]
    #[case("ftp://wrapt.example")]
    #[case("https://")]
    #[case("https://wrapt.example:")]
    #[case("https://wrapt.example:80a")]
    #[case("https://user@wrapt.example")]
    #[case("https://wrapt.example?x=1")]
    #[case("https://[::1")]
    #[case("https://[::1]x")]
    #[case("https://[::1]:")]
    #[case("https://[::1]:80/path")]
    #[case("https://[]")]
    #[case("https://[wrapt]")]
    #[case("https://::1")]
    #[case("")]
    fn bad_origins(#[case] origin: &str) {
        assert!(HttpConfig::new(origin).validate().is_err(), "{origin}");
    }

    #[test]
    fn limits_must_be_positive() {
        let mut c = HttpConfig::new("https://wrapt.example");
        c.body_limit_bytes = 0;
        assert!(c.validate().is_err());
        let mut c = HttpConfig::new("https://wrapt.example");
        c.handler_timeout_ms = 0;
        assert!(c.validate().is_err());
    }
}
