//! The admin sign-up endpoints (OS6d, ADR-0120 sections 4 and 5).
//!
//! * `GET` and `PATCH /admin/signup`: who may create an account (`invite`, `domain`, `approval`
//!   or `closed`), the domains `domain` mode admits and the role such a person gets. The view
//!   also says whether some way to verify an address exists (`verification_available`); a change
//!   to `domain` or `approval` without one is `409`, reason `verification_unavailable`.
//! * `GET /admin/signup-requests`, `POST /admin/signup-requests/{id}:approve` and `:deny`: the
//!   queue of people who asked to join, and the admin's decision.
//!
//! Identity authorizes: reads are admin only (a member gets `404`), every change and decision
//! needs a fresh sign-in (`step_up_required`; a personal access token never has one). A change
//! names the `If-Match` revision in the `ETag`. A request is shown with its address until it is
//! approved and never with a token or a hash.

use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, FieldError, Problem, Version};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, IfNoneMatch, Json, Versioned, precondition};
use wrapt_identity::{
    Identity, IdentityError, SignupMode, SignupPolicy, SignupRequest, SignupRequestQuery,
    SignupRequestStatus, UpdateSignupPolicy,
};

/// The most requests a page holds.
const PAGE_MAX: u32 = 200;

pub(crate) fn routes(identity: Identity) -> ApiRouter {
    let api = ApiRouter::<Identity>::new()
        .routes(routes!(admin_signup_get, admin_signup_update))
        .routes(routes!(admin_signup_requests_list))
        .routes(routes!(admin_signup_requests_approve))
        .routes(routes!(admin_signup_requests_deny));
    ApiRouter::new().nest("/api/v1", api).with_state(identity)
}

// ------------------------------------------------------------------------------ wire shapes

/// Who may create an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignupModeView {
    /// Only an invited person (the default).
    Invite,
    /// A verified address on a listed domain creates its own account.
    Domain,
    /// A verified person asks; an admin approves.
    Approval,
    /// Nobody signs up; invites still work.
    Closed,
}

impl From<SignupMode> for SignupModeView {
    fn from(mode: SignupMode) -> Self {
        match mode {
            SignupMode::Invite => Self::Invite,
            SignupMode::Domain => Self::Domain,
            SignupMode::Approval => Self::Approval,
            SignupMode::Closed => Self::Closed,
        }
    }
}

impl From<SignupModeView> for SignupMode {
    fn from(mode: SignupModeView) -> Self {
        match mode {
            SignupModeView::Invite => Self::Invite,
            SignupModeView::Domain => Self::Domain,
            SignupModeView::Approval => Self::Approval,
            SignupModeView::Closed => Self::Closed,
        }
    }
}

/// The role a `domain` sign-up gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignupDomainRole {
    /// A member.
    Member,
    /// A guest.
    Guest,
}

impl From<SignupDomainRole> for Role {
    fn from(role: SignupDomainRole) -> Self {
        match role {
            SignupDomainRole::Member => Self::Member,
            SignupDomainRole::Guest => Self::Guest,
        }
    }
}

/// The role an admin gives an approved person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignupApprovalRole {
    /// A member.
    Member,
    /// A guest.
    Guest,
    /// An admin.
    Admin,
}

impl From<SignupApprovalRole> for Role {
    fn from(role: SignupApprovalRole) -> Self {
        match role {
            SignupApprovalRole::Member => Self::Member,
            SignupApprovalRole::Guest => Self::Guest,
            SignupApprovalRole::Admin => Self::Admin,
        }
    }
}

/// The role a decided request carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignupRequestRole {
    /// A member.
    Member,
    /// A guest.
    Guest,
    /// An admin.
    Admin,
}

impl SignupRequestRole {
    fn from_role(role: Role) -> Result<Self, ApiError> {
        match role {
            Role::Member => Ok(Self::Member),
            Role::Guest => Ok(Self::Guest),
            Role::Admin => Ok(Self::Admin),
        }
    }
}

/// Where a request came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignupRequestSource {
    /// An emailed confirmation.
    Mail,
    /// A verified sign-in with an external provider.
    Oidc,
}

/// Where a request is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignupRequestStatusView {
    /// A mail was sent and its link is not used yet.
    Unconfirmed,
    /// Confirmed; waits for an admin.
    Pending,
    /// An admin approved it; the user exists.
    Approved,
    /// An admin denied it.
    Denied,
}

