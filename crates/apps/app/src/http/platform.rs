//! The platform's own HTTP routes (plan D14, D15, D16).
//!
//! * health ([`super::health`]);
//! * `GET /api/v1/bootstrap`, `GET /api/v1/me`, the caller's sessions and personal access
//!   tokens, and the admin user list (D14), over [`Identity`]'s service functions: handlers
//!   extract, call identity with the caller's context and map the result to a DTO
//!   ([`super::dto`]). Identity's errors become problems through `HasErrorCode`.
//!
//! `refs` (D15, `http/refs.rs`) and the people directory (ID2, `http/users.rs`) merge in below.

use std::sync::Arc;

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Problem};
use wrapt_db::Db;
use wrapt_events::audit::AuditWriter;
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_http::{ApiError, ApiRouter, Auth, Ctx, Json};
use wrapt_identity::passkey::PasskeyError;
use wrapt_identity::password::{ChangePassword, PasswordError, SessionRequest};
use wrapt_identity::{
    Identity, IdentityError, NewLocalAccount, ProfilePatch, SessionInfo, SetupError, USER_PAGE_MAX,
    UserKey,
};

use super::Readiness;
use super::dto::InvitePerson;
use super::dto::{
    AccountCreate, AdminGrant, AdminGrantCreate, AdminGrantList, AdminGrantPatch, AdminUser,
    AdminUserPage, AdminUserPatch, AgentEpoch, AgentFreezeRequest, Bootstrap, BootstrapPlugin,
    BootstrapProject, BootstrapProjectModule, CreatedPat, Environment, Me, MeUpdate, PasskeyItem,
    PasskeyList, PasskeyRename, PasswordChange, PasswordResetLink, PasswordStatus, PatCreate,
    PatList, Release, SessionList, Telemetry,
};
use crate::Platform;
use crate::builder::ModuleInfo;
use crate::config::{EnvironmentConfig, ReleaseConfig};

/// Every platform route.
pub(crate) fn routes(
    platform: &Platform,
    readiness: &Readiness,
    modules: &[ModuleInfo],
    audit_writer: Option<Arc<AuditWriter>>,
) -> ApiRouter {
    let state = PlatformHttp {
        db: platform.db.clone(),
        identity: platform.identity.clone(),
        settings: platform.settings.clone(),
        release: platform.release.clone(),
        environment: platform.environment,
        env_name: platform.env_name.clone(),
        modules: modules.iter().map(|m| m.id.clone()).collect(),
        integrations: Arc::new(platform.integrations.clone()),
        projects: platform.projects.clone(),
        plugins: platform.plugins.clone(),
        mode: platform.mode.clone(),
        ai: platform.ai.service(),
        progress: super::invites::ProgressDeps {
            db: platform.db.clone(),
            clock: platform.clock.clone(),
            source: platform.step_source(),
            modules: Arc::new(platform.plugin_gate.clone()),
        },
    };
    let first_invite = super::first_invite::FirstInviteDeps {
        identity: platform.identity.clone(),
        mail: platform.mail.clone(),
        threads: platform.threads_late.clone(),
    };
    let api = ApiRouter::<PlatformHttp>::new()
        .routes(routes!(bootstrap))
        .routes(routes!(me, me_update))
        .routes(routes!(sessions_list))
        .routes(routes!(sessions_revoke))
        .routes(routes!(tokens_list, tokens_create))
        .routes(routes!(tokens_revoke))
        .routes(routes!(tokens_revoke_current))
        .routes(routes!(passkeys_list))
        .routes(routes!(passkeys_rename, passkeys_remove))
        .routes(routes!(password_status))
        .routes(routes!(password_change))
        .routes(routes!(account_create))
        .routes(routes!(admin_users_list))
        .routes(routes!(admin_users_update))
        .routes(routes!(admin_users_password_reset_link))
        .routes(routes!(admin_grants_list, admin_grants_create))
        .routes(routes!(admin_grants_update))
        .routes(routes!(admin_agents_freeze))
        .routes(routes!(admin_agents_unfreeze));
    ApiRouter::new()
        .merge(super::health::routes(
            platform.db.clone(),
            readiness.clone(),
            platform.clickhouse.is_some(),
        ))
        .merge(super::version::routes(platform.release.clone()))
        .merge(ApiRouter::new().nest("/api/v1", api).with_state(state))
        .merge(super::settings::routes(platform.settings.clone()))
        .merge(super::admin::routes(platform))
        .merge(super::tickets::routes(platform.identity.clone()))
        .merge(super::signup::routes(platform.identity.clone()))
        .merge(super::auth_providers::routes(platform.identity.clone()))
        .merge(super::sign_in_methods::routes(platform.identity.clone()))
        .merge(super::invites::routes(first_invite.clone()))
        .merge(super::first_invite::routes(first_invite))
        .merge(super::users::routes(
            platform.identity.clone(),
            audit_writer,
        ))
        .merge(super::refs::routes(
            platform.db.clone(),
            platform.graph.clone(),
            std::sync::Arc::new(platform.projects.clone()),
            {
                let gate = platform.plugin_gate.clone();
                std::sync::Arc::new(move || gate.disabled_modules())
            },
        ))
}

