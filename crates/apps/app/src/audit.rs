//! [`AuditSink`]: identity events as ADR-0006 security audit rows, written in the identity
//! transaction (plan D21).
//!
//! Identity calls its [`IdentityEventSink`] inside each writing transaction, so the audit row and
//! the change commit or roll back together: an error here fails the identity write, which is the
//! sink's contract ("an error aborts the write").
//!
//! The rows hold ids, roles, statuses, methods and reasons, never content (the audit content
//! gate refuses anything else). Identity opens the sign-in and sign-out transactions with its own
//! system context, since nobody is authenticated yet, so the sink names the actor itself with
//! [`wrapt_events::audit::record_as`]:
//!
//! | Event | Recorded as |
//! |---|---|
//! | `SignedIn`, `SignedOut` | the event's user |
//! | `SignInRefused` | the transaction's actor (nobody is signed in) |
//! | `SessionRevoked`, `UserRoleChanged`, `UserStatusChanged` | `by` |
//! | `DataClassGranted`, `DataClassRevoked` | `granted_by`, `revoked_by` (a grant's reason: a code the content gate accepts as is, other text as a hash and length) |
//! | `AgentsFrozen`, `AgentsUnfrozen` | `by` (the admin) |
//! | `InviteCreated`, `InviteResent`, `InviteRevoked` | `by` (the admin) |
//! | `InviteRedeemed`, `UserOnboarded` | the redeemed or onboarded user |
//! | `DesktopLoginApproved`, `DesktopLoginRedeemed`, `DesktopLoginSessionStarted` | the event's user |
//! | `DesktopLoginRefused` | the transaction's actor (nobody is signed in) |
//! | `SignInFailed`, `ThrottleEngaged` | the transaction's actor (nobody is signed in); hashes and reason codes only |
//! | `PasswordChanged`, `PasswordResetUsed` | the event's user |
//! | `PasskeyAdded`, `PasskeyRenamed`, `PasskeyRemoved`, `PasskeySignInSucceeded`, `PasskeyStepUp` | the event's user; ids and the name's length only, never a credential id or a name |
//! | `PasskeySignInFailed` | the transaction's actor (nobody is signed in); a reason code and the address hash only |
//! | `PasswordResetRequested`, `MagicLinkRequested` | the transaction's actor (nobody is signed in); the user id only, never an address or link |
//! | `PasswordResetLinkIssued` | the issuing admin (the system user for the operator's CLI) |
//! | `AuthProviderCreated`, `AuthProviderUpdated`, `AuthProviderEnabled`, `AuthProviderDisabled`, `AuthProviderTested` | `by` (the admin); ids, slug, kind, field names and (for a test) closed failure codes only, never a secret or an issuer URL |
//! | `SignInMethodLinked`, `SignInMethodUnlinked` | the event's user; the provider slug only, never a subject or address |
//! | `InstanceSetupCompleted` | `by` (the admin), or the transaction's actor for a seed |
//! | `LocalOwnerCreated`, `LocalAccountCreated` | the owner |
//! | `ProfileChanged` | the event's user; ids and the names of the changed fields only, never a name or time zone |
//! | `SetupTokenIssued`, `AdminCliAdminCreated`, `AdminCliPasswordResetIssued`, `AdminCliPasswordEnabled` | the transaction's actor (`host`, the operator's console); ids and flags only, never a token, link or address |
//! | `SignupModeChanged`, `SignupApproved`, `SignupDenied` | `by` (the admin); modes, ids, counts only, never an address |
//! | `SignupRequested`, `SignupConfirmed` | the transaction's actor (nobody is signed in); the address hash only |
//! | the rest (`PatCreated`, `PatRevoked`, `UserProvisioned`, `AgentGrantIssued`, `AgentGrantRevoked`, `AgentGrantAmended`, `AgentTokenSandboxMismatch`, `AgentTokenIssued`, `ServiceAccountCreated`, `ServiceAccountRevoked`) | the transaction's actor |
//!
//! A `by` that is the system user (a bootstrap-admin promotion) is recorded as the system.
//!
//! The sink also emits the `identity.*` domain event of each [`IdentityEvent`] that changes what
//! someone may do (plan D15), in the same transaction and with exactly the actor its audit row
//! uses, so the security audit, the outbox event and the `audit.domain_writes` record of that
//! event name the same actor, and the event rolls back with the change when the audit row cannot
//! be written. [`domain_event`] is an exhaustive `match`: a new [`IdentityEvent`] variant does not
//! compile until it is mapped (to an event, or to none).

