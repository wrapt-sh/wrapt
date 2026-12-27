//! The admin invite endpoints (OB1, ADR-0109 §2, plan section 3.1) and the Users list's first-run
//! block.
//!
//! * `POST /admin/invites`, `GET /admin/invites`, `POST /admin/invites/{id}:resend` and
//!   `POST /admin/invites/{id}:revoke` over identity's invite service. Identity authorizes (admin,
//!   step-up for the `admin` role) and returns the token once; this module sends the email inline
//!   through the platform [`EmailSender`] when the mail transport is enabled (identity must not
//!   depend on the mail crate), reports `email_status`, and never lets a failed email lose the
//!   link.
//! * The create and resend responses carry the link, so both are marked [`OmitStoredBody`]: a
//!   keyed retry never finds it in `api.idempotency`.
//! * [`admin_user_rows`] builds `AdminUser.onboarding` and `invited_by`: identity's facts plus
//!   the checklist progress computed here from the integrations connections as an admin sees them
//!   (a required step is one whose provider is configured).

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};
use wrapt_identity::{
    CreateInvites, CreateOutcome, CreateOutcomeKind, INVITE_PAGE_MAX, Identity, Invite,
    InviteDelivery, InviteKey, InviteQuery, InviteRevokeReason, InviteState, IssuedInvite,
};
use wrapt_integrations_api::IntegrationsService;
use wrapt_mail::Mail;
use wrapt_mail_api::{EmailMessage, EmailTemplate, Html, Mailbox, html, single_line};

use super::dto::{AdminUser, AdminUserOnboarding, InvitePerson, Role};
use super::first_invite::{self, FirstInviteDeps};

/// The default page size.
const DEFAULT_PAGE: u32 = 50;

#[derive(Clone)]
struct InvitesHttp {
    identity: Identity,
    mail: Mail,
    first_invite: FirstInviteDeps,
}

/// The invite routes.
pub(crate) fn routes(first_invite: FirstInviteDeps) -> ApiRouter {
    let (identity, mail) = (first_invite.identity.clone(), first_invite.mail.clone());
    let api = ApiRouter::<InvitesHttp>::new()
        .routes(routes!(admin_invites_create, admin_invites_list))
        .routes(routes!(admin_invites_resend))
        .routes(routes!(admin_invites_revoke));
    ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(InvitesHttp {
            identity,
            mail,
            first_invite,
        })
}

// ------------------------------------------------------------------------------ wire shapes

/// Where an invite stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InviteViewState {
    /// Open and not expired.
    Pending,
    /// Open past its expiry.
    Expired,
    /// Used to sign in.
    Redeemed,
    /// Closed by an admin or replaced.
    Revoked,
}

impl From<InviteState> for InviteViewState {
    fn from(state: InviteState) -> Self {
        match state {
            InviteState::Pending => Self::Pending,
            InviteState::Expired => Self::Expired,
            InviteState::Redeemed => Self::Redeemed,
            InviteState::Revoked => Self::Revoked,
        }
    }
}

/// Why a revoked invite was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InviteViewRevokeReason {
    /// An admin revoked it.
    Revoked,
    /// A resend replaced it.
    Resent,
    /// A new invite for the address replaced an expired one.
    Expired,
}

impl From<InviteRevokeReason> for InviteViewRevokeReason {
    fn from(reason: InviteRevokeReason) -> Self {
        match reason {
            InviteRevokeReason::Revoked => Self::Revoked,
            InviteRevokeReason::Resent => Self::Resent,
            InviteRevokeReason::Expired => Self::Expired,
        }
    }
}

/// How the admin chose to hand the invite over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InviteViewDelivery {
    /// The admin hands the link over.
    Link,
    /// The link is also emailed.
    Email,
}

impl From<InviteDelivery> for InviteViewDelivery {
    fn from(delivery: InviteDelivery) -> Self {
        match delivery {
            InviteDelivery::Link => Self::Link,
            InviteDelivery::Email => Self::Email,
        }
    }
}

