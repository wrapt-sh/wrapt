//! The internal sandbox API (AG3 plan D7-D9), mounted at `/api/internal` on the sandbox listener
//! only: the egress tier's three calls.
//!
//! | Route | What |
//! |---|---|
//! | `GET /sandbox/egress` | the directory: every bound sandbox with addresses, policy and integrations |
//! | `GET /sandbox/{id}/session` | a fresh agent token  |
//! | `POST /sandbox/egress/records` | a batch of egress records, one audit row each |
//!
//! Only the egress tier's own service accounts pass: a service-account principal holding
//! `sandbox:admin` whose account id is in `[sandbox] egress_accounts` (ids, as
//! `wrapt-server service-accounts create` prints them; empty refuses everyone). Every runner's
//! account (a paired runner's, Lima's, the managed local runner's) holds `sandbox:admin` too and is
//! `403` here, as are the console gateway and a control-plane account unless listed. The check
//! runs first in every handler, before a path id, a body, a provider or identity is touched, so a
//! refused caller learns nothing about which sandboxes exist and writes nothing. Every other
//! credential is `401` at the authentication layer or `403` here. The routes are not in the public
//! OpenAPI document. The session body is never logged; an error carries no
//! body of the session.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::json;
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::id::GrantId;
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_db::{Db, Tx};
use wrapt_egress_api::internal::{
    Confirmation, DirectoryResponse, EgressDenial, EgressRecord, MAX_RECORDS_PER_BATCH,
    RecordBatch, SessionResponse,
};
use wrapt_egress_api::{DirectoryError, EgressDirectory};
use wrapt_events::audit;
use wrapt_http::{ApiError, RequestInfo};
use wrapt_identity::{Identity, IdentityError};

use crate::App;

/// The longest sandbox id the session route looks up (identity's own limit).
const SANDBOX_ID_MAX: usize = 128;

/// What the handlers share.
#[derive(Clone)]
struct InternalState {
    identity: Identity,
    db: Db,
    clock: Arc<dyn Clock>,
    egress: Arc<dyn EgressDirectory>,
    /// `[sandbox] egress_accounts`.
    accounts: Arc<[Uuid]>,
}

impl InternalState {
    /// The context the providers and identity's broker calls run under: the platform's, since the
    /// route has already checked who the caller is.
    fn system(&self) -> Ctx {
        Ctx::system("egress", self.clock.clone())
    }
}

/// The routes under `/api/internal`.
pub(super) fn router(app: &App) -> Router {
    let platform = &app.platform;
    let state = InternalState {
        identity: platform.identity.clone(),
        db: platform.db.clone(),
        clock: platform.clock.clone(),
        egress: platform.egress.clone(),
        accounts: platform.sandbox_egress_accounts.clone(),
    };
    Router::new()
        .route("/sandbox/egress", get(directory))
        .route("/sandbox/egress/records", post(records))
        .route("/sandbox/{id}/session", get(session))
        .with_state(state)
}

/// Only the egress tier's listed service accounts (`[sandbox] egress_accounts`, each holding
/// `sandbox:admin`); no runner's account is among them.
async fn require_egress_tier(
    st: &InternalState,
    cx: &Ctx,
    headers: &HeaderMap,
) -> Result<(), ApiError> {
    match super::internal_tickets::require_listed(&st.identity, &st.accounts, cx, headers).await? {
        Some(_) => Ok(()),
        None => Err(ApiError::from_code(ErrorCode::Forbidden).with_detail(
            "The internal sandbox egress API is for the egress tier's listed service account.",
        )),
    }
}

/// A provider failure: `503`, so the egress tier keeps what it had. The provider's message goes to
/// the log, not to the client.
fn unavailable(error: &DirectoryError) -> ApiError {
    tracing::warn!(%error, "an egress directory provider failed");
    ApiError::from_code(ErrorCode::ServiceUnavailable)
}

async fn directory(
    State(st): State<InternalState>,
    cx: wrapt_http::Ctx,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_egress_tier(&st, &cx, &headers).await?;
    let sandboxes = st
        .egress
        .sandboxes(&st.system())
        .await
        .map_err(|e| unavailable(&e))?;
    Ok(axum::Json(DirectoryResponse {
        sandboxes,
        generated_at: cx.now().as_jiff(),
    })
    .into_response())
}

