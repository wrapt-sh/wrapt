//! Wrapt identity (ADR-0009): users, groups, data-class grants, sessions and tokens, the
//! principal every request carries, and the sign-in flows.
//!
//! This is the foundation slice (KR3 task C):
//!
//! * [`IdentityConfig`], [`RuntimeEnv`] and [`guard`]: configuration and the origin guard that
//!   [`Identity::new`] runs first.
//! * [`Identity`]: the handle. [`Identity::provision_google`] creates or finds the user of a
//!   verified Google identity; [`Identity::seed_users`] and [`Identity::load_fixture_people`]
//!   create fixed users; [`Identity::principal_for`] builds a [`Principal`].
//! * [`Identity::set_role`], [`Identity::set_status`], [`Identity::grant_data_class`] and
//!   [`Identity::revoke_grant`]: the admin functions (admin role and step-up required).
//! * [`events`]: the hook for the event outbox (KR5).
//!
//! * Sessions ([`Identity::start_session`], [`Identity::sign_out`], [`Identity::sessions`]),
//!   CSRF ([`Identity::verify_csrf`]), personal access tokens ([`Identity::tokens`]), credential
//!   resolution ([`Identity::authenticate`]) and the bootstrap and `me` payloads (KR3 task E).
//!
//! The `/auth/*` router ([`Identity::router`]): Google OIDC, the password, passkey and
//! email-link sign-in, and sign-out (KR3 task F).

use std::sync::Arc;

use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::migrate::MigratorSpec;
use wrapt_db::{Db, Schema};

mod admin;
mod agent_authn;
mod agents;
mod alarm;
mod authenticator;
mod authn;
mod cache;
mod config;
mod csrf;
mod current;
mod directory;
pub mod domain_events;
mod epoch;
mod error;
pub mod events;
mod fixtures;
pub mod guard;
mod invites;
mod jobs;
pub mod local_access;
mod local_owner;
mod locks;
mod magic_link;
mod membership;
mod model;
pub mod move_check;
pub mod move_provider_test;
mod onboarding;
pub mod passkey;
pub mod password;
mod people;
mod plugin_accounts;
mod plugin_prefs;
mod principal;
pub mod privacy;
mod profile;
mod projects;
pub mod provider_check;
mod providers;
pub mod retention;
mod secrets;
mod service;
mod service_accounts;
mod sessions;
mod setup;
mod sign_in_methods;
mod signup;
mod signup_request;
mod tickets;
mod token_prune;
mod tokens;
mod users;
mod web;

