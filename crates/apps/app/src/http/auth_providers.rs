//! The admin sign-in provider endpoints (OS6b, ADR-0120 sections 3 to 5).
//!
//! * `GET` and `POST /admin/auth-providers`, `GET` and `PATCH /admin/auth-providers/{id}`,
//!   `POST /admin/auth-providers/{id}:enable`, `:disable` and `:setSecret` over identity's
//!   registry service. Identity authorizes: reads are admin only (a member gets `404`), every
//!   change needs a fresh sign-in (`step_up_required`; a personal access token never has one).
//! * `POST /admin/auth-providers:test` (OS6g-3) checks an issuer's discovery document and keys
//!   as the live sign-in reads them. A failed check is a `200` with a failed item; only bad
//!   input (`422`), an unknown provider and permission are errors. It is read-class (nothing is
//!   stored for a retry), takes no client secret and returns closed codes only.
//! * The views carry `has_secret` and never a secret. The secret travels in one request body only
//!   (`:setSecret`, no `PUT`, ADR-0004), is wrapped in [`Secret`] so `Debug` and logs show
//!   `[redacted]`, and its response is marked [`OmitStoredBody`]: a keyed retry is a conflict
//!   that never replays anything.
//! * A change names the `If-Match` revision in the `ETag`; the issuer of a provider never
//!   changes (`409`, reason `issuer_immutable`). Conflicts and the unavailable secret store carry
//!   a `reason` extension (`managed_by_configuration`, `provider_exists`,
//!   `secret_store_unconfigured`); turning off the last enabled way to sign in is `409` reason
//!   `last_sign_in_method_instance` (OS6g-2).

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, Problem, Version};
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, IfNoneMatch, Json, Versioned, precondition};
use wrapt_identity::{
    AuthProvider, CheckCode, CheckId, CheckStatus, CredentialSource, Identity, IdentityError,
    NewAuthProvider, Preset, ProviderKind, ProviderTestResult, ProviderTestTarget,
    UpdateAuthProvider,
};

/// The route and the `Location` base of a provider.
const BASE: &str = "/api/v1/admin/auth-providers";

pub(crate) fn routes(identity: Identity) -> ApiRouter {
    let api = ApiRouter::<Identity>::new()
        .routes(routes!(
            admin_auth_providers_list,
            admin_auth_providers_create
        ))
        .routes(routes!(
            admin_auth_providers_get,
            admin_auth_providers_update
        ))
        .routes(routes!(admin_auth_providers_enable))
        .routes(routes!(admin_auth_providers_disable))
        .routes(routes!(admin_auth_providers_set_secret))
        .routes(routes!(admin_auth_providers_test));
    ApiRouter::new().nest("/api/v1", api).with_state(identity)
}

// ------------------------------------------------------------------------------ wire shapes

/// What a provider is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthProviderKind {
    /// Email and password.
    Password,
    /// An OpenID Connect issuer, Google included.
    Oidc,
    /// Passkeys (WebAuthn); one row, with no issuer, client or secret.
    Passkey,
    /// A one-time sign-in link sent by email (one managed entry; it cannot be created).
    MagicLink,
}

impl From<ProviderKind> for AuthProviderKind {
    fn from(kind: ProviderKind) -> Self {
        match kind {
            ProviderKind::Password => Self::Password,
            ProviderKind::Oidc => Self::Oidc,
            ProviderKind::Passkey => Self::Passkey,
            ProviderKind::MagicLink => Self::MagicLink,
        }
    }
}

impl From<AuthProviderKind> for ProviderKind {
    fn from(kind: AuthProviderKind) -> Self {
        match kind {
            AuthProviderKind::Password => Self::Password,
            AuthProviderKind::Oidc => Self::Oidc,
            AuthProviderKind::Passkey => Self::Passkey,
            AuthProviderKind::MagicLink => Self::MagicLink,
        }
    }
}

/// A built-in provider shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthProviderPreset {
    /// Google: trusted for email by default, slug `google`.
    Google,
}

