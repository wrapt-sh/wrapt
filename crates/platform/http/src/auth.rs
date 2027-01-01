//! Authentication, `Ctx` and CSRF (plan D7).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::body::{Body, HttpBody};
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::header::{
    AUTHORIZATION, CONTENT_LENGTH, COOKIE, ORIGIN, TRANSFER_ENCODING, WWW_AUTHENTICATE,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method};
use axum::middleware::Next;
use axum::response::Response;
use http_body_util::Limited;
use jiff::SignedDuration;
use wrapt_core::ErrorCode;
use wrapt_core::actor::ActorKind;
use wrapt_core::auth::{AuthError, Authenticated, Authorization, Credentials, Listener};
use wrapt_core::ctx::{Credential, Origin};
use wrapt_core::principal::PrincipalKind;

use crate::context::{HttpContext, RequestInfo, request_path};
use crate::error::ApiError;
use crate::json::is_json_content_type;
use crate::layers::{Shared, reject};

/// What the authentication layer made of the request's credentials; in the request extensions.
#[derive(Debug, Clone)]
pub enum Authentication {
    /// No session cookie and no `Authorization` header.
    Anonymous,
    /// The authenticator accepted the credentials.
    Authenticated(Arc<Authenticated>),
    /// The authenticator refused or could not answer.
    Failed(AuthError),
}

/// The session cookie value in the `Cookie` headers: the named cookie, else its pre-rename twins,
/// newest generation first (ADR-0113, ADR-0124, removed in WR3).
fn session_cookie(headers: &HeaderMap, cookie_name: &str) -> Option<String> {
    let find = |wanted: &str| {
        headers
            .get_all(COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .find(|(name, value)| *name == wanted && !value.is_empty())
            .map(|(_, value)| value.to_owned())
    };
    find(cookie_name).or_else(|| {
        wrapt_core::auth::legacy_session_cookie_names(cookie_name)
            .iter()
            .find_map(|legacy| find(legacy))
    })
}

/// `Authorization: Bearer <token>` as `Bearer`; any other scheme, a malformed value or several
/// headers as `Other`. The layer never rejects a header itself: precedence is the
/// authenticator's (ADR-0009).
fn authorization(headers: &HeaderMap) -> Option<Authorization> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return Some(Authorization::Other);
    }
    let Ok(text) = first.to_str() else {
        return Some(Authorization::Other);
    };
    Some(Authorization::parse(text))
}

/// The longest sandbox id accepted.
const MAX_SANDBOX_LEN: usize = 128;

/// `X-Wrapt-Sandbox` (set by the egress proxy; ADR-0012 item 1): exactly one value of 1 to 128
/// visible ASCII characters, else `None`. Only the sandbox listener reads it. A guest image built
/// before the rename sends `X-Workplace-Sandbox` or `X-Harness-Sandbox`, read in that order when
/// the new name is absent (ADR-0113, ADR-0124, removed in WR3).
fn sandbox(headers: &HeaderMap) -> Option<String> {
    let name = [
        "x-wrapt-sandbox",
        "x-workplace-sandbox", // legacy (ADR-0124): removed in WR3
        "x-harness-sandbox",   // legacy (ADR-0113): removed in WR3
    ]
    .into_iter()
    .find(|name| headers.contains_key(*name))
    .unwrap_or("x-wrapt-sandbox");
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let text = value.to_str().ok()?;
    (!text.is_empty()
        && text.len() <= MAX_SANDBOX_LEN
        && text.bytes().all(|b| b.is_ascii_graphic()))
    .then(|| text.to_owned())
}

fn client_ip(req: &Request) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0));
    }
    diff == 0
}

/// Whether the request has a body, as `wrapt-identity` defines it: a `Content-Length` above 0
/// (or one that cannot be read or parsed) or, with no `Content-Length`, any `Transfer-Encoding`.
fn has_body(headers: &HeaderMap) -> bool {
    match headers.get(CONTENT_LENGTH) {
        Some(v) => v
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .is_none_or(|n| n > 0),
        None => headers.contains_key(TRANSFER_ENCODING),
    }
}

/// ADR-0009's third condition: a request with a body is JSON; one without passes. `stream_has_body`
/// is the body stream's own answer (`!is_end_stream()`), so a body that no header announces (over
/// HTTP/2, or a `Content-Length: 0` beside a `Transfer-Encoding`) still counts.
fn content_type_ok(headers: &HeaderMap, stream_has_body: bool) -> bool {
    !(stream_has_body || has_body(headers)) || is_json_content_type(headers)
}