pub use agents::{
    AgentAmendment, AgentEpoch, AgentGrant, AgentGrants, AgentToken, Binding, NewAgentGrant,
    SandboxSession,
};
pub use authn::{Authentication, CredentialRequest, Listener, SessionInfo};
pub use config::{
    GoogleConfig, IdentityConfig, InvitesConfig, LocalAccessConfig, PasskeyConfig, PasswordConfig,
    TicketsConfig,
};
pub use csrf::CsrfRequest;
pub use directory::{
    DIRECTORY_BATCH_MAX, DIRECTORY_PAGE_MAX, DIRECTORY_QUERY_MAX, DirectoryEntry, DirectoryKey,
    DirectoryLookupKey, DirectoryPage, DirectoryQuery, PersonBrief,
};
pub use error::{IdentityError, Refusal};
pub use events::{IdentityEvent, IdentityEventSink, OnboardingMethod, TracingSink};
pub use fixtures::{FIXTURE_PEOPLE, FixturePerson, parse_fixture_people};
pub use guard::RuntimeEnv;
pub use invites::{
    CreateInvites, CreateOutcome, CreateOutcomeKind, INVITE_BATCH_MAX, INVITE_PAGE_MAX,
    INVITE_PREFIX, Invite, InviteDelivery, InviteKey, InviteMethod, InvitePage,
    InvitePasswordFailure, InvitePasswordRedeemed, InviteQuery, InviteRefusal, InviteRevokeReason,
    InviteState, IssuedInvite, RedeemFailure, email_sha256_hex, invite_token_hash,
    invite_token_is_well_formed,
};
pub use local_owner::NewLocalAccount;
pub use magic_link::{
    MAGIC_PREFIX, MAGIC_TTL_SECS, MagicLinkFailure, MagicLinkNotice, MagicLinkNotifier, MagicLinks,
    MagicSignIn,
};
pub use membership::MembershipProvider;
pub use model::{
    Grant, GrantKind, GrantTarget, IdentityOrigin, SeedUser, SignInMethod, User, UserStatus,
    VerifiedGoogleIdentity, VerifiedIdentity,
};
pub use onboarding::{OnboardingFacts, OnboardingRequirement, OnboardingState};
pub use people::{People, PeopleError, Person, RemotePeople, serve_people};
pub use plugin_accounts::{CreatedPluginAccount, PluginAccountSpec, PluginAccounts};
pub use plugin_prefs::{PLUGIN_PREF_KEY_MAX, PLUGIN_PREF_VALUE_MAX, PluginPref};
pub use profile::ProfilePatch;
pub use projects::{ProjectMemberRole, ProjectsProvider, ProjectsView};
pub use providers::{
    AuthProvider, CheckCode, CheckId, CheckStatus, CredentialSource, NewAuthProvider, Preset,
    ProviderCredentials, ProviderKind, ProviderTestCheck, ProviderTestResult, ProviderTestTarget,
    UpdateAuthProvider,
};
pub use service::{BootstrapIdentity, Me, UserView};
pub use service_accounts::{
    CreateServiceAccount, CreatedServiceAccount, ServiceAccountSummary, ServiceAccounts,
};
pub use sessions::{
    DEV_HTTP_SESSION_COOKIE, NewSession, SESSION_COOKIE, SessionSummary, Sessions, StartSession,
};
pub use setup::{
    CliAdminCreated, FirstAdmin, Instance, InstancePreset, IssuedSetupToken, NewCliAdmin,
    NewFirstAdmin, SETUP_PREFIX, SetupCompleter, SetupError, SetupProof, SetupSession, SetupState,
    new_setup_code,
};
pub use sign_in_methods::{
    GOOGLE_METHOD_ID, LinkStart, LinkableProvider, LinkedIdentity, MethodsView, PasswordMethod,
    SignInMethods,
};
pub use signup::{
    Admission, Admit, DOMAINS_MAX, PENDING_CAP, SignupMode, SignupNotice, SignupNotifier,
    SignupPolicy, UpdateSignupPolicy, admission,
};
pub use signup_request::{
    ApprovedSignup, ConfirmFailure, ConfirmedSignup, SignupRequest, SignupRequestError,
    SignupRequestPage, SignupRequestQuery, SignupRequestStatus,
};
pub use tickets::{ConsumedTicket, IssuedTicket, Jwk, Jwks, TicketError, Tickets};
pub use token_prune::PruneReport;
pub use tokens::{
    CreatePat, CreatedPat, PatSummary, Tokens, agent_token_is_well_formed, generate_agent_token,
    generate_pat, generate_service_account_token, pat_is_well_formed, plugin_token_is_well_formed,
    service_account_token_is_well_formed,
};
pub use users::{USER_PAGE_MAX, UserKey, UserPage};
pub use web::{DESKTOP_DEEP_LINKS, InstanceNameSource, SpaShell};
pub use wrapt_core::principal::{
    DataClass, DataClassSet, Principal, PrincipalKind, Role, SYSTEM_USER_ID,
};

/// The schema this crate owns.
pub const SCHEMA: Schema = Schema::new("identity");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// What [`Identity::new`] needs besides the configuration.
pub struct IdentityDeps {
    /// The database.
    pub db: Db,
    /// The clock every time comes from.
    pub clock: Arc<dyn Clock>,
    /// Receives identity events in the writing transaction.
    pub sink: Arc<dyn IdentityEventSink>,
    /// The modules' membership providers (none in Phase 0).
    pub membership: Vec<Arc<dyn MembershipProvider>>,
}

impl std::fmt::Debug for IdentityDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityDeps")
            .field("membership", &self.membership.len())
            .finish_non_exhaustive()
    }
}

/// Answers which plugins are not enabled for the instance
/// ([`Principal::sources_off`](wrapt_core::principal::Principal::sources_off)): their ids, or
/// `None` while that must not be used yet. It must answer from memory: it is asked whenever a
/// principal is built.
pub type SourcesOff = Arc<dyn Fn() -> Option<Vec<String>> + Send + Sync>;

/// The identity handle. Cloning is cheap; each clone shares the database, the clock, the sink
/// and the configuration.
#[derive(Clone)]
pub struct Identity {
    inner: Arc<Inner>,
}

