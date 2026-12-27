//! CSRF verification for cookie sessions and the WebSocket origin check (plan D8).

use http::Method;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, ORIGIN, TRANSFER_ENCODING};
use subtle::ConstantTimeEq as _;

use crate::{Authentication, Identity, IdentityError};

/// The generic message of every refusal: the reason goes to the debug log only.
const REFUSED: &str = "the request was refused";

/// What the CSRF check looks at.
#[derive(Debug, Clone, Copy)]
pub struct CsrfRequest<'a> {
    /// The HTTP method.
    pub method: &'a Method,
    /// The `X-CSRF-Token` header.
    pub csrf_header: Option<&'a str>,
    /// The `Origin` header.
    pub origin: Option<&'a str>,
    /// The `Sec-Fetch-Site` header.
    pub sec_fetch_site: Option<&'a str>,
    /// The `Content-Type` header.
    pub content_type: Option<&'a str>,
    /// Whether the request has a body.
    pub has_body: bool,
}

impl<'a> CsrfRequest<'a> {
    /// Reads the relevant headers of `parts`. `has_body` is true for a `Content-Length` above 0
    /// (or one that cannot be read) and for any `Transfer-Encoding`.
    #[must_use]
    pub fn from_parts(parts: &'a http::request::Parts) -> Self {
        let header = |name: &str| parts.headers.get(name).and_then(|v| v.to_str().ok());
        let has_body = match parts.headers.get(CONTENT_LENGTH) {
            Some(v) => v
                .to_str()
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .is_none_or(|n| n > 0),
            None => parts.headers.contains_key(TRANSFER_ENCODING),
        };
        Self {
            method: &parts.method,
            csrf_header: header("x-csrf-token"),
            origin: header(ORIGIN.as_str()),
            sec_fetch_site: header("sec-fetch-site"),
            content_type: header(CONTENT_TYPE.as_str()),
            has_body,
        }
    }
}

/// Whether `content_type` (parameters allowed) is a JSON media type: `application/json`,
/// `application/merge-patch+json` or any `application/<name>+json`.
fn is_json(content_type: &str) -> bool {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if essence == "application/json" {
        return true;
    }
    essence
        .strip_prefix("application/")
        .and_then(|rest| rest.strip_suffix("+json"))
        .is_some_and(|name| !name.is_empty() && !name.contains('/'))
}

fn refuse(reason: &'static str) -> IdentityError {
    tracing::debug!(reason, "request refused by the CSRF check");
    IdentityError::Forbidden(REFUSED)
}

impl Identity {
    pub(crate) fn origin_string(&self) -> String {
        self.config().public_origin.origin().ascii_serialization()
    }

    /// Checks an unsafe request that authenticated with a session cookie: the `X-CSRF-Token`
    /// header equals the session's token (compared in constant time), the `Origin` equals the
    /// public origin (or, with no `Origin`, `Sec-Fetch-Site` is `same-origin`), and a request
    /// with a body is JSON. Safe methods and non-session credentials (Bearer, anonymous) pass:
    /// they carry no ambient cookie to forge.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`]; the reason is logged at debug level, not returned.
    pub fn verify_csrf(
        &self,
        auth: &Authentication,
        req: &CsrfRequest<'_>,
    ) -> Result<(), IdentityError> {
        let Authentication::Session { session, .. } = auth else {
            return Ok(());
        };
        if matches!(*req.method, Method::GET | Method::HEAD | Method::OPTIONS) {
            return Ok(());
        }
        let Some(sent) = req.csrf_header else {
            return Err(refuse("no CSRF token"));
        };
        if !bool::from(sent.as_bytes().ct_eq(session.csrf_token.as_bytes())) {
            return Err(refuse("wrong CSRF token"));
        }
        match req.origin {
            Some(origin) => {
                if origin != self.origin_string() {
                    return Err(refuse("foreign origin"));
                }
            }
            None => {
                if req.sec_fetch_site != Some("same-origin") {
                    return Err(refuse("no origin and no same-origin fetch metadata"));
                }
            }
        }
        if req.has_body && !req.content_type.is_some_and(is_json) {
            return Err(refuse("a body that is not JSON"));
        }
        Ok(())
    }

    /// Checks the `Origin` of a WebSocket upgrade (ADR-0005): it must be present and equal the
    /// public origin. Bearer clients that send none do not call this.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`].
    pub fn check_websocket_origin(&self, origin: Option<&str>) -> Result<(), IdentityError> {
        match origin {
            Some(o) if o == self.origin_string() => Ok(()),
            Some(_) => Err(refuse("foreign WebSocket origin")),
            None => Err(refuse("no WebSocket origin")),
        }
    }
}