/// ADR-0009's three CSRF conditions for a cookie-authenticated unsafe request.
fn csrf_ok(
    headers: &HeaderMap,
    stream_has_body: bool,
    session: &Authenticated,
    app_origin: &str,
) -> bool {
    let token_ok = match (
        headers.get("x-csrf-token").and_then(|v| v.to_str().ok()),
        session.csrf_token.as_deref(),
    ) {
        (Some(sent), Some(expected)) => constant_time_eq(sent, expected),
        _ => false,
    };
    let origin_ok = match headers.get(ORIGIN) {
        Some(origin) => origin
            .to_str()
            .is_ok_and(|o| o.eq_ignore_ascii_case(app_origin)),
        None => headers
            .get("sec-fetch-site")
            .is_some_and(|v| v.as_bytes() == b"same-origin"),
    };
    token_ok && origin_ok && content_type_ok(headers, stream_has_body)
}

fn is_safe_method(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// The authentication layer: the body limit, the credentials, the authenticator and CSRF.
pub(crate) async fn authenticate(
    State(shared): State<Shared>,
    req: Request,
    next: Next,
) -> Response {
    let info = req.extensions().get::<RequestInfo>().cloned();
    let config = shared.cx.config();

    // The body limit is enforced here, at the first consumer: a declared Content-Length over the
    // limit is refused before reading, and every later reader goes through the bounded body.
    let body_limit = shared.cx.body_limit_for(request_path(&req));
    let declared = req
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|len| len > body_limit as u64) {
        return reject(
            info.as_ref(),
            ApiError::from_code(ErrorCode::PayloadTooLarge)
                .with_detail("The request body is over the size limit."),
        );
    }
    let (parts, body) = req.into_parts();
    let body = Body::new(Limited::new(body, body_limit));
    let mut req = Request::from_parts(parts, body);

    let session = session_cookie(req.headers(), shared.cx.session_cookie());
    let authorization = authorization(req.headers());
    let authentication = if session.is_some() || authorization.is_some() {
        let credentials = Credentials {
            listener: config.listener,
            session,
            authorization,
            client_ip: client_ip(&req),
            sandbox: (config.listener == Listener::Sandbox)
                .then(|| sandbox(req.headers()))
                .flatten(),
        };
        match shared.cx.authenticator().authenticate(&credentials).await {
            Ok(authenticated) => Authentication::Authenticated(Arc::new(authenticated)),
            Err(error) => Authentication::Failed(error),
        }
    } else {
        Authentication::Anonymous
    };

    if let Authentication::Authenticated(who) = &authentication
        && who.principal.kind == PrincipalKind::Session
        && !is_safe_method(req.method())
        && !shared.cx.csrf_delegated(request_path(&req))
        && !csrf_ok(
            req.headers(),
            !HttpBody::is_end_stream(req.body()),
            who,
            &config.app_origin,
        )
    {
        return reject(
            info.as_ref(),
            ApiError::from_code(ErrorCode::Forbidden).with_detail("CSRF check failed"),
        );
    }
    req.extensions_mut().insert(authentication);
    next.run(req).await
}

/// The path the client sent, before any rewrite, from request parts.
fn request_path_of(parts: &Parts) -> &str {
    parts
        .extensions
        .get::<axum::extract::OriginalUri>()
        .map_or_else(|| parts.uri.path(), |u| u.0.path())
}

fn http_context(parts: &Parts) -> Result<&Arc<HttpContext>, ApiError> {
    parts
        .extensions
        .get::<Arc<HttpContext>>()
        .ok_or_else(|| ApiError::from_code(ErrorCode::Internal))
}

fn authenticated(parts: &Parts) -> Result<Arc<Authenticated>, ApiError> {
    match parts.extensions.get::<Authentication>() {
        Some(Authentication::Authenticated(who)) => Ok(who.clone()),
        Some(Authentication::Failed(AuthError::Unavailable)) => {
            Err(ApiError::from(AuthError::Unavailable))
        }
        _ => Err(ApiError::from(AuthError::Unauthenticated).with_header(
            WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"wrapt\""),
        )),
    }
}

/// The request context extractor: the authenticated actor, request id, correlation id, the
/// injected clock and a deadline of now plus the handler timeout.
///
/// A newtype over [`wrapt_core::Ctx`]; rejects with `401 unauthenticated` (and
/// `WWW-Authenticate`) when the request has no valid credentials, `503` when the authenticator
/// could not answer.
#[derive(Debug, Clone)]
pub struct Ctx(pub wrapt_core::Ctx);

