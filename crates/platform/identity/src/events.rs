//! The event hook for KR5 (plan D12).
//!
//! Write functions call an [`IdentityEventSink`] inside the writing transaction, so KR5 can
//! implement the sink as an outbox insert in the same commit. The variants carry ids, roles,
//! methods and reasons only, never emails, names or tokens. The invite variants name the invited
//! address by its SHA-256 hex only (ADR-0109); no event carries the address or the token.

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{DataClass, Role, Scope};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::IdentityError;
use crate::model::{GrantKind, SignInMethod, UserStatus};
use crate::signup::SignupMode;

/// A change to identity that other modules or the audit trail may want to hear about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityEvent {
    /// A user row was created.
    UserProvisioned {
        /// The user.
        user_id: UserId,
        /// The role the user was created with.
        role: Role,
    },
    /// A user's role changed.
    UserRoleChanged {
        /// The user.
        user_id: UserId,
        /// The previous role.
        from: Role,
        /// The new role.
        to: Role,
        /// Who changed it (the system user for a bootstrap promotion).
        by: UserId,
    },
    /// A user's status changed.
    UserStatusChanged {
        /// The user.
        user_id: UserId,
        /// The previous status.
        from: UserStatus,
        /// The new status.
        to: UserStatus,
        /// Who changed it.
        by: UserId,
    },
    /// A user signed in.
    SignedIn {
        /// The user.
        user_id: UserId,
        /// How.
        method: SignInMethod,
    },
    /// A sign-in was refused for an invite reason (not invited, wrong account, used, expired,
    /// revoked or unknown link). Never holds the address or the token.
    SignInRefused {
        /// SHA-256 of the lowercased address, hex.
        email_sha256: String,
        /// The refusal's stable code (`not_invited`, `wrong_account`, ...).
        reason: String,
    },
    /// A password sign-in, step-up or current-password check failed. Never holds the address,
    /// the password or the client address: hashes and a reason code only.
    SignInFailed {
        /// A stable word: `unknown_user`, `inactive`, `no_credential`, `bad_password`,
        /// `bad_current_password`, `magic_wrong_browser`.
        reason: String,
        /// SHA-256 of the lowercased address, hex.
        email_sha256: String,
        /// SHA-256 of `ip:<address>`, hex; none when the request had no client address.
        ip_hash: Option<String>,
    },
    /// A failure counter reached its threshold and now answers "try again later".
    ThrottleEngaged {
        /// The consecutive failures counted.
        failures: u32,
        /// `account` or `ip`.
        scope: String,
    },
    /// A person set or changed their password. Never holds the password or its hash.
    PasswordChanged {
        /// The person.
        user_id: UserId,
    },
    /// A person registered a passkey. Never holds the name, the credential id or the key.
    PasskeyAdded {
        /// The person.
        user_id: UserId,
        /// The passkey row.
        passkey_id: Uuid,
        /// The length of the name in characters, never its content.
        name_len: usize,
    },
    /// A person renamed a passkey. Never holds either name.
    PasskeyRenamed {
        /// The person.
        user_id: UserId,
        /// The passkey row.
        passkey_id: Uuid,
        /// The length of the new name in characters.
        name_len: usize,
    },
    /// A person removed a passkey.
    PasskeyRemoved {
        /// The person.
        user_id: UserId,
        /// The passkey row.
        passkey_id: Uuid,
    },
    /// A person signed in with a passkey. Never holds the credential id.
    PasskeySignInSucceeded {
        /// The person.
        user_id: UserId,
        /// The passkey row.
        passkey_id: Uuid,
    },
    /// A passkey sign-in failed. Never holds a credential id, a challenge or a response: a reason
    /// code and the address hash only.
    PasskeySignInFailed {
        /// A stable word: `unknown_credential`, `inactive`, `bad_response`, `origin_mismatch`,
        /// `credential_possibly_cloned`, `challenge`, and for a step-up `wrong_person`.
        reason: String,
        /// SHA-256 of `ip:<address>`, hex; none when the request had no client address.
        ip_hash: Option<String>,
    },
    /// A person confirmed themselves with a passkey (the step-up of ADR-0009). Never holds the
    /// credential id.
    PasskeyStepUp {
        /// The person.
        user_id: UserId,
        /// The passkey row.
        passkey_id: Uuid,
    },
    /// A reset link was requested for an active person (the audit row is internal: the caller
    /// is never told whether the address exists). Never holds the address or the token.
    PasswordResetRequested {
        /// The person.
        user_id: UserId,
    },
    /// A person set a new password with a reset link. Never holds the password or the token.
    PasswordResetUsed {
        /// The person.
        user_id: UserId,
    },
    /// A sign-in link was issued for an active person (OS6i; the audit row is internal: the caller
    /// is never told whether the address exists). Never holds the address, the token or the link.
    MagicLinkRequested {
        /// The person.
        user_id: UserId,
    },
    /// An admin (or the operator's CLI, as the system user) issued a reset link for a person.
    /// Never holds the token or the link.
    PasswordResetLinkIssued {
        /// The person the link is for.
        user_id: UserId,
        /// The admin who issued it.
        admin_id: UserId,
    },
    /// An admin created a sign-in provider. Never holds the issuer, client id or any secret.
    AuthProviderCreated {
        /// The provider.
        provider_id: Uuid,
        /// Its slug.
        slug: String,
        /// `password` or `oidc`.
        kind: &'static str,
        /// The admin.
        by: UserId,
    },
    /// An admin changed a sign-in provider. Names the fields, never their values: a secret change
    /// is the field `client_secret`.
    AuthProviderUpdated {
        /// The provider.
        provider_id: Uuid,
        /// Its slug.
        slug: String,
        /// The fields that changed (`display_name`, `client_id`, `scopes`, `trusted_for_email`,
        /// `display_order`, `client_secret`).
        changed: Vec<&'static str>,
        /// The admin.
        by: UserId,
    },
    /// An admin tested an OIDC provider or draft issuer (OS6g-3). Never holds the issuer URL, the
    /// client secret or any text from the issuer: only the closed codes of the failed checks.
    AuthProviderTested {
        /// The provider; `None` for a draft.
        provider_id: Option<Uuid>,
        /// Its slug, or the draft's.
        slug: Option<String>,
        /// Whether every check passed.
        ok: bool,
        /// The codes of the failed checks (`unreachable`, `issuer_mismatch`, ...).
        failed: Vec<&'static str>,
        /// The admin.
        by: UserId,
    },
    /// An admin turned a sign-in provider on.
    AuthProviderEnabled {
        /// The provider.
        provider_id: Uuid,
        /// Its slug.
        slug: String,
        /// The admin.
        by: UserId,
    },
    /// An admin turned a sign-in provider off.
    AuthProviderDisabled {
        /// The provider.
        provider_id: Uuid,
        /// Its slug.
        slug: String,
        /// The admin.
        by: UserId,
    },
    /// A person linked a provider identity to their own account (OS6g-2). Never holds the
    /// provider's subject or address.
    SignInMethodLinked {
        /// The person.
        user_id: UserId,
        /// The provider's slug (`google` for the Google preset).
        provider: String,
    },
    /// A person unlinked a provider identity from their own account (OS6g-2). Never holds the
    /// provider's subject or address.
    SignInMethodUnlinked {
        /// The person.
        user_id: UserId,
        /// The provider's slug (`google` for the Google preset).
        provider: String,
    },
    /// A setup link (the first-admin token, OS6c) was issued. Never holds the token or the link.
    SetupTokenIssued {
        /// The token row's id.
        token_id: Uuid,
        /// When the link stops working.
        expires_at: Timestamp,
        /// Whether the earlier tokens were burned by this one (`setup-token --rotate`).
        rotated: bool,
    },
    /// Instance setup was completed: by an admin in the wizard (`admin`), by the operator's CLI
    /// (`cli`) or by seeding an admin (`seed`).
    InstanceSetupCompleted {
        /// The admin who completed it; none for a seed.
        by: Option<UserId>,
        /// `admin`, `cli` or `seed`.
        via: &'static str,
    },
    /// The local owner was created on this computer (OV1b D6): an admin with no credential and no
    /// address of a person.
    LocalOwnerCreated {
        /// The owner.
        user_id: UserId,
    },
    /// The local owner created their account (OV1b D8): a real address and a password replaced
    /// the placeholder, local mode ended and every `local` session was revoked. Never holds the
    /// address.
    LocalAccountCreated {
        /// The owner.
        user_id: UserId,
    },
    /// The local owner changed their own profile (local-profile-edit D4). Holds the names of the
    /// fields that changed (`display_name`, `timezone`), never a value.
    ProfileChanged {
        /// The owner.
        user_id: UserId,
        /// The changed fields, in the order `display_name`, `timezone`.
        fields: Vec<&'static str>,
    },
    /// The operator's CLI created an admin (OS6c). Never holds the address or the link.
    AdminCliAdminCreated {
        /// The new admin.
        user_id: UserId,
        /// Whether the same command completed instance setup.
        setup_completed: bool,
    },
    /// The operator's CLI issued a password reset link for a person (OS6c). Never holds the token
    /// or the link.
    AdminCliPasswordResetIssued {
        /// The person the link is for.
        user_id: UserId,
    },
    /// The operator's CLI turned password sign-in on (`admin create` on a pending instance, or
    /// `--enable-password`; OS6c, ADR-0120 D13): an explicit, host-authorized policy change.
    AdminCliPasswordEnabled {
        /// The password provider row.
        provider_id: Uuid,
    },
    /// A person asked to join and a request is waiting for an admin (OS6d). Never holds the
    /// address or the token.
    SignupRequested {
        /// The request.
        request_id: Uuid,
        /// `oidc` or `mail`.
        source: &'static str,
        /// SHA-256 of the lowercased address, hex.
        email_sha256: String,
    },
    /// A person confirmed the emailed link and the request moved on.
    SignupConfirmed {
        /// The request.
        request_id: Uuid,
    },
    /// An admin approved a request and the user was created.
    SignupApproved {
        /// The request.
        request_id: Uuid,
        /// The new user.
        user_id: UserId,
        /// The role the admin chose.
        role: Role,
        /// The admin.
        by: UserId,
    },
    /// An admin denied a request. Quiet: nobody is told.
    SignupDenied {
        /// The request.
        request_id: Uuid,
        /// The admin.
        by: UserId,
    },
    /// An admin changed the sign-up policy. Counts the domains, never lists them.
    SignupModeChanged {
        /// The mode before.
        from: SignupMode,
        /// The mode after.
        to: SignupMode,
        /// How many domains the policy lists now.
        domain_count: usize,
        /// The role a `domain` sign-up gets now.
        domain_role: Role,
        /// The admin.
        by: UserId,
    },
    /// A user signed out.
    SignedOut {
        /// The user.
        user_id: UserId,
        /// The session that ended.
        session_id: Uuid,
    },
    /// A session was revoked.
    SessionRevoked {
        /// The session's user.
        user_id: UserId,
        /// The session.
        session_id: Uuid,
        /// Why (`user_deactivated`, `user_suspended`, ...).
        reason: String,
        /// Who caused it: the user signing in for a rotation, the user for their own
        /// revocation, the admin for a deactivation or suspension.
        by: UserId,
    },
    /// A personal access token was created.
    PatCreated {
        /// The token's user.
        user_id: UserId,
        /// The token.
        token_id: Uuid,
    },
    /// A personal access token was revoked.
    PatRevoked {
        /// The token's user.
        user_id: UserId,
        /// The token.
        token_id: Uuid,
        /// Why (`user_deactivated`, `user_suspended`, `revoked`, `self_revoked`).
        reason: String,
    },
    /// A single-use ticket was issued. Claims and the JWT are never recorded.
    TicketIssued {
        /// The ticket's id.
        jti: Uuid,
        /// The intended gateway.
        audience: String,
        /// The ticket's user.
        subject: UserId,
        /// When the ticket expires.
        expires_at: Timestamp,
    },
    /// A ticket was consumed successfully, in the consuming transaction.
    TicketConsumed {
        /// The ticket's id.
        jti: Uuid,
        /// The intended gateway.
        audience: String,
        /// The ticket's user.
        subject: UserId,
    },
    /// A service account and its first token were created.
    ServiceAccountCreated {
        /// The account.
        account_id: Uuid,
        /// The first token (its id, never the secret).
        token_id: Uuid,
        /// The scopes it holds.
        scopes: Vec<Scope>,
        /// When the token expires.
        expires_at: Timestamp,
    },
    /// A service account and its tokens were revoked.
    ServiceAccountRevoked {
        /// The account.
        account_id: Uuid,
        /// Why (`revoked`).
        reason: String,
    },
    /// A data class was granted.
    DataClassGranted {
        /// The grant.
        grant_id: Uuid,
        /// Whether the grantee is a user or a group.
        principal_kind: GrantKind,
        /// The grantee.
        principal_id: Uuid,
        /// The class.
        data_class: DataClass,
        /// The admin who granted it.
        granted_by: UserId,
        /// Why (the admin's text, 1 to 1000 characters).
        reason: String,
    },
    /// A data-class grant was revoked.
    DataClassRevoked {
        /// The grant.
        grant_id: Uuid,
        /// Whether the grantee is a user or a group.
        principal_kind: GrantKind,
        /// The grantee.
        principal_id: Uuid,
        /// The class.
        data_class: DataClass,
        /// The admin who revoked it.
        revoked_by: UserId,
    },
    /// An agent grant was issued.
    AgentGrantIssued {
        /// The grant.
        grant_id: GrantId,
        /// The user the agent acts for.
        user_id: UserId,
        /// The thread or loop-run reference.
        subject: String,
        /// The agent epoch the grant was issued in.
        epoch: u32,
        /// When the grant expires.
        expires_at: Timestamp,
    },
    /// An agent grant and its tokens were revoked.
    AgentGrantRevoked {
        /// The grant.
        grant_id: GrantId,
        /// The user the agent acts for.
        user_id: UserId,
        /// Why (`user_suspended`, `role_downgraded`, or the caller's reason).
        reason: String,
    },
    /// A live agent grant's scopes, classes, toolsets, policies or expiry changed (same id).
    AgentGrantAmended {
        /// The grant.
        grant_id: GrantId,
        /// The user the agent acts for.
        user_id: UserId,
        /// The expiry after the change.
        expires_at: Timestamp,
    },
    /// A live agent token was presented on the sandbox listener by a sandbox other than the one
    /// its grant is bound to (token replay). The request was refused.
    AgentTokenSandboxMismatch {
        /// The grant.
        grant_id: GrantId,
        /// The user the agent acts for.
        user_id: UserId,
        /// The sandbox id presented, when it is a well-formed id; `None` otherwise.
        presented_sandbox: Option<String>,
    },
    /// An agent token was minted.
    AgentTokenIssued {
        /// The grant.
        grant_id: GrantId,
        /// The token (its id, never the secret).
        token_id: Uuid,
        /// The agent epoch.
        epoch: u32,
        /// When the token expires.
        expires_at: Timestamp,
    },
    /// An admin invited an email address. The token is never in an event.
    InviteCreated {
        /// The invite.
        invite_id: Uuid,
        /// The role the invite grants.
        role: Role,
        /// SHA-256 of the lowercased address, hex.
        email_sha256: String,
        /// The admin.
        by: UserId,
    },
    /// An invite was replaced by a new one (new token, new expiry).
    InviteResent {
        /// The new invite.
        invite_id: Uuid,
        /// The invite it replaced (now revoked with reason `resent`).
        resent_from: Uuid,
        /// The role.
        role: Role,
        /// SHA-256 of the lowercased address, hex.
        email_sha256: String,
        /// The admin.
        by: UserId,
    },
    /// An invite was closed without being redeemed.
    InviteRevoked {
        /// The invite.
        invite_id: Uuid,
        /// The role.
        role: Role,
        /// SHA-256 of the lowercased address, hex.
        email_sha256: String,
        /// `revoked` (an admin) or `expired` (closed because a new invite replaced it).
        reason: String,
        /// The admin.
        by: UserId,
    },
    /// An invite was redeemed by the person it was for.
    InviteRedeemed {
        /// The invite.
        invite_id: Uuid,
        /// The user the redemption created.
        user_id: UserId,
        /// The role the user got.
        role: Role,
        /// SHA-256 of the lowercased address, hex.
        email_sha256: String,
        /// The admin who invited.
        invited_by: UserId,
    },
    /// A person finished the first-run checklist and is no longer gated.
    UserOnboarded {
        /// The user.
        user_id: UserId,
        /// How.
        method: OnboardingMethod,
    },
    /// A person approved a desktop sign-in in the system browser: a one-time code was stored.
    /// Never holds the code, the challenge or the binding.
    DesktopLoginApproved {
        /// The approving user.
        user_id: UserId,
        /// The browser session that approved.
        session_id: Uuid,
        /// `sign_in` or `step_up`.
        purpose: String,
    },
    /// A desktop sign-in code was redeemed: a ticket was issued and, for a sign-in, a token.
    DesktopLoginRedeemed {
        /// The user.
        user_id: UserId,
        /// `sign_in` or `step_up`.
        purpose: String,
        /// The read-only token created with the ticket (its id, never the secret).
        token_id: Option<Uuid>,
    },
    /// A desktop ticket was redeemed and a session started from it.
    DesktopLoginSessionStarted {
        /// The user.
        user_id: UserId,
        /// The new session.
        session_id: Uuid,
        /// `sign_in` or `step_up`.
        purpose: String,
    },
    /// A desktop sign-in call was refused. The reason is coarse and never a secret.
    DesktopLoginRefused {
        /// `token` or `session`.
        stage: String,
        /// A stable word: `unknown`, `used`, `expired`, `verifier`, `redirect_uri`, `session`,
        /// `user`, `binding`, `origin`, `step_up`.
        reason: String,
        /// The code's user, when the code or ticket named a row.
        user_id: Option<UserId>,
    },
    /// Every agent grant was frozen (the epoch advanced).
    AgentsFrozen {
        /// The new epoch.
        epoch: u32,
        /// The admin.
        by: UserId,
        /// Why.
        reason: String,
    },
    /// The freeze was lifted (the epoch stays; only later grants work).
    AgentsUnfrozen {
        /// The epoch.
        epoch: u32,
        /// The admin.
        by: UserId,
        /// Why.
        reason: String,
    },
}

/// How a person left the first-run gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingMethod {
    /// The person finished the checklist (there is no admin waiver, ADR-0109).
    Completed,
}

impl OnboardingMethod {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
        }
    }
}

/// Receives identity events inside the writing transaction.
pub trait IdentityEventSink: Send + Sync {
    /// Records `event` in `tx`. An error aborts the write.
    fn record<'a>(
        &'a self,
        tx: &'a mut Tx,
        event: IdentityEvent,
    ) -> BoxFuture<'a, Result<(), IdentityError>>;
}

/// The default sink: logs the event at debug level and records nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct TracingSink;

impl IdentityEventSink for TracingSink {
    fn record<'a>(
        &'a self,
        _tx: &'a mut Tx,
        event: IdentityEvent,
    ) -> BoxFuture<'a, Result<(), IdentityError>> {
        Box::pin(async move {
            tracing::debug!(?event, "identity event");
            Ok(())
        })
    }
}
