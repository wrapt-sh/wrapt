//! The status API (D13, PRD-00, ADR-0004): thin handlers over [`IntegrationsService`] under
//! `/api/v1`, tag `integrations`.
//!
//! * The service authorizes every call itself; the handlers add the checks that need the HTTP
//!   principal: the admin role for org connections, the recent sign-in (step-up) for every
//!   change, and the `harness:read` scope for scoped tokens on reads.
//! * Errors are RFC 9457 problems. The standard `code` is the platform's; the service's stable
//!   code (`unknown_provider`, `invalid_config`, `missing_secret`, `unsupported_scope`,
//!   `integrations_key_missing`, `provider_rejected`, `provider_unavailable`) is the `reason`
//!   extension member.
//! * Secrets are write-only: request bodies hold [`SecretValue`](wrapt_integrations_api::dto::SecretValue)s
//!   (redacted `Debug`, no `Serialize`) and nothing here logs a body.
//! * Connect, reconnect and disconnect are audited with ids and outcome only.

use std::collections::BTreeMap;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Redirect, Response};
use garde::Validate;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_authz::{AuthzError, require_admin, require_step_up};
use wrapt_core::principal::{ModuleName, Principal, ScopeLevel};
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_db::Tx;
use wrapt_events::audit;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};
use wrapt_integrations_api::dto::{
    AuthMode, CatalogEntry, ConnectRequest, Connection, ConnectionId, OAuthStart, ReconnectRequest,
    ScopeKind, SecretValue,
};
use wrapt_integrations_api::{IntegrationsError, IntegrationsService as _};

use crate::SCHEMA;
use crate::events::connection_subject;
use crate::oauth::{CallbackParams, OAuthOptions};
use crate::service::Integrations;

/// The status API mounted at `/api/v1`.
#[must_use]
pub fn routes(svc: Integrations) -> ApiRouter {
    let api = ApiRouter::<Integrations>::new()
        .routes(routes!(integrations_catalog))
        .routes(routes!(integrations_list_connections))
        .routes(routes!(integrations_connect))
        .routes(routes!(integrations_reconnect))
        .routes(routes!(integrations_disconnect))
        .routes(routes!(integrations_oauth_callback));
    ApiRouter::<Integrations>::new()
        .nest("/api/v1", api)
        .with_state(svc)
}

/// The body of `POST /integrations/connections:connect`: the service's [`ConnectRequest`] with
/// the validation hook the JSON extractor needs. Unknown members are refused; secrets are
/// write-only and redacted in `Debug`.
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
struct ConnectBody {
    /// The provider id from the catalog.
    #[garde(skip)]
    provider: String,
    /// Organization or user connection.
    #[garde(skip)]
    scope_kind: ScopeKind,
    /// Non-secret settings, validated against the provider's `config_schema`.
    #[serde(default)]
    #[garde(skip)]
    #[schema(value_type = std::collections::BTreeMap<String, Value>, additional_properties = true)]
    config: Map<String, Value>,
    /// Secrets by name; never echoed or logged.
    #[serde(default)]
    #[garde(skip)]
    secrets: BTreeMap<String, SecretValue>,
    /// Optional features of an OAuth provider; a closed list (`email`: ask Google for permission
    /// to send mail, ADR-0110). The consent keeps what the person already granted.
    #[serde(default)]
    #[garde(skip)]
    features: Vec<String>,
    /// Where the callback returns the person: a path under `/settings/connections`,
    /// `/settings/move`, `/inbox/review`, `/r/`, `/crm/`, `/campaigns/`, `/review`, `/welcome`,
    /// `/setup` or `/admin/runners`, with no `//` or scheme; otherwise `422 return_to_invalid`.
    #[serde(default)]
    #[garde(skip)]
    return_to: Option<String>,
}