/// An invite. It never holds the token or the link.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct InviteView {
    /// The invite's id.
    pub id: Uuid,
    /// The invited address, lowercase.
    pub email: String,
    /// The role the person gets.
    pub role: Role,
    /// `pending`, `expired`, `redeemed` or `revoked`.
    pub state: InviteViewState,
    /// Why it was revoked; `null` unless `state` is `revoked`.
    #[schema(required = true)]
    pub revoke_reason: Option<InviteViewRevokeReason>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it stops working.
    pub expires_at: Timestamp,
    /// When it was used; `null` until then.
    #[schema(required = true)]
    pub redeemed_at: Option<Timestamp>,
    /// When it was closed; `null` unless revoked.
    #[schema(required = true)]
    pub revoked_at: Option<Timestamp>,
    /// The admin who created it.
    pub invited_by: InvitePerson,
    /// The person who redeemed it; `null` until then.
    #[schema(required = true)]
    pub redeemed_user: Option<InvitePerson>,
    /// `link` (the admin hands it over) or `email` (the link was also emailed).
    pub delivery: InviteViewDelivery,
}

impl From<Invite> for InviteView {
    fn from(i: Invite) -> Self {
        Self {
            id: i.id,
            email: i.email,
            role: i.role.into(),
            state: i.state.into(),
            revoke_reason: i.revoke_reason.map(Into::into),
            created_at: i.created_at,
            expires_at: i.expires_at,
            redeemed_at: i.redeemed_at,
            revoked_at: i.revoked_at,
            invited_by: InvitePerson {
                id: i.invited_by.as_uuid(),
                name: i.invited_by_name,
            },
            redeemed_user: i.redeemed_user.zip(i.redeemed_user_name).map(|(id, name)| {
                InvitePerson {
                    id: id.as_uuid(),
                    name,
                }
            }),
            delivery: i.delivery.into(),
        }
    }
}

/// The body of `POST /api/v1/admin/invites`.
#[derive(Debug, Clone, Deserialize, garde::Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateInviteBody {
    /// The addresses, 1 to 50.
    #[garde(length(min = 1, max = 50), inner(length(max = 320)))]
    #[schema(min_items = 1, max_items = 50)]
    pub emails: Vec<String>,
    /// The role every invite grants. `admin` needs a sign-in within 15 minutes.
    #[garde(skip)]
    pub role: Role,
    /// Email the link when the mail transport is enabled (default true).
    #[serde(default)]
    #[garde(skip)]
    pub send_email: Option<bool>,
}

/// What became of one address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CreateInviteOutcome {
    /// An invite was created.
    Invited,
    /// A user with the address exists.
    AlreadyAUser,
    /// An open invite exists: resend it.
    InvitePending,
    /// The address is outside the Workspace domains (member and admin invites).
    InvalidDomain,
    /// The text is not an email address.
    InvalidEmail,
}

impl From<CreateOutcomeKind> for CreateInviteOutcome {
    fn from(kind: CreateOutcomeKind) -> Self {
        match kind {
            CreateOutcomeKind::Invited => Self::Invited,
            CreateOutcomeKind::AlreadyAUser => Self::AlreadyAUser,
            CreateOutcomeKind::InvitePending => Self::InvitePending,
            CreateOutcomeKind::InvalidDomain => Self::InvalidDomain,
            CreateOutcomeKind::InvalidEmail => Self::InvalidEmail,
        }
    }
}

/// Whether the email went out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InviteEmailStatus {
    /// The mail transport accepted it.
    Sent,
    /// Sending failed; the link still works.
    Failed,
    /// No email was asked for or mail is disabled.
    NotRequested,
}

/// The result for one address of `POST /api/v1/admin/invites`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CreateInviteResult {
    /// The address: lowercase when it parsed, as typed otherwise.
    pub email: String,
    /// What happened.
    pub outcome: CreateInviteOutcome,
    /// The invite; only when `outcome` is `invited`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invite: Option<InviteView>,
    /// The link, `https://<origin>/invite#hrn_inv_...`; shown once, only when `invited`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Whether the email went out; only when `invited`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email_status: Option<InviteEmailStatus>,
}