impl From<SignupRequestStatus> for SignupRequestStatusView {
    fn from(status: SignupRequestStatus) -> Self {
        match status {
            SignupRequestStatus::Unconfirmed => Self::Unconfirmed,
            SignupRequestStatus::Pending => Self::Pending,
            SignupRequestStatus::Approved => Self::Approved,
            SignupRequestStatus::Denied => Self::Denied,
        }
    }
}

impl From<SignupRequestStatusView> for SignupRequestStatus {
    fn from(status: SignupRequestStatusView) -> Self {
        match status {
            SignupRequestStatusView::Unconfirmed => Self::Unconfirmed,
            SignupRequestStatusView::Pending => Self::Pending,
            SignupRequestStatusView::Approved => Self::Approved,
            SignupRequestStatusView::Denied => Self::Denied,
        }
    }
}

/// The instance's sign-up policy.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SignupPolicyView {
    /// Who may create an account.
    pub mode: SignupModeView,
    /// The domains `domain` mode admits (lowercase, exact, no subdomains).
    pub domains: Vec<String>,
    /// The role a `domain` sign-up gets.
    pub domain_role: SignupDomainRole,
    /// Whether some way to verify an address exists: mail plus password sign-in, or an enabled
    /// provider trusted for email. `domain` and `approval` need it.
    pub verification_available: bool,
    /// The row's revision, also the `ETag`; send it back as `If-Match`.
    pub revision: Version,
    /// When it last changed; `null` while it was never changed.
    #[schema(required = true)]
    pub updated_at: Option<Timestamp>,
}

impl SignupPolicyView {
    fn build(policy: SignupPolicy, verification_available: bool) -> Result<Self, ApiError> {
        let domain_role = match policy.domain_role {
            Role::Member => SignupDomainRole::Member,
            Role::Guest => SignupDomainRole::Guest,
            Role::Admin => return Err(ApiError::from_code(ErrorCode::Internal)),
        };
        Ok(Self {
            mode: policy.mode.into(),
            domains: policy.domains,
            domain_role,
            verification_available,
            revision: Version::try_from(policy.revision)
                .map_err(|_| ApiError::from_code(ErrorCode::Internal))?,
            updated_at: policy.updated_at,
        })
    }
}

/// The body of `PATCH /api/v1/admin/signup`: a missing field is left alone.
#[derive(Debug, Clone, Default, Deserialize, garde::Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSignupBody {
    /// The new mode.
    #[serde(default)]
    #[garde(skip)]
    pub mode: Option<SignupModeView>,
    /// The new domain list, at most 50; replaces the old one. Each is a host name.
    #[serde(default)]
    #[garde(skip)]
    pub domains: Option<Vec<String>>,
    /// The role a `domain` sign-up gets.
    #[serde(default)]
    #[garde(skip)]
    pub domain_role: Option<SignupDomainRole>,
}

/// A person's request to join. Never a token or a hash.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SignupRequestView {
    /// The request's id.
    pub id: Uuid,
    /// The address; `null` once approved (the user holds it).
    #[schema(required = true)]
    pub email: Option<String>,
    /// Where it came from.
    pub source: SignupRequestSource,
    /// Where it is.
    pub status: SignupRequestStatusView,
    /// The role the admin chose, once approved.
    #[schema(required = true)]
    pub role: Option<SignupRequestRole>,
    /// When it was asked.
    pub requested_at: Timestamp,
    /// When the address was confirmed.
    #[schema(required = true)]
    pub confirmed_at: Option<Timestamp>,
    /// When an admin decided.
    #[schema(required = true)]
    pub decided_at: Option<Timestamp>,
    /// The admin who decided.
    #[schema(required = true)]
    pub decided_by: Option<Uuid>,
    /// The user an approval created.
    #[schema(required = true)]
    pub user_id: Option<Uuid>,
}

impl TryFrom<SignupRequest> for SignupRequestView {
    type Error = ApiError;

    fn try_from(r: SignupRequest) -> Result<Self, ApiError> {
        let source = match r.source.as_str() {
            "mail" => SignupRequestSource::Mail,
            "oidc" => SignupRequestSource::Oidc,
            _ => return Err(ApiError::from_code(ErrorCode::Internal)),
        };
        Ok(Self {
            id: r.id,
            email: r.email,
            source,
            status: r.status.into(),
            role: r.role.map(SignupRequestRole::from_role).transpose()?,
            requested_at: r.requested_at,
            confirmed_at: r.confirmed_at,
            decided_at: r.decided_at,
            decided_by: r.decided_by.map(|u| u.as_uuid()),
            user_id: r.user_id.map(|u| u.as_uuid()),
        })
    }
}