impl From<ConnectBody> for ConnectRequest {
    fn from(body: ConnectBody) -> Self {
        Self {
            provider: body.provider,
            scope_kind: body.scope_kind,
            config: body.config,
            secrets: body.secrets,
        }
    }
}

/// The body of `POST /integrations/connections/{id}:connect`.
#[derive(Debug, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
struct ReconnectBody {
    /// Replaces the connection's non-secret settings when present.
    #[serde(default)]
    #[garde(skip)]
    #[schema(value_type = Option<std::collections::BTreeMap<String, Value>>, additional_properties = true)]
    config: Option<Map<String, Value>>,
    /// Secrets by name; each becomes a new version. Never echoed or logged.
    #[serde(default)]
    #[garde(skip)]
    secrets: BTreeMap<String, SecretValue>,
    /// As `features` of the connect body.
    #[serde(default)]
    #[garde(skip)]
    features: Vec<String>,
    /// As `return_to` of the connect body.
    #[serde(default)]
    #[garde(skip)]
    return_to: Option<String>,
}

impl From<ReconnectBody> for ReconnectRequest {
    fn from(body: ReconnectBody) -> Self {
        Self {
            config: body.config,
            secrets: body.secrets,
        }
    }
}

/// A service error as a problem with the stable code in `reason`.
fn problem(error: IntegrationsError) -> ApiError {
    let reason = error.code();
    let api = match &error {
        IntegrationsError::KeyMissing => ApiError::new(
            Problem::new(ErrorCode::Conflict)
                .detail("No encryption key is configured, so secrets cannot be stored."),
        ),
        IntegrationsError::InvalidConfig(errors) => ApiError::from(error.clone())
            .with_detail(format!("{} field(s) are invalid.", errors.len()))
            .with_errors(errors.clone()),
        _ => ApiError::from(error),
    };
    api.with_extension("reason", reason)
}

/// A scoped token needs `harness:read`; sessions and unscoped callers pass.
fn require_read(p: &Principal) -> Result<(), AuthzError> {
    let Some(scopes) = &p.scopes else {
        return Ok(());
    };
    let allowed = "harness"
        .parse::<ModuleName>()
        .is_ok_and(|m| scopes.grants_module(m, ScopeLevel::Read));
    if allowed {
        Ok(())
    } else {
        Err(AuthzError::Forbidden(wrapt_authz::Reason::Scope))
    }
}

/// A path id; anything that is not a UUID is the same `404` as a missing connection.
fn id_of(raw: &str) -> Result<ConnectionId, ApiError> {
    if raw.len() == 36
        && let Ok(id) = Uuid::parse_str(raw)
    {
        return Ok(ConnectionId::from_uuid(id));
    }
    Err(problem(IntegrationsError::NotFound))
}

/// Records the outcome of a change: ids, provider and outcome only. A failed audit write is
/// logged and does not turn a finished change into an error.
async fn audit_change<T>(
    svc: &Integrations,
    cx: &wrapt_core::Ctx,
    action: &str,
    provider: Option<&str>,
    connection: Option<Uuid>,
    result: &Result<T, IntegrationsError>,
) {
    let (outcome, code) = match result {
        Ok(_) => (AuditOutcome::Success, None),
        Err(e) => (AuditOutcome::Failed, Some(e.code())),
    };
    audit_record(svc, cx, action, provider, connection, outcome, code).await;
}

/// Writes the audit entry of a change (see [`audit_change`]).
async fn audit_record(
    svc: &Integrations,
    cx: &wrapt_core::Ctx,
    action: &str,
    provider: Option<&str>,
    connection: Option<Uuid>,
    outcome: AuditOutcome,
    code: Option<&str>,
) {
    let mut draft = AuditDraft::new(AuditCategory::Security, action, outcome).details(json!({
        "provider": provider,
        "connection_id": connection.map(|c| c.to_string()),
        "error": code,
    }));
    if let Some(id) = connection
        && let Ok(subject) = connection_subject(id)
    {
        draft = draft.subject(subject.reference, id);
    }
    draft.request_id = Some(cx.request_id());
    let written = async {
        let mut tx = Tx::begin(svc.db(), SCHEMA, cx)
            .await
            .map_err(|e| e.to_string())?;
        audit::record(&mut tx, draft)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())
    }
    .await;
    if let Err(error) = written {
        tracing::error!(%error, action, "integrations: audit write failed");
    }
}

