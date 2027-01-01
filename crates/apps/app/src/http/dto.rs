//! The platform endpoints' request and response bodies (plan D14), named after the SPA's
//! `PlatformPaths` types so the generated TypeScript lines up: `Bootstrap`, `Me`, `UserView`,
//! `SessionSummary`, `PatSummary`, `PatCreate`, `CreatedPat`, `AdminUser`, `AdminUserPatch`,
//! `Role`, `DataClass`, `SignInMethod`, and the list wrappers `SessionList`, `PatList` and
//! `AdminUserPage`, and the directory's `UserSummary`, `UserSummaryPage`, `UserSummaryList`.
//!
//! Identity's own types are the source; these are the wire shapes with their schemas.

use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::principal::Scope;
use wrapt_core::time::Timestamp;
use wrapt_identity as identity;

/// A user's role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Workspace administrator.
    Admin,
    /// A regular employee.
    Member,
    /// An outside collaborator.
    Guest,
}

impl From<wrapt_core::principal::Role> for Role {
    fn from(role: wrapt_core::principal::Role) -> Self {
        match role {
            wrapt_core::principal::Role::Admin => Self::Admin,
            wrapt_core::principal::Role::Member => Self::Member,
            wrapt_core::principal::Role::Guest => Self::Guest,
        }
    }
}

impl From<Role> for wrapt_core::principal::Role {
    fn from(role: Role) -> Self {
        match role {
            Role::Admin => Self::Admin,
            Role::Member => Self::Member,
            Role::Guest => Self::Guest,
        }
    }
}

/// A class of sensitive data gated by a grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum DataClass {
    /// Revenue and subscription figures.
    #[serde(rename = "revenue")]
    Revenue,
    /// Personal data in the CRM.
    #[serde(rename = "crm.pii")]
    CrmPii,
    /// Private meeting recordings.
    #[serde(rename = "recordings.private")]
    RecordingsPrivate,
    /// Personal data in analytics.
    #[serde(rename = "analytics.pii")]
    AnalyticsPii,
    /// Secrets and credentials.
    #[serde(rename = "secrets")]
    Secrets,
}

/// A data class the HTTP contract does not carry: a plugin class (ADR-0115). Plugin classes stay
/// unreachable through HTTP until the contract opens them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginDataClass;

impl TryFrom<wrapt_core::principal::DataClass> for DataClass {
    type Error = PluginDataClass;

    fn try_from(class: wrapt_core::principal::DataClass) -> Result<Self, Self::Error> {
        use wrapt_core::principal::DataClass as C;
        match class {
            C::Revenue => Ok(Self::Revenue),
            C::CrmPii => Ok(Self::CrmPii),
            C::RecordingsPrivate => Ok(Self::RecordingsPrivate),
            C::AnalyticsPii => Ok(Self::AnalyticsPii),
            C::Secrets => Ok(Self::Secrets),
            _ => Err(PluginDataClass),
        }
    }
}

impl From<DataClass> for wrapt_core::principal::DataClass {
    fn from(class: DataClass) -> Self {
        use wrapt_core::principal::DataClass as C;
        match class {
            DataClass::Revenue => C::Revenue,
            DataClass::CrmPii => C::CrmPii,
            DataClass::RecordingsPrivate => C::RecordingsPrivate,
            DataClass::AnalyticsPii => C::AnalyticsPii,
            DataClass::Secrets => C::Secrets,
        }
    }
}

/// How a session was created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignInMethod {
    /// Google Workspace sign-in.
    Google,
    /// The development sign-in.
    Dev,
    /// Email and password.
    Password,
    /// A generic OpenID Connect provider of the sign-in registry.
    Oidc,
    /// A passkey (WebAuthn).
    Passkey,
    /// A one-time link sent to the person's email address.
    MagicLink,
    /// This computer: the local owner's sign-in, proven by the request.
    Local,
}

impl From<identity::SignInMethod> for SignInMethod {
    fn from(method: identity::SignInMethod) -> Self {
        match method {
            identity::SignInMethod::Google => Self::Google,
            identity::SignInMethod::Dev => Self::Dev,
            identity::SignInMethod::Password => Self::Password,
            identity::SignInMethod::Oidc => Self::Oidc,
            identity::SignInMethod::Passkey => Self::Passkey,
            identity::SignInMethod::MagicLink => Self::MagicLink,
            identity::SignInMethod::Local => Self::Local,
        }
    }
}