struct Inner {
    db: Db,
    /// Where the read-only lookups run once the composition has set it (`set_lookup_db`).
    lookup_db: std::sync::OnceLock<Db>,
    /// The modules this server does not have (`set_absent_modules`).
    absent_modules: std::sync::RwLock<Vec<String>>,
    env_name: String,
    clock: Arc<dyn Clock>,
    sink: Arc<dyn IdentityEventSink>,
    membership: Vec<Arc<dyn MembershipProvider>>,
    projects: std::sync::RwLock<Option<Arc<dyn ProjectsProvider>>>,
    sources_off: std::sync::RwLock<Option<SourcesOff>>,
    onboarding_requirement: std::sync::RwLock<Option<Arc<dyn OnboardingRequirement>>>,
    config: IdentityConfig,
    local_access: local_access::LocalAccess,
    cache: cache::AuthCache,
    epoch: epoch::EpochCache,
    web: web::Shared,
    alarm: alarm::AlarmState,
    ticket_keys: tickets::TicketKeys,
    hasher: password::hash::Hasher,
    provider_secrets: providers::secret::ProviderSecrets,
    reset_notifier: std::sync::RwLock<Option<Arc<dyn password::PasswordResetNotifier>>>,
    signup_notifier: std::sync::RwLock<Option<Arc<dyn signup::SignupNotifier>>>,
    magic_notifier: std::sync::RwLock<Option<Arc<dyn magic_link::MagicLinkNotifier>>>,
    spa_shell: std::sync::RwLock<Option<Arc<dyn web::SpaShell>>>,
    instance_name: std::sync::RwLock<Option<Arc<dyn web::InstanceNameSource>>>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("google_enabled", &self.inner.config.google.enabled())
            .finish_non_exhaustive()
    }
}

impl Identity {
    /// Builds the handle after validating `config` and running the guard (plan D6): an `http`
    /// origin is refused wherever it would reach beyond this Mac. Logs one startup line saying
    /// whether Google sign-in is on, and one deprecation warning when the removed
    /// `[identity.dev_sign_in]` section is still set.
    ///
    /// # Errors
    /// [`IdentityError::Config`] for an invalid configuration,
    /// [`IdentityError::InsecureOrigin`] from the guard.
    pub fn new(
        deps: IdentityDeps,
        config: IdentityConfig,
        env: &RuntimeEnv,
    ) -> Result<Identity, IdentityError> {
        use garde::Validate as _;
        config
            .validate()
            .map_err(|report| IdentityError::Config(describe(&report)))?;
        guard::check(&config, env)?;
        let ticket_keys = tickets::TicketKeys::load(&config.tickets, env)?;
        let hasher = password::hash::Hasher::new(&config.password);
        let local_access = local_access::LocalAccess::new(
            &config.public_origin,
            &config.local_access,
            env.in_container,
        );
        let provider_secrets = providers::secret::ProviderSecrets::new(
            config
                .provider_secret_key
                .as_ref()
                .and_then(|k| config::decode_provider_key(k.expose())),
        );

        let google = config.google.enabled();
        if config.deprecated_dev_sign_in.is_some() {
            tracing::warn!(
                "identity: the [identity.dev_sign_in] section is deprecated and ignored; the development sign-in was removed (sign in with a password; load fixtures with `wrapt-server fixtures load`)"
            );
        }
        if google {
            tracing::info!("identity: Google sign-in is enabled");
        } else {
            tracing::info!(
                "identity: Google sign-in is disabled (set WRAPT__IDENTITY__GOOGLE__CLIENT_ID and \
                 WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET to enable it)"
            );
        }
        Ok(Identity {
            inner: Arc::new(Inner {
                db: deps.db,
                lookup_db: std::sync::OnceLock::new(),
                absent_modules: std::sync::RwLock::default(),
                env_name: env.env_name.clone(),
                clock: deps.clock,
                sink: deps.sink,
                membership: deps.membership,
                projects: std::sync::RwLock::new(None),
                sources_off: std::sync::RwLock::new(None),
                onboarding_requirement: std::sync::RwLock::new(None),
                config,
                local_access,
                cache: cache::AuthCache::new(),
                epoch: epoch::EpochCache::default(),
                web: web::Shared::default(),
                alarm: alarm::AlarmState::default(),
                ticket_keys,
                hasher,
                provider_secrets,
                reset_notifier: std::sync::RwLock::new(None),
                signup_notifier: std::sync::RwLock::new(None),
                magic_notifier: std::sync::RwLock::new(None),
                spa_shell: std::sync::RwLock::new(None),
                instance_name: std::sync::RwLock::new(None),
            }),
        })
    }