/// The answer of `POST /api/v1/admin/invites`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CreateInviteResponse {
    /// Whether the mail transport is enabled on this server.
    pub email_enabled: bool,
    /// One result per address, in request order.
    pub results: Vec<CreateInviteResult>,
}

/// The optional body of `POST /api/v1/admin/invites/{id}:resend`.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResendInviteBody {
    /// Email the new link when the mail transport is enabled (default true).
    #[serde(default)]
    pub send_email: Option<bool>,
}

/// The answer of `POST /api/v1/admin/invites/{id}:resend`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ResendInviteResponse {
    /// The new invite.
    pub invite: InviteView,
    /// The new link; shown once.
    pub link: String,
    /// Whether the email went out.
    pub email_status: InviteEmailStatus,
}

/// A page of invites, newest first.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct InvitePage {
    /// The invites.
    pub items: Vec<InviteView>,
    /// The cursor of the next page; `null` on the last page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
    /// Whether the mail transport is enabled on this server (as in the create answer).
    pub email_enabled: bool,
}

// ------------------------------------------------------------------------------ the email

/// The invitation email: names the inviter and the role, carries the link, no tracking.
struct InviteEmail {
    inviter: String,
    role: &'static str,
    link: String,
    expires_at: Timestamp,
}

impl EmailTemplate for InviteEmail {
    const ID: &'static str = "identity.invite";

    fn subject(&self) -> String {
        single_line(&format!("{} invited you to Wrapt", self.inviter), 120)
    }

    fn text(&self) -> String {
        format!(
            "{} invited you to Wrapt as {}.\n\nOpen this link and sign in with your Google \
             account to accept: {}\n\nThe link works until {} and can be used once.",
            single_line(&self.inviter, 120),
            self.role,
            self.link,
            self.expires_at,
        )
    }

    fn html(&self) -> Html {
        let link = Html::link(&self.link, "Accept the invitation")
            .unwrap_or_else(|_| Html::escape(&self.link));
        Html::document(
            "You are invited to Wrapt",
            html![
                "<p>",
                single_line(&self.inviter, 120),
                " invited you to Wrapt as ",
                self.role,
                ".</p><p>Sign in with your Google account to accept: ",
                link,
                "</p><p>The link works until ",
                self.expires_at.to_string(),
                " and can be used once.</p>"
            ],
        )
    }
}

/// Sends the invitation inline. A failure never loses the link: the status says `failed` and
/// the response still carries it.
async fn send_invite_email(
    st: &InvitesHttp,
    cx: &Ctx,
    issued: &IssuedInvite,
    to: &str,
) -> InviteEmailStatus {
    let message = Mailbox::new(to, None).and_then(|to| {
        EmailMessage::from_template(
            to,
            &InviteEmail {
                inviter: issued.invite.invited_by_name.clone(),
                role: issued.invite.role.as_str(),
                link: issued.link.clone(),
                expires_at: issued.invite.expires_at,
            },
            format!("identity.invite:{}", issued.invite.id),
        )
    });
    let Ok(message) = message else {
        return InviteEmailStatus::Failed;
    };
    match st.mail.sender().send(cx, message).await {
        Ok(_) => InviteEmailStatus::Sent,
        Err(error) => {
            // The error names a closed code, never an address or the link.
            tracing::warn!(%error, invite_id = %issued.invite.id, "invite email not sent");
            InviteEmailStatus::Failed
        }
    }
}

// ------------------------------------------------------------------------------ handlers

