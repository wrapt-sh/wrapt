//! The idempotency layer (plan D10): claim, run, store or release, and guarded replay.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{CONTENT_TYPE, ETAG, LOCATION};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use wrapt_core::Ctx;
use wrapt_core::ErrorCode;
use wrapt_core::actor::ActorKind;
use wrapt_core::auth::Authenticated;
use wrapt_core::ctx::CtxError;
use wrapt_core::principal::PrincipalKind;

use super::store::{self, Claim, Claimed, Outcome, Owned, Stored};
use super::{
    ClaimAdmission, IdempotencyState, KeptAnswer, NotAdmitted, OmitStoredBody, StoredOutcome,
    read_key,
};
use crate::auth::Authentication;
use crate::classify::{bypasses_idempotency, is_read_class};
use crate::context::RequestInfo;
use crate::error::{ApiError, ResponseResources};
use crate::json::{body_error, is_json_content_type};
use crate::layers::Shared;

/// A response body over this many bytes is completed as omitted.
const MAX_STORED_BODY_BYTES: usize = 1024 * 1024;

/// The response headers a replay restores.
const KEPT_HEADERS: [HeaderName; 3] = [CONTENT_TYPE, ETAG, LOCATION];

const REPLAYED: &str = "idempotent-replayed";

/// How a response is kept in `api.idempotency.response`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredResponse {
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    omitted: bool,
}

/// What the layer knows about the caller and request while it works.
struct Call<'a> {
    state: &'a IdempotencyState,
    shared: &'a Shared,
    who: &'a Authenticated,
    info: &'a RequestInfo,
    cx: Ctx,
}

impl Call<'_> {
    fn now(&self) -> wrapt_core::time::Timestamp {
        self.shared.cx.clock().now()
    }
}

fn ctx_for(shared: &Shared, who: &Authenticated, info: &RequestInfo) -> Result<Ctx, CtxError> {
    Ctx::builder(
        who.actor(),
        Arc::clone(&who.principal),
        shared.cx.clock().clone(),
    )
    .request_id(info.request_id)
    .correlation_id(info.correlation_id)
    .build()
}

fn request_hash(method: &Method, path: &str, query: Option<&str>, body: &[u8]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(method.as_str().as_bytes());
    hasher.update([0]);
    hasher.update(path.as_bytes());
    hasher.update([0]);
    hasher.update(query.unwrap_or("").as_bytes());
    hasher.update([0]);
    hasher.update(body);
    hasher.finalize().to_vec()
}

/// The layer: acts on `POST` and `PATCH` with an `Idempotency-Key`, and requires one of agents
/// and integrations on write `POST`s. A pass-through when the context has no storage.
pub(crate) async fn idempotency(
    State(shared): State<Shared>,
    req: Request,
    next: Next,
) -> Response {
    let Some(state) = shared.cx.idempotency() else {
        return next.run(req).await;
    };
    let Some(info) = req.extensions().get::<RequestInfo>().cloned() else {
        return next.run(req).await;
    };
    let method = req.method().clone();
    if !matches!(method, Method::POST | Method::PATCH)
        || is_read_class(&method, info.classify_path())
        || bypasses_idempotency(&method, info.classify_path())
    {
        return next.run(req).await;
    }
    let Some(Authentication::Authenticated(who)) =
        req.extensions().get::<Authentication>().cloned()
    else {
        return next.run(req).await;
    };

    let key = match read_key(req.headers()) {
        Ok(Some(key)) => key.to_owned(),
        Ok(None) => {
            // The principal's kind decides (an agent whose actor degraded to its user still
            // counts); the actor kinds follow from it.
            let must_send = method == Method::POST
                && (matches!(
                    who.principal.kind,
                    PrincipalKind::Agent | PrincipalKind::ServiceAccount
                ) || matches!(
                    who.actor().kind(),
                    ActorKind::Agent | ActorKind::Integration
                ));
            if must_send {
                return ApiError::from_code(ErrorCode::PreconditionRequired)
                    .with_detail("Send an Idempotency-Key header with this request.")
                    .render(&info);
            }
            return next.run(req).await;
        }
        Err(()) => {
            return ApiError::from_code(ErrorCode::MalformedRequest)
                .with_detail(
                    "Idempotency-Key must be one value of 1 to 64 visible ASCII characters.",
                )
                .render(&info);
        }
    };

    // A transport may refuse the request before anything is claimed or replayed (a request that
    // came over another runner's link): its refusal is returned as it is.
    if let Some(admission) = req.extensions().get::<ClaimAdmission>().cloned()
        && let Some(refusal) = admission.0.admit(&who, req.extensions()).await
    {
        return refusal;
    }

    // Read the body (bounded by the authentication layer) before claiming the key, so an
    // oversized request never leaves a claimed key and never reaches the handler.
    let query = req.uri().query().map(ToOwned::to_owned);
    let (parts, body) = req.into_parts();
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => return body_error(&error).render(&info),
    };
    let hash = request_hash(&method, info.instance(), query.as_deref(), &bytes);

    // Cannot fail: the actor is derived from the principal.
    let Ok(cx) = ctx_for(&shared, &who, &info) else {
        return ApiError::from_code(ErrorCode::Internal).render(&info);
    };
    let call = Call {
        state,
        shared: &shared,
        who: &who,
        info: &info,
        cx,
    };
    let claim = Claim {
        principal: who.credential_id,
        key: &key,
        method: method.as_str(),
        path: info.instance(),
        hash: &hash,
        fingerprint: &who.access_fingerprint,
        now: call.now(),
    };
    match store::claim(&state.db, &call.cx, &claim).await {
        Err(error) => ApiError::from(error).render(&info),
        Ok(Claimed::Reused) => ApiError::from_code(ErrorCode::IdempotencyKeyReused)
            .with_detail("This Idempotency-Key was already used with a different request.")
            .render(&info),
        Ok(Claimed::InProgress) => ApiError::from_code(ErrorCode::IdempotencyInProgress)
            .with_detail("A request with this Idempotency-Key is still running; retry shortly.")
            .render(&info),
        Ok(Claimed::Completed(stored)) => replay(&call, stored).await,
        Ok(Claimed::Proceed(attempt)) => {
            let owned = Owned {
                principal: who.credential_id,
                key: &key,
                attempt,
            };
            // The handler timeout sits outside this layer and can drop this future: the guard
            // then releases the key, as for a 5xx.
            let mut guard = ReleaseOnDrop::new(state, &call.cx, &owned);
            let response = next
                .run(Request::from_parts(parts, Body::from(bytes)))
                .await;
            guard.disarm();
            finish(&call, &owned, method.as_str(), response).await
        }
    }
}