    /// The configuration.
    #[must_use]
    pub fn config(&self) -> &IdentityConfig {
        &self.inner.config
    }

    /// The proven-local rule's settings, built at start (OV1b plan D1).
    #[must_use]
    pub fn local_access(&self) -> &local_access::LocalAccess {
        &self.inner.local_access
    }

    /// Whether the request is proven to come from the computer this instance runs on
    /// ([`local_access::proven_local`]).
    #[must_use]
    pub fn proven_local(&self, parts: &http::request::Parts) -> bool {
        local_access::proven_local(parts, &self.inner.local_access)
    }

    pub(crate) fn clock(&self) -> Arc<dyn Clock> {
        self.inner.clock.clone()
    }

    /// The password hasher: argon2id with the configured parameters and hashing gate.
    #[must_use]
    pub fn password_hasher(&self) -> &password::hash::Hasher {
        &self.inner.hasher
    }

    /// The sign-in throttle functions, bound to the identity clock.
    #[must_use]
    pub fn throttle(&self) -> password::throttle::Throttle {
        password::throttle::Throttle::new(self.inner.clock.clone())
    }

    pub(crate) fn provider_secrets(&self) -> &providers::secret::ProviderSecrets {
        &self.inner.provider_secrets
    }

    pub(crate) fn cache(&self) -> &cache::AuthCache {
        &self.inner.cache
    }

    pub(crate) fn epoch_cache(&self) -> &epoch::EpochCache {
        &self.inner.epoch
    }

    pub(crate) fn alarm(&self) -> &alarm::AlarmState {
        &self.inner.alarm
    }

    pub(crate) fn web(&self) -> &web::Shared {
        &self.inner.web
    }

    pub(crate) fn env_name(&self) -> &str {
        &self.inner.env_name
    }

    pub(crate) fn db(&self) -> &Db {
        &self.inner.db
    }

    /// Runs the read-only lookups (users, the directory, principals) on `db`, a small pool of
    /// their own (ADR-0003, PJ8i; the first call wins and `false` says there was one). Modules ask
    /// for a name or a principal while their transaction holds a connection of the main pool. On
    /// that same pool, enough of them at once wait for each other until the acquire timeout.
    pub fn set_lookup_db(&self, db: Db) -> bool {
        self.inner.lookup_db.set(db).is_ok()
    }

    /// The pool of the lookups. A lookup must not ask for a second connection while it holds one.
    #[must_use]
    pub fn lookup_db(&self) -> &Db {
        self.inner.lookup_db.get().unwrap_or(&self.inner.db)
    }

    /// Names the modules this server does not have: a token without a scope list of its own and
    /// the consent pages leave them out. Replaces what was named before: a plugin may be installed
    /// or purged while the server runs.
    pub fn set_absent_modules(&self, modules: Vec<String>) {
        *self
            .inner
            .absent_modules
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = modules;
    }