use futures_core::future::BoxFuture;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;
use wrapt_core::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::SYSTEM_USER_ID;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_db::Tx;
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};
use wrapt_events::{AclSnapshot, EventDraft, Events, Subject};
use wrapt_identity::domain_events::{
    self as ev, AgentsEpochV1, GrantChangedV1, InviteCreatedV1, InviteRedeemedV1, InviteResentV1,
    InviteRevokedV1, SessionRevokedV1, TokenCreatedV1, TokenRevokedV1, UserDeactivatedV1,
    UserOnboardedV1, UserProvisionedV1, UserReactivatedV1, UserRoleChangedV1,
};
use wrapt_identity::{GrantKind, IdentityError, IdentityEvent, IdentityEventSink, UserStatus};

/// The component name of the system actor in audit rows written for the system user.
const SYSTEM_COMPONENT: &str = "identity";

/// Writes every identity event as a `security` audit row and emits its `identity.*` domain event.
#[derive(Debug, Clone)]
pub struct AuditSink {
    events: Events,
}

impl AuditSink {
    /// A sink that emits domain events through `events`.
    #[must_use]
    pub fn new(events: Events) -> Self {
        Self { events }
    }
}

/// How a row is attributed.
enum Who {
    /// The transaction's actor.
    Transaction,
    /// This user, or the system for the system user.
    User(UserId),
}

fn row(action: &str, who: Who, details: Value) -> (AuditDraft, Who) {
    (
        AuditDraft::new(AuditCategory::Security, action, AuditOutcome::Success).details(details),
        who,
    )
}