/// A user's lifecycle status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UserStatus {
    /// Can sign in.
    Active,
    /// Temporarily blocked.
    Suspended,
    /// Left the company.
    Deactivated,
}

impl From<identity::UserStatus> for UserStatus {
    fn from(status: identity::UserStatus) -> Self {
        match status {
            identity::UserStatus::Active => Self::Active,
            identity::UserStatus::Suspended => Self::Suspended,
            identity::UserStatus::Deactivated => Self::Deactivated,
        }
    }
}

/// The signed-in user as bootstrap and `me` show them.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserView {
    /// The user's id.
    pub id: Uuid,
    /// The email address.
    pub email: String,
    /// The handle, for example `@maya`.
    pub handle: String,
    /// The name shown to others.
    pub display_name: String,
    /// The avatar's URL; `null` when there is none.
    #[schema(required = true)]
    pub avatar_url: Option<String>,
    /// An IANA time zone.
    pub timezone: String,
}

impl From<identity::UserView> for UserView {
    fn from(u: identity::UserView) -> Self {
        Self {
            id: u.id.as_uuid(),
            email: u.email,
            handle: u.handle,
            display_name: u.display_name,
            avatar_url: u.avatar_url,
            timezone: u.timezone,
        }
    }
}

/// The release the server runs.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Release {
    /// The running version.
    pub version: String,
    /// The oldest client version the server accepts.
    pub min_client_version: String,
}

/// What kind of data the instance holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DataMode {
    /// Real company data.
    Real,
    /// Sample data.
    Sample,
}

impl From<crate::config::DataMode> for DataMode {
    fn from(mode: crate::config::DataMode) -> Self {
        match mode {
            crate::config::DataMode::Real => Self::Real,
            crate::config::DataMode::Sample => Self::Sample,
        }
    }
}

/// The environment the server runs in.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Environment {
    /// The environment name, for example `development`.
    pub name: String,
    /// Real or sample data.
    pub data_mode: DataMode,
}

/// Client-side error reporting.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Telemetry {
    /// The error-tracking DSN; `null` when reporting is off.
    #[schema(required = true)]
    pub dsn: Option<String>,
}

/// `GET /api/v1/bootstrap`: everything the SPA needs to start.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Bootstrap {
    /// The signed-in user.
    pub user: UserView,
    /// The user's role.
    pub role: Role,
    /// The data classes the user may see.
    pub data_classes: Vec<DataClass>,
    /// The session's CSRF synchronizer token (`X-CSRF-Token` on unsafe requests); empty for a
    /// personal access token, which is not subject to CSRF.
    pub csrf_token: String,
    /// Client-visible runtime settings.
    #[schema(additional_properties = true)]
    pub settings: serde_json::Map<String, serde_json::Value>,
    /// The flags that are on for this user.
    pub features: Vec<String>,
    /// The release.
    pub release: Release,
    /// The environment.
    pub environment: Environment,
    /// Client-side error reporting.
    pub telemetry: Telemetry,
    /// The registered module ids.
    pub modules: Vec<String>,
    /// The caller's preferences (the shell module's; the defaults until they change any).
    pub preferences: wrapt_shell::Preferences,
    /// The first-run checklist state; the SPA goes to `/welcome` while `pending`.
    pub onboarding: OnboardingStateBlock,
    /// The caller's active projects with their role and module switches, so the SPA draws the
    /// switcher and the nav with no extra call (ADR-0112). A workspace admin sees every project
    /// with role `admin`; an agent sees none. With isolation off it is the one "Default" project.
    pub projects: Vec<BootstrapProject>,
    /// Whether project isolation is on (`projects.isolation`); the switcher is hidden while off.
    pub isolation: bool,
    /// True only for an admin while instance setup is pending: the SPA sends them to `/setup`.
    /// Omitted in every other case.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup_pending: Option<bool>,
    /// The state of a move of this instance to another server (OV4f): the SPA shows the read-only
    /// banner while `moving`. Always set by the server; optional in the schema so earlier clients
    /// and typed fixtures are unaffected.
    #[serde(rename = "move", skip_serializing_if = "Option::is_none")]
    pub move_state: Option<MoveBlock>,
    /// Whether the person may use Home's Ask (ADR-0129, PRD-00 SHL-FR-148): false for a guest, a
    /// caller that is not a browser session, an instance with no AI provider key, and a disabled
    /// `shell.ask` route, with the reason. The web app's Ask mode, ⌘J and the ⌘K row read it.
    /// Always set by the server; optional in the schema so earlier clients and typed fixtures are
    /// unaffected (a missing block means Ask is unavailable).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask: Option<wrapt_shell::AskAvailability>,
    /// The installed plugins that are on; what this server was built with is in `modules`. Always
    /// set by the server; optional in the schema so earlier clients and typed fixtures are
    /// unaffected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<BootstrapPlugin>>,
}