/// What the handlers share besides the request: the identity handle and the few configured
/// values bootstrap reports.
#[derive(Clone)]
struct PlatformHttp {
    db: Db,
    identity: Identity,
    settings: wrapt_settings::Settings,
    release: ReleaseConfig,
    environment: EnvironmentConfig,
    env_name: String,
    modules: Arc<[String]>,
    integrations: Arc<dyn wrapt_integrations_api::IntegrationsService>,
    projects: wrapt_projects::Projects,
    plugins: wrapt_plugins::Plugins,
    progress: super::invites::ProgressDeps,
    mode: wrapt_relocation::mode::ModeWatcher,
    /// The model API, asked only for the `shell.ask` route's status (no provider request).
    ai: Arc<dyn wrapt_ai_api::AiService>,
}

// ------------------------------------------------------------------------------ bootstrap, me

/// What the SPA needs to start: the signed-in user, the session's CSRF token and the instance's
/// own facts.
#[utoipa::path(
    get,
    path = "/bootstrap",
    operation_id = "bootstrap_get",
    tag = "platform",
    responses(
        (status = 200, description = "The bootstrap payload", body = Bootstrap),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn bootstrap(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Auth(who): Auth,
) -> Result<Json<Bootstrap>, ApiError> {
    // A personal access token has no session: its CSRF token is empty (bearer requests skip
    // CSRF), and the credential id stands in for the session id.
    let session = SessionInfo {
        id: who.credential_id,
        csrf_token: who.csrf_token.clone().unwrap_or_default(),
        auth_time: who.principal.auth_time,
    };
    let identity = st.identity.bootstrap(&ctx, &session).await?;
    let setup_pending = {
        use wrapt_core::principal::{PrincipalKind, Role};
        let admin = who.principal.role == Role::Admin && who.principal.kind != PrincipalKind::Agent;
        (admin && st.identity.instance().state().await? == wrapt_identity::SetupState::Pending)
            .then_some(true)
    };
    let client = st.settings.client_view(ctx.principal());
    let preferences = wrapt_shell::preferences_for(&st.db, who.principal.user_id)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(Bootstrap {
        user: identity.user.into(),
        role: identity.role.into(),
        data_classes: identity
            .data_classes
            .into_iter()
            .filter_map(|c| crate::http::dto::DataClass::try_from(c).ok())
            .collect(),
        csrf_token: identity.csrf_token,
        settings: client.settings,
        features: client.features,
        release: Release {
            version: st.release.version.clone(),
            min_client_version: st.release.min_client_version.clone(),
        },
        environment: Environment {
            name: st.env_name.clone(),
            data_mode: st.environment.data_mode.into(),
        },
        telemetry: Telemetry { dsn: None },
        modules: st.modules.to_vec(),
        preferences,
        onboarding: identity.onboarding.into(),
        projects: bootstrap_projects(&st.projects, &ctx).await?,
        isolation: st.projects.isolation_on(),
        setup_pending,
        move_state: Some(move_block(&st.mode)),
        ask: Some(wrapt_shell::ask_availability(
            &who.principal,
            st.ai.as_ref(),
        )),
        plugins: Some(bootstrap_plugins(&st.plugins, &ctx).await?),
    }))
}

/// The installed plugins that are on, with the addresses of their screens.
async fn bootstrap_plugins(
    plugins: &wrapt_plugins::Plugins,
    ctx: &Ctx,
) -> Result<Vec<BootstrapPlugin>, ApiError> {
    let offers = plugins
        .process_plugins()
        .map(wrapt_plugins::Programs::offers)
        .unwrap_or_default();
    let installed = plugins.installed(ctx).await.map_err(ApiError::from)?;
    Ok(installed
        .into_iter()
        .filter(|plugin| plugin.state == wrapt_plugins_api::PluginState::Enabled)
        .filter_map(|plugin| {
            let about = plugin.manifest?.plugin;
            let (id, version) = (about.id, about.version.to_string());
            let web = offers
                .iter()
                // Just after an update the program's side may still be at the version before.
                .find(|o| o.id == id && o.manifest.plugin.version == about.version)
                .and_then(|o| o.web.as_ref())
                .map(|web| web.served_at(&format!("/plugins/{id}/{version}/")));
            Some(BootstrapPlugin {
                id,
                name: about.name,
                version,
                web,
            })
        })
        .collect())
}

/// The `move` block of the bootstrap: the mode this process last read.
fn move_block(mode: &wrapt_relocation::mode::ModeWatcher) -> crate::http::dto::MoveBlock {
    use crate::http::dto::{MoveBlock, MoveState};
    use wrapt_relocation_api::Mode;
    let (state, moved_to) = match mode.mode() {
        Mode::Moving => (MoveState::Moving, None),
        Mode::Moved => (MoveState::Moved, mode.moved_to()),
        Mode::Normal | Mode::Receiving => (MoveState::Normal, None),
    };
    MoveBlock { state, moved_to }
}

