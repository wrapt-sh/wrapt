//! Provider response headers, parsed without storing arbitrary header contents.

use std::time::Duration;

use http::HeaderMap;
use serde::{Deserialize, Serialize};
use wrapt_core::Timestamp;

/// One rate-limit dimension. Invalid or absent fields remain unknown, never zero.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateLimit {
    /// Current limit for this model.
    pub limit: Option<u64>,
    /// Remaining capacity.
    pub remaining: Option<u64>,
    /// RFC 3339 reset time.
    pub reset: Option<Timestamp>,
}

/// All four per-model rate-limit dimensions. Gate policy belongs to G4.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateLimitSnapshot {
    /// Requests per time window.
    pub requests: RateLimit,
    /// Combined tokens.
    pub tokens: RateLimit,
    /// Input tokens (cache reads do not consume this capacity).
    pub input_tokens: RateLimit,
    /// Output tokens.
    pub output_tokens: RateLimit,
}

/// Metadata available as soon as response headers arrive, including for SSE.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ResponseMetadata {
    /// Provider delay in seconds, if supplied and valid.
    pub retry_after: Option<Duration>,
    /// Latest per-model limits.
    pub rate_limits: RateLimitSnapshot,
    /// Opaque provider request id; omitted from diagnostics.
    pub request_id: Option<String>,
}

impl std::fmt::Debug for ResponseMetadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponseMetadata")
            .field("retry_after", &self.retry_after)
            .field("rate_limits", &self.rate_limits)
            .finish_non_exhaustive()
    }
}

impl ResponseMetadata {
    /// Parses only known response headers; malformed values are ignored individually.
    #[must_use]
    pub fn from_headers(headers: &HeaderMap) -> Self {
        Self {
            retry_after: text(headers, "retry-after")
                .and_then(|s| s.parse::<u64>().ok())
                .map(Duration::from_secs),
            rate_limits: RateLimitSnapshot {
                requests: dimension(headers, "requests"),
                tokens: dimension(headers, "tokens"),
                input_tokens: dimension(headers, "input-tokens"),
                output_tokens: dimension(headers, "output-tokens"),
            },
            request_id: text(headers, "request-id").map(str::to_owned),
        }
    }
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok().map(str::trim)
}

fn dimension(headers: &HeaderMap, name: &str) -> RateLimit {
    let prefix = format!("anthropic-ratelimit-{name}");
    RateLimit {
        limit: text(headers, &format!("{prefix}-limit")).and_then(|s| s.parse().ok()),
        remaining: text(headers, &format!("{prefix}-remaining")).and_then(|s| s.parse().ok()),
        reset: text(headers, &format!("{prefix}-reset")).and_then(|s| s.parse().ok()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn missing_malformed_and_zero_headers_do_not_invent_capacity_or_delays() {
        let mut headers = HeaderMap::new();
        assert_eq!(
            ResponseMetadata::from_headers(&headers),
            ResponseMetadata::default()
        );
        for value in [
            "-1",
            "NaN",
            "1.5",
            "18446744073709551616",
            "Sun, 25 Oct 2026 12:00:00 GMT",
        ] {
            headers.insert("retry-after", value.parse().unwrap());
            assert_eq!(ResponseMetadata::from_headers(&headers).retry_after, None);
        }
        headers.insert("retry-after", "0".parse().unwrap());
        headers.insert(
            "anthropic-ratelimit-requests-limit",
            "invalid".parse().unwrap(),
        );
        headers.insert(
            "anthropic-ratelimit-requests-remaining",
            "0".parse().unwrap(),
        );
        headers.insert(
            "anthropic-ratelimit-requests-reset",
            "invalid".parse().unwrap(),
        );
        let parsed = ResponseMetadata::from_headers(&headers);
        assert_eq!(parsed.retry_after, Some(Duration::ZERO));
        assert_eq!(
            parsed.rate_limits.requests,
            RateLimit {
                limit: None,
                remaining: Some(0),
                reset: None
            }
        );
    }
}