/// An installed plugin of the bootstrap payload.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BootstrapPlugin {
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// The installed version.
    pub version: String,
    /// Its screens, with paths from the root of this address; absent when it has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web: Option<wrapt_plugin_sdk::web::WebFile>,
}

/// The `move` block of `bootstrap`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MoveBlock {
    /// `normal`, `moving` or `moved`.
    pub state: MoveState,
    /// The new address, once `moved`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moved_to: Option<String>,
}

/// Whether this instance is being moved to another server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MoveState {
    /// Nothing is moving.
    Normal,
    /// Writes are paused until the move finishes or is cancelled.
    Moving,
    /// The move finished: the instance now lives at `moved_to`.
    Moved,
}

/// One project of the bootstrap payload.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BootstrapProject {
    /// The project id.
    pub id: Uuid,
    /// The URL slug.
    pub slug: String,
    /// The display name.
    pub name: String,
    /// The project's currency, an ISO 4217 code: the one the CRM shows (CP3a). Always set by the
    /// server; optional in the schema so earlier clients and typed fixtures are unaffected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// The caller's role in it (`admin` for a workspace admin).
    pub role: wrapt_projects_api::ProjectRole,
    /// Every switchable module with its state in the project.
    pub modules: Vec<BootstrapProjectModule>,
}

/// A switchable module's state in a project.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BootstrapProjectModule {
    /// The module id of the manifest.
    pub id: String,
    /// Whether the module is on in the project.
    pub enabled: bool,
    /// How its setup ended in the project; absent while nobody finished or skipped it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<wrapt_projects_api::ModuleSetup>,
}

/// The `onboarding` block of `bootstrap` and `me`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct OnboardingStateBlock {
    /// `pending`, `done` or `not_required`.
    pub state: AdminOnboardingState,
}

impl From<identity::OnboardingState> for OnboardingStateBlock {
    fn from(state: identity::OnboardingState) -> Self {
        Self {
            state: state.into(),
        }
    }
}

/// `GET /api/v1/me`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Me {
    /// The signed-in user.
    pub user: UserView,
    /// The user's role.
    pub role: Role,
    /// The data classes the user may see.
    pub data_classes: Vec<DataClass>,
    /// The first-run checklist state; the SPA goes to `/welcome` while `pending`.
    pub onboarding: OnboardingStateBlock,
}

impl From<identity::Me> for Me {
    fn from(me: identity::Me) -> Self {
        Self {
            user: me.user.into(),
            role: me.role.into(),
            data_classes: me
                .data_classes
                .into_iter()
                .filter_map(|c| DataClass::try_from(c).ok())
                .collect(),
            onboarding: me.onboarding.into(),
        }
    }
}

/// One browser session of the caller.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SessionSummary {
    /// The session's id.
    pub id: Uuid,
    /// When it started.
    pub created_at: Timestamp,
    /// When it was last used.
    pub last_seen_at: Timestamp,
    /// The client address it started from; `null` when unknown.
    #[schema(required = true)]
    pub ip: Option<String>,
    /// The browser's `User-Agent`; `null` when unknown.
    #[schema(required = true)]
    pub user_agent: Option<String>,
    /// How it was created.
    pub sign_in_method: SignInMethod,
    /// The display name of the provider an `oidc` session signed in through (`Google` for the
    /// Google method); absent for a password or development session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
    /// Whether this is the session that made the request.
    pub current: bool,
}