/// The caller's active projects with their role and the switchable modules' state. A workspace
/// admin reaches every project as `admin`; an agent manages none and sees none.
async fn bootstrap_projects(
    projects: &wrapt_projects::Projects,
    ctx: &Ctx,
) -> Result<Vec<BootstrapProject>, ApiError> {
    use wrapt_core::principal::{PrincipalKind, Role};
    use wrapt_projects_api::{ProjectRole, ProjectStatus, ProjectsService};

    let principal = ctx.principal();
    if principal.kind == PrincipalKind::Agent {
        return Ok(Vec::new());
    }
    let admin = principal.kind == PrincipalKind::System || principal.role == Role::Admin;
    let views = projects.list(ctx, admin).await.map_err(ApiError::from)?;
    let modules = projects.switchable_modules();
    let ids: Vec<_> = views.iter().map(|v| v.project.id).collect();
    let setups = projects
        .module_setups(ctx, &ids)
        .await
        .map_err(ApiError::from)?;
    Ok(views
        .into_iter()
        .filter(|v| v.project.status == ProjectStatus::Active)
        .map(|v| BootstrapProject {
            id: v.project.id.as_uuid(),
            slug: v.project.slug,
            name: v.project.name,
            currency: Some(v.project.currency),
            role: if admin {
                ProjectRole::Admin
            } else {
                v.role.unwrap_or(ProjectRole::Member)
            },
            modules: modules
                .iter()
                .map(|m| BootstrapProjectModule {
                    id: m.clone(),
                    enabled: !v.modules_off.contains(m),
                    setup: setups
                        .iter()
                        .find(|(p, module, _)| *p == v.project.id && module == m)
                        .map(|(_, _, outcome)| *outcome),
                })
                .collect(),
        })
        .collect())
}