    /// The modules a person's token may be offered here, in the order people read them.
    pub(crate) fn offered_modules(&self) -> Vec<&'static str> {
        let absent = self
            .inner
            .absent_modules
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        wrapt_core::principal::MODULES
            .iter()
            .copied()
            .filter(|m| !tokens::is_unlisted_module(m))
            .filter(|m| !absent.iter().any(|a| a == m))
            .collect()
    }

    pub(crate) fn sink(&self) -> &dyn IdentityEventSink {
        self.inner.sink.as_ref()
    }

    /// Registers the projects provider (ADR-0112); the projects service calls it once at
    /// composition. Replaces any earlier provider. Without one every principal is `Unscoped`.
    pub fn set_projects_provider(&self, provider: Arc<dyn ProjectsProvider>) {
        *self
            .inner
            .projects
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(provider);
        self.evict_cached_all();
    }

    /// Registers who knows which plugins are not enabled; every principal of a person, a token,
    /// an agent and a service plugin carries the answer. The owner of the states drops the cached
    /// credentials ([`evict_cached_all`](Identity::evict_cached_all)) when its answer changes.
    /// Without one, no principal says anything about it.
    pub fn set_sources_off(&self, probe: SourcesOff) {
        *self
            .inner
            .sources_off
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(probe);
        self.evict_cached_all();
    }

    /// `principal` with the plugins that are not enabled now.
    pub(crate) fn with_sources_off(&self, mut principal: Principal) -> Principal {
        principal.sources_off = self
            .inner
            .sources_off
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(|probe| probe());
        principal
    }

    /// Registers how a password-reset link is delivered (the app's mail service). Without one (mail
    /// off) a reset request answers the same and sends nothing. Replaces any earlier notifier.
    pub fn set_password_reset_notifier(&self, notifier: Arc<dyn password::PasswordResetNotifier>) {
        *self
            .inner
            .reset_notifier
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(notifier);
    }

    /// The installed notifier, only while it reports itself available.
    pub(crate) fn reset_notifier(&self) -> Option<Arc<dyn password::PasswordResetNotifier>> {
        self.inner
            .reset_notifier
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .filter(|notifier| notifier.available())
    }

    /// Registers how a magic-link sign-in link is delivered (the app's mail service), only when
    /// mail is on. Without one the method is unavailable: its routes answer `404`, `GET
    /// /auth/options` reports `magic_link: false` and enabling the registry entry is refused
    /// (`mail_unavailable`). Replaces any earlier notifier.
    pub fn set_magic_link_notifier(&self, notifier: Arc<dyn magic_link::MagicLinkNotifier>) {
        *self
            .inner
            .magic_notifier
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(notifier);
    }

    pub(crate) fn magic_notifier(&self) -> Option<Arc<dyn magic_link::MagicLinkNotifier>> {
        self.inner
            .magic_notifier
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .filter(|notifier| notifier.available())
    }

    pub(crate) fn install_signup_notifier(&self, notifier: Arc<dyn signup::SignupNotifier>) {
        *self
            .inner
            .signup_notifier
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(notifier);
    }

    /// Registers the SPA shell (OS6g), once at composition and only when a web directory is
    /// served. With one installed the server's pre-session pages hand off to the SPA and `/setup`
    /// serves the shell while setup is pending. Replaces any earlier one.
    pub fn set_spa_shell(&self, shell: Arc<dyn web::SpaShell>) {
        *self
            .inner
            .spa_shell
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(shell);
    }

    pub(crate) fn spa_shell(&self) -> Option<Arc<dyn web::SpaShell>> {
        self.inner
            .spa_shell
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Registers where the instance name is read from (OS6g): the composition root answers from the
    /// settings store. Without one `GET /auth/options` reports "Wrapt".
    pub fn set_instance_name_source(&self, source: Arc<dyn web::InstanceNameSource>) {
        *self
            .inner
            .instance_name
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(source);
    }

    pub(crate) fn instance_name_source(&self) -> Option<Arc<dyn web::InstanceNameSource>> {
        self.inner
            .instance_name
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The installed notifier, only while it reports itself available.
    pub(crate) fn signup_notifier(&self) -> Option<Arc<dyn signup::SignupNotifier>> {
        self.inner
            .signup_notifier
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .filter(|notifier| notifier.available())
    }

    /// Registers the onboarding requirement (OS6e): the shell answers whether any first-run step
    /// is required, once at composition. Replaces any earlier one. Without one every new member
    /// or admin who comes through an invite is gated, as before.
    pub fn set_onboarding_requirement(&self, requirement: Arc<dyn OnboardingRequirement>) {
        *self
            .inner
            .onboarding_requirement
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(requirement);
    }

    pub(crate) fn onboarding_requirement(&self) -> Option<Arc<dyn OnboardingRequirement>> {
        self.inner
            .onboarding_requirement
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn projects_provider(&self) -> Option<Arc<dyn ProjectsProvider>> {
        self.inner
            .projects
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn membership(&self) -> &[Arc<dyn MembershipProvider>] {
        &self.inner.membership
    }

    /// The context of the operator's console (`wrapt-server setup-token` and `admin`): the
    /// system user as the component `host`, so audit rows name the host as the actor (OS6c).
    pub(crate) fn host_cx(&self) -> Ctx {
        Ctx::system("host", self.inner.clock.clone())
    }

    /// The context of identity's own work before anyone is authenticated.
    pub(crate) fn system_cx(&self) -> Ctx {
        Ctx::system("identity", self.inner.clock.clone())
    }
}

/// The failed fields of a validation report, without their values.
fn describe(report: &garde::Report) -> String {
    let mut fields: Vec<String> = report.iter().map(|(path, _)| path.to_string()).collect();
    fields.sort();
    fields.dedup();
    format!("invalid fields: {}", fields.join(", "))
}