impl From<identity::SessionSummary> for SessionSummary {
    fn from(s: identity::SessionSummary) -> Self {
        Self {
            id: s.id,
            created_at: s.created_at,
            last_seen_at: s.last_seen_at,
            ip: s.ip,
            user_agent: s.user_agent,
            sign_in_method: s.sign_in_method.into(),
            provider_name: s.provider_name,
            current: s.current,
        }
    }
}

/// `GET /api/v1/me/sessions`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SessionList {
    /// The caller's live sessions, newest first.
    pub items: Vec<SessionSummary>,
}

/// A personal access token as listed; the secret is never returned again.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PatSummary {
    /// The token's id.
    pub id: Uuid,
    /// The label.
    pub name: String,
    /// `<module>:<level>` or `dc:<class>`.
    pub scopes: Vec<String>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it expires.
    pub expires_at: Timestamp,
    /// When it was last used; `null` when never.
    #[schema(required = true)]
    pub last_used_at: Option<Timestamp>,
}

impl From<identity::PatSummary> for PatSummary {
    fn from(p: identity::PatSummary) -> Self {
        Self {
            id: p.id,
            name: p.name,
            scopes: p.scopes.iter().map(ToString::to_string).collect(),
            created_at: p.created_at,
            expires_at: p.expires_at,
            last_used_at: p.last_used_at,
        }
    }
}

/// `GET /api/v1/me/tokens`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PatList {
    /// The caller's tokens that are not revoked, newest first.
    pub items: Vec<PatSummary>,
}

/// The body of `POST /api/v1/me/tokens`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatCreate {
    /// A label, 1 to 100 characters.
    #[garde(length(chars, min = 1, max = 100))]
    pub name: String,
    /// `<module>:read|write|admin` or `dc:<class>`; omitted means every module at read and
    /// write.
    #[serde(default)]
    #[garde(custom(valid_scopes))]
    pub scopes: Option<Vec<String>>,
    /// Days until expiry, 1 to 365; omitted means 90.
    #[serde(default)]
    #[garde(range(min = 1, max = 365))]
    pub expires_in_days: Option<u16>,
}

fn valid_scopes(value: &Option<Vec<String>>, _ctx: &()) -> garde::Result {
    let Some(scopes) = value else { return Ok(()) };
    if scopes.is_empty() {
        return Err(garde::Error::new("must name at least one scope"));
    }
    if scopes.len() > 100 {
        return Err(garde::Error::new("must name at most 100 scopes"));
    }
    match scopes.iter().find(|s| s.parse::<Scope>().is_err()) {
        Some(bad) => Err(garde::Error::new(format!(
            "`{}` is not `<module>:read|write|admin` or `dc:<class>`",
            bad.chars().take(64).collect::<String>()
        ))),
        None => Ok(()),
    }
}

impl PatCreate {
    /// The request identity takes. Scopes were validated, so a failed parse cannot happen; one
    /// is dropped rather than panicking if it ever did, and identity then refuses an empty list.
    pub fn into_request(self) -> identity::CreatePat {
        identity::CreatePat {
            name: self.name,
            scopes: self
                .scopes
                .map(|all| all.iter().filter_map(|s| s.parse().ok()).collect()),
            expires_in_days: self.expires_in_days,
        }
    }
}

/// Whether the caller has a password (`GET /api/v1/me/password`). Never the hash.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
pub struct PasswordStatus {
    /// Whether a password is set.
    pub set: bool,
    /// When the current password was set or last changed.
    pub changed_at: Option<Timestamp>,
}

impl From<identity::password::PasswordStatus> for PasswordStatus {
    fn from(status: identity::password::PasswordStatus) -> Self {
        Self {
            set: status.set,
            changed_at: status.changed_at,
        }
    }
}

/// One of the caller's passkeys (`GET /api/v1/me/passkeys`): a name and two dates. Never the
/// credential id, the public key or anything else of the credential.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PasskeyItem {
    /// The passkey's id, the address of rename and remove.
    pub id: Uuid,
    /// The name the person gave it, 1 to 60 characters.
    pub name: String,
    /// When it was registered.
    pub created_at: Timestamp,
    /// When it last signed the person in or confirmed them; `null` if never.
    #[schema(required = true)]
    pub last_used_at: Option<Timestamp>,
}