/// A page of requests, newest first.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SignupRequestPage {
    /// The requests.
    pub items: Vec<SignupRequestView>,
    /// The cursor of the next page; `null` on the last page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// The body of `POST /api/v1/admin/signup-requests/{id}:approve`.
#[derive(Debug, Clone, Deserialize, garde::Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveSignupBody {
    /// The role the new user gets.
    #[garde(skip)]
    pub role: SignupApprovalRole,
}

/// The outcome of an approval.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ApprovedSignupView {
    /// The request's id.
    pub id: Uuid,
    /// Always `approved`.
    pub status: SignupRequestStatusView,
    /// The role the user got.
    pub role: SignupRequestRole,
    /// The user that was created.
    pub user_id: Uuid,
}

// ------------------------------------------------------------------------------ handlers

/// The sign-up policy (admin).
#[utoipa::path(
    get,
    path = "/admin/signup",
    operation_id = "admin_signup_get",
    tag = "platform",
    params(("If-None-Match" = Option<String>, Header, description = "A previously read ETag.")),
    responses(
        (status = 200, description = "The policy", body = SignupPolicyView,
            headers(("ETag" = String, description = "The revision."))),
        (status = 304, description = "Unchanged", headers(("ETag" = String, description = "The revision."))),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_signup_get(
    State(identity): State<Identity>,
    cx: Ctx,
    if_none_match: IfNoneMatch,
) -> Result<Response, ApiError> {
    let policy = identity.get_signup_policy(&cx).await.map_err(problem)?;
    let available = identity
        .signup_verification_available()
        .await
        .map_err(problem)?;
    let view = SignupPolicyView::build(policy, available)?;
    // `verification_available` follows the providers, not the policy row, so the tag also covers
    // the body: a provider change must not read as "not modified".
    Ok(Versioned::new(view.revision, view)
        .varies_with_access()
        .revalidatable()
        .respond(&if_none_match))
}

/// Changes the sign-up policy (admin, fresh sign-in). `If-Match` names the revision read; a stale
/// one is `412`. `domain` and `approval` need a way to verify an address (`409`, reason
/// `verification_unavailable`, otherwise).
#[utoipa::path(
    patch,
    path = "/admin/signup",
    operation_id = "admin_signup_update",
    tag = "platform",
    params(
        ("If-Match" = Option<String>, Header, description = "The ETag read by the caller."),
        ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key."),
    ),
    request_body(content(
        (UpdateSignupBody = "application/merge-patch+json"),
        (UpdateSignupBody = "application/json"),
    )),
    responses(
        (status = 200, description = "The policy", body = SignupPolicyView,
            headers(("ETag" = String, description = "The new revision."))),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "`step_up_required`: a sign-in within 15 minutes is needed", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "`verification_unavailable`: no mail with password sign-in and no provider trusted for email", body = Problem,
            content_type = "application/problem+json"),
        (status = 412, description = "The revision is stale", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "A bad domain, too many domains or a bad role", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_signup_update(
    State(identity): State<Identity>,
    cx: Ctx,
    if_match: IfMatch,
    Json(body): Json<UpdateSignupBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let policy = identity
        .set_signup_policy(
            &cx,
            UpdateSignupPolicy {
                mode: body.mode.map(Into::into),
                domains: body.domains,
                domain_role: body.domain_role.map(Into::into),
            },
            expected,
        )
        .await
        .map_err(problem)?;
    let available = identity
        .signup_verification_available()
        .await
        .map_err(problem)?;
    let view = SignupPolicyView::build(policy, available)?;
    Ok(Versioned::new(view.revision, view).into_response())
}

/// Lists the requests to join, newest first (admin). The list never shows a token or a hash.
#[utoipa::path(
    get,
    path = "/admin/signup-requests",
    operation_id = "admin_signup_requests_list",
    tag = "platform",
    params(
        ("status" = Option<SignupRequestStatusView>, Query, description = "Only requests in this status."),
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous page."),
        ("limit" = Option<u32>, Query, description = "Page size, 1 to 200 (default 50)."),
    ),
    responses(
        (status = 200, description = "A page of requests", body = SignupRequestPage),
        (status = 400, description = "An invalid `status`, `cursor` or `limit`", body = Problem,
            content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_signup_requests_list(
    State(identity): State<Identity>,
    cx: Ctx,
    RawQuery(query): RawQuery,
) -> Result<Json<SignupRequestPage>, ApiError> {
    let q = parse_list_query(query.as_deref().unwrap_or_default())?;
    let page = identity
        .list_signup_requests(&cx, &q)
        .await
        .map_err(problem)?;
    Ok(Json(SignupRequestPage {
        items: page
            .items
            .into_iter()
            .map(SignupRequestView::try_from)
            .collect::<Result<_, _>>()?,
        next_cursor: page.next.map(|id| id.to_string()),
    }))
}

/// Approves a pending request (admin, fresh sign-in): creates the user with the chosen role. A
/// person who asked by mail is mailed a link to set a password when mail is on.
#[utoipa::path(
    post,
    path = "/admin/signup-requests/{id}:approve",
    operation_id = "admin_signup_requests_approve",
    tag = "platform",
    params(
        ("id" = Uuid, Path, description = "The request's id."),
        ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key."),
    ),
    request_body = ApproveSignupBody,
    responses(
        (status = 200, description = "The approval", body = ApprovedSignupView),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "`step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin, or no such request", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "The request is not pending, or a user with the address exists", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_signup_requests_approve(
    State(identity): State<Identity>,
    cx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<ApproveSignupBody>,
) -> Result<Json<ApprovedSignupView>, ApiError> {
    let id = item_id(&id)?;
    let role = Role::from(body.role);
    let approved = identity
        .approve_signup(&cx, id, role)
        .await
        .map_err(problem)?;
    Ok(Json(ApprovedSignupView {
        id: approved.request_id,
        status: SignupRequestStatusView::Approved,
        role: SignupRequestRole::from_role(role)?,
        user_id: approved.user.id.as_uuid(),
    }))
}

/// Denies a pending request (admin, fresh sign-in). Quiet: nobody is told. Denying a denied
/// request changes nothing.
#[utoipa::path(
    post,
    path = "/admin/signup-requests/{id}:deny",
    operation_id = "admin_signup_requests_deny",
    tag = "platform",
    params(
        ("id" = Uuid, Path, description = "The request's id."),
        ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key."),
    ),
    responses(
        (status = 204, description = "Denied"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "`step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin, or no such request", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "The request is not pending", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_signup_requests_deny(
    State(identity): State<Identity>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = item_id(&id)?;
    identity.deny_signup(&cx, id).await.map_err(problem)?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------------------ helpers

/// The id of a route; an unparseable one names nothing.
fn item_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::from_code(ErrorCode::NotFound))
}

fn invalid_parameter(name: &str, message: &str) -> ApiError {
    ApiError::new(
        Problem::new(ErrorCode::InvalidQuery)
            .detail(format!("Invalid query parameter `{name}`: {message}"))
            .field_error(FieldError::new(
                format!("/{name}"),
                "invalid_parameter",
                message,
            )),
    )
}

/// `status`, `cursor` and `limit` (default 50, 1 to 200); anything else is `invalid_query`.
fn parse_list_query(query: &str) -> Result<SignupRequestQuery, ApiError> {
    let mut q = SignupRequestQuery::default();
    let mut seen: Vec<String> = Vec::new();
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let name = name.into_owned();
        if seen.contains(&name) {
            return Err(invalid_parameter(&name, "given more than once"));
        }
        match name.as_str() {
            "status" => {
                q.status = Some(value.parse::<SignupRequestStatus>().map_err(|_| {
                    invalid_parameter("status", "one of unconfirmed, pending, approved, denied")
                })?);
            }
            "cursor" => {
                q.after =
                    Some(Uuid::parse_str(&value).map_err(|_| {
                        invalid_parameter("cursor", "not a cursor this server issued")
                    })?);
            }
            "limit" => {
                let n: u32 = value
                    .parse()
                    .map_err(|_| invalid_parameter("limit", "expected a whole number"))?;
                if !(1..=PAGE_MAX).contains(&n) {
                    return Err(invalid_parameter("limit", "must be 1 to 200"));
                }
                q.limit = Some(n);
            }
            other => return Err(invalid_parameter(other, "unknown parameter")),
        }
        seen.push(name);
    }
    Ok(q)
}

/// Service errors as problems; a conflict also names its `reason`.
fn problem(error: IdentityError) -> ApiError {
    match error {
        IdentityError::Conflict(reason) => ApiError::from_code(ErrorCode::Conflict)
            .with_detail(format!("conflict: {reason}"))
            .with_extension("reason", reason),
        other => ApiError::from(other),
    }
}