/// The providers this server has, and whether each can be connected now.
#[utoipa::path(
    get,
    path = "/integrations/catalog",
    operation_id = "integrations_catalog",
    tag = "integrations",
    responses((status = 200, description = "The catalog", body = Vec<CatalogEntry>))
)]
async fn integrations_catalog(
    State(svc): State<Integrations>,
    cx: Ctx,
) -> Result<Json<Vec<CatalogEntry>>, ApiError> {
    require_read(cx.principal())?;
    svc.catalog(&cx).await.map(Json).map_err(problem)
}

/// Connections: all of them for admins, a member's own user connections otherwise.
#[utoipa::path(
    get,
    path = "/integrations/connections",
    operation_id = "integrations_list_connections",
    tag = "integrations",
    responses((status = 200, description = "The connections", body = Vec<Connection>))
)]
async fn integrations_list_connections(
    State(svc): State<Integrations>,
    cx: Ctx,
) -> Result<Json<Vec<Connection>>, ApiError> {
    require_read(cx.principal())?;
    svc.list_connections(&cx).await.map(Json).map_err(problem)
}

/// Connects a provider. Organization connections need an admin; every change needs a recent
/// sign-in.
#[utoipa::path(
    post,
    path = "/integrations/connections:connect",
    operation_id = "integrations_connect",
    tag = "integrations",
    request_body = ConnectBody,
    responses(
        (status = 200, description = "The connection", body = Connection),
        (status = 202, description = "An OAuth provider: send the browser to `authorize_url`", body = OAuthStart)
    )
)]
async fn integrations_connect(
    State(svc): State<Integrations>,
    cx: Ctx,
    Json(body): Json<ConnectBody>,
) -> Result<Response, ApiError> {
    if body.scope_kind == ScopeKind::Org {
        require_admin(cx.principal())?;
    }
    require_step_up(cx.principal(), cx.now())?;
    let provider = body.provider.clone();
    if is_oauth(&svc, &provider) {
        if !body.config.is_empty() || !body.secrets.is_empty() {
            return Err(oauth_body_refused());
        }
        let options = OAuthOptions {
            features: body.features,
            return_to: body.return_to,
        };
        return start_oauth(&svc, &cx, &provider, body.scope_kind, None, options).await;
    }
    if !body.features.is_empty() || body.return_to.is_some() {
        return Err(problem(IntegrationsError::UnsupportedFeature));
    }
    let result = svc.connect(&cx, body.into()).await;
    let id = result.as_ref().ok().map(|c| c.id.as_uuid());
    audit_change(
        &svc,
        &cx,
        "integrations.connect",
        Some(&provider),
        id,
        &result,
    )
    .await;
    result.map(|c| Json(c).into_response()).map_err(problem)
}

/// Whether `provider` connects through a consent screen.
fn is_oauth(svc: &Integrations, provider: &str) -> bool {
    svc.descriptor(provider)
        .is_some_and(|d| d.auth_mode == AuthMode::Oauth2)
}

/// The `422` of a body that sends settings or secrets to an OAuth provider.
fn oauth_body_refused() -> ApiError {
    problem(IntegrationsError::InvalidConfig(vec![FieldError::new(
        "/",
        "oauth_provider",
        "an OAuth provider takes no config or secrets; the person grants access on the provider's page",
    )]))
}