impl From<identity::passkey::PasskeyView> for PasskeyItem {
    fn from(view: identity::passkey::PasskeyView) -> Self {
        Self {
            id: view.id,
            name: view.name,
            created_at: view.created_at,
            last_used_at: view.last_used_at,
        }
    }
}

/// The caller's passkeys and the state of the method (`GET /api/v1/me/passkeys`).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PasskeyList {
    /// Whether the method is on: released by the operator and enabled by an admin.
    pub enabled: bool,
    /// Whether this instance's public origin can be used for passkeys at all (HTTPS or localhost).
    pub supported: bool,
    /// The caller's passkeys, oldest first.
    pub items: Vec<PasskeyItem>,
}

impl From<identity::passkey::PasskeyList> for PasskeyList {
    fn from(list: identity::passkey::PasskeyList) -> Self {
        Self {
            enabled: list.enabled,
            supported: list.supported,
            items: list.items.into_iter().map(Into::into).collect(),
        }
    }
}

/// The body of `PATCH /api/v1/me/passkeys/{id}`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasskeyRename {
    /// The new name: 1 to 60 characters after trimming, no control characters.
    #[garde(length(chars, max = 1024))]
    pub name: String,
}

/// A password-reset link an admin issued for a person (`POST /api/v1/admin/users/{id}/password-reset-link`).
/// Shown once: it is not stored and not kept for an idempotent retry. `Debug` is written by hand so
/// the link never reaches a log.
#[derive(Clone, Serialize, ToSchema)]
pub struct PasswordResetLink {
    /// The link to hand over (out of band) to the person. The token is in its fragment.
    pub url: String,
    /// When the link stops working: 24 hours after it was issued.
    pub expires_at: Timestamp,
}

impl std::fmt::Debug for PasswordResetLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasswordResetLink")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// The body of `POST /api/v1/me/password:change`. `Debug` is written by hand so a password never
/// reaches a log.
#[derive(Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasswordChange {
    /// The password now set. Required when one is set; omitted for the first password (which
    /// needs a sign-in within the last 15 minutes).
    #[serde(default)]
    #[garde(inner(length(chars, max = 1024)))]
    #[schema(format = Password)]
    pub current_password: Option<String>,
    /// The new password: 12 to 256 characters, not on the list of common passwords, and not
    /// containing the part of the email address before the `@`.
    #[garde(length(chars, min = 1, max = 1024))]
    #[schema(format = Password)]
    pub new_password: String,
}

impl std::fmt::Debug for PasswordChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasswordChange").finish_non_exhaustive()
    }
}

/// The body of `POST /api/v1/me/account:create`: the local owner's address, name and password.
/// `Debug` is written by hand so a password never reaches a log.
#[derive(Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AccountCreate {
    /// The address the owner signs in with: trimmed and lowercased, not used by anyone else.
    #[garde(length(chars, min = 1, max = 320))]
    pub email: String,
    /// The name to show; "Owner" stays when it is omitted or empty.
    #[serde(default)]
    #[garde(inner(length(chars, max = 200)))]
    pub display_name: Option<String>,
    /// The password: 12 to 256 characters, not on the list of common passwords, and not containing
    /// the part of the email address before the `@`.
    #[garde(length(chars, min = 1, max = 1024))]
    #[schema(format = Password)]
    pub password: String,
}

impl std::fmt::Debug for AccountCreate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountCreate").finish_non_exhaustive()
    }
}

/// `PATCH /api/v1/me`: the local owner's name and time zone, as a merge patch. An absent member
/// keeps its value; `null` is refused (neither can be cleared). Any other member, such as an
/// `id`, is an unknown field.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MeUpdate {
    /// The name to show: trimmed, 1 to 100 characters, no control characters.
    #[serde(default, deserialize_with = "present")]
    #[garde(skip)]
    #[schema(value_type = Option<String>, nullable = false)]
    pub display_name: Option<Option<String>>,
    /// An IANA time zone name such as `Europe/Berlin`; saved under its canonical spelling.
    #[serde(default, deserialize_with = "present")]
    #[garde(skip)]
    #[schema(value_type = Option<String>, nullable = false)]
    pub timezone: Option<Option<String>>,
}