impl From<AuthProviderPreset> for Preset {
    fn from(preset: AuthProviderPreset) -> Self {
        match preset {
            AuthProviderPreset::Google => Self::Google,
        }
    }
}

impl From<Preset> for AuthProviderPreset {
    fn from(preset: Preset) -> Self {
        match preset {
            Preset::Google => Self::Google,
        }
    }
}

/// Where a provider's issuer, client id and secret come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthProviderCredentialSource {
    /// The server configuration: only the name, order, `enabled` and `trusted_for_email` change.
    Config,
    /// The provider's own row and its sealed secret.
    Database,
}

impl From<CredentialSource> for AuthProviderCredentialSource {
    fn from(source: CredentialSource) -> Self {
        match source {
            CredentialSource::Config => Self::Config,
            CredentialSource::Database => Self::Database,
        }
    }
}

/// A sign-in provider. It never holds the client secret: `has_secret` says whether one is set.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuthProviderView {
    /// The provider's id.
    pub id: Uuid,
    /// The URL-safe name (`google`, `password`, or an admin's choice).
    pub slug: String,
    /// `password` or `oidc`.
    pub kind: AuthProviderKind,
    /// The built-in shape; `null` for a provider an admin created.
    #[schema(required = true)]
    pub preset: Option<AuthProviderPreset>,
    /// The name on the sign-in page.
    pub display_name: String,
    /// The OIDC issuer URL; `null` for a password provider.
    #[schema(required = true)]
    pub issuer_url: Option<String>,
    /// The OAuth client id; `null` for a password provider.
    #[schema(required = true)]
    pub client_id: Option<String>,
    /// The scopes requested.
    pub scopes: Vec<String>,
    /// Whether people can sign in with it now.
    pub enabled: bool,
    /// Whether an existing account may be matched by email through this provider.
    pub trusted_for_email: bool,
    /// Where it sorts on the sign-in page (ascending).
    pub display_order: i64,
    /// Where its credentials come from.
    pub credential_source: AuthProviderCredentialSource,
    /// Whether a client secret is set. The secret itself is never returned.
    pub has_secret: bool,
    /// The row's revision, also the `ETag`; send it back as `If-Match`.
    pub revision: Version,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

impl TryFrom<AuthProvider> for AuthProviderView {
    type Error = ApiError;

    fn try_from(p: AuthProvider) -> Result<Self, ApiError> {
        // Listing and reading seed the configuration rows, so every provider answered here has a
        // row; anything else is a server fault, not something to invent values for.
        // The one exception is the virtual, disabled magic-link entry (OS6i): it persists nothing
        // until an administrator enables it, so it is shown with the epoch and revision 1.
        let virtual_magic = p.kind == ProviderKind::MagicLink && p.created_at.is_none();
        let (created_at, updated_at, revision) = if virtual_magic {
            (
                Timestamp::from_microsecond(0).ok(),
                Timestamp::from_microsecond(0).ok(),
                1,
            )
        } else {
            (p.created_at, p.updated_at, p.revision)
        };
        let (Some(id), Some(created_at), Some(updated_at), Ok(revision)) =
            (p.id, created_at, updated_at, Version::try_from(revision))
        else {
            return Err(ApiError::from_code(ErrorCode::Internal));
        };
        Ok(Self {
            id,
            slug: p.slug,
            kind: p.kind.into(),
            preset: p.preset.map(Into::into),
            display_name: p.display_name,
            issuer_url: p.issuer_url,
            client_id: p.client_id,
            scopes: p.scopes,
            enabled: p.enabled,
            trusted_for_email: p.trusted_for_email,
            display_order: p.display_order,
            credential_source: p.credential_source.into(),
            has_secret: p.has_secret,
            revision,
            created_at,
            updated_at,
        })
    }
}

/// The providers, in sign-in page order.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuthProviderList {
    /// The providers.
    pub items: Vec<AuthProviderView>,
}