impl std::ops::Deref for Ctx {
    type Target = wrapt_core::Ctx;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Ctx {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let who = authenticated(parts)?;
        let cx = http_context(parts)?;
        let info = parts
            .extensions
            .get::<RequestInfo>()
            .ok_or_else(|| ApiError::from_code(ErrorCode::Internal))?;
        let clock = cx.clock().clone();
        let timeout = SignedDuration::try_from(cx.handler_timeout_for(request_path_of(parts)))
            .unwrap_or(SignedDuration::MAX);
        let mut builder =
            wrapt_core::Ctx::builder(who.actor(), Arc::clone(&who.principal), clock.clone())
                .request_id(info.request_id)
                .correlation_id(info.correlation_id)
                .origin(Origin {
                    credential: Some(Credential {
                        id: who.credential_id,
                        fingerprint: who.access_fingerprint.clone(),
                    }),
                    asked_at: Some(clock.now()),
                });
        if let Ok(deadline) = clock.now().as_jiff().checked_add(timeout) {
            builder = builder.deadline(deadline.into());
        }
        let cx = builder
            .build()
            .map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
        Ok(Self(cx))
    }
}

/// The authenticated caller itself (credential id, subject, kind, fingerprint).
#[derive(Debug, Clone)]
pub struct Auth(pub Arc<Authenticated>);

impl<S: Send + Sync> FromRequestParts<S> for Auth {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        authenticated(parts).map(Self)
    }
}

/// What an agent says about a write: `Workplace-Reason` (at most 500 characters) and
/// `Workplace-Confidence` (a number in `[0, 1]`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AgentContext {
    /// Why the agent is doing this.
    pub reason: Option<String>,
    /// How sure the agent is.
    pub confidence: Option<f64>,
}

/// The longest `Workplace-Reason`, in characters.
const MAX_REASON_CHARS: usize = 500;

impl<S: Send + Sync> FromRequestParts<S> for AgentContext {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let malformed = |detail: &str| {
            ApiError::from_code(ErrorCode::MalformedRequest).with_detail(detail.to_owned())
        };
        let reason = match parts.headers.get("workplace-reason") {
            None => None,
            Some(value) => {
                let text = value
                    .to_str()
                    .map_err(|_| malformed("Workplace-Reason must be visible ASCII text."))?;
                if text.chars().count() > MAX_REASON_CHARS {
                    return Err(malformed("Workplace-Reason is over 500 characters."));
                }
                Some(text.to_owned())
            }
        };
        let confidence = match parts.headers.get("workplace-confidence") {
            None => None,
            Some(value) => {
                let number = value
                    .to_str()
                    .ok()
                    .and_then(|t| t.trim().parse::<f64>().ok())
                    .filter(|n| n.is_finite() && (0.0..=1.0).contains(n))
                    .ok_or_else(|| {
                        malformed("Workplace-Confidence must be a number from 0 to 1.")
                    })?;
                Some(number)
            }
        };
        Ok(Self { reason, confidence })
    }
}

/// Whether `ctx` acts for an agent (agents must send a specific version when overwriting): the
/// principal's kind decides, so an agent principal whose actor degraded to its user still counts.
pub(crate) fn is_agent(ctx: &wrapt_core::Ctx) -> bool {
    ctx.principal().kind == PrincipalKind::Agent
        || ctx.principal().plugin_id.is_some()
        || ctx.actor().kind() == ActorKind::Agent
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_static(v));
        }
        h
    }

    #[test]
    fn has_body_follows_identitys_definition() {
        assert!(!has_body(&headers(&[])));
        assert!(!has_body(&headers(&[("content-length", "0")])));
        assert!(has_body(&headers(&[("content-length", "5")])));
        assert!(has_body(&headers(&[("content-length", "abc")])));
        assert!(has_body(&headers(&[("content-length", "-1")])));
        assert!(has_body(&headers(&[("transfer-encoding", "chunked")])));
        assert!(!has_body(&headers(&[
            ("content-length", "0"),
            ("transfer-encoding", "chunked")
        ])));
    }

    #[test]
    fn an_unparsable_content_length_without_json_fails_the_content_type_rule() {
        let mut h = headers(&[("content-length", "abc")]);
        assert!(!content_type_ok(&h, false));
        h.insert("content-type", HeaderValue::from_static("application/json"));
        assert!(content_type_ok(&h, false));
        assert!(content_type_ok(&headers(&[]), false));
        // The stream's answer counts even when no header announces a body.
        assert!(!content_type_ok(&headers(&[]), true));
    }
}