/// Tells an absent member from a `null` one: a present member is `Some`, holding `None` for
/// `null`.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// A new token; `token` is shown once. `Debug` is written by hand so the secret never reaches a log.
#[derive(Clone, Serialize, ToSchema)]
pub struct CreatedPat {
    /// The token's id.
    pub id: Uuid,
    /// The secret, `hrn_pat_…`; never shown again.
    pub token: String,
    /// The label.
    pub name: String,
    /// The scopes.
    pub scopes: Vec<String>,
    /// When it expires.
    pub expires_at: Timestamp,
}

impl std::fmt::Debug for CreatedPat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedPat")
            .field("id", &self.id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl From<identity::CreatedPat> for CreatedPat {
    fn from(p: identity::CreatedPat) -> Self {
        Self {
            id: p.id,
            token: p.token,
            name: p.name,
            scopes: p.scopes.iter().map(ToString::to_string).collect(),
            expires_at: p.expires_at,
        }
    }
}

/// A user row of Admin, Users.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AdminUser {
    /// The user's id.
    pub id: Uuid,
    /// The email address.
    pub email: String,
    /// The handle, for example `@maya`.
    pub handle: String,
    /// The name shown to others.
    pub display_name: String,
    /// The avatar's URL; `null` when there is none.
    #[schema(required = true)]
    pub avatar_url: Option<String>,
    /// The user's role.
    pub role: Role,
    /// The user's status.
    pub status: UserStatus,
    /// When the user last signed in; `null` when never.
    #[schema(required = true)]
    pub last_login_at: Option<Timestamp>,
    /// Where the person stands with the first-run checklist (ADR-0109).
    pub onboarding: AdminUserOnboarding,
    /// The admin who invited the person; `null` when they were not invited (bootstrap admins,
    /// seeded and earlier users).
    #[schema(required = true)]
    pub invited_by: Option<InvitePerson>,
}

impl AdminUser {
    /// The row of `u` with its first-run facts and checklist progress.
    pub fn new(
        u: identity::User,
        onboarding: AdminUserOnboarding,
        invited_by: Option<InvitePerson>,
    ) -> Self {
        Self {
            id: u.id.as_uuid(),
            email: u.email,
            handle: u.handle,
            display_name: u.display_name,
            avatar_url: u.avatar_url,
            role: u.role.into(),
            status: u.status.into(),
            last_login_at: u.last_login_at,
            onboarding,
            invited_by,
        }
    }
}

/// A person by id and name, as the invite views and the Users list show an inviter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct InvitePerson {
    /// The user's id.
    pub id: Uuid,
    /// The display name.
    pub name: String,
}

/// Where a person stands with the first-run checklist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdminOnboardingState {
    /// Guests never see the checklist.
    NotRequired,
    /// Gated: the checklist is not finished.
    Pending,
    /// Finished, or the person was in before the checklist existed.
    Done,
}

impl From<identity::OnboardingState> for AdminOnboardingState {
    fn from(state: identity::OnboardingState) -> Self {
        match state {
            identity::OnboardingState::Pending => Self::Pending,
            identity::OnboardingState::Done => Self::Done,
            identity::OnboardingState::NotRequired => Self::NotRequired,
        }
    }
}

/// The `onboarding` block of a Users list row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AdminUserOnboarding {
    /// `not_required`, `pending` or `done`.
    pub state: AdminOnboardingState,
    /// When the person finished the checklist or was marked in; `null` while pending.
    #[schema(required = true)]
    pub onboarded_at: Option<Timestamp>,
    /// How many required steps are done now; `null` unless `pending`.
    #[schema(required = true, minimum = 0)]
    pub steps_done: Option<u8>,
    /// How many steps are required of the person in all (the list `steps_done` counts from);
    /// `null` unless `pending`.
    #[schema(required = true, minimum = 0)]
    pub steps_total: Option<u8>,
    /// True for a person who is done but has a required connection that needs to be
    /// reconnected.
    pub needs_attention: bool,
}

/// `GET /api/v1/admin/users`: a page of users.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AdminUserPage {
    /// The users, oldest first.
    pub items: Vec<AdminUser>,
    /// The cursor of the next page; `null` on the last page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// The body of `PATCH /api/v1/admin/users/{id}` (merge patch).
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AdminUserPatch {
    /// The new role. The only member a patch can change, so a patch without it is refused.
    #[serde(default)]
    #[garde(skip)]
    pub role: Option<Role>,
}