/// The audit row an event becomes, and who it is attributed to.
fn describe(event: &IdentityEvent) -> (AuditDraft, Who) {
    match event {
        IdentityEvent::UserProvisioned { user_id, role } => row(
            "user.provisioned",
            Who::Transaction,
            json!({"user_id": user_id, "role": role.as_str()}),
        ),
        IdentityEvent::UserRoleChanged {
            user_id,
            from,
            to,
            by,
        } => row(
            "user.role_changed",
            Who::User(*by),
            json!({"user_id": user_id, "from": from.as_str(), "to": to.as_str(), "by": by}),
        ),
        IdentityEvent::UserStatusChanged {
            user_id,
            from,
            to,
            by,
        } => row(
            "user.status_changed",
            Who::User(*by),
            json!({"user_id": user_id, "from": from.as_str(), "to": to.as_str(), "by": by}),
        ),
        IdentityEvent::SignedIn { user_id, method } => row(
            "session.signed_in",
            Who::User(*user_id),
            json!({"user_id": user_id, "method": method.as_str()}),
        ),
        IdentityEvent::SignInRefused {
            email_sha256,
            reason,
        } => (
            AuditDraft::new(
                AuditCategory::Security,
                "session.sign_in_refused",
                AuditOutcome::Denied,
            )
            .details(json!({"email_sha256_128": &email_sha256[..32], "reason": reason})),
            Who::Transaction,
        ),
        IdentityEvent::SignedOut {
            user_id,
            session_id,
        } => row(
            "session.signed_out",
            Who::User(*user_id),
            json!({"user_id": user_id, "session_id": session_id}),
        ),
        IdentityEvent::SessionRevoked {
            user_id,
            session_id,
            reason,
            by,
        } => row(
            "session.revoked",
            Who::User(*by),
            json!({"user_id": user_id, "session_id": session_id, "reason": reason, "by": by}),
        ),
        IdentityEvent::PatCreated { user_id, token_id } => row(
            "token.created",
            Who::Transaction,
            json!({"user_id": user_id, "token_id": token_id}),
        ),
        IdentityEvent::PatRevoked {
            user_id,
            token_id,
            reason,
        } => row(
            "token.revoked",
            Who::Transaction,
            json!({"user_id": user_id, "token_id": token_id, "reason": reason}),
        ),
        IdentityEvent::TicketIssued {
            jti,
            audience,
            subject,
            expires_at,
        } => row(
            "ticket.issued",
            Who::Transaction,
            json!({"jti": jti, "audience": audience, "subject": subject, "expires_at": expires_at}),
        ),
        IdentityEvent::TicketConsumed {
            jti,
            audience,
            subject,
        } => row(
            "ticket.consumed",
            Who::Transaction,
            json!({"jti": jti, "audience": audience, "subject": subject}),
        ),
        IdentityEvent::ServiceAccountCreated {
            account_id,
            token_id,
            scopes,
            expires_at,
        } => row(
            "service_account.created",
            Who::Transaction,
            json!({
                "account_id": account_id,
                "token_id": token_id,
                "scopes": scopes.iter().map(ToString::to_string).collect::<Vec<_>>(),
                "expires_at": expires_at,
            }),
        ),
        IdentityEvent::ServiceAccountRevoked { account_id, reason } => row(
            "service_account.revoked",
            Who::Transaction,
            with_reason(json!({"account_id": account_id}), reason),
        ),
        IdentityEvent::DataClassGranted {
            grant_id,
            principal_kind,
            principal_id,
            data_class,
            granted_by,
            reason,
        } => row(
            "grant.created",
            Who::User(*granted_by),
            with_reason(
                json!({
                    "grant_id": grant_id,
                    "principal_kind": principal_kind.as_str(),
                    "principal_id": principal_id,
                    "data_class": data_class.as_str(),
                    "granted_by": granted_by,
                }),
                reason,
            ),
        ),
        IdentityEvent::DataClassRevoked {
            grant_id,
            principal_kind,
            principal_id,
            data_class,
            revoked_by,
        } => row(
            "grant.revoked",
            Who::User(*revoked_by),
            json!({
                "grant_id": grant_id,
                "principal_kind": principal_kind.as_str(),
                "principal_id": principal_id,
                "data_class": data_class.as_str(),
                "revoked_by": revoked_by,
            }),
        ),
        IdentityEvent::AgentGrantIssued {
            grant_id,
            user_id,
            subject,
            epoch,
            expires_at,
        } => row(
            "agent.grant_issued",
            Who::Transaction,
            json!({
                "grant_id": grant_id,
                "user_id": user_id,
                "subject": subject,
                "epoch": epoch,
                "expires_at": expires_at,
            }),
        ),
        IdentityEvent::AgentGrantRevoked {
            grant_id,
            user_id,
            reason,
        } => row(
            "agent.grant_revoked",
            Who::Transaction,
            with_reason(json!({"grant_id": grant_id, "user_id": user_id}), reason),
        ),
        IdentityEvent::AgentGrantAmended {
            grant_id,
            user_id,
            expires_at,
        } => row(
            "agent.grant_amended",
            Who::Transaction,
            json!({"grant_id": grant_id, "user_id": user_id, "expires_at": expires_at}),
        ),
        IdentityEvent::AgentTokenSandboxMismatch {
            grant_id,
            user_id,
            presented_sandbox,
        } => row(
            "agent.token_sandbox_mismatch",
            Who::Transaction,
            json!({
                "grant_id": grant_id,
                "user_id": user_id,
                "presented_sandbox": presented_sandbox,
            }),
        ),
        IdentityEvent::AgentTokenIssued {
            grant_id,
            token_id,
            epoch,
            expires_at,
        } => row(
            "agent.token_issued",
            Who::Transaction,
            json!({
                "grant_id": grant_id,
                "token_id": token_id,
                "epoch": epoch,
                "expires_at": expires_at,
            }),
        ),
        IdentityEvent::InviteCreated {
            invite_id,
            role,
            email_sha256,
            by,
        } => row(
            "invite.created",
            Who::User(*by),
            json!({
                "invite_id": invite_id,
                "role": role.as_str(),
                "email_sha256_128": &email_sha256[..32],
                "by": by,
            }),
        ),
        IdentityEvent::InviteResent {
            invite_id,
            resent_from,
            role,
            email_sha256,
            by,
        } => row(
            "invite.resent",
            Who::User(*by),
            json!({
                "invite_id": invite_id,
                "resent_from": resent_from,
                "role": role.as_str(),
                "email_sha256_128": &email_sha256[..32],
                "by": by,
            }),
        ),
        IdentityEvent::InviteRevoked {
            invite_id,
            role,
            email_sha256,
            reason,
            by,
        } => row(
            "invite.revoked",
            Who::User(*by),
            with_reason(
                json!({
                    "invite_id": invite_id,
                    "role": role.as_str(),
                    "email_sha256_128": &email_sha256[..32],
                    "by": by,
                }),
                reason,
            ),
        ),
        IdentityEvent::InviteRedeemed {
            invite_id,
            user_id,
            role,
            email_sha256,
            invited_by,
        } => row(
            "invite.redeemed",
            Who::User(*user_id),
            json!({
                "invite_id": invite_id,
                "user_id": user_id,
                "role": role.as_str(),
                "email_sha256_128": &email_sha256[..32],
                "invited_by": invited_by,
            }),
        ),
        IdentityEvent::UserOnboarded { user_id, method } => row(
            "user.onboarded",
            Who::User(*user_id),
            json!({"user_id": user_id, "method": method.as_str()}),
        ),
        IdentityEvent::DesktopLoginApproved {
            user_id,
            session_id,
            purpose,
        } => row(
            "desktop_login.approved",
            Who::User(*user_id),
            json!({"user_id": user_id, "session_id": session_id, "purpose": purpose}),
        ),
        IdentityEvent::DesktopLoginRedeemed {
            user_id,
            purpose,
            token_id,
        } => row(
            "desktop_login.redeemed",
            Who::User(*user_id),
            json!({"user_id": user_id, "purpose": purpose, "token_id": token_id}),
        ),
        IdentityEvent::DesktopLoginSessionStarted {
            user_id,
            session_id,
            purpose,
        } => row(
            "desktop_login.session_started",
            Who::User(*user_id),
            json!({"user_id": user_id, "session_id": session_id, "purpose": purpose}),
        ),
        IdentityEvent::DesktopLoginRefused {
            stage,
            reason,
            user_id,
        } => (
            AuditDraft::new(
                AuditCategory::Security,
                "desktop_login.refused",
                AuditOutcome::Denied,
            )
            .details(json!({"stage": stage, "reason": reason, "user_id": user_id})),
            Who::Transaction,
        ),
        IdentityEvent::SignInFailed {
            reason,
            email_sha256,
            ip_hash,
        } => (
            AuditDraft::new(
                AuditCategory::Security,
                "password.sign_in_failed",
                AuditOutcome::Denied,
            )
            .details(json!({
                "reason": reason,
                "email_sha256_128": email_sha256.get(..32).unwrap_or(email_sha256),
                "ip_hash_128": ip_hash.as_deref().map(|h| h.get(..32).unwrap_or(h)),
            })),
            Who::Transaction,
        ),
        IdentityEvent::ThrottleEngaged { failures, scope } => (
            AuditDraft::new(
                AuditCategory::Security,
                "password.throttle_engaged",
                AuditOutcome::Denied,
            )
            .details(json!({"failures": failures, "scope": scope})),
            Who::Transaction,
        ),
        IdentityEvent::PasswordChanged { user_id } => row(
            "password.changed",
            Who::User(*user_id),
            json!({"user_id": user_id}),
        ),
        IdentityEvent::PasskeyAdded {
            user_id,
            passkey_id,
            name_len,
        } => row(
            "passkey.added",
            Who::User(*user_id),
            json!({"user_id": user_id, "passkey_id": passkey_id, "name_len": name_len}),
        ),
        IdentityEvent::PasskeyRenamed {
            user_id,
            passkey_id,
            name_len,
        } => row(
            "passkey.renamed",
            Who::User(*user_id),
            json!({"user_id": user_id, "passkey_id": passkey_id, "name_len": name_len}),
        ),
        IdentityEvent::PasskeyRemoved {
            user_id,
            passkey_id,
        } => row(
            "passkey.removed",
            Who::User(*user_id),
            json!({"user_id": user_id, "passkey_id": passkey_id}),
        ),
        IdentityEvent::PasskeySignInSucceeded {
            user_id,
            passkey_id,
        } => row(
            "passkey.signin_succeeded",
            Who::User(*user_id),
            json!({"user_id": user_id, "passkey_id": passkey_id}),
        ),
        IdentityEvent::PasskeySignInFailed { reason, ip_hash } => (
            AuditDraft::new(
                AuditCategory::Security,
                "passkey.signin_failed",
                AuditOutcome::Denied,
            )
            .details(json!({
                "reason": reason,
                "ip_hash_128": ip_hash.as_deref().map(|h| h.get(..32).unwrap_or(h)),
            })),
            Who::Transaction,
        ),
        IdentityEvent::PasskeyStepUp {
            user_id,
            passkey_id,
        } => row(
            "passkey.step_up",
            Who::User(*user_id),
            json!({"user_id": user_id, "passkey_id": passkey_id}),
        ),
        IdentityEvent::PasswordResetRequested { user_id } => row(
            "password.reset_requested",
            Who::Transaction,
            json!({"user_id": user_id}),
        ),
        IdentityEvent::MagicLinkRequested { user_id } => row(
            "magic_link.requested",
            Who::Transaction,
            json!({"user_id": user_id}),
        ),
        IdentityEvent::PasswordResetUsed { user_id } => row(
            "password.reset_used",
            Who::User(*user_id),
            json!({"user_id": user_id}),
        ),
        IdentityEvent::PasswordResetLinkIssued { user_id, admin_id } => row(
            "password.reset_link_issued",
            Who::User(*admin_id),
            json!({"user_id": user_id, "admin_id": admin_id}),
        ),
        IdentityEvent::AuthProviderCreated {
            provider_id,
            slug,
            kind,
            by,
        } => row(
            "auth_provider.created",
            Who::User(*by),
            json!({"provider_id": provider_id, "slug": slug, "kind": kind, "by": by}),
        ),
        IdentityEvent::AuthProviderUpdated {
            provider_id,
            slug,
            changed,
            by,
        } => row(
            "auth_provider.updated",
            Who::User(*by),
            json!({"provider_id": provider_id, "slug": slug, "changed": changed, "by": by}),
        ),
        IdentityEvent::AuthProviderTested {
            provider_id,
            slug,
            ok,
            failed,
            by,
        } => row(
            "auth_provider.tested",
            Who::User(*by),
            json!({"provider_id": provider_id, "slug": slug, "ok": ok, "failed": failed, "by": by}),
        ),
        IdentityEvent::AuthProviderEnabled {
            provider_id,
            slug,
            by,
        } => row(
            "auth_provider.enabled",
            Who::User(*by),
            json!({"provider_id": provider_id, "slug": slug, "by": by}),
        ),
        IdentityEvent::SignupRequested {
            request_id,
            source,
            email_sha256,
        } => row(
            "signup.requested",
            Who::Transaction,
            json!({"request_id": request_id, "source": source, "email_sha256_128": &email_sha256[..32]}),
        ),
        IdentityEvent::SignupConfirmed { request_id } => row(
            "signup.confirmed",
            Who::Transaction,
            json!({"request_id": request_id}),
        ),
        IdentityEvent::SignupApproved {
            request_id,
            user_id,
            role,
            by,
        } => row(
            "signup.approved",
            Who::User(*by),
            json!({"request_id": request_id, "user_id": user_id, "role": role.as_str(), "by": by}),
        ),
        IdentityEvent::SignupDenied { request_id, by } => row(
            "signup.denied",
            Who::User(*by),
            json!({"request_id": request_id, "by": by}),
        ),
        IdentityEvent::SignupModeChanged {
            from,
            to,
            domain_count,
            domain_role,
            by,
        } => row(
            "signup.mode_changed",
            Who::User(*by),
            json!({
                "from": from.as_str(), "to": to.as_str(), "domain_count": domain_count,
                "domain_role": domain_role.as_str(), "by": by
            }),
        ),
        IdentityEvent::AuthProviderDisabled {
            provider_id,
            slug,
            by,
        } => row(
            "auth_provider.disabled",
            Who::User(*by),
            json!({"provider_id": provider_id, "slug": slug, "by": by}),
        ),
        IdentityEvent::SignInMethodLinked { user_id, provider } => row(
            "sign_in_method.linked",
            Who::User(*user_id),
            json!({"user_id": user_id, "provider": provider}),
        ),
        IdentityEvent::SignInMethodUnlinked { user_id, provider } => row(
            "sign_in_method.unlinked",
            Who::User(*user_id),
            json!({"user_id": user_id, "provider": provider}),
        ),
        IdentityEvent::SetupTokenIssued {
            token_id,
            expires_at,
            rotated,
        } => row(
            "setup_token.issued",
            Who::Transaction,
            json!({"token_id": token_id, "expires_at": expires_at, "rotated": rotated}),
        ),
        IdentityEvent::InstanceSetupCompleted { by, via } => row(
            "instance.setup_completed",
            by.map_or(Who::Transaction, Who::User),
            json!({"by": by, "via": via}),
        ),
        IdentityEvent::LocalOwnerCreated { user_id } => row(
            "local_owner.created",
            Who::User(*user_id),
            json!({"user_id": user_id}),
        ),
        IdentityEvent::LocalAccountCreated { user_id } => row(
            "local_account.created",
            Who::User(*user_id),
            json!({"user_id": user_id}),
        ),
        IdentityEvent::ProfileChanged { user_id, fields } => row(
            "user.profile_changed",
            Who::User(*user_id),
            json!({"user_id": user_id, "fields": fields}),
        ),
        IdentityEvent::AdminCliAdminCreated {
            user_id,
            setup_completed,
        } => row(
            "admin_cli.admin_created",
            Who::Transaction,
            json!({"user_id": user_id, "setup_completed": setup_completed}),
        ),
        IdentityEvent::AdminCliPasswordResetIssued { user_id } => row(
            "admin_cli.password_reset_issued",
            Who::Transaction,
            json!({"user_id": user_id}),
        ),
        IdentityEvent::AdminCliPasswordEnabled { provider_id } => row(
            "admin_cli.password_enabled",
            Who::Transaction,
            json!({"provider_id": provider_id}),
        ),
        IdentityEvent::AgentsFrozen { epoch, by, reason } => row(
            "agents.frozen",
            Who::User(*by),
            with_reason(json!({"epoch": epoch, "by": by}), reason),
        ),
        IdentityEvent::AgentsUnfrozen { epoch, by, reason } => row(
            "agents.unfrozen",
            Who::User(*by),
            with_reason(json!({"epoch": epoch, "by": by}), reason),
        ),
    }
}