/// Invites people by email address (admin; an `admin` invite needs a sign-in within 15
/// minutes). The link is shown in this response only.
#[utoipa::path(
    post,
    path = "/admin/invites",
    operation_id = "admin_invites_create",
    tag = "platform",
    request_body = CreateInviteBody,
    responses(
        (status = 200, description = "One result per address", body = CreateInviteResponse),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "The instance's first invite waits for the first-invite checklist (`first_invite_checklist_incomplete`, with the blocking `items`), or `account_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "No addresses, more than 50, or an invalid body", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_invites_create(
    State(st): State<InvitesHttp>,
    cx: Ctx,
    Json(body): Json<CreateInviteBody>,
) -> Result<Response, ApiError> {
    // The first invite of the instance waits for the checklist (OV5d, ADR-0125 section 7).
    // `first_invite_pending` refuses a non-admin before anything else is read.
    // In local mode (no account yet) the invite keeps its own earlier answer, `account_required`
    // (OV1b); the checklist shows the account item.
    if st.identity.first_invite_pending(&cx).await?
        && st.identity.instance().local_mode().await?.is_none()
    {
        let checklist =
            first_invite::compute(&st.first_invite, &cx, &st.first_invite.origin()).await?;
        if !checklist.ready {
            let blocking: Vec<serde_json::Value> = checklist
                .items
                .iter()
                .filter(|item| item.blocks())
                .map(|item| {
                    serde_json::json!({
                        "id": item.id,
                        "state": item.state,
                        "detail": item.detail,
                    })
                })
                .collect();
            return Err(
                ApiError::from_code(ErrorCode::FirstInviteChecklistIncomplete)
                    .with_extension("items", serde_json::Value::Array(blocking)),
            );
        }
    }
    let email_enabled = st.mail.is_enabled();
    let want_email = email_enabled && body.send_email.unwrap_or(true);
    let outcomes = st
        .identity
        .create_invites(
            &cx,
            CreateInvites {
                emails: body.emails,
                role: body.role.into(),
                delivery: if want_email {
                    InviteDelivery::Email
                } else {
                    InviteDelivery::Link
                },
            },
        )
        .await?;
    let results = futures_util::future::join_all(
        outcomes
            .into_iter()
            .map(|outcome| result_of(&st, &cx, outcome, want_email)),
    )
    .await;
    let mut response = Json(CreateInviteResponse {
        email_enabled,
        results,
    })
    .into_response();
    // The links are shown once: the idempotency layer completes the key without the body.
    response.extensions_mut().insert(OmitStoredBody);
    Ok(response)
}

async fn result_of(
    st: &InvitesHttp,
    cx: &Ctx,
    outcome: CreateOutcome,
    want_email: bool,
) -> CreateInviteResult {
    let CreateOutcome {
        email,
        kind,
        issued,
    } = outcome;
    let Some(issued) = issued else {
        return CreateInviteResult {
            email,
            outcome: kind.into(),
            invite: None,
            link: None,
            email_status: None,
        };
    };
    let email_status = if want_email {
        send_invite_email(st, cx, &issued, &email).await
    } else {
        InviteEmailStatus::NotRequested
    };
    CreateInviteResult {
        email,
        outcome: kind.into(),
        link: Some(issued.link),
        invite: Some(issued.invite.into()),
        email_status: Some(email_status),
    }
}