/// A data-class grant to a person, as Admin > Grants shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AdminGrant {
    /// The grant's id.
    pub id: Uuid,
    /// The person who holds the class.
    pub user_id: Uuid,
    /// The class.
    pub data_class: DataClass,
    /// Why it was granted.
    pub reason: String,
    /// The admin who granted it.
    pub granted_by: InvitePerson,
    /// When it was granted.
    pub granted_at: Timestamp,
    /// When it lapses; `null` when it does not.
    #[schema(required = true)]
    pub expires_at: Option<Timestamp>,
    /// When it was revoked; `null` while it holds.
    #[schema(required = true)]
    pub revoked_at: Option<Timestamp>,
}

/// `GET /api/v1/admin/grants`: the active grants to people, oldest first.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AdminGrantList {
    /// The grants.
    pub items: Vec<AdminGrant>,
}

/// The body of `POST /api/v1/admin/grants`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AdminGrantCreate {
    /// The person who gets the class.
    #[garde(skip)]
    pub user_id: Uuid,
    /// The class.
    #[garde(skip)]
    pub data_class: DataClass,
    /// Why, 1 to 1000 characters. A short code (`monthly_review`) is kept in the audit row as
    /// it is; longer prose is stored as a hash there and in full in identity's own row.
    #[garde(skip)]
    pub reason: String,
    /// When the grant lapses; it must be in the future. Omit for no expiry.
    #[serde(default)]
    #[garde(skip)]
    pub expires_at: Option<Timestamp>,
}

/// The body of `PATCH /api/v1/admin/grants/{id}` (merge patch).
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AdminGrantPatch {
    /// `true` revokes the grant. The only member a patch can set, and only `true` is accepted.
    #[serde(default)]
    #[garde(skip)]
    pub revoked: Option<bool>,
}

/// The body of `POST /api/v1/admin/agents:freeze` and `:unfreeze`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentFreezeRequest {
    /// Why, 1 to 1000 characters. A short code (`incident_42`) is kept in the audit row as it
    /// is; longer prose is stored as a hash there and in full in identity's own row.
    #[garde(length(chars, min = 1, max = 1000))]
    pub reason: String,
}

/// The agent epoch and the freeze flag after `agents:freeze` or `agents:unfreeze`.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
pub struct AgentEpoch {
    /// The epoch every live agent grant must carry. Freezing bumps it; unfreezing keeps it, so
    /// only grants issued afterwards work.
    pub epoch: u32,
    /// Whether agents are frozen now.
    pub frozen: bool,
}

impl From<identity::AgentEpoch> for AgentEpoch {
    fn from(state: identity::AgentEpoch) -> Self {
        Self {
            epoch: state.epoch,
            frozen: state.frozen,
        }
    }
}

/// The minimal profile a colleague may read from the people directory.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserSummary {
    /// The user's id.
    pub id: Uuid,
    /// The handle, including its `@`.
    pub handle: String,
    /// The name shown to others.
    pub display_name: String,
    /// The avatar's URL; `null` when there is none.
    #[schema(required = true)]
    pub avatar_url: Option<String>,
    /// Whether the user's status is active.
    pub active: bool,
}

impl From<identity::DirectoryEntry> for UserSummary {
    fn from(entry: identity::DirectoryEntry) -> Self {
        Self {
            id: entry.id.as_uuid(),
            handle: entry.handle,
            display_name: entry.display_name,
            avatar_url: entry.avatar_url,
            active: entry.active,
        }
    }
}

/// `GET /api/v1/users`: a page of visible people in directory search order.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserSummaryPage {
    /// The people in this page, once each.
    pub items: Vec<UserSummary>,
    /// The cursor bound to these search filters; `null` on the last page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// `GET /api/v1/users:batchGet`: the visible people requested by id or handle.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserSummaryList {
    /// Each person once, in order of first appearance: ids first, then handles.
    pub items: Vec<UserSummary>,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn the_created_token_dto_never_prints_its_secret() {
        let secret = "hrn_pat_example_secret_value";
        let created = CreatedPat {
            id: Uuid::nil(),
            token: secret.to_owned(),
            name: "ci".to_owned(),
            scopes: vec![],
            expires_at: Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH),
        };
        assert!(!format!("{created:?}").contains(secret));
        assert!(!format!("{created:#?}").contains(secret));
    }
}
