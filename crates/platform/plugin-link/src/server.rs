//! Accepting signed requests.

use std::sync::Arc;

use axum::Json;
use axum::body::{Body, to_bytes};
use axum::extract::{FromRequestParts, OptionalFromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use wrapt_core::time::Clock;

use crate::MAX_BODY;
use crate::caller::{self, Caller, CallerError, Sealer};
use crate::sign::{ANSWER, CALLER, IDEMPOTENCY, SIGNATURE, Side, Signed, StartKey, TIME};

/// Checks every request of the other side: its signature, its age, its size and its caller.
/// Use it as a layer: `from_fn_with_state(guard, Guard::check)`.
#[derive(Debug, Clone)]
pub struct Guard {
    key: StartKey,
    accepts: Side,
    callers: Callers,
    clock: Arc<dyn Clock>,
}

#[derive(Debug, Clone)]
enum Callers {
    /// The plugin reads what Wrapt wrote.
    Read(Arc<str>),
    /// Wrapt opens what it sealed itself.
    Open(Sealer),
}

impl Guard {
    /// The guard of a plugin.
    #[must_use]
    pub fn of_plugin(key: StartKey, plugin: &str, clock: Arc<dyn Clock>) -> Self {
        Self {
            key,
            accepts: Side::Wrapt,
            callers: Callers::Read(plugin.into()),
            clock,
        }
    }

    /// The guard of Wrapt, for the requests of one plugin.
    #[must_use]
    pub fn of_wrapt(key: StartKey, sealer: Sealer, clock: Arc<dyn Clock>) -> Self {
        Self {
            key,
            accepts: Side::Plugin,
            callers: Callers::Open(sealer),
            clock,
        }
    }

    /// The layer.
    pub async fn check(State(guard): State<Self>, request: Request, next: Next) -> Response {
        let header = |headers: &HeaderMap, name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        };
        let (mut parts, body) = request.into_parts();
        let signature = header(&parts.headers, SIGNATURE);
        let caller = header(&parts.headers, CALLER);
        let idempotency = header(&parts.headers, IDEMPOTENCY);
        let Ok(body) = to_bytes(body, MAX_BODY).await else {
            return refuse(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large", "");
        };
        let target = parts.uri.path_and_query().map_or("/", |t| t.as_str());
        let ok = guard.key.accepts(
            &Signed {
                side: guard.accepts,
                method: parts.method.as_str(),
                target,
                time: &header(&parts.headers, TIME),
                caller: &caller,
                idempotency: &idempotency,
                body: &body,
            },
            &signature,
            guard.clock.now().as_jiff().as_millisecond(),
        );
        if !ok {
            // Whoever this is does not know the key; the answer carries no signature either.
            return refuse(StatusCode::UNAUTHORIZED, "not_signed", "");
        }
        let opened = if caller.is_empty() {
            Ok(None)
        } else {
            match &guard.callers {
                Callers::Read(plugin) => caller::read(&caller, plugin, guard.clock.now()),
                Callers::Open(sealer) => sealer.open(&caller, guard.clock.now()),
            }
            .map(Some)
        };
        let mut response = match opened {
            Ok(who) => {
                parts.extensions.insert(Opened {
                    who,
                    sealed: caller,
                });
                parts.extensions.insert(IdempotencyKey(
                    (!idempotency.is_empty()).then_some(idempotency),
                ));
                next.run(Request::from_parts(parts, Body::from(body))).await
            }
            Err(error) => refuse_caller(&error),
        };
        let answer = guard
            .key
            .sign_answer(&signature, response.status().as_u16());
        if let Ok(value) = HeaderValue::from_str(&answer) {
            response.headers_mut().insert(ANSWER, value);
        }
        response
    }
}

fn refuse_caller(error: &CallerError) -> Response {
    refuse(
        StatusCode::UNAUTHORIZED,
        "caller_refused",
        &error.to_string(),
    )
}

/// A problem answer in the format of the public API.
#[must_use]
pub fn refuse(status: StatusCode, code: &str, detail: &str) -> Response {
    let mut response = (
        status,
        Json(json!({
            "type": "about:blank",
            "title": status.canonical_reason().unwrap_or("Error"),
            "status": status.as_u16(),
            "code": code,
            "detail": detail,
        })),
    )
        .into_response();
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    response
}

#[derive(Debug, Clone)]
struct Opened {
    who: Option<Caller>,
    sealed: String,
}

/// The idempotency key of the request, if it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdempotencyKey(pub Option<String>);

/// Extracts the caller; a request without one is refused.
#[derive(Debug, Clone)]
pub struct CallerOf {
    /// The caller.
    pub caller: Caller,
    /// Its sealed text, for asking Wrapt something on the caller's behalf.
    pub sealed: String,
}

impl<S: Send + Sync> FromRequestParts<S> for CallerOf {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Response> {
        match parts.extensions.get::<Opened>() {
            Some(Opened {
                who: Some(caller),
                sealed,
            }) => Ok(Self {
                caller: caller.clone(),
                sealed: sealed.clone(),
            }),
            _ => Err(refuse(
                StatusCode::UNAUTHORIZED,
                "caller_missing",
                "This call needs a caller.",
            )),
        }
    }
}

impl<S: Send + Sync> OptionalFromRequestParts<S> for CallerOf {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(
            <Self as FromRequestParts<S>>::from_request_parts(parts, state)
                .await
                .ok(),
        )
    }
}

impl<S: Send + Sync> FromRequestParts<S> for IdempotencyKey {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(parts
            .extensions
            .get::<Self>()
            .cloned()
            .unwrap_or(Self(None)))
    }
}