/// Releases the claimed key when the request future is dropped before `finish` runs (the
/// handler timeout or a closed connection cancelled it); ADR-0004: a 5xx releases the key.
struct ReleaseOnDrop {
    db: wrapt_db::Db,
    cx: Ctx,
    principal: uuid::Uuid,
    key: String,
    attempt: uuid::Uuid,
    armed: bool,
}

impl ReleaseOnDrop {
    fn new(state: &IdempotencyState, cx: &Ctx, owned: &Owned<'_>) -> Self {
        Self {
            db: state.db.clone(),
            cx: cx.clone(),
            principal: owned.principal,
            key: owned.key.to_owned(),
            attempt: owned.attempt,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let db = self.db.clone();
        let cx = self.cx.clone();
        let principal = self.principal;
        let key = std::mem::take(&mut self.key);
        let attempt = self.attempt;
        runtime.spawn(async move {
            let owned = Owned {
                principal,
                key: &key,
                attempt,
            };
            if let Err(error) = store::release(&db, &cx, &owned).await {
                tracing::warn!(%error, "could not release an idempotency key after a cancelled request");
            }
        });
    }
}

/// Stores the handler's outcome, or releases the key after a 5xx, a 429 or a response marked
/// [`NotAdmitted`]. One marked [`KeptAnswer`] is given as a replay.
async fn finish(call: &Call<'_>, owned: &Owned<'_>, method: &str, response: Response) -> Response {
    let status = response.status();
    // A refusal before the handler ran (`NotAdmitted`) does not use the key up, as for a 5xx.
    if status.is_server_error()
        || status == StatusCode::TOO_MANY_REQUESTS
        || response.extensions().get::<NotAdmitted>().is_some()
    {
        if let Err(error) = store::release(&call.state.db, &call.cx, owned).await {
            tracing::warn!(request_id = %call.info.request_id, %error, "could not release an idempotency key");
        }
        return response;
    }

    let (mut parts, body) = response.into_parts();
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => {
            // The handler's body failed midway: nothing sensible to store or return.
            if let Err(error) = store::release(&call.state.db, &call.cx, owned).await {
                tracing::warn!(request_id = %call.info.request_id, %error, "could not release an idempotency key");
            }
            return ApiError::from_code(ErrorCode::Internal).render(call.info);
        }
    };
    let resources = parts
        .extensions
        .get::<ResponseResources>()
        .map(|r| r.0.clone())
        .unwrap_or_default();