/// The body of `POST /api/v1/admin/auth-providers`. A new provider is off until enabled and has
/// no secret until `:setSecret`.
#[derive(Debug, Clone, Deserialize, garde::Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateAuthProviderBody {
    /// 1 to 40 of `a-z`, `0-9` and `-`, not starting or ending with `-`; `google` and `password`
    /// are reserved.
    #[garde(skip)]
    pub slug: String,
    /// The name on the sign-in page, 1 to 100 characters.
    #[garde(skip)]
    pub display_name: String,
    /// `oidc` (the default). A password provider exists already.
    #[serde(default)]
    #[garde(skip)]
    pub kind: Option<AuthProviderKind>,
    /// A built-in shape: `google` keeps Google's rules (slug `google`, trusted for email by
    /// default, the workspace-domain rule on `hd`) and exists once. Omitted means none.
    #[serde(default)]
    #[garde(skip)]
    pub preset: Option<AuthProviderPreset>,
    /// The issuer URL: `https`, or `http` for a loopback host; no credentials, query or fragment.
    /// Required for `oidc`; a `passkey` provider has none.
    #[serde(default)]
    #[garde(skip)]
    pub issuer_url: Option<String>,
    /// The OAuth client id. Required for `oidc`; a `passkey` provider has none.
    #[serde(default)]
    #[garde(skip)]
    pub client_id: Option<String>,
    /// The scopes; default `openid email profile`; must include `openid`.
    #[serde(default)]
    #[garde(skip)]
    pub scopes: Option<Vec<String>>,
    /// Default false.
    #[serde(default)]
    #[garde(skip)]
    pub trusted_for_email: Option<bool>,
    /// Default 100.
    #[serde(default)]
    #[garde(skip)]
    pub display_order: Option<i64>,
}

/// The body of `PATCH /api/v1/admin/auth-providers/{id}`: a missing field is left alone. The
/// issuer cannot change; naming the current one is allowed.
#[derive(Debug, Clone, Default, Deserialize, garde::Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateAuthProviderBody {
    /// The name on the sign-in page.
    #[serde(default)]
    #[garde(skip)]
    pub display_name: Option<String>,
    /// Only the current issuer is accepted (`409`, reason `issuer_immutable`, otherwise).
    #[serde(default)]
    #[garde(skip)]
    pub issuer_url: Option<String>,
    /// The OAuth client id (not for a configuration-managed provider).
    #[serde(default)]
    #[garde(skip)]
    pub client_id: Option<String>,
    /// The scopes (must include `openid`).
    #[serde(default)]
    #[garde(skip)]
    pub scopes: Option<Vec<String>>,
    /// Whether an existing account may be matched by email.
    #[serde(default)]
    #[garde(skip)]
    pub trusted_for_email: Option<bool>,
    /// Where it sorts on the sign-in page.
    #[serde(default)]
    #[garde(skip)]
    pub display_order: Option<i64>,
}

/// The body of `POST /api/v1/admin/auth-providers/{id}:setSecret`.
#[derive(Deserialize, garde::Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetAuthProviderSecretBody {
    /// The client secret, 1 to 4096 characters. Write-only: nothing returns, logs or stores it
    /// in the clear.
    #[schema(value_type = String, min_length = 1, max_length = 4096, write_only)]
    #[garde(skip)]
    pub secret: Secret,
}

impl std::fmt::Debug for SetAuthProviderSecretBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetAuthProviderSecretBody")
            .field("secret", &"[redacted]")
            .finish()
    }
}

/// The body of `POST /api/v1/admin/auth-providers:test`: either a configured provider
/// (`provider_id`) or a draft (`issuer_url`, with an optional `slug` that only shapes the
/// redirect URI shown). Naming both, or neither, is `422`. There is no secret field: the test
/// reads public documents only.
#[derive(Debug, Clone, Deserialize, garde::Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TestAuthProviderBody {
    /// A provider of the registry (OIDC, Google included).
    #[serde(default)]
    #[garde(skip)]
    pub provider_id: Option<Uuid>,
    /// A draft issuer: `https`, or `http` for a loopback host; no credentials, query or fragment.
    #[serde(default)]
    #[garde(skip)]
    pub issuer_url: Option<String>,
    /// The slug a draft would get, for the redirect URI in the answer.
    #[serde(default)]
    #[garde(skip)]
    pub slug: Option<String>,
}