/// The signed-in user.
#[utoipa::path(
    get,
    path = "/me",
    operation_id = "me_get",
    tag = "platform",
    responses(
        (status = 200, description = "The caller", body = Me),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn me(State(st): State<PlatformHttp>, ctx: Ctx) -> Result<Json<Me>, ApiError> {
    Ok(Json(st.identity.me(&ctx).await?.into()))
}

/// Saves the caller's own display name and/or time zone. Only the local owner, from a browser
/// session, while the instance is in local mode: outside local mode names come from the sign-in
/// provider, so every person gets `409 profile_managed`; a token gets `403`. There is no user id
/// in the path or body (an `id` member is an unknown field), so another person's profile is
/// unreachable. No step-up: the change touches no credential, role or access. A `null` for
/// either member is refused; an empty patch answers `200` and writes nothing.
#[utoipa::path(
    patch,
    path = "/me",
    operation_id = "me_update",
    tag = "platform",
    request_body(content(
        (MeUpdate = "application/merge-patch+json"),
        (MeUpdate = "application/json"),
    )),
    responses(
        (status = 200, description = "The caller, as `GET /me` answers", body = Me),
        (status = 400, description = "An unknown member (`unknown_field`) or a malformed body", body = Problem,
            content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "Not the local owner, or not in local mode (`profile_managed`)", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "The name (`/display_name`) or the time zone (`/timezone`) is not valid", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn me_update(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Json(body): Json<MeUpdate>,
) -> Result<Json<Me>, ApiError> {
    let patch = ProfilePatch {
        display_name: body.display_name.as_ref().map(Option::as_deref),
        timezone: body.timezone.as_ref().map(Option::as_deref),
    };
    let me = st
        .identity
        .update_local_profile(&ctx, patch)
        .await
        .map_err(profile_error)?;
    Ok(Json(me.into()))
}

/// A refused profile update as a problem: `409` with `reason`, a field error for what the owner
/// can fix. Never a value.
fn profile_error(error: IdentityError) -> ApiError {
    let field = |pointer: &str, code: &str, text: &str| {
        ApiError::from_code(ErrorCode::ValidationFailed).with_errors(vec![FieldError::new(
            pointer,
            code,
            text.to_owned(),
        )])
    };
    match error {
        IdentityError::Conflict(reason) => {
            ApiError::from_code(ErrorCode::Conflict).with_extension("reason", reason)
        }
        IdentityError::Invalid("invalid_name") => field(
            "/display_name",
            "invalid_name",
            "Enter a name of 1 to 100 characters.",
        ),
        IdentityError::Invalid("invalid_timezone") => field(
            "/timezone",
            "invalid_timezone",
            "Choose an IANA time zone such as Europe/Berlin.",
        ),
        other => ApiError::from(other),
    }
}

// ------------------------------------------------------------------------------ sessions

/// The caller's live sessions, newest first; the one making the request is marked `current`.
#[utoipa::path(
    get,
    path = "/me/sessions",
    operation_id = "me_sessions_list",
    tag = "platform",
    responses(
        (status = 200, description = "The caller's sessions", body = SessionList),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn sessions_list(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Auth(who): Auth,
) -> Result<Json<SessionList>, ApiError> {
    let current =
        (who.principal.kind == wrapt_core::principal::PrincipalKind::Session).then(|| {
            SessionInfo {
                id: who.credential_id,
                csrf_token: who.csrf_token.clone().unwrap_or_default(),
                auth_time: who.principal.auth_time,
            }
        });
    let items = st
        .identity
        .sessions()
        .list_mine(&ctx, current.as_ref())
        .await?;
    Ok(Json(SessionList {
        items: items.into_iter().map(Into::into).collect(),
    }))
}

/// Revokes one of the caller's own sessions.
#[utoipa::path(
    delete,
    path = "/me/sessions/{id}",
    operation_id = "me_sessions_revoke",
    tag = "platform",
    params(("id" = Uuid, Path, description = "The session's id.")),
    responses(
        (status = 204, description = "The session is revoked"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not one of the caller's sessions", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn sessions_revoke(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    st.identity
        .sessions()
        .revoke_mine(&ctx, item_id(&id)?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------------------ tokens

/// The caller's personal access tokens that are not revoked, newest first. Metadata only.
#[utoipa::path(
    get,
    path = "/me/tokens",
    operation_id = "me_tokens_list",
    tag = "platform",
    responses(
        (status = 200, description = "The caller's tokens", body = PatList),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn tokens_list(State(st): State<PlatformHttp>, ctx: Ctx) -> Result<Json<PatList>, ApiError> {
    let items = st.identity.tokens().list_mine(&ctx).await?;
    Ok(Json(PatList {
        items: items.into_iter().map(Into::into).collect(),
    }))
}

/// Creates a personal access token. Needs a browser session that signed in within 15 minutes.
/// The token is in the response once; the response is never stored under an `Idempotency-Key`,
/// so a retry with the same key is a `409 conflict` that says the first attempt completed.
#[utoipa::path(
    post,
    path = "/me/tokens",
    operation_id = "me_tokens_create",
    tag = "platform",
    params(("Idempotency-Key" = Option<String>, Header,
        description = "A client-chosen key (1 to 64 visible ASCII characters). A retry with the same key is a 409 and creates no second token.")),
    request_body = PatCreate,
    responses(
        (status = 201, description = "The new token, shown once", body = CreatedPat),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not a session, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "The body is not valid", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn tokens_create(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Json(body): Json<PatCreate>,
) -> Result<Response, ApiError> {
    let created = st
        .identity
        .tokens()
        .create(&ctx, body.into_request())
        .await?;
    let mut response = (StatusCode::CREATED, Json(CreatedPat::from(created))).into_response();
    // The secret is shown once: KR7's idempotency layer completes the key without the body.
    response.extensions_mut().insert(OmitStoredBody);
    Ok(response)
}

/// Revokes one of the caller's tokens. Needs a browser session that signed in within 15 minutes.
#[utoipa::path(
    delete,
    path = "/me/tokens/{id}",
    operation_id = "me_tokens_revoke",
    tag = "platform",
    params(("id" = Uuid, Path, description = "The token's id.")),
    responses(
        (status = 204, description = "The token is revoked"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "`step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not one of the caller's tokens", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn tokens_revoke(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    st.identity
        .tokens()
        .revoke_mine(&ctx, item_id(&id)?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Revokes the personal access token that authenticated this request. No body and no step-up: it
/// only removes the credential's own power (the desktop app's sign-out). Only a personal access
/// token may call it; a browser session signs out through `/auth/logout`. A second call with the
/// same token is `401`, as for any revoked token.
#[utoipa::path(
    post,
    path = "/me/tokens:revokeCurrent",
    operation_id = "me_tokens_revoke_current",
    tag = "platform",
    responses(
        (status = 204, description = "The calling token is revoked"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not a personal access token", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn tokens_revoke_current(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Auth(who): Auth,
) -> Result<StatusCode, ApiError> {
    st.identity
        .tokens()
        .revoke_current(&ctx, who.credential_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------------------ password

/// Whether the caller has a password, and since when. Never the hash.
#[utoipa::path(
    get,
    path = "/me/password",
    operation_id = "me_password_get",
    tag = "platform",
    responses(
        (status = 200, description = "Whether a password is set", body = PasswordStatus),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn password_status(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
) -> Result<Json<PasswordStatus>, ApiError> {
    Ok(Json(st.identity.passwords().status(&ctx).await?.into()))
}

/// Sets the caller's first password or changes it (ADR-0120). The first password needs a browser
/// session that signed in within 15 minutes and no current password; a change needs
/// `current_password`. A change revokes the caller's other sessions and personal access tokens
/// (not service-account tokens, not this session). A browser session only; a token is refused.
/// The request is never stored under an `Idempotency-Key`: it carries passwords.
#[utoipa::path(
    post,
    path = "/me/password:change",
    operation_id = "me_password_change",
    tag = "platform",
    request_body = PasswordChange,
    responses(
        (status = 204, description = "The password is set"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session, or `step_up_required` for the first password", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Password sign-in is not enabled", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "The password changed while the request ran", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "The new password does not meet the policy, or the current password is missing or wrong", body = Problem,
            content_type = "application/problem+json"),
        (status = 429, description = "Too many wrong current passwords; see `Retry-After`", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn password_change(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Auth(who): Auth,
    Json(body): Json<PasswordChange>,
) -> Result<StatusCode, ApiError> {
    st.identity
        .passwords()
        .change(
            &ctx,
            Some(who.credential_id),
            &ChangePassword {
                current: body.current_password.as_deref(),
                new: &body.new_password,
            },
        )
        .await
        .map_err(password_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Creates the local owner's account (OV1b D8): a real address, a name and a password for the one
/// person of an instance in local mode. It ends local mode, revokes every `local` session and
/// answers with the new password session's cookie; the SPA reloads bootstrap because the CSRF
/// token changed. Only the local owner, from a browser session that signed in within 15 minutes.
/// The request is never stored under an `Idempotency-Key`: it carries a password.
#[utoipa::path(
    post,
    path = "/me/account:create",
    operation_id = "me_account_create",
    tag = "platform",
    request_body = AccountCreate,
    responses(
        (status = 204, description = "The account exists and a new session cookie is set"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "The caller is not the local owner, or local mode is off", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "The address belongs to someone else (`email_unavailable`)", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "The address or name is not valid, or the password does not meet the policy", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn account_create(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    headers: HeaderMap,
    Json(body): Json<AccountCreate>,
) -> Result<Response, ApiError> {
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let started = st
        .identity
        .create_local_account(
            &ctx,
            &SessionRequest {
                presented: None,
                ip: None,
                user_agent,
            },
            NewLocalAccount {
                email: &body.email,
                display_name: body.display_name.as_deref(),
                password: &body.password,
            },
        )
        .await
        .map_err(account_error)?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    let cookie = HeaderValue::from_str(&started.set_cookie)
        .map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
    response.headers_mut().append(header::SET_COOKIE, cookie);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.extensions_mut().insert(OmitStoredBody);
    Ok(response)
}

/// A refused account creation as a problem: a field error for what the owner can fix, `409` for a
/// taken address. Never the password or the address.
fn account_error(error: SetupError) -> ApiError {
    let field = |pointer: &str, code: &str, text: &str| {
        vec![FieldError::new(pointer, code, text.to_owned())]
    };
    match error {
        SetupError::Policy(violation) => ApiError::from_code(ErrorCode::ValidationFailed)
            .with_errors(field("/password", violation.code(), &violation.to_string())),
        SetupError::Validation("email_unavailable") => ApiError::from_code(ErrorCode::Conflict)
            .with_errors(field(
                "/email",
                "email_unavailable",
                "this address is already in use",
            )),
        SetupError::Validation(code) => {
            let pointer = if code == "invalid_name" {
                "/display_name"
            } else {
                "/email"
            };
            ApiError::from_code(ErrorCode::ValidationFailed).with_errors(field(
                pointer,
                code,
                "this value cannot be used",
            ))
        }
        SetupError::Error(e) => ApiError::from(e),
        SetupError::NotFound
        | SetupError::Complete
        | SetupError::AdminExists
        | SetupError::Invalid
        | SetupError::PasswordOff => ApiError::from_code(ErrorCode::NotFound),
    }
}

/// A refused password operation as a problem: a field error for what the person can fix, a
/// `Retry-After` for a throttle. Never the password.
fn password_error(error: IdentityError) -> ApiError {
    let IdentityError::Password(refusal) = &error else {
        return ApiError::from(error);
    };
    let api = ApiError::from_code(refusal.error_code());
    match refusal {
        PasswordError::Throttled { retry_after_secs } => {
            match HeaderValue::from_str(&retry_after_secs.to_string()) {
                Ok(value) => api.with_header(axum::http::header::RETRY_AFTER, value),
                Err(_) => api,
            }
        }
        other => match other.field() {
            Some((pointer, code)) => {
                api.with_errors(vec![FieldError::new(pointer, code, other.to_string())])
            }
            None => api,
        },
    }
}

// ------------------------------------------------------------------------------ passkeys

/// The caller's passkeys and the state of the method (ADR-0120). Always answers for a signed-in
/// person, also with the method off, so retained passkeys stay visible and removable. Never any
/// credential material.
#[utoipa::path(
    get,
    path = "/me/passkeys",
    operation_id = "me_passkeys_list",
    tag = "platform",
    responses(
        (status = 200, description = "Whether passkeys are enabled and supported, and the caller's passkeys", body = PasskeyList),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn passkeys_list(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
) -> Result<Json<PasskeyList>, ApiError> {
    Ok(Json(st.identity.passkeys().list(&ctx).await?.into()))
}

/// Renames one of the caller's passkeys. A browser session only; available while the method is
/// off.
#[utoipa::path(
    patch,
    path = "/me/passkeys/{id}",
    operation_id = "me_passkeys_rename",
    tag = "platform",
    params(("id" = Uuid, Path, description = "The passkey's id.")),
    request_body = PasskeyRename,
    responses(
        (status = 200, description = "The renamed passkey", body = PasskeyItem),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not one of the caller's passkeys", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "The name is empty, too long or has control characters (`invalid_name`)", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn passkeys_rename(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<PasskeyRename>,
) -> Result<Json<PasskeyItem>, ApiError> {
    let view = st
        .identity
        .passkeys()
        .rename(&ctx, item_id(&id)?, &body.name)
        .await
        .map_err(passkey_error)?;
    Ok(Json(view.into()))
}

/// Removes one of the caller's passkeys. A browser session that signed in within 15 minutes.
/// Refused while it is the person's last way to sign in (`409`, reason `last_sign_in_method`).
/// Available while the method is off.
#[utoipa::path(
    delete,
    path = "/me/passkeys/{id}",
    operation_id = "me_passkeys_remove",
    tag = "platform",
    params(("id" = Uuid, Path, description = "The passkey's id.")),
    responses(
        (status = 204, description = "The passkey is removed"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not one of the caller's passkeys", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "`last_sign_in_method` (in `reason`): no other usable way to sign in would remain", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn passkeys_remove(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    st.identity
        .passkeys()
        .remove(&ctx, item_id(&id)?)
        .await
        .map_err(passkey_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// A refused passkey operation as a problem: the stable code in `reason`, a field error for a bad
/// name. Never a name's content.
fn passkey_error(error: IdentityError) -> ApiError {
    let IdentityError::Passkey(refusal) = &error else {
        return ApiError::from(error);
    };
    let api = ApiError::from_code(refusal.error_code()).with_extension("reason", refusal.code());
    match refusal {
        PasskeyError::InvalidName => api.with_errors(vec![FieldError::new(
            "/name",
            refusal.code(),
            refusal.to_string(),
        )]),
        _ => api,
    }
}

// ------------------------------------------------------------------------------ admin users

/// The users, oldest first (admin). Every status is listed; the system user is not.
#[utoipa::path(
    get,
    path = "/admin/users",
    operation_id = "admin_users_list",
    tag = "platform",
    params(
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous page."),
        ("limit" = Option<u32>, Query, description = "Page size, 1 to 200 (default 50)."),
    ),
    responses(
        (status = 200, description = "A page of users", body = AdminUserPage),
        (status = 400, description = "An invalid `cursor` or `limit`", body = Problem,
            content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_users_list(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    RawQuery(query): RawQuery,
) -> Result<Json<AdminUserPage>, ApiError> {
    let (after, limit) = parse_page_query(query.as_deref().unwrap_or_default())?;
    let page = st.identity.list_users(&ctx, after, limit).await?;
    let items = super::invites::admin_user_rows(
        &st.identity,
        st.integrations.as_ref(),
        &st.progress,
        &ctx,
        page.users,
    )
    .await?;
    Ok(Json(AdminUserPage {
        items,
        next_cursor: page.next.map(encode_cursor),
    }))
}

/// Changes a user's role with an RFC 7396 merge patch (admin; needs a sign-in within 15
/// minutes). The last admin cannot be demoted.
#[utoipa::path(
    patch,
    path = "/admin/users/{id}",
    operation_id = "admin_users_update",
    tag = "platform",
    params(("id" = Uuid, Path, description = "The user's id.")),
    request_body(content(
        (AdminUserPatch = "application/merge-patch+json"),
        (AdminUserPatch = "application/json"),
    )),
    responses(
        (status = 200, description = "The updated user", body = AdminUser),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "No such user", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "The last admin, or the system user", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "The patch is not valid", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_users_update(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    Json(patch): Json<AdminUserPatch>,
) -> Result<Json<AdminUser>, ApiError> {
    let user = UserId::from_uuid(item_id(&id)?);
    let Some(role) = patch.role else {
        return Err(ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail("The patch changes nothing: `role` is the only member a patch can set.")
                .errors(vec![FieldError::new(
                    "/role",
                    "required",
                    "a role is required",
                )]),
        ));
    };
    let updated = st.identity.set_role(&ctx, user, role.into()).await?;
    let mut rows = super::invites::admin_user_rows(
        &st.identity,
        st.integrations.as_ref(),
        &st.progress,
        &ctx,
        vec![updated],
    )
    .await?;
    rows.pop()
        .map(Json)
        .ok_or_else(|| ApiError::from_code(ErrorCode::NotFound))
}

/// Issues a password-reset link for a person (admin, with a sign-in within 15 minutes; a token
/// never passes). The link is shown in this response only: it is not stored, so a keyed retry
/// cannot replay it and issues nothing. It lasts 24 hours and is used like a mailed link; an admin
/// can neither set nor read anyone's password. Answers `404` while password sign-in is off.
#[utoipa::path(
    post,
    path = "/admin/users/{id}/password-reset-link",
    operation_id = "admin_users_password_reset_link",
    tag = "platform",
    params(("id" = Uuid, Path, description = "The user's id.")),
    responses(
        (status = 200, description = "The link, shown once", body = PasswordResetLink),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "No such user, or password sign-in is off", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "The person is suspended or deactivated", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_users_password_reset_link(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let user = UserId::from_uuid(item_id(&id)?);
    let issued = st
        .identity
        .passwords()
        .issue_reset_link(&ctx, user)
        .await
        .map_err(password_error)?;
    let mut response = Json(PasswordResetLink {
        url: issued.link,
        expires_at: issued.expires_at,
    })
    .into_response();
    // Shown once: the idempotency layer completes the key without the body.
    response.extensions_mut().insert(OmitStoredBody);
    Ok(response)
}

// ---------------------------------------------------------------------------- admin grants

/// A grant as the admin API shows it: the granter by name (one directory call per response).
async fn admin_grant_rows(
    st: &PlatformHttp,
    ctx: &Ctx,
    grants: Vec<wrapt_identity::Grant>,
) -> Result<Vec<AdminGrant>, ApiError> {
    let by: Vec<UserId> = grants.iter().map(|g| g.granted_by).collect();
    let names = st.identity.display_names(ctx, &by).await?;
    grants
        .into_iter()
        .map(|g| {
            let data_class = super::dto::DataClass::try_from(g.data_class)
                .map_err(|_| ApiError::from_code(ErrorCode::NotFound))?;
            Ok(AdminGrant {
                id: g.id,
                user_id: g.principal_id,
                data_class,
                reason: g.reason,
                granted_by: InvitePerson {
                    id: g.granted_by.as_uuid(),
                    name: names
                        .get(&g.granted_by)
                        .map_or_else(String::new, |p| p.display_name.clone()),
                },
                granted_at: g.granted_at,
                expires_at: g.expires_at,
                revoked_at: g.revoked_at,
            })
        })
        .collect()
}

/// The active data-class grants to people, oldest first (admin). Grants to groups and of
/// plugin classes are not listed.
#[utoipa::path(
    get,
    path = "/admin/grants",
    operation_id = "admin_grants_list",
    tag = "platform",
    responses(
        (status = 200, description = "The active grants to people", body = AdminGrantList),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_grants_list(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
) -> Result<Json<AdminGrantList>, ApiError> {
    let grants = st.identity.list_grants(&ctx).await?;
    Ok(Json(AdminGrantList {
        items: admin_grant_rows(&st, &ctx, grants).await?,
    }))
}

/// Grants a built-in data class to a person, an admin themselves included (admin; needs a
/// sign-in within 15 minutes). The change is audited under the admin's name with the reason.
#[utoipa::path(
    post,
    path = "/admin/grants",
    operation_id = "admin_grants_create",
    tag = "platform",
    request_body = AdminGrantCreate,
    responses(
        (status = 201, description = "The new grant", body = AdminGrant),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "No such person", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "The system user, or the person already holds the class", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "The body is not valid", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_grants_create(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Json(body): Json<AdminGrantCreate>,
) -> Result<Response, ApiError> {
    let mut errors = Vec::new();
    let reason_chars = body.reason.trim().chars().count();
    if !(1..=1000).contains(&reason_chars) {
        errors.push(FieldError::new(
            "/reason",
            "length",
            "the reason must be between 1 and 1000 characters",
        ));
    }
    if body.expires_at.is_some_and(|at| at <= ctx.now()) {
        errors.push(FieldError::new(
            "/expires_at",
            "future",
            "the expiry must be in the future",
        ));
    }
    if !errors.is_empty() {
        return Err(ApiError::new(
            Problem::new(ErrorCode::ValidationFailed).errors(errors),
        ));
    }
    let grant = st
        .identity
        .grant_data_class(
            &ctx,
            wrapt_identity::GrantTarget::User(UserId::from_uuid(body.user_id)),
            body.data_class.into(),
            &body.reason,
            body.expires_at,
        )
        .await?;
    let mut rows = admin_grant_rows(&st, &ctx, vec![grant]).await?;
    let row = rows
        .pop()
        .ok_or_else(|| ApiError::from_code(ErrorCode::NotFound))?;
    Ok((StatusCode::CREATED, Json(row)).into_response())
}

/// Revokes a grant with an RFC 7396 merge patch (admin; needs a sign-in within 15 minutes):
/// `{"revoked": true}` is the only patch. Revoking a revoked grant answers the same grant.
#[utoipa::path(
    patch,
    path = "/admin/grants/{id}",
    operation_id = "admin_grants_update",
    tag = "platform",
    params(("id" = Uuid, Path, description = "The grant's id.")),
    request_body(content(
        (AdminGrantPatch = "application/merge-patch+json"),
        (AdminGrantPatch = "application/json"),
    )),
    responses(
        (status = 200, description = "The revoked grant", body = AdminGrant),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "No such grant to a person", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "The patch is not valid", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_grants_update(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    Json(patch): Json<AdminGrantPatch>,
) -> Result<Json<AdminGrant>, ApiError> {
    let grant_id = item_id(&id)?;
    if patch.revoked != Some(true) {
        return Err(ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail("The patch changes nothing: `revoked: true` is the only change a patch can make.")
                .errors(vec![FieldError::new(
                    "/revoked",
                    "required",
                    "`revoked` must be true",
                )]),
        ));
    }
    let grant = st.identity.revoke_person_grant(&ctx, grant_id).await?;
    let mut rows = admin_grant_rows(&st, &ctx, vec![grant]).await?;
    rows.pop()
        .map(Json)
        .ok_or_else(|| ApiError::from_code(ErrorCode::NotFound))
}

/// Freezes every agent (admin; needs a sign-in within 15 minutes): the agent epoch advances, so
/// every existing agent grant and token fails at once (ADR-0057 control 13). Freezing while
/// frozen changes nothing.
#[utoipa::path(
    post,
    path = "/admin/agents:freeze",
    operation_id = "admin_agents_freeze",
    tag = "platform",
    request_body = AgentFreezeRequest,
    responses(
        (status = 200, description = "The epoch and the flag after the freeze", body = AgentEpoch),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "The reason is missing or too long", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_agents_freeze(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Json(body): Json<AgentFreezeRequest>,
) -> Result<Json<AgentEpoch>, ApiError> {
    let state = st
        .identity
        .agent_grants()
        .freeze(&ctx, &body.reason)
        .await?;
    Ok(Json(state.into()))
}

/// Lifts the agent freeze (admin; needs a sign-in within 15 minutes). The epoch stays, so only
/// grants issued afterwards work. Unfreezing while not frozen changes nothing.
#[utoipa::path(
    post,
    path = "/admin/agents:unfreeze",
    operation_id = "admin_agents_unfreeze",
    tag = "platform",
    request_body = AgentFreezeRequest,
    responses(
        (status = 200, description = "The epoch and the flag after the unfreeze", body = AgentEpoch),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin, or `step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "The reason is missing or too long", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_agents_unfreeze(
    State(st): State<PlatformHttp>,
    ctx: Ctx,
    Json(body): Json<AgentFreezeRequest>,
) -> Result<Json<AgentEpoch>, ApiError> {
    let state = st
        .identity
        .agent_grants()
        .unfreeze(&ctx, &body.reason)
        .await?;
    Ok(Json(state.into()))
}

// ------------------------------------------------------------------------------ helpers

/// An item path segment: a UUID, else `404 not_found` (probing says no more than "not found").
fn item_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::from_code(ErrorCode::NotFound))
}

/// What a user-list cursor carries: the key of the last row of the page.
#[derive(Serialize, Deserialize)]
struct CursorKey {
    t: Timestamp,
    i: Uuid,
}

/// The opaque cursor of a key: base64url of its JSON.
fn encode_cursor(key: UserKey) -> String {
    let json = serde_json::to_vec(&CursorKey {
        t: key.created_at,
        i: key.id.as_uuid(),
    })
    .unwrap_or_default();
    URL_SAFE_NO_PAD.encode(json)
}

fn decode_cursor(cursor: &str) -> Option<UserKey> {
    let bytes = URL_SAFE_NO_PAD.decode(cursor).ok()?;
    let key: CursorKey = serde_json::from_slice(&bytes).ok()?;
    Some(UserKey {
        created_at: key.t,
        id: UserId::from_uuid(key.i),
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

/// `cursor` and `limit` (default 50, 1 to 200); anything else is `invalid_query`.
fn parse_page_query(query: &str) -> Result<(Option<UserKey>, u32), ApiError> {
    let mut after = None;
    let mut limit = None;
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match name.as_ref() {
            "cursor" if after.is_none() => {
                after = Some(decode_cursor(&value).ok_or_else(|| {
                    invalid_parameter("cursor", "not a cursor this server issued")
                })?);
            }
            "limit" if limit.is_none() => {
                let n: u32 = value
                    .parse()
                    .map_err(|_| invalid_parameter("limit", "expected a whole number"))?;
                if !(1..=USER_PAGE_MAX).contains(&n) {
                    return Err(invalid_parameter("limit", "must be 1 to 200"));
                }
                limit = Some(n);
            }
            "cursor" | "limit" => return Err(invalid_parameter(&name, "given more than once")),
            other => return Err(invalid_parameter(other, "unknown parameter")),
        }
    }
    Ok((after, limit.unwrap_or(DEFAULT_PAGE)))
}

/// The page size when `limit` is absent.
const DEFAULT_PAGE: u32 = 50;