/// Adds the reason to a row's details. The audit content gate refuses prose (over 200 characters,
/// or an email, URL or phone number in it), and a refused row would roll back the freeze or the
/// revocation it describes. A reason that is a code the gate accepts stays as it is; any other
/// text, including a code the gate would refuse (`ticket-1234567` holds a run of seven digits, which
/// it reads as a phone number), is replaced by the first 128 bits of its SHA-256
/// (`reason_sha256_128`, 32 hex characters, which the gate reads as a benign identifier; a full
/// 64-character digest could hold a run of seven digits and be refused as a phone number) and its
/// length, and the text stays in identity's own row.
fn with_reason(mut details: Value, reason: &str) -> Value {
    let is_code = !reason.is_empty()
        && reason.len() <= 64
        && reason
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && reason.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
        && audit::check_details(&json!({ "reason": reason })).is_ok();
    if let Some(map) = details.as_object_mut() {
        if is_code {
            map.insert("reason".to_owned(), json!(reason));
        } else {
            let digest = Sha256::digest(reason.as_bytes());
            map.insert("reason_sha256_128".to_owned(), json!(hex(&digest[..16])));
            map.insert("reason_chars".to_owned(), json!(reason.chars().count()));
        }
    }
    details
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn actor_for(user: UserId) -> Actor {
    if user == SYSTEM_USER_ID {
        Actor::System {
            user_id: SYSTEM_USER_ID,
            component: SYSTEM_COMPONENT.to_owned(),
        }
    } else {
        Actor::User { user_id: user }
    }
}

/// An external subject (`user:<id>`, `group:<id>`, `identity:agents`).
fn subject(namespace: &str, id: &str, uuid: Uuid) -> Result<Subject, IdentityError> {
    let reference = ExternalRef::new(namespace, id)
        .map_err(|_| IdentityError::Internal("an identity event subject is invalid"))?;
    Ok(Subject {
        reference: Ref::External(reference),
        id: uuid,
        version: None,
    })
}

fn user_draft(
    event_type: &str,
    user: UserId,
    payload: &impl Serialize,
) -> Result<Option<EventDraft>, IdentityError> {
    let uuid = user.as_uuid();
    draft(
        event_type,
        subject("user", &uuid.to_string(), uuid)?,
        payload,
        AclSnapshot::restricted(vec![uuid]),
    )
}

fn draft(
    event_type: &str,
    subject: Subject,
    payload: &impl Serialize,
    acl: AclSnapshot,
) -> Result<Option<EventDraft>, IdentityError> {
    EventDraft::new(event_type, subject, payload, acl)
        .map(Some)
        .map_err(|_| IdentityError::Internal("an identity event payload cannot be serialised"))
}

/// The `identity.*` domain event of `event`, or none for the events that change no access and are
/// frequent (`SignedIn`, `AgentTokenIssued`) or that no one listens to (`ServiceAccountCreated`
/// and `ServiceAccountRevoked` are in the security audit log only: a service account is not a
/// person's access, and no `identity.*` consumer would act on it). Payloads hold ids, roles, statuses, class names and
/// reason codes only; the subject and the ACL are the user's (or the group's), and nobody's for
/// the agent freeze.
fn domain_event(event: &IdentityEvent) -> Result<Option<EventDraft>, IdentityError> {
    match event {
        IdentityEvent::UserProvisioned { user_id, role } => user_draft(
            ev::USER_PROVISIONED,
            *user_id,
            &UserProvisionedV1 {
                user_id: user_id.as_uuid(),
                role: role.as_str().to_owned(),
            },
        ),
        IdentityEvent::UserRoleChanged {
            user_id,
            from,
            to,
            by,
        } => user_draft(
            ev::USER_ROLE_CHANGED,
            *user_id,
            &UserRoleChangedV1 {
                user_id: user_id.as_uuid(),
                from: from.as_str().to_owned(),
                to: to.as_str().to_owned(),
                by: by.as_uuid(),
            },
        ),
        IdentityEvent::UserStatusChanged {
            user_id,
            from,
            to,
            by,
        } => {
            if *to == UserStatus::Active {
                user_draft(
                    ev::USER_REACTIVATED,
                    *user_id,
                    &UserReactivatedV1 {
                        user_id: user_id.as_uuid(),
                        from: from.as_str().to_owned(),
                        by: by.as_uuid(),
                    },
                )
            } else {
                user_draft(
                    ev::USER_DEACTIVATED,
                    *user_id,
                    &UserDeactivatedV1 {
                        user_id: user_id.as_uuid(),
                        from: from.as_str().to_owned(),
                        status: to.as_str().to_owned(),
                        by: by.as_uuid(),
                    },
                )
            }
        }
        IdentityEvent::SignedIn { .. }
        | IdentityEvent::SignInRefused { .. }
        | IdentityEvent::TicketIssued { .. }
        | IdentityEvent::TicketConsumed { .. }
        | IdentityEvent::AgentTokenIssued { .. }
        | IdentityEvent::AgentTokenSandboxMismatch { .. }
        | IdentityEvent::ServiceAccountCreated { .. }
        | IdentityEvent::ServiceAccountRevoked { .. }
        | IdentityEvent::DesktopLoginApproved { .. }
        | IdentityEvent::DesktopLoginRedeemed { .. }
        | IdentityEvent::DesktopLoginSessionStarted { .. }
        | IdentityEvent::DesktopLoginRefused { .. }
        | IdentityEvent::SignInFailed { .. }
        | IdentityEvent::ThrottleEngaged { .. }
        | IdentityEvent::PasswordChanged { .. }
        | IdentityEvent::PasskeyAdded { .. }
        | IdentityEvent::PasskeyRenamed { .. }
        | IdentityEvent::PasskeyRemoved { .. }
        | IdentityEvent::PasskeySignInSucceeded { .. }
        | IdentityEvent::PasskeySignInFailed { .. }
        | IdentityEvent::PasskeyStepUp { .. }
        | IdentityEvent::PasswordResetRequested { .. }
        | IdentityEvent::MagicLinkRequested { .. }
        | IdentityEvent::PasswordResetUsed { .. }
        | IdentityEvent::PasswordResetLinkIssued { .. }
        | IdentityEvent::AuthProviderCreated { .. }
        | IdentityEvent::AuthProviderUpdated { .. }
        | IdentityEvent::AuthProviderTested { .. }
        | IdentityEvent::AuthProviderEnabled { .. }
        | IdentityEvent::AuthProviderDisabled { .. }
        | IdentityEvent::SignInMethodLinked { .. }
        | IdentityEvent::SignInMethodUnlinked { .. }
        | IdentityEvent::SetupTokenIssued { .. }
        | IdentityEvent::InstanceSetupCompleted { .. }
        | IdentityEvent::LocalOwnerCreated { .. }
        | IdentityEvent::LocalAccountCreated { .. }
        | IdentityEvent::ProfileChanged { .. }
        | IdentityEvent::AdminCliAdminCreated { .. }
        | IdentityEvent::AdminCliPasswordResetIssued { .. }
        | IdentityEvent::AdminCliPasswordEnabled { .. } => Ok(None),
        IdentityEvent::SignupRequested { .. }
        | IdentityEvent::SignupConfirmed { .. }
        | IdentityEvent::SignupApproved { .. }
        | IdentityEvent::SignupDenied { .. }
        | IdentityEvent::SignupModeChanged { .. } => Ok(None),
        IdentityEvent::SignedOut {
            user_id,
            session_id,
        } => user_draft(
            ev::SESSION_REVOKED,
            *user_id,
            &SessionRevokedV1 {
                user_id: user_id.as_uuid(),
                session_id: *session_id,
                reason: "signed_out".to_owned(),
            },
        ),
        IdentityEvent::SessionRevoked {
            user_id,
            session_id,
            reason,
            ..
        } => user_draft(
            ev::SESSION_REVOKED,
            *user_id,
            &SessionRevokedV1 {
                user_id: user_id.as_uuid(),
                session_id: *session_id,
                reason: reason.clone(),
            },
        ),
        IdentityEvent::PatCreated { user_id, token_id } => user_draft(
            ev::TOKEN_CREATED,
            *user_id,
            &TokenCreatedV1 {
                user_id: user_id.as_uuid(),
                token_id: *token_id,
            },
        ),
        IdentityEvent::PatRevoked {
            user_id,
            token_id,
            reason,
        } => user_draft(
            ev::TOKEN_REVOKED,
            *user_id,
            &TokenRevokedV1 {
                user_id: user_id.as_uuid(),
                token_id: *token_id,
                reason: reason.clone(),
            },
        ),
        IdentityEvent::DataClassGranted {
            grant_id,
            principal_kind,
            principal_id,
            data_class,
            ..
        } => data_class_draft(
            "granted",
            *grant_id,
            *principal_kind,
            *principal_id,
            data_class.as_str(),
        ),
        IdentityEvent::DataClassRevoked {
            grant_id,
            principal_kind,
            principal_id,
            data_class,
            ..
        } => data_class_draft(
            "revoked",
            *grant_id,
            *principal_kind,
            *principal_id,
            data_class.as_str(),
        ),
        IdentityEvent::AgentGrantIssued {
            grant_id, user_id, ..
        } => agent_grant_draft("granted", grant_id.as_uuid(), *user_id),
        IdentityEvent::AgentGrantRevoked {
            grant_id, user_id, ..
        } => agent_grant_draft("revoked", grant_id.as_uuid(), *user_id),
        IdentityEvent::AgentGrantAmended {
            grant_id, user_id, ..
        } => agent_grant_draft("amended", grant_id.as_uuid(), *user_id),
        IdentityEvent::InviteCreated {
            invite_id,
            role,
            email_sha256,
            by,
        } => invite_draft(
            ev::INVITE_CREATED,
            *invite_id,
            &InviteCreatedV1 {
                invite_id: *invite_id,
                role: role.as_str().to_owned(),
                email_sha256: email_sha256.clone(),
                by: by.as_uuid(),
            },
            vec![by.as_uuid()],
        ),
        IdentityEvent::InviteResent {
            invite_id,
            resent_from,
            role,
            email_sha256,
            by,
        } => invite_draft(
            ev::INVITE_RESENT,
            *invite_id,
            &InviteResentV1 {
                invite_id: *invite_id,
                resent_from: *resent_from,
                role: role.as_str().to_owned(),
                email_sha256: email_sha256.clone(),
                by: by.as_uuid(),
            },
            vec![by.as_uuid()],
        ),
        IdentityEvent::InviteRevoked {
            invite_id,
            role,
            email_sha256,
            reason,
            by,
        } => invite_draft(
            ev::INVITE_REVOKED,
            *invite_id,
            &InviteRevokedV1 {
                invite_id: *invite_id,
                role: role.as_str().to_owned(),
                email_sha256: email_sha256.clone(),
                reason: reason.clone(),
                by: by.as_uuid(),
            },
            vec![by.as_uuid()],
        ),
        IdentityEvent::InviteRedeemed {
            invite_id,
            user_id,
            role,
            email_sha256,
            invited_by,
        } => invite_draft(
            ev::INVITE_REDEEMED,
            *invite_id,
            &InviteRedeemedV1 {
                invite_id: *invite_id,
                user_id: user_id.as_uuid(),
                role: role.as_str().to_owned(),
                email_sha256: email_sha256.clone(),
                invited_by: invited_by.as_uuid(),
            },
            vec![user_id.as_uuid(), invited_by.as_uuid()],
        ),
        IdentityEvent::UserOnboarded { user_id, method } => user_draft(
            ev::USER_ONBOARDED,
            *user_id,
            &UserOnboardedV1 {
                user_id: user_id.as_uuid(),
                method: method.as_str().to_owned(),
            },
        ),
        IdentityEvent::AgentsFrozen { epoch, .. } => agents_draft(ev::AGENTS_FROZEN, *epoch),
        IdentityEvent::AgentsUnfrozen { epoch, .. } => agents_draft(ev::AGENTS_UNFROZEN, *epoch),
    }
}

fn data_class_draft(
    change: &str,
    grant_id: Uuid,
    kind: GrantKind,
    principal_id: Uuid,
    class: &str,
) -> Result<Option<EventDraft>, IdentityError> {
    let namespace = kind.as_str();
    draft(
        ev::GRANT_CHANGED,
        subject(namespace, &principal_id.to_string(), principal_id)?,
        &GrantChangedV1 {
            kind: "data_class".to_owned(),
            change: change.to_owned(),
            grant_id,
            principal_kind: Some(kind.as_str().to_owned()),
            principal_id: Some(principal_id),
            data_class: Some(class.to_owned()),
            user_id: None,
        },
        AclSnapshot::restricted(vec![principal_id]),
    )
}

fn agent_grant_draft(
    change: &str,
    grant_id: Uuid,
    user: UserId,
) -> Result<Option<EventDraft>, IdentityError> {
    user_draft(
        ev::GRANT_CHANGED,
        user,
        &GrantChangedV1 {
            kind: "agent".to_owned(),
            change: change.to_owned(),
            grant_id,
            principal_kind: None,
            principal_id: None,
            data_class: None,
            user_id: Some(user.as_uuid()),
        },
    )
}

/// An invite event: subject `invite:<id>`, visible to the people named (the admin, and for a
/// redemption the new user). The payload holds the address only as its SHA-256.
fn invite_draft(
    event_type: &str,
    invite_id: Uuid,
    payload: &impl Serialize,
    principals: Vec<Uuid>,
) -> Result<Option<EventDraft>, IdentityError> {
    draft(
        event_type,
        subject("invite", &invite_id.to_string(), invite_id)?,
        payload,
        AclSnapshot::restricted(principals),
    )
}

fn agents_draft(event_type: &str, epoch: u32) -> Result<Option<EventDraft>, IdentityError> {
    draft(
        event_type,
        subject("identity", "agents", Uuid::nil())?,
        &AgentsEpochV1 { epoch },
        AclSnapshot::restricted(Vec::new()),
    )
}

impl IdentityEventSink for AuditSink {
    fn record<'a>(
        &'a self,
        tx: &'a mut Tx,
        event: IdentityEvent,
    ) -> BoxFuture<'a, Result<(), IdentityError>> {
        Box::pin(async move {
            let (draft, who) = describe(&event);
            let domain = domain_event(&event)?;
            let actor = match &who {
                Who::Transaction => None,
                Who::User(user) => Some(actor_for(*user)),
            };
            let result = match &actor {
                None => audit::record(tx, draft).await,
                Some(actor) => audit::record_as(tx, actor, draft).await,
            };
            result.map(|_| ()).map_err(|error| {
                // The failure aborts the identity write; say why in the log, without the draft.
                tracing::error!(%error, "the security audit row could not be written");
                IdentityError::Internal("the security audit row could not be written")
            })?;
            if let Some(domain) = domain {
                let emitted = match &actor {
                    None => self.events.emit_platform(tx, domain).await,
                    Some(actor) => self.events.emit_platform_as(tx, actor, domain).await,
                };
                emitted.map(|_| ()).map_err(|error| {
                    tracing::error!(%error, "the identity domain event could not be emitted");
                    IdentityError::Internal("the identity domain event could not be emitted")
                })?;
            }
            Ok(())
        })
    }
}