/// Which check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthProviderTestCheckId {
    /// The discovery document is served and is valid provider metadata.
    Discovery,
    /// The document names the configured issuer exactly.
    Issuer,
    /// The authorization and token endpoints are present.
    Endpoints,
    /// The keys are served and one can verify an RS256 ID token.
    Jwks,
}

impl From<CheckId> for AuthProviderTestCheckId {
    fn from(id: CheckId) -> Self {
        match id {
            CheckId::Discovery => Self::Discovery,
            CheckId::Issuer => Self::Issuer,
            CheckId::Endpoints => Self::Endpoints,
            CheckId::Jwks => Self::Jwks,
        }
    }
}

/// How a check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthProviderTestStatus {
    /// It held.
    Pass,
    /// It did not; `code` says why.
    Fail,
    /// An earlier check it depends on failed.
    Skipped,
}

impl From<CheckStatus> for AuthProviderTestStatus {
    fn from(status: CheckStatus) -> Self {
        match status {
            CheckStatus::Pass => Self::Pass,
            CheckStatus::Fail => Self::Fail,
            CheckStatus::Skipped => Self::Skipped,
        }
    }
}

/// Why a check failed: a closed set, never text or a URL from the issuer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthProviderTestCode {
    /// The issuer could not be reached.
    Unreachable,
    /// The issuer did not answer in time.
    Timeout,
    /// The document is not there (`404`).
    NotFound,
    /// Any other status, a redirect included.
    BadStatus,
    /// Not JSON, not served as JSON, or not valid provider metadata or key set.
    NotJson,
    /// More than 1 MiB.
    TooLarge,
    /// The document names another issuer.
    IssuerMismatch,
    /// No usable `authorization_endpoint`.
    MissingAuthorizationEndpoint,
    /// No usable `token_endpoint`.
    MissingTokenEndpoint,
    /// No usable `jwks_uri`.
    MissingJwksUri,
    /// The key set could not be fetched.
    JwksUnreachable,
    /// The key set has no key that can verify RS256.
    NoUsableKey,
}

impl From<CheckCode> for AuthProviderTestCode {
    fn from(code: CheckCode) -> Self {
        match code {
            CheckCode::Unreachable => Self::Unreachable,
            CheckCode::Timeout => Self::Timeout,
            CheckCode::NotFound => Self::NotFound,
            CheckCode::BadStatus => Self::BadStatus,
            CheckCode::NotJson => Self::NotJson,
            CheckCode::TooLarge => Self::TooLarge,
            CheckCode::IssuerMismatch => Self::IssuerMismatch,
            CheckCode::MissingAuthorizationEndpoint => Self::MissingAuthorizationEndpoint,
            CheckCode::MissingTokenEndpoint => Self::MissingTokenEndpoint,
            CheckCode::MissingJwksUri => Self::MissingJwksUri,
            CheckCode::JwksUnreachable => Self::JwksUnreachable,
            CheckCode::NoUsableKey => Self::NoUsableKey,
        }
    }
}

/// One check of a provider test.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuthProviderTestCheck {
    /// Which check.
    pub id: AuthProviderTestCheckId,
    /// How it ended.
    pub status: AuthProviderTestStatus,
    /// Why it failed; absent unless `status` is `fail`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<AuthProviderTestCode>,
}

/// The answer of `POST /api/v1/admin/auth-providers:test`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuthProviderTestResult {
    /// Whether every check passed.
    pub ok: bool,
    /// The issuer tested.
    pub issuer_url: String,
    /// The redirect URI the issuer must allow; `null` for a draft without a slug.
    #[schema(required = true)]
    pub redirect_uri: Option<String>,
    /// `discovery`, `issuer`, `endpoints`, `jwks`, in that order.
    pub checks: Vec<AuthProviderTestCheck>,
}

impl From<ProviderTestResult> for AuthProviderTestResult {
    fn from(result: ProviderTestResult) -> Self {
        Self {
            ok: result.ok,
            issuer_url: result.issuer_url,
            redirect_uri: result.redirect_uri,
            checks: result
                .checks
                .into_iter()
                .map(|c| AuthProviderTestCheck {
                    id: c.id.into(),
                    status: c.status.into(),
                    code: c.code.map(Into::into),
                })
                .collect(),
        }
    }
}