/// `410 grant_revoked` (ADR-0009): the sandbox's latest grant is revoked, expired or stale. There
/// is no such code in the shared table, so the problem is written here, in the same shape.
fn grant_revoked(info: &RequestInfo) -> Response {
    let body = json!({
        "type": "/problems/grant_revoked",
        "title": "Grant revoked",
        "status": 410,
        "code": "grant_revoked",
        "detail": "The agent grant of this sandbox is revoked, expired or from an earlier epoch.",
        "instance": info.instance(),
        "request_id": info.request_id,
    });
    let mut response = Response::new(Body::from(body.to_string()));
    *response.status_mut() = StatusCode::GONE;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn session(
    State(st): State<InternalState>,
    Path(sandbox): Path<String>,
    cx: wrapt_http::Ctx,
    info: RequestInfo,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_egress_tier(&st, &cx, &headers).await?;
    if sandbox.len() > SANDBOX_ID_MAX {
        return Err(ApiError::from_code(ErrorCode::NotFound));
    }
    let system = st.system();
    let granted = match st
        .identity
        .agent_grants()
        .sandbox_session(&system, &sandbox)
        .await
    {
        Ok(session) => session,
        Err(IdentityError::NotFound) => return Err(ApiError::from_code(ErrorCode::NotFound)),
        Err(IdentityError::GrantRevoked) => return Ok(grant_revoked(&info)),
        Err(error) => return Err(ApiError::from(error)),
    };
    let body = SessionResponse {
        credentials: std::collections::BTreeMap::new(),
        grant_id: granted.grant_id.to_string(),
        token: granted.token,
        expires_at: granted.expires_at.as_jiff(),
        epoch: granted.epoch,
        cnf: Confirmation {
            sandbox: granted.sandbox,
        },
        policies: granted.policies,
        toolsets: granted.toolsets,
        subject: granted.subject,
    };
    let mut response = axum::Json(body).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
        })
}

/// Who a record is attributed to: the actor of the grant the egress tier stamped on it when the
/// connection was authorized (when that grant is bound to the record's sandbox), else the latest
/// grant for the sandbox if it is for the record's subject, else the reporting service account.
/// A buffered record therefore keeps its own run's identity after the sandbox id is reused.
async fn actor_of(
    st: &InternalState,
    system: &Ctx,
    cx: &Ctx,
    record: &EgressRecord,
) -> Result<Actor, ApiError> {
    let grants = st.identity.agent_grants();
    if let Some(stamped) = record
        .grant_id
        .as_deref()
        .and_then(|id| id.parse::<GrantId>().ok())
    {
        match grants.get(system, stamped).await {
            Ok(grant) if grant.sandbox_id.as_deref() == Some(record.sandbox.as_str()) => {
                return Ok(grant.actor());
            }
            Ok(_) | Err(IdentityError::NotFound) => {}
            Err(error) => return Err(ApiError::from(error)),
        }
    }
    match grants.latest_for_sandbox(system, &record.sandbox).await {
        Ok(grant) if grant.subject.to_string() == record.subject => Ok(grant.actor()),
        // The service account reports a sandbox that never had a grant, or whose newest grant is
        // for another subject, under its own name.
        Ok(_) | Err(IdentityError::NotFound) => Ok(cx.actor().clone()),
        Err(error) => Err(ApiError::from(error)),
    }
}

/// `POST /sandbox/egress/records`: the platform's append-only egress record (ADR-0057 control 11).
/// One `security` audit row per record, attributed by [`actor_of`], and
/// the denials to the providers. All in one transaction: a provider that fails makes the batch a
/// `503` with nothing written, so the egress tier retries the same batch under the same
/// `Idempotency-Key` (the standard layer replays a completed batch instead of applying it twice).
async fn records(
    State(st): State<InternalState>,
    cx: wrapt_http::Ctx,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    require_egress_tier(&st, &cx, &headers).await?;
    if !is_json(&headers) {
        return Err(ApiError::from_code(ErrorCode::UnsupportedMediaType)
            .with_detail("Send the body as application/json."));
    }
    let batch: RecordBatch = serde_json::from_slice(&body).map_err(|_| {
        ApiError::from_code(ErrorCode::MalformedRequest)
            .with_detail("The body is not a batch of egress records.")
    })?;
    if batch.validate().is_err() {
        return Err(
            ApiError::from_code(ErrorCode::MalformedRequest).with_detail(format!(
                "A batch holds at most {MAX_RECORDS_PER_BATCH} records."
            )),
        );
    }
    if batch.records.is_empty() {
        return Ok(StatusCode::NO_CONTENT);
    }

    // Who each record's agent is, once per distinct (sandbox, grant, subject) of the batch.
    let system = st.system();
    let mut actors: HashMap<(&str, Option<&str>, &str), Actor> = HashMap::new();
    for record in &batch.records {
        let key = (
            record.sandbox.as_str(),
            record.grant_id.as_deref(),
            record.subject.as_str(),
        );
        if actors.contains_key(&key) {
            continue;
        }
        let actor = actor_of(&st, &system, &cx, record).await?;
        actors.insert(key, actor);
    }

    let mut tx = Tx::begin(&st.db, wrapt_identity::SCHEMA, &cx)
        .await
        .map_err(ApiError::from)?;
    for record in &batch.records {
        let key = (
            record.sandbox.as_str(),
            record.grant_id.as_deref(),
            record.subject.as_str(),
        );
        let Some(actor) = actors.get(&key) else {
            continue;
        };
        audit::record_as(&mut tx, actor, crate::egress::audit_draft(record))
            .await
            .map_err(|error| {
                tracing::error!(%error, "an egress audit row could not be written");
                ApiError::from_code(ErrorCode::Internal)
            })?;
    }
    let denials: Vec<EgressDenial> = batch
        .records
        .iter()
        .filter_map(Option::<EgressDenial>::from)
        .collect();
    if !denials.is_empty() {
        st.egress
            .record_denials(&system, &denials)
            .await
            .map_err(|e| unavailable(&e))?;
    }
    tx.commit().await.map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}