/// Starts a consent and answers `202` with the provider's URL.
async fn start_oauth(
    svc: &Integrations,
    cx: &Ctx,
    provider: &str,
    scope: ScopeKind,
    target: Option<ConnectionId>,
    options: OAuthOptions,
) -> Result<Response, ApiError> {
    let result = svc
        .oauth_start_with(cx, provider, scope, target, options)
        .await;
    audit_change(
        svc,
        cx,
        "integrations.oauth_start",
        Some(provider),
        target.map(|t| t.as_uuid()),
        &result,
    )
    .await;
    result
        .map(|start| (StatusCode::ACCEPTED, Json(start)).into_response())
        .map_err(problem)
}

/// The connection the caller may change, or the `404` of a missing or invisible one.
async fn changeable(svc: &Integrations, cx: &Ctx, raw_id: &str) -> Result<Connection, ApiError> {
    let id = id_of(raw_id)?;
    let current = svc.get(cx, id).await.map_err(problem)?;
    if current.scope_kind == ScopeKind::Org {
        require_admin(cx.principal())?;
    }
    require_step_up(cx.principal(), cx.now())?;
    Ok(current)
}

/// Gives a connection new settings or secrets (each secret becomes a new version).
#[utoipa::path(
    post,
    path = "/integrations/connections/{id}:connect",
    operation_id = "integrations_reconnect",
    tag = "integrations",
    params(("id" = Uuid, Path, description = "The connection id.")),
    request_body = ReconnectBody,
    responses(
        (status = 200, description = "The connection", body = Connection),
        (status = 202, description = "An OAuth connection: send the browser to `authorize_url`", body = OAuthStart)
    )
)]
async fn integrations_reconnect(
    State(svc): State<Integrations>,
    cx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<ReconnectBody>,
) -> Result<Response, ApiError> {
    let current = changeable(&svc, &cx, &id).await?;
    if is_oauth(&svc, &current.provider) {
        if body.config.is_some() || !body.secrets.is_empty() {
            return Err(oauth_body_refused());
        }
        let target = current.id;
        let options = OAuthOptions {
            features: body.features,
            return_to: body.return_to,
        };
        return start_oauth(
            &svc,
            &cx,
            &current.provider,
            current.scope_kind,
            Some(target),
            options,
        )
        .await;
    }
    if !body.features.is_empty() || body.return_to.is_some() {
        return Err(problem(IntegrationsError::UnsupportedFeature));
    }
    let result = svc.reconnect(&cx, current.id, body.into()).await;
    audit_change(
        &svc,
        &cx,
        "integrations.reconnect",
        Some(&current.provider),
        Some(current.id.as_uuid()),
        &result,
    )
    .await;
    result.map(|c| Json(c).into_response()).map_err(problem)
}

/// Disconnects a connection: it is revoked and its credentials are deactivated.
#[utoipa::path(
    post,
    path = "/integrations/connections/{id}:disconnect",
    operation_id = "integrations_disconnect",
    tag = "integrations",
    params(("id" = Uuid, Path, description = "The connection id.")),
    responses((status = 200, description = "The connection, revoked", body = Connection))
)]
async fn integrations_disconnect(
    State(svc): State<Integrations>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<Connection>, ApiError> {
    let current = changeable(&svc, &cx, &id).await?;
    let result = svc.disconnect(&cx, current.id).await;
    audit_change(
        &svc,
        &cx,
        "integrations.disconnect",
        Some(&current.provider),
        Some(current.id.as_uuid()),
        &result,
    )
    .await;
    result.map(Json).map_err(problem)
}

/// The query of the provider's redirect. Other members (`scope`, `authuser`, `prompt`, `hd`) are
/// ignored.
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct CallbackQuery {
    /// The `state` issued by `:connect`.
    state: Option<String>,
    /// The authorization code.
    code: Option<String>,
    /// The provider's error code.
    error: Option<String>,
}

/// Where the outcome is shown when the start had no `return_to`, or the state is not trusted. A
/// person who has not finished the first-run checklist (ADR-0109) is sent back to the welcome
/// page, whatever the scope; the query parameters are the same.
fn screen_of(scope: Option<ScopeKind>, pending: bool) -> &'static str {
    if pending {
        return "/welcome";
    }
    match scope {
        Some(ScopeKind::Org) => "/admin/integrations",
        _ => "/settings/connections",
    }
}