// ------------------------------------------------------------------------------ handlers

/// Lists the sign-in providers (admin). The first call seeds the configuration-managed rows.
#[utoipa::path(
    get,
    path = "/admin/auth-providers",
    operation_id = "admin_auth_providers_list",
    tag = "platform",
    responses(
        (status = 200, description = "The providers, in sign-in page order", body = AuthProviderList),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_auth_providers_list(
    State(identity): State<Identity>,
    cx: Ctx,
) -> Result<Json<AuthProviderList>, ApiError> {
    let items = identity
        .list_auth_providers(&cx)
        .await
        .map_err(problem)?
        .into_iter()
        .map(AuthProviderView::try_from)
        .collect::<Result<_, _>>()?;
    Ok(Json(AuthProviderList { items }))
}

/// Creates an OIDC provider (admin, fresh sign-in). It is off until enabled and has no secret
/// until `:setSecret`. With `kind` `passkey` (slug `passkey`, no issuer or client) it enables the
/// passkey method instead: the row exists only while the method is on, and is deleted by
/// `:disable`.
#[utoipa::path(
    post,
    path = "/admin/auth-providers",
    operation_id = "admin_auth_providers_create",
    tag = "platform",
    params(("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = CreateAuthProviderBody,
    responses(
        (status = 201, description = "The provider", body = AuthProviderView,
            headers(("ETag" = String, description = "The revision."),
                ("Location" = String, description = "The provider's URL."))),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "`step_up_required`: a sign-in within 15 minutes is needed", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "The slug is taken, or the preset exists (`reason` `provider_exists`); for a passkey provider `passkey_not_released`, `passkey_origin_unsupported` or `passkey_slug_taken`", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "A bad slug, issuer, client id, name or scopes", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_auth_providers_create(
    State(identity): State<Identity>,
    cx: Ctx,
    Json(body): Json<CreateAuthProviderBody>,
) -> Result<Response, ApiError> {
    let provider = identity
        .create_auth_provider(
            &cx,
            NewAuthProvider {
                slug: body.slug,
                kind: body.kind.map_or(ProviderKind::Oidc, Into::into),
                preset: body.preset.map(Into::into),
                display_name: body.display_name,
                issuer_url: body.issuer_url,
                client_id: body.client_id,
                scopes: body.scopes,
                trusted_for_email: body.trusted_for_email,
                display_order: body.display_order,
            },
        )
        .await
        .map_err(problem)?;
    let view = AuthProviderView::try_from(provider)?;
    let location = format!("{BASE}/{}", view.id);
    Ok(Versioned::new(view.revision, view).created(location))
}

/// One provider (admin).
#[utoipa::path(
    get,
    path = "/admin/auth-providers/{id}",
    operation_id = "admin_auth_providers_get",
    tag = "platform",
    params(
        ("id" = Uuid, Path, description = "The provider's id."),
        ("If-None-Match" = Option<String>, Header, description = "A previously read ETag."),
    ),
    responses(
        (status = 200, description = "The provider", body = AuthProviderView,
            headers(("ETag" = String, description = "The revision."))),
        (status = 304, description = "Unchanged", headers(("ETag" = String, description = "The revision."))),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin, or no such provider", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_auth_providers_get(
    State(identity): State<Identity>,
    cx: Ctx,
    Path(id): Path<String>,
    if_none_match: IfNoneMatch,
) -> Result<Response, ApiError> {
    let id = item_id(&id)?;
    let view =
        AuthProviderView::try_from(identity.get_auth_provider(&cx, id).await.map_err(problem)?)?;
    Ok(Versioned::new(view.revision, view).respond(&if_none_match))
}

/// Changes a provider (admin, fresh sign-in). `If-Match` names the revision read; a stale one is
/// `412`. The issuer cannot change.
#[utoipa::path(
    patch,
    path = "/admin/auth-providers/{id}",
    operation_id = "admin_auth_providers_update",
    tag = "platform",
    params(
        ("id" = Uuid, Path, description = "The provider's id."),
        ("If-Match" = Option<String>, Header, description = "The ETag read by the caller."),
        ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key."),
    ),
    request_body(content(
        (UpdateAuthProviderBody = "application/merge-patch+json"),
        (UpdateAuthProviderBody = "application/json"),
    )),
    responses(
        (status = 200, description = "The provider", body = AuthProviderView,
            headers(("ETag" = String, description = "The new revision."))),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "`step_up_required`: a sign-in within 15 minutes is needed", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin, or no such provider", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "`issuer_immutable`, or `managed_by_configuration` for a field the configuration owns", body = Problem,
            content_type = "application/problem+json"),
        (status = 412, description = "The revision is stale", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "A bad client id, name, scopes or order", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_auth_providers_update(
    State(identity): State<Identity>,
    cx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
    Json(body): Json<UpdateAuthProviderBody>,
) -> Result<Response, ApiError> {
    let id = item_id(&id)?;
    let expected = precondition(&if_match, None)?.expected();
    let provider = identity
        .update_auth_provider(
            &cx,
            id,
            UpdateAuthProvider {
                display_name: body.display_name,
                issuer_url: body.issuer_url,
                client_id: body.client_id,
                scopes: body.scopes,
                trusted_for_email: body.trusted_for_email,
                display_order: body.display_order,
            },
            expected,
        )
        .await
        .map_err(problem)?;
    versioned(provider)
}

/// Turns a provider on (admin, fresh sign-in).
#[utoipa::path(
    post,
    path = "/admin/auth-providers/{id}:enable",
    operation_id = "admin_auth_providers_enable",
    tag = "platform",
    params(
        ("id" = Uuid, Path, description = "The provider's id."),
        ("If-Match" = Option<String>, Header, description = "The ETag read by the caller; optional, and a stale one is 412."),
        ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key."),
    ),
    responses(
        (status = 200, description = "The provider", body = AuthProviderView,
            headers(("ETag" = String, description = "The revision."))),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "`step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin, or no such provider", body = Problem,
            content_type = "application/problem+json"),
        (status = 412, description = "The revision is stale", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_auth_providers_enable(
    State(identity): State<Identity>,
    cx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    set_enabled(&identity, &cx, &id, true, &if_match).await
}

/// Turns a provider off (admin, fresh sign-in).
#[utoipa::path(
    post,
    path = "/admin/auth-providers/{id}:disable",
    operation_id = "admin_auth_providers_disable",
    tag = "platform",
    params(
        ("id" = Uuid, Path, description = "The provider's id."),
        ("If-Match" = Option<String>, Header, description = "The ETag read by the caller; optional, and a stale one is 412."),
        ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key."),
    ),
    responses(
        (status = 200, description = "The provider", body = AuthProviderView,
            headers(("ETag" = String, description = "The revision."))),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "`step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin, or no such provider", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "`last_sign_in_method_instance`: it is the last enabled way to sign in (no other provider, password sign-in off)", body = Problem,
            content_type = "application/problem+json"),
        (status = 412, description = "The revision is stale", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_auth_providers_disable(
    State(identity): State<Identity>,
    cx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    set_enabled(&identity, &cx, &id, false, &if_match).await
}

async fn set_enabled(
    identity: &Identity,
    cx: &Ctx,
    id: &str,
    enabled: bool,
    if_match: &IfMatch,
) -> Result<Response, ApiError> {
    let id = item_id(id)?;
    let expected = precondition(if_match, None)?.expected();
    let provider = identity
        .set_auth_provider_enabled(cx, id, enabled, expected)
        .await
        .map_err(problem)?;
    versioned(provider)
}

/// Sets or rotates the client secret of a database-sourced OIDC provider (admin, fresh
/// sign-in). Write-only: the secret is sealed at once and never returned, logged, audited or
/// kept in an idempotent replay (a keyed retry is `409`; read the provider instead).
#[utoipa::path(
    post,
    path = "/admin/auth-providers/{id}:setSecret",
    operation_id = "admin_auth_providers_set_secret",
    tag = "platform",
    params(
        ("id" = Uuid, Path, description = "The provider's id."),
        ("If-Match" = Option<String>, Header, description = "The ETag read by the caller; optional, and a stale one is 412."),
        ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key."),
    ),
    request_body = SetAuthProviderSecretBody,
    responses(
        (status = 200, description = "The provider, without the secret", body = AuthProviderView,
            headers(("ETag" = String, description = "The new revision."))),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "`step_up_required`", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin, or no such provider", body = Problem,
            content_type = "application/problem+json"),
        (status = 412, description = "The revision is stale", body = Problem,
            content_type = "application/problem+json"),
        (status = 409, description = "`managed_by_configuration`, or a retry with the same Idempotency-Key: the original completed (`completed_status` 200) and the secret is never kept, so the response is not replayed (ADR-0004)", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "An empty or oversized secret, or a password provider", body = Problem,
            content_type = "application/problem+json"),
        (status = 503, description = "`secret_store_unconfigured`: `[identity] provider_secret_key` is not set", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_auth_providers_set_secret(
    State(identity): State<Identity>,
    cx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
    Json(body): Json<SetAuthProviderSecretBody>,
) -> Result<Response, ApiError> {
    let id = item_id(&id)?;
    let expected = precondition(&if_match, None)?.expected();
    let provider = identity
        .set_auth_provider_secret(&cx, id, body.secret, expected)
        .await
        .map_err(problem)?;
    let mut response = versioned(provider)?;
    response.extensions_mut().insert(OmitStoredBody);
    Ok(response)
}

/// Tests an OIDC issuer (admin, fresh sign-in): its discovery document and keys, read the way
/// the sign-in reads them. A failed check is a `200` with a failed item, a stalled issuer a
/// `timeout` item. Read-class: a retry runs the test again and nothing is stored. No secret is
/// accepted or read.
#[utoipa::path(
    post,
    path = "/admin/auth-providers:test",
    operation_id = "admin_auth_providers_test",
    tag = "platform",
    request_body = TestAuthProviderBody,
    responses(
        (status = 200, description = "The checks; a failed check is not an error", body = AuthProviderTestResult),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "`step_up_required`: a sign-in within 15 minutes is needed", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Not an admin, or no such provider", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "Both or neither of `provider_id` and `issuer_url`, a bad issuer or slug, or a provider that is not OIDC", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_auth_providers_test(
    State(identity): State<Identity>,
    cx: Ctx,
    Json(body): Json<TestAuthProviderBody>,
) -> Result<Json<AuthProviderTestResult>, ApiError> {
    let target = match (body.provider_id, body.issuer_url) {
        (Some(id), None) if body.slug.is_none() => ProviderTestTarget::Provider(id),
        (None, Some(issuer_url)) => ProviderTestTarget::Draft {
            issuer_url,
            slug: body.slug,
        },
        _ => {
            return Err(problem(IdentityError::Invalid(
                "name either provider_id, or issuer_url with an optional slug",
            )));
        }
    };
    let result = identity
        .test_auth_provider(&cx, target)
        .await
        .map_err(problem)?;
    Ok(Json(result.into()))
}

// ------------------------------------------------------------------------------ helpers

fn versioned(provider: AuthProvider) -> Result<Response, ApiError> {
    let view = AuthProviderView::try_from(provider)?;
    Ok(Versioned::new(view.revision, view).into_response())
}

/// The id of a route; an unparseable one names nothing.
fn item_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::from_code(ErrorCode::NotFound))
}

/// Service errors as problems; a conflict or an unavailable store also names its `reason`.
fn problem(error: IdentityError) -> ApiError {
    match error {
        IdentityError::Conflict(reason) => ApiError::from_code(ErrorCode::Conflict)
            .with_detail(format!("conflict: {reason}"))
            .with_extension("reason", reason),
        IdentityError::ServiceUnavailable(reason) => {
            ApiError::from_code(ErrorCode::ServiceUnavailable).with_extension("reason", reason)
        }
        other => ApiError::from(other),
    }
}