/// Lists invites, newest first (admin). The list never shows a link.
#[utoipa::path(
    get,
    path = "/admin/invites",
    operation_id = "admin_invites_list",
    tag = "platform",
    params(
        ("state" = Option<InviteViewState>, Query, description = "Only invites in this state."),
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous page."),
        ("limit" = Option<u32>, Query, description = "Page size, 1 to 100 (default 50)."),
    ),
    responses(
        (status = 200, description = "A page of invites", body = InvitePage),
        (status = 400, description = "An invalid `state`, `cursor` or `limit`", body = Problem,
            content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_invites_list(
    State(st): State<InvitesHttp>,
    cx: Ctx,
    RawQuery(query): RawQuery,
) -> Result<Json<InvitePage>, ApiError> {
    let q = parse_list_query(query.as_deref().unwrap_or_default())?;
    let page = st.identity.list_invites(&cx, q).await?;
    Ok(Json(InvitePage {
        items: page.invites.into_iter().map(Into::into).collect(),
        next_cursor: page.next.map(encode_cursor),
        email_enabled: st.mail.is_enabled(),
    }))
}

/// Replaces a pending or expired invite with a new one (admin; resending an `admin` invite needs
/// a sign-in within 15 minutes). The old invite is revoked with reason `resent`.
#[utoipa::path(
    post,
    path = "/admin/invites/{id}:resend",
    operation_id = "admin_invites_resend",
    tag = "platform",
    params(("id" = Uuid, Path, description = "The invite's id.")),
    request_body = Option<ResendInviteBody>,
    responses(
        (status = 200, description = "The new invite and its link", body = ResendInviteResponse),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "No such invite", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "The invite is redeemed or revoked", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "The body is not valid", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_invites_resend(
    State(st): State<InvitesHttp>,
    cx: Ctx,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let id = item_id(&id)?;
    let body: ResendInviteBody = if body.iter().all(u8::is_ascii_whitespace) {
        ResendInviteBody::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| {
            ApiError::new(
                Problem::new(ErrorCode::ValidationFailed)
                    .detail("The body must be `{}` or `{\"send_email\": true|false}`.")
                    .errors(vec![FieldError::new(
                        "/",
                        "invalid_body",
                        "expected an object with an optional boolean send_email",
                    )]),
            )
        })?
    };
    let email_enabled = st.mail.is_enabled();
    let want_email = email_enabled && body.send_email.unwrap_or(true);
    let issued = st
        .identity
        .resend_invite(
            &cx,
            id,
            if want_email {
                InviteDelivery::Email
            } else {
                InviteDelivery::Link
            },
        )
        .await?;
    let email_status = if want_email {
        let to = issued.invite.email.clone();
        send_invite_email(&st, &cx, &issued, &to).await
    } else {
        InviteEmailStatus::NotRequested
    };
    let mut response = Json(ResendInviteResponse {
        link: issued.link,
        invite: issued.invite.into(),
        email_status,
    })
    .into_response();
    response.extensions_mut().insert(OmitStoredBody);
    Ok(response)
}

/// Revokes an invite that is not redeemed (admin).
#[utoipa::path(
    post,
    path = "/admin/invites/{id}:revoke",
    operation_id = "admin_invites_revoke",
    tag = "platform",
    params(("id" = Uuid, Path, description = "The invite's id.")),
    responses(
        (status = 200, description = "The revoked invite", body = InviteView),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "No such invite", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "The invite is redeemed or already revoked", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_invites_revoke(
    State(st): State<InvitesHttp>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<InviteView>, ApiError> {
    let invite = st.identity.revoke_invite(&cx, item_id(&id)?).await?;
    Ok(Json(invite.into()))
}

// ------------------------------------------------------------------------------ helpers

fn item_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::from_code(ErrorCode::NotFound))
}

#[derive(Serialize, Deserialize)]
struct CursorKey {
    t: Timestamp,
    i: Uuid,
}

fn encode_cursor(key: InviteKey) -> String {
    let json = serde_json::to_vec(&CursorKey {
        t: key.created_at,
        i: key.id,
    })
    .unwrap_or_default();
    URL_SAFE_NO_PAD.encode(json)
}

fn decode_cursor(cursor: &str) -> Option<InviteKey> {
    let bytes = URL_SAFE_NO_PAD.decode(cursor).ok()?;
    let key: CursorKey = serde_json::from_slice(&bytes).ok()?;
    Some(InviteKey {
        created_at: key.t,
        id: key.i,
    })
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

/// `state`, `cursor` and `limit` (default 50, 1 to 100); anything else is `invalid_query`.
fn parse_list_query(query: &str) -> Result<InviteQuery, ApiError> {
    let mut state = None;
    let mut after = None;
    let mut limit = None;
    let mut seen: Vec<String> = Vec::new();
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let name = name.into_owned();
        if seen.contains(&name) {
            return Err(invalid_parameter(&name, "given more than once"));
        }
        match name.as_str() {
            "state" => {
                state = Some(value.parse::<InviteState>().map_err(|_| {
                    invalid_parameter("state", "one of pending, expired, redeemed, revoked")
                })?);
            }
            "cursor" => {
                after = Some(decode_cursor(&value).ok_or_else(|| {
                    invalid_parameter("cursor", "not a cursor this server issued")
                })?);
            }
            "limit" => {
                let n: u32 = value
                    .parse()
                    .map_err(|_| invalid_parameter("limit", "expected a whole number"))?;
                if !(1..=INVITE_PAGE_MAX).contains(&n) {
                    return Err(invalid_parameter("limit", "must be 1 to 100"));
                }
                limit = Some(n);
            }
            other => return Err(invalid_parameter(other, "unknown parameter")),
        }
        seen.push(name);
    }
    Ok(InviteQuery {
        state,
        after,
        limit: limit.unwrap_or(DEFAULT_PAGE),
    })
}

// ------------------------------------------------------------------------------ AdminUser rows

/// What the Users list needs to evaluate the checklist for each person: the shell's own inputs
/// (the instance policy, the plugin gate, the registered steps and the self-report ticks).
#[derive(Clone)]
pub(crate) struct ProgressDeps {
    pub(crate) db: wrapt_db::Db,
    pub(crate) clock: std::sync::Arc<dyn wrapt_core::time::Clock>,
    pub(crate) source: std::sync::Arc<dyn wrapt_shell::StepSource>,
    pub(crate) modules: std::sync::Arc<dyn wrapt_plugins_api::ModuleProbe>,
}

/// The Users list rows: each user with identity's first-run facts and the checklist progress.
/// `steps_done` and `steps_total` are set for pending people only; `needs_attention` for people who are done and
/// have a required connection to reconnect. The progress is the shell's effective step
/// evaluation (required by policy, owner enabled, provider configured, connections as the
/// calling admin reads them, self-report ticks); a failure to read the catalog or the
/// connections leaves the connection steps unmet.
///
/// # Errors
/// Identity's failure to read the facts, or the shell's failure to read the policy.
pub(crate) async fn admin_user_rows(
    identity: &Identity,
    integrations: &dyn IntegrationsService,
    progress: &ProgressDeps,
    cx: &Ctx,
    users: Vec<wrapt_identity::User>,
) -> Result<Vec<AdminUser>, ApiError> {
    let ids: Vec<UserId> = users.iter().map(|u| u.id).collect();
    let facts = identity.onboarding_facts(cx, &ids).await?;
    let catalog = integrations.catalog(cx).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "the Users list could not read the catalog");
        Vec::new()
    });
    let connections = match integrations.list_connections(cx).await {
        Ok(connections) => connections,
        Err(error) => {
            tracing::warn!(%error, "the Users list could not read connections");
            Vec::new()
        }
    };
    let by_user = wrapt_shell::onboarding_progress(
        &progress.db,
        progress.clock.clone(),
        progress.source.as_ref(),
        progress.modules.as_ref(),
        &catalog,
        &connections,
        &ids,
    )
    .await
    .map_err(|error| {
        tracing::warn!(%error, "the Users list could not evaluate the checklist");
        ApiError::from_code(ErrorCode::Internal)
    })?;
    Ok(users
        .into_iter()
        .map(|u| {
            let fact = facts.get(&u.id);
            let state = fact.map_or(wrapt_identity::OnboardingState::Done, |f| f.state);
            let progress = by_user.get(&u.id).copied();
            let (steps_done, steps_total, needs_attention) = match state {
                wrapt_identity::OnboardingState::Pending => (
                    Some(progress.map_or(0, |p| p.done)),
                    Some(progress.map_or(0, |p| p.total)),
                    false,
                ),
                wrapt_identity::OnboardingState::Done => {
                    (None, None, progress.is_some_and(|p| p.attention))
                }
                wrapt_identity::OnboardingState::NotRequired => (None, None, false),
            };
            let onboarding = AdminUserOnboarding {
                state: state.into(),
                onboarded_at: fact.and_then(|f| f.onboarded_at),
                steps_done,
                steps_total,
                needs_attention,
            };
            let invited_by =
                fact.and_then(|f| f.invited_by.as_ref())
                    .map(|(id, name)| InvitePerson {
                        id: id.as_uuid(),
                        name: name.clone(),
                    });
            AdminUser::new(u, onboarding, invited_by)
        })
        .collect())
}