fn location(screen: &str, pairs: &[(&str, &str)]) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in pairs {
        query.append_pair(name, value);
    }
    let query = query.finish();
    // `screen` is an in-app path that may already carry a query and a fragment: the outcome
    // joins the query and the fragment stays last.
    let (path, fragment) = match screen.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (screen, None),
    };
    let joiner = match path.split_once('?') {
        None => "?",
        Some((_, existing)) if existing.is_empty() || existing.ends_with('&') => "",
        Some(_) => "&",
    };
    let mut to = format!("{path}{joiner}{query}");
    if let Some(fragment) = fragment {
        to.push('#');
        to.push_str(fragment);
    }
    to
}

/// Where the provider sends the person back. It always answers `303 See Other` with
/// `oauth=connected&provider&connection` or `oauth=failed&reason` (and `provider` when known), so
/// the screen can say what happened. The screen is the start's `return_to` for a success, and
/// for a failure once the state is checked (live, the caller's own); otherwise, and for an
/// unknown, expired or another person's state, the connections screen of the scope. A request
/// without a session is the API's normal `401`.
#[utoipa::path(
    get,
    path = "/integrations/oauth/callback",
    operation_id = "integrations_oauth_callback",
    tag = "integrations",
    params(CallbackQuery),
    responses((
        status = 303,
        description = "Redirect with the outcome to the start's `return_to`, or to the connections screen"
    ))
)]
async fn integrations_oauth_callback(
    State(svc): State<Integrations>,
    cx: Ctx,
    query: Result<Query<CallbackQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let query = query.map(|Query(q)| q).unwrap_or_default();
    let result = svc
        .oauth_complete_with(
            &cx,
            CallbackParams {
                state: query.state,
                code: query.code,
                error: query.error,
            },
        )
        .await;
    match result {
        Ok(done) => {
            let connection = done.connection;
            audit_record(
                &svc,
                &cx,
                "integrations.oauth_callback",
                Some(&connection.provider),
                Some(connection.id.as_uuid()),
                AuditOutcome::Success,
                None,
            )
            .await;
            let id = connection.id.as_uuid().to_string();
            let mut pairs = vec![
                ("oauth", "connected"),
                ("provider", connection.provider.as_str()),
                ("connection", id.as_str()),
            ];
            // Only a flow that asked for email says how it came out.
            if let Some(email) = done.features.iter().find(|f| f.feature == "email") {
                pairs.push(("email", if email.granted { "enabled" } else { "declined" }));
            }
            let screen = done.return_to.as_deref().unwrap_or_else(|| {
                screen_of(
                    Some(connection.scope_kind),
                    cx.principal().onboarding_pending,
                )
            });
            let to = location(screen, &pairs);
            Ok(Redirect::to(&to).into_response())
        }
        Err(failure) if failure.reason == "forbidden" => Err(problem(IntegrationsError::Forbidden)),
        Err(failure) => {
            audit_record(
                &svc,
                &cx,
                "integrations.oauth_callback",
                failure.provider.as_deref(),
                None,
                AuditOutcome::Failed,
                Some(failure.reason),
            )
            .await;
            let mut pairs = vec![("oauth", "failed"), ("reason", failure.reason)];
            if let Some(provider) = failure.provider.as_deref() {
                pairs.push(("provider", provider));
            }
            let screen = failure
                .return_to
                .as_deref()
                .unwrap_or_else(|| screen_of(failure.scope, cx.principal().onboarding_pending));
            let to = location(screen, &pairs);
            Ok(Redirect::to(&to).into_response())
        }
    }
}