    let mut stored = to_stored(&parts.headers, &bytes);
    if parts.extensions.get::<OmitStoredBody>().is_some() {
        // The handler said its body must not be kept (a secret shown once).
        stored.body = None;
        stored.omitted = !bytes.is_empty();
    }
    let value = serde_json::to_value(&stored).unwrap_or(Value::Null);
    let outcome = Outcome {
        status: status.as_u16(),
        response: &value,
        resource_ids: &resources,
    };
    if let Err(error) = store::complete(&call.state.db, &call.cx, owned, &outcome, call.now()).await
    {
        // The client still gets its response; the claim ends as abandoned after 60 seconds.
        tracing::warn!(request_id = %call.info.request_id, %error, "could not store an idempotent outcome");
    }
    if parts.extensions.get::<KeptAnswer>().is_some() {
        let stored = Stored {
            method: method.to_owned(),
            path: call.info.instance().to_owned(),
            status: status.as_u16(),
            response: value,
            resource_ids: resources,
            access_fingerprint: call.who.access_fingerprint.clone(),
        };
        return replay(call, stored).await;
    }
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(bytes))
}

fn to_stored(headers: &axum::http::HeaderMap, bytes: &[u8]) -> StoredResponse {
    let kept = KEPT_HEADERS
        .iter()
        .filter_map(|name| {
            let value = headers.get(name)?.to_str().ok()?;
            Some((name.as_str().to_owned(), value.to_owned()))
        })
        .collect();
    let (body, omitted) = if bytes.is_empty() {
        (None, false)
    } else if bytes.len() > MAX_STORED_BODY_BYTES || !is_json_content_type(headers) {
        (None, true)
    } else {
        match serde_json::from_slice::<Value>(bytes) {
            Ok(value) => (Some(value), false),
            Err(_) => (None, true),
        }
    };
    StoredResponse {
        headers: kept,
        body,
        omitted,
    }
}

/// May `stored` be replayed to the current caller, content included?
async fn authorized(call: &Call<'_>, stored: &Stored, response: &StoredResponse) -> bool {
    if stored.access_fingerprint != call.who.access_fingerprint {
        return false;
    }
    if !stored.resource_ids.is_empty() {
        let Some(guard) = &call.state.guard else {
            return false;
        };
        let outcome = StoredOutcome {
            method: stored.method.clone(),
            path: stored.path.clone(),
            status: stored.status,
            resource_ids: stored.resource_ids.clone(),
        };
        return matches!(guard.may_replay(call.who, &outcome).await, Ok(true));
    }
    // No declared resources: a problem or an empty body carries no entity content; a 2xx body
    // does, and its authorization cannot be established.
    let carries_content = (200..300).contains(&stored.status)
        && (response.omitted || response.body.as_ref().is_some_and(|b| !b.is_null()));
    !carries_content
}

fn refused(
    call: &Call<'_>,
    status: u16,
    detail: &str,
    headers: &StoredResponse,
    keep: bool,
) -> Response {
    let mut error = ApiError::from_code(ErrorCode::Conflict)
        .with_detail(detail)
        .with_extension("completed_status", status);
    if keep {
        for name in [ETAG, LOCATION] {
            if let Some(value) = headers
                .headers
                .get(name.as_str())
                .and_then(|v| HeaderValue::from_str(v).ok())
            {
                error = error.with_header(name, value);
            }
        }
    }
    error.render(call.info)
}

async fn replay(call: &Call<'_>, stored: Stored) -> Response {
    let response: StoredResponse =
        serde_json::from_value(stored.response.clone()).unwrap_or(StoredResponse {
            headers: BTreeMap::new(),
            body: None,
            omitted: true,
        });
    let allowed = authorized(call, &stored, &response).await;
    if response.omitted {
        return refused(
            call,
            stored.status,
            "The original request completed; its response was too large to keep. Read the resource instead.",
            &response,
            allowed,
        );
    }
    if !allowed {
        return refused(
            call,
            stored.status,
            "The original request completed, but its response cannot be replayed to you now; read the resource instead.",
            &response,
            false,
        );
    }

    let is_problem = response
        .headers
        .get(CONTENT_TYPE.as_str())
        .is_some_and(|v| v.starts_with("application/problem+json"));
    let body = match response.body {
        None => Vec::new(),
        Some(mut value) => {
            if is_problem && let Some(object) = value.as_object_mut() {
                object.insert(
                    "request_id".to_owned(),
                    Value::String(call.info.request_id.to_string()),
                );
                object.insert(
                    "instance".to_owned(),
                    Value::String(call.info.instance().to_owned()),
                );
            }
            serde_json::to_vec(&value).unwrap_or_default()
        }
    };
    let status = StatusCode::from_u16(stored.status).unwrap_or(StatusCode::OK);
    let mut out = Response::new(Body::from(body));
    *out.status_mut() = status;
    for (name, value) in &response.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::try_from(name.as_str()),
            HeaderValue::from_str(value),
        ) {
            out.headers_mut().insert(name, value);
        }
    }
    out.headers_mut().insert(
        HeaderName::from_static(REPLAYED),
        HeaderValue::from_static("true"),
    );
    out
}
