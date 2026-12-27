//! Instance setup (OS6c, ADR-0120 sections 1, 2 and 4): the setup state, the one-time setup link,
//! the first admin, completing setup and the operator's `admin` CLI service.
//!
//! A fresh instance is *pending* until an admin completes setup. The operator gets a setup link
//! (`<public_origin>/setup#token=wsetup_...`): the token is 32 random bytes in base64url, only its
//! SHA-256 is stored, it lives a day (`[identity] setup_token_ttl_hours`), at most five are live,
//! and it is burned when the first admin is created. An exchange trades the token for a setup
//! session (an hour, never longer than the token) whose hash lives on the token row.
//!
//! One guard decides who the first admin is (plan D12): every path that can establish an admin
//! while setup is pending (the redemption, `admin create`, a bootstrap admin created at sign-in)
//! locks `identity.instance` `FOR UPDATE` first, rechecks "no active non-system admin" inside its
//! transaction and burns every live setup token when it creates one. The lock order is the
//! instance row, then the setup tokens, then the identity mutex, then the new user's rows.
//!
//! The setup token, the setup session secret, passwords, reset links and addresses are never
//! logged, never put in an error and never in an event.

use std::fmt;

use sqlx::{query, query_as, query_scalar};
use subtle::ConstantTimeEq as _;
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role, SYSTEM_USER_ID, known_data_classes};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::events::IdentityEvent;
use crate::model::{GrantKind, SignInMethod};
use crate::password::policy::{self, PolicyViolation};
use crate::password::{IssuedReset, SessionRequest};
use crate::providers::ProviderKind;
use crate::secrets::{b64, plus, random, sha256};
use crate::sessions::{StartSession, Tier};
use crate::{Identity, IdentityError, NewSession, SCHEMA};

/// The prefix of a setup token.
pub const SETUP_PREFIX: &str = "wsetup_";
/// A new setup code: `wsetup_` and 32 random bytes in base64url (ADR-0120 section 1). The one
/// generator of setup codes: a move that creates a server for Wrapt makes its code with it (OV4g).
///
/// # Errors
/// [`IdentityError`] when the system's random source fails.
pub fn new_setup_code() -> Result<String, IdentityError> {
    Ok(format!("{SETUP_PREFIX}{}", b64(&random::<32>()?)))
}

/// The most live setup tokens at once: the sixth drops the oldest.
const LIVE_MAX: i64 = 5;
/// How long a setup session lasts, at most.
const SESSION_TTL_SECS: i64 = 3_600;
/// The longest address accepted (the database's own practical limit).
const EMAIL_MAX: usize = 254;
/// The longest display name accepted.
const NAME_MAX: usize = 100;

/// Whether the instance is still being set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupState {
    /// Setup is not complete: the setup link and the wizard are live.
    Pending,
    /// Setup is complete (or the instance row is missing: the fail-safe reading).
    Complete,
}

/// The preset the first admin chose for the instance (ADR-0120 section 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstancePreset {
    /// One person, a few plugins.
    Personal,
    /// A company: Tasks, Notes, Meetings, CRM.
    Company,
    /// One person on their own computer (OV1, ADR-0123).
    Local,
}

impl InstancePreset {
    /// The stored and wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Company => "company",
            Self::Local => "local",
        }
    }

    /// The preset called `name`, if there is one.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "personal" => Some(Self::Personal),
            "company" => Some(Self::Company),
            "local" => Some(Self::Local),
            _ => None,
        }
    }
}

/// An issued setup link, shown once. `Debug` omits the link.
#[derive(Clone)]
pub struct IssuedSetupToken {
    /// The token row's id.
    pub id: Uuid,
    /// `<public_origin>/setup#token=...`.
    pub link: String,
    /// When the link stops working.
    pub expires_at: Timestamp,
}

impl IssuedSetupToken {
    /// The setup code: the token of the link, which the setup screen accepts on its own (OV1b D3).
    #[must_use]
    pub fn code(&self) -> &str {
        self.link
            .split_once("#token=")
            .map_or("", |(_, token)| token)
    }
}

impl fmt::Debug for IssuedSetupToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedSetupToken")
            .field("id", &self.id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// What entitles a caller to create the first admin (OV1b plan D2).
#[derive(Debug, Clone, Copy)]
pub enum SetupProof<'a> {
    /// The secret of a live setup session (the cookie of [`Instance::exchange`]).
    Session(&'a str),
    /// A request the caller has proven local and same-origin
    /// ([`crate::local_access::proven_local`]). No session is looked up; the instance row is still
    /// locked and "pending and no admin" is rechecked in the same transaction.
    Local,
}

/// The setup session an exchange opened. `Debug` omits the secret.
#[derive(Clone)]
pub struct SetupSession {
    /// The cookie value; only its SHA-256 is stored.
    pub secret: String,
    /// When the session ends.
    pub expires_at: Timestamp,
}

impl fmt::Debug for SetupSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetupSession")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// The first admin, as the setup page posts it. The password is never formatted.
#[derive(Clone, Copy)]
pub struct NewFirstAdmin<'a> {
    /// The address (trimmed and lowercased here).
    pub email: &'a str,
    /// The display name; the local part of the address when absent.
    pub display_name: Option<&'a str>,
    /// The first password. `None` says the admin will sign in with a trusted provider.
    pub password: Option<&'a str>,
    /// The preset to record.
    pub preset: Option<InstancePreset>,
}

impl fmt::Debug for NewFirstAdmin<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewFirstAdmin").finish_non_exhaustive()
    }
}

/// The first admin that was created.
#[derive(Debug, Clone)]
pub struct FirstAdmin {
    /// The new admin.
    pub user_id: UserId,
    /// The session to set: present for a password admin, none for a provider choice.
    pub session: Option<NewSession>,
}

/// What the operator's `admin create` asks for. The address is never formatted.
#[derive(Clone, Copy)]
pub struct NewCliAdmin<'a> {
    /// The address (trimmed and lowercased here).
    pub email: &'a str,
    /// The display name; the local part of the address when absent.
    pub display_name: Option<&'a str>,
    /// Create an admin although one exists.
    pub force_additional: bool,
    /// Complete instance setup in the same transaction.
    pub complete_setup: bool,
    /// Turn password sign-in on when it is off (D13), as an audited step.
    pub enable_password: bool,
}

impl fmt::Debug for NewCliAdmin<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewCliAdmin")
            .field("force_additional", &self.force_additional)
            .field("complete_setup", &self.complete_setup)
            .field("enable_password", &self.enable_password)
            .finish_non_exhaustive()
    }
}

/// An admin made by the operator's CLI.
#[derive(Debug, Clone)]
pub struct CliAdminCreated {
    /// The new admin.
    pub user_id: UserId,
    /// The one-day link to choose a password.
    pub reset: IssuedReset,
    /// Whether this command turned password sign-in on.
    pub password_enabled: bool,
    /// Whether this command completed instance setup.
    pub setup_completed: bool,
}

/// A setup call that did not do what it was asked.
#[derive(Debug)]
pub enum SetupError {
    /// Setup is complete: there is no setup.
    Complete,
    /// An active non-system admin exists, so no setup link or first admin is made.
    AdminExists,
    /// The token or the setup session is malformed, unknown, used, expired or of an instance that
    /// is no longer in setup: one answer for every cause.
    Invalid,
    /// The password does not meet the policy; the token and session are still good.
    Policy(PolicyViolation),
    /// The request is not acceptable: a stable code (`invalid_email`, `invalid_name`,
    /// `email_unavailable`, `no_trusted_provider`).
    Validation(&'static str),
    /// Password sign-in is off and the command may not turn it on.
    PasswordOff,
    /// No such person (or the system user).
    NotFound,
    /// Anything else.
    Error(IdentityError),
}

impl<E: Into<IdentityError>> From<E> for SetupError {
    fn from(error: E) -> Self {
        Self::Error(error.into())
    }
}

/// The person who completed setup, as the setup screens show them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupCompleter {
    /// The user's id.
    pub user_id: UserId,
    /// The name the person has now (a user erased later reads "Former member" but is cleared).
    pub display_name: String,
}

/// The setup functions of an [`Identity`].
#[derive(Debug, Clone, Copy)]
pub struct Instance<'a> {
    identity: &'a Identity,
}

impl Identity {
    /// The instance setup service: state, setup link, first admin, completion and the CLI's
    /// `admin` commands (OS6c).
    #[must_use]
    pub fn instance(&self) -> Instance<'_> {
        Instance { identity: self }
    }
}

/// Locks the instance row `FOR UPDATE`: the first lock of every setup writer. `Some(true)` when
/// setup is complete, `Some(false)` when pending, `None` when there is no row (read as complete).
pub(crate) async fn lock_instance(tx: &mut Tx) -> Result<Option<bool>, IdentityError> {
    Ok(query_scalar(
        "SELECT setup_completed_at IS NOT NULL FROM identity.instance WHERE id FOR UPDATE",
    )
    .fetch_optional(&mut **tx)
    .await?)
}

/// Whether setup is pending, given [`lock_instance`]'s answer.
const fn pending(locked: Option<bool>) -> bool {
    matches!(locked, Some(false))
}

/// Whether an active, non-system admin exists.
pub(crate) async fn admin_exists(tx: &mut Tx) -> Result<bool, IdentityError> {
    Ok(query_scalar(
        "SELECT EXISTS (SELECT 1 FROM identity.\"user\" \
         WHERE role = 'admin' AND status = 'active' AND NOT is_system)",
    )
    .fetch_one(&mut **tx)
    .await?)
}

/// The address of the local owner: RFC 6761 `.invalid`, never deliverable and never mailed (D6).
const LOCAL_OWNER_EMAIL: &str = "owner@local.invalid";

/// The local owner, when local mode holds, read inside `tx`. The caller has locked
/// `identity.instance` `FOR UPDATE` first ([`lock_instance`], or [`lock_local_mode`]) so the answer
/// cannot change before the transaction ends (OV1b D6 "Serialization").
///
/// Local mode is: `local_owner_id` is set, that user is active, and the user is the only active
/// non-system user.
pub(crate) async fn local_mode_in(tx: &mut Tx) -> Result<Option<UserId>, IdentityError> {
    let owner: Option<Uuid> = query_scalar(
        "SELECT u.id FROM identity.instance i \
         JOIN identity.\"user\" u ON u.id = i.local_owner_id \
         WHERE i.id AND u.status = 'active' AND NOT u.is_system \
           AND NOT EXISTS (SELECT 1 FROM identity.\"user\" o \
                           WHERE o.status = 'active' AND NOT o.is_system AND o.id <> u.id)",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(owner.map(UserId::from_uuid))
}

/// Locks `identity.instance` `FOR UPDATE` (the first lock of every writer that reads or ends local
/// mode) and returns the local owner when local mode holds. Every such writer calls this first.
pub(crate) async fn lock_local_mode(tx: &mut Tx) -> Result<Option<UserId>, IdentityError> {
    lock_instance(tx).await?;
    local_mode_in(tx).await
}

/// The reason of the grants single-user mode writes: a
/// code, so the audit content gate records it as is.
pub const SINGLE_USER_GRANT_REASON: &str = "single_user";

/// The one person while single-user mode holds, read inside `tx` (plan
/// 2026-12-17-admin-menu-groups D4): the instance preset is `local` ("Just me, on this
/// computer"), the public origin is a loopback address (`loopback`, from
/// [`crate::local_access::LocalAccess::public_origin_loopback`]) and exactly one active
/// non-system person exists. Wider than local mode: it holds before and after the owner creates
/// an account, and ends when a move gives the instance a server's origin or a second person
/// becomes active. A writer that acts on the answer has locked `identity.instance` first.
pub(crate) async fn single_user_in(
    tx: &mut Tx,
    loopback: bool,
) -> Result<Option<UserId>, IdentityError> {
    if !loopback {
        return Ok(None);
    }
    let person: Option<Uuid> = query_scalar(
        "SELECT u.id FROM identity.instance i \
         JOIN identity.\"user\" u ON u.status = 'active' AND NOT u.is_system \
         WHERE i.id AND i.preset = $1 \
           AND NOT EXISTS (SELECT 1 FROM identity.\"user\" o \
                           WHERE o.status = 'active' AND NOT o.is_system AND o.id <> u.id)",
    )
    .bind(InstancePreset::Local.as_str())
    .fetch_optional(&mut **tx)
    .await?;
    Ok(person.map(UserId::from_uuid))
}

/// In single-user mode, makes the one person hold every data class this process knows through a
/// permanent `single_user` grant from the system. Only a
/// grant with no expiry counts: an active grant of the class that expires is revoked by the system
/// (its row is kept) and replaced, so nothing lapses while Admin hides Grants. Each write records
/// its `DataClassGranted` or `DataClassRevoked` event. The caller has locked `identity.instance`
/// `FOR UPDATE` (ADR-0009's serialization rule) and evicts the person's cached principal after its
/// commit. Returns the person and the number of grants written, or `None` outside single-user mode.
pub(crate) async fn grant_every_class_if_single_user(
    identity: &Identity,
    tx: &mut Tx,
    now: Timestamp,
) -> Result<Option<(UserId, u32)>, IdentityError> {
    let loopback = identity.local_access().public_origin_loopback();
    let Some(person) = single_user_in(tx, loopback).await? else {
        return Ok(None);
    };
    let mut written = 0;
    for class in known_data_classes() {
        let active: Vec<(Uuid, Option<Timestamp>)> = query_as(
            "SELECT id, expires_at FROM identity.\"grant\" \
             WHERE principal_kind = 'user' AND principal_id = $1 AND data_class = $2 \
               AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > $3) \
             FOR UPDATE",
        )
        .bind(person.as_uuid())
        .bind(class.as_str())
        .bind(now)
        .fetch_all(&mut **tx)
        .await?;
        if active.iter().any(|(_, expires)| expires.is_none()) {
            continue;
        }
        for (grant_id, _) in &active {
            query("UPDATE identity.\"grant\" SET revoked_at = $2, revoked_by = $3 WHERE id = $1")
                .bind(grant_id)
                .bind(now)
                .bind(SYSTEM_USER_ID.as_uuid())
                .execute(&mut **tx)
                .await?;
            identity
                .sink()
                .record(
                    tx,
                    IdentityEvent::DataClassRevoked {
                        grant_id: *grant_id,
                        principal_kind: GrantKind::User,
                        principal_id: person.as_uuid(),
                        data_class: class,
                        revoked_by: SYSTEM_USER_ID,
                    },
                )
                .await?;
        }
        let grant_id = Uuid::now_v7();
        query(
            "INSERT INTO identity.\"grant\" \
                 (id, principal_kind, principal_id, data_class, reason, granted_by, granted_at) \
             VALUES ($1, 'user', $2, $3, $4, $5, $6)",
        )
        .bind(grant_id)
        .bind(person.as_uuid())
        .bind(class.as_str())
        .bind(SINGLE_USER_GRANT_REASON)
        .bind(SYSTEM_USER_ID.as_uuid())
        .bind(now)
        .execute(&mut **tx)
        .await?;
        identity
            .sink()
            .record(
                tx,
                IdentityEvent::DataClassGranted {
                    grant_id,
                    principal_kind: GrantKind::User,
                    principal_id: person.as_uuid(),
                    data_class: class,
                    granted_by: SYSTEM_USER_ID,
                    reason: SINGLE_USER_GRANT_REASON.to_owned(),
                },
            )
            .await?;
        written += 1;
    }
    Ok(Some((person, written)))
}

/// Burns every live setup token (and with it every setup session).
pub(crate) async fn burn_tokens(tx: &mut Tx, now: Timestamp) -> Result<(), IdentityError> {
    query("UPDATE identity.setup_token SET used_at = $1 WHERE used_at IS NULL")
        .bind(now)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Marks a pending instance complete. Returns whether it was pending.
pub(crate) async fn mark_complete(
    tx: &mut Tx,
    now: Timestamp,
    by: Option<UserId>,
) -> Result<bool, IdentityError> {
    let done = query(
        "UPDATE identity.instance SET setup_completed_at = $1, setup_completed_by = $2 \
         WHERE id AND setup_completed_at IS NULL",
    )
    .bind(now)
    .bind(by.map(|u| u.as_uuid()))
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(done == 1)
}

/// The index of the row whose hash equals `presented`, comparing every row in constant time (no
/// early exit, so the time does not say which row matched).
pub(crate) fn matching_index(presented: &[u8; 32], hashes: &[Vec<u8>]) -> Option<usize> {
    let mut found = None;
    for (index, hash) in hashes.iter().enumerate() {
        if bool::from(hash.as_slice().ct_eq(presented.as_slice())) {
            found = Some(index);
        }
    }
    found
}

/// A lowercase address that looks like one, or the code of why not.
pub(crate) fn normalize_email(email: &str) -> Result<String, SetupError> {
    let email = email.trim().to_lowercase();
    let ok = !email.is_empty()
        && email.len() <= EMAIL_MAX
        && email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && domain.contains('.')
                && !domain.contains('@')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
        })
        && !email.chars().any(|c| c.is_whitespace() || c.is_control());
    if ok {
        Ok(email)
    } else {
        Err(SetupError::Validation("invalid_email"))
    }
}

/// A display name without control characters, or the code of why not.
pub(crate) fn clean_name(name: Option<&str>) -> Result<Option<String>, SetupError> {
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
        return Ok(None);
    };
    if name.chars().count() > NAME_MAX || name.chars().any(char::is_control) {
        return Err(SetupError::Validation("invalid_name"));
    }
    Ok(Some(name.to_owned()))
}

/// The 32 bytes of 64 lowercase hex digits.
fn decode_hex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, pair) in text.as_bytes().chunks(2).enumerate() {
        let digit = |b: u8| if b <= b'9' { b - b'0' } else { b - b'a' + 10 };
        out[i] = (digit(pair[0]) << 4) | digit(pair[1]);
    }
    Some(out)
}

impl Instance<'_> {
    /// Whether setup is pending or complete. A missing row reads as complete.
    ///
    /// # Errors
    /// A database failure.
    pub async fn state(&self) -> Result<SetupState, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let complete: Option<bool> =
            query_scalar("SELECT setup_completed_at IS NOT NULL FROM identity.instance WHERE id")
                .fetch_optional(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok(if complete == Some(false) {
            SetupState::Pending
        } else {
            SetupState::Complete
        })
    }

    /// Whether an active, non-system admin exists.
    ///
    /// # Errors
    /// A database failure.
    pub async fn has_admin(&self) -> Result<bool, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let exists = admin_exists(&mut tx).await?;
        tx.rollback().await?;
        Ok(exists)
    }

    /// When setup was completed; `None` while it is pending (or when there is no instance row).
    ///
    /// # Errors
    /// A database failure.
    pub async fn completed_at(&self) -> Result<Option<Timestamp>, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let at: Option<Option<Timestamp>> =
            query_scalar("SELECT setup_completed_at FROM identity.instance WHERE id")
                .fetch_optional(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok(at.flatten())
    }

    /// Who completed setup, when it is recorded: `None` while pending, for an instance whose
    /// setup completed before the actor was written, and for a person erased since (erasure
    /// clears the column). The date stays in [`Self::completed_at`].
    ///
    /// # Errors
    /// A database failure.
    pub async fn completed_by(&self) -> Result<Option<SetupCompleter>, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let row: Option<(Uuid, String)> = query_as(
            "SELECT u.id, u.display_name FROM identity.instance i \
             JOIN identity.\"user\" u ON u.id = i.setup_completed_by WHERE i.id",
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(row.map(|(id, display_name)| SetupCompleter {
            user_id: UserId::from_uuid(id),
            display_name,
        }))
    }

    /// The preset the first admin chose, if any.
    ///
    /// # Errors
    /// A database failure.
    pub async fn preset(&self) -> Result<Option<InstancePreset>, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let name: Option<Option<String>> =
            query_scalar("SELECT preset FROM identity.instance WHERE id")
                .fetch_optional(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok(name.flatten().as_deref().and_then(InstancePreset::parse))
    }

    /// Records the preset while setup is pending. Admin with a recent sign-in.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for a non-admin or when setup is complete,
    /// [`IdentityError::Authz`] without a recent sign-in, or a database failure.
    pub async fn set_preset(&self, cx: &Ctx, preset: InstancePreset) -> Result<(), IdentityError> {
        require_admin(cx.principal()).map_err(|_| IdentityError::NotFound)?;
        require_step_up(cx.principal(), cx.now())?;
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        if !pending(lock_instance(&mut tx).await?) {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        }
        query("UPDATE identity.instance SET preset = $1 WHERE id")
            .bind(preset.as_str())
            .execute(&mut *tx)
            .await?;
        // "Just me, on this computer" with one person: that person holds every class (D5).
        let granted = grant_every_class_if_single_user(self.identity, &mut tx, cx.now()).await?;
        tx.commit().await?;
        if let Some((person, n)) = granted
            && n > 0
        {
            self.identity.evict_user(person);
        }
        Ok(())
    }

    /// When the preset's defaults were applied, if they were.
    ///
    /// # Errors
    /// A database failure.
    pub async fn preset_applied_at(&self) -> Result<Option<Timestamp>, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let at: Option<Option<Timestamp>> =
            query_scalar("SELECT preset_applied_at FROM identity.instance WHERE id")
                .fetch_optional(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok(at.flatten())
    }

    /// Records that the preset's defaults were applied, once: a second call changes nothing.
    /// Admin with a recent sign-in, while setup is pending.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for a non-admin or when setup is complete,
    /// [`IdentityError::Authz`] without a recent sign-in, or a database failure.
    pub async fn mark_preset_applied(&self, cx: &Ctx) -> Result<(), IdentityError> {
        require_admin(cx.principal()).map_err(|_| IdentityError::NotFound)?;
        require_step_up(cx.principal(), cx.now())?;
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        if !pending(lock_instance(&mut tx).await?) {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        }
        query(
            "UPDATE identity.instance SET preset_applied_at = $1 \
             WHERE id AND preset_applied_at IS NULL",
        )
        .bind(cx.now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Stores a new token in `tx` (instance row already locked) and returns it.
    async fn insert_token(
        &self,
        tx: &mut Tx,
        now: Timestamp,
        rotate: bool,
    ) -> Result<(IssuedSetupToken, bool), IdentityError> {
        let identity = self.identity;
        if rotate {
            burn_tokens(tx, now).await?;
        } else {
            // Keep the newest four live tokens; the one inserted below makes five.
            query(
                "DELETE FROM identity.setup_token WHERE id IN ( \
                   SELECT id FROM identity.setup_token \
                   WHERE used_at IS NULL AND expires_at > $1 \
                   ORDER BY created_at DESC, id DESC OFFSET $2)",
            )
            .bind(now)
            .bind(LIVE_MAX - 1)
            .execute(&mut **tx)
            .await?;
        }
        let token = new_setup_code()?;
        let id = Uuid::now_v7();
        let ttl = i64::from(identity.config().setup_token_ttl_hours) * 3_600;
        let expires_at = plus(now, ttl);
        query(
            "INSERT INTO identity.setup_token (id, token_hash, created_at, expires_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(sha256(token.as_bytes()).to_vec())
        .bind(now)
        .bind(expires_at)
        .execute(&mut **tx)
        .await?;
        identity
            .sink()
            .record(
                tx,
                IdentityEvent::SetupTokenIssued {
                    token_id: id,
                    expires_at,
                    rotated: rotate,
                },
            )
            .await?;
        let origin = identity
            .config()
            .public_origin
            .as_str()
            .trim_end_matches('/');
        Ok((
            IssuedSetupToken {
                id,
                link: format!("{origin}/setup#token={token}"),
                expires_at,
            },
            rotate,
        ))
    }

    /// Issues a setup link for the operator's console. With `rotate` the earlier tokens are burned
    /// first; otherwise at most five stay live (the sixth drops the oldest).
    ///
    /// # Errors
    /// [`SetupError::Complete`] when setup is complete, [`SetupError::AdminExists`] when an admin
    /// exists, or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn issue_token(&self, rotate: bool) -> Result<IssuedSetupToken, SetupError> {
        let identity = self.identity;
        let cx = identity.host_cx();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        if !pending(lock_instance(&mut tx).await?) {
            tx.rollback().await?;
            return Err(SetupError::Complete);
        }
        if admin_exists(&mut tx).await? {
            tx.rollback().await?;
            return Err(SetupError::AdminExists);
        }
        let (issued, _) = self.insert_token(&mut tx, cx.now(), rotate).await?;
        tx.commit().await?;
        Ok(issued)
    }

    /// How long the preset setup token lives from its first insertion (OV4g): 72 hours.
    const PRESET_TTL_SECS: i64 = 72 * 3_600;

    /// The preset setup code (OV4g plan D3): while setup is pending and no admin exists, inserts
    /// one live setup token whose hash is `[identity] setup_token_sha256`, expiring 72 hours after
    /// this first insertion. It is inserted once ever: the hash is recorded on the instance row,
    /// so a token that was burned, claimed by a move, expired or deleted is never armed again.
    /// Returns the new token's id, or `None` when nothing was inserted (no setting, setup
    /// complete, an admin exists, or already armed). Call it right before
    /// [`Self::ensure_token_at_start`]: the random start token is made only when no token is live.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all)]
    pub async fn ensure_preset_token(&self) -> Result<Option<Uuid>, IdentityError> {
        let identity = self.identity;
        let Some(hex) = identity.config().setup_token_sha256.as_deref() else {
            return Ok(None);
        };
        let Some(hash) = decode_hex32(hex) else {
            return Ok(None);
        };
        let cx = identity.host_cx();
        let now = cx.now();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        if !pending(lock_instance(&mut tx).await?) || admin_exists(&mut tx).await? {
            tx.rollback().await?;
            return Ok(None);
        }
        let armed: Option<Option<Vec<u8>>> =
            query_scalar("SELECT preset_token_hash FROM identity.instance WHERE id")
                .fetch_optional(&mut *tx)
                .await?;
        if armed.flatten().is_some_and(|h| h == hash) {
            tx.rollback().await?;
            return Ok(None);
        }
        // The preset token counts toward the five live tokens: keep the newest four others.
        query(
            "DELETE FROM identity.setup_token WHERE id IN ( \
               SELECT id FROM identity.setup_token \
               WHERE used_at IS NULL AND expires_at > $1 \
               ORDER BY created_at DESC, id DESC OFFSET $2)",
        )
        .bind(now)
        .bind(LIVE_MAX - 1)
        .execute(&mut *tx)
        .await?;
        let id = Uuid::now_v7();
        let expires_at = plus(now, Self::PRESET_TTL_SECS);
        let inserted = query(
            "INSERT INTO identity.setup_token (id, token_hash, created_at, expires_at) \
             VALUES ($1, $2, $3, $4) ON CONFLICT (token_hash) DO NOTHING",
        )
        .bind(id)
        .bind(hash.to_vec())
        .bind(now)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        query("UPDATE identity.instance SET preset_token_hash = $1 WHERE id")
            .bind(hash.to_vec())
            .execute(&mut *tx)
            .await?;
        if inserted == 1 {
            identity
                .sink()
                .record(
                    &mut tx,
                    IdentityEvent::SetupTokenIssued {
                        token_id: id,
                        expires_at,
                        rotated: false,
                    },
                )
                .await?;
        }
        tx.commit().await?;
        Ok((inserted == 1).then_some(id))
    }

    /// The link `serve` prints at start: a token is made only when setup is pending, no admin
    /// exists and no live token exists.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all)]
    pub async fn ensure_token_at_start(&self) -> Result<Option<IssuedSetupToken>, IdentityError> {
        let identity = self.identity;
        let cx = identity.host_cx();
        let now = cx.now();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        if !pending(lock_instance(&mut tx).await?) || admin_exists(&mut tx).await? {
            tx.rollback().await?;
            return Ok(None);
        }
        let live: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM identity.setup_token WHERE used_at IS NULL AND expires_at > $1)",
        )
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        if live {
            tx.rollback().await?;
            return Ok(None);
        }
        let (issued, _) = self.insert_token(&mut tx, now, false).await?;
        tx.commit().await?;
        Ok(Some(issued))
    }

    /// The live setup tokens as `(id, SHA-256(token))`: what a move target needs to find the one
    /// a source's code belongs to (OV4f plan D3). Only hashes: no token is ever stored in clear.
    ///
    /// # Errors
    /// A database failure.
    pub async fn live_token_hashes(&self) -> Result<Vec<(Uuid, [u8; 32])>, IdentityError> {
        let cx = self.identity.system_cx();
        let now = cx.now();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let rows: Vec<(Uuid, Vec<u8>)> = query_as(
            "SELECT id, token_hash FROM identity.setup_token \
             WHERE used_at IS NULL AND expires_at > $1",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, hash)| Some((id, <[u8; 32]>::try_from(hash.as_slice()).ok()?)))
            .collect())
    }

    /// Claims this server for a move with the setup token `id`: under the setup lock, atomically,
    /// checks that setup is still pending, no admin and no local owner exist and the token is
    /// live (unused, unexpired), then burns every live setup token (so no setup session can
    /// complete setup before the fenced restart). `Ok(false)` changes nothing: the server is no
    /// longer fresh or the token is stale.
    ///
    /// # Errors
    /// A database failure.
    pub async fn claim_for_move(&self, id: Uuid) -> Result<bool, IdentityError> {
        let cx = self.identity.system_cx();
        let now = cx.now();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        if !pending(lock_instance(&mut tx).await?)
            || admin_exists(&mut tx).await?
            || local_mode_in(&mut tx).await?.is_some()
        {
            tx.rollback().await?;
            return Ok(false);
        }
        let live: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM identity.setup_token \
             WHERE id = $1 AND used_at IS NULL AND expires_at > $2)",
        )
        .bind(id)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        if !live {
            tx.rollback().await?;
            return Ok(false);
        }
        burn_tokens(&mut tx, now).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Trades a setup token for a setup session. Every failure is [`SetupError::Invalid`]: the
    /// token is malformed, unknown, used or expired, or the instance is no longer in setup. A
    /// second exchange replaces the first session.
    ///
    /// # Errors
    /// [`SetupError::Invalid`], or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn exchange(&self, token: &str) -> Result<SetupSession, SetupError> {
        let identity = self.identity;
        let cx = identity.system_cx();
        let now = cx.now();
        let presented = sha256(token.as_bytes());
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        if !pending(lock_instance(&mut tx).await?) || admin_exists(&mut tx).await? {
            tx.rollback().await?;
            return Err(SetupError::Invalid);
        }
        // Every live row is compared, in constant time, whatever the token looks like.
        let rows: Vec<(Uuid, Vec<u8>, Timestamp)> = query_as(
            "SELECT id, token_hash, expires_at FROM identity.setup_token \
             WHERE used_at IS NULL AND expires_at > $1",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await?;
        let hashes: Vec<Vec<u8>> = rows.iter().map(|r| r.1.clone()).collect();
        let Some((id, _, expires_at)) =
            matching_index(&presented, &hashes).and_then(|i| rows.get(i))
        else {
            tx.rollback().await?;
            return Err(SetupError::Invalid);
        };
        let secret = b64(&random::<32>()?);
        let ends = plus(now, SESSION_TTL_SECS).min(*expires_at);
        query(
            "UPDATE identity.setup_token SET session_hash = $2, session_expires_at = $3 WHERE id = $1",
        )
        .bind(id)
        .bind(sha256(secret.as_bytes()).to_vec())
        .bind(ends)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(SetupSession {
            secret,
            expires_at: ends,
        })
    }

    /// Whether `secret` is a live setup session (read only). The setup page asks this on load, so
    /// a reload that dropped the link's fragment still shows the form.
    ///
    /// # Errors
    /// A database failure.
    pub async fn session_live(&self, secret: &str) -> Result<bool, IdentityError> {
        self.session_open(secret, self.identity.system_cx().now())
            .await
    }

    /// Whether `secret` is a live setup session (read only, for a cheap check before hashing).
    async fn session_open(&self, secret: &str, now: Timestamp) -> Result<bool, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let open: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM identity.setup_token \
             WHERE session_hash = $1 AND used_at IS NULL AND session_expires_at > $2 AND expires_at > $2)",
        )
        .bind(sha256(secret.as_bytes()).to_vec())
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(open)
    }

    /// Whether the password provider counts as on inside `tx`: the row's explicit value, else
    /// `[identity.password] enabled`.
    pub(crate) async fn password_on_in(&self, tx: &mut Tx) -> Result<bool, IdentityError> {
        let row: Option<Option<bool>> =
            query_scalar("SELECT enabled FROM identity.auth_provider WHERE kind = 'password'")
                .fetch_optional(&mut **tx)
                .await?;
        Ok(row
            .flatten()
            .unwrap_or(self.identity.config().password.enabled))
    }

    /// Sets the password provider row to enabled (creating it when missing). Returns the row's id.
    pub(crate) async fn enable_password_row(
        &self,
        tx: &mut Tx,
        now: Timestamp,
    ) -> Result<Uuid, IdentityError> {
        let existing: Option<Uuid> = query_scalar(
            "SELECT id FROM identity.auth_provider WHERE kind = 'password' FOR UPDATE",
        )
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(id) = existing {
            query(
                "UPDATE identity.auth_provider SET enabled = true, revision = revision + 1, updated_at = $2 \
                 WHERE id = $1",
            )
            .bind(id)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            return Ok(id);
        }
        let id = Uuid::now_v7();
        query(
            "INSERT INTO identity.auth_provider \
             (id, slug, kind, display_name, enabled, trusted_for_email, display_order, \
              credential_source, created_at, updated_at) \
             VALUES ($1, 'password', 'password', 'Password', true, false, 900, 'config', $2, $2) \
             ON CONFLICT (slug) DO UPDATE SET enabled = true, revision = identity.auth_provider.revision + 1, \
                 updated_at = EXCLUDED.updated_at",
        )
        .bind(id)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        let id: Uuid =
            query_scalar("SELECT id FROM identity.auth_provider WHERE kind = 'password'")
                .fetch_one(&mut **tx)
                .await?;
        Ok(id)
    }

    /// Creates an active admin in `tx` (the instance row is already locked and rechecked): the
    /// identity mutex, a free handle, onboarded now, the projects hook and `UserProvisioned`.
    async fn insert_admin(
        &self,
        tx: &mut Tx,
        now: Timestamp,
        email: &str,
        name: Option<&str>,
    ) -> Result<UserId, SetupError> {
        let identity = self.identity;
        crate::locks::lock(tx).await?;
        let taken: bool =
            query_scalar("SELECT EXISTS (SELECT 1 FROM identity.\"user\" WHERE email = $1)")
                .bind(email)
                .fetch_one(&mut **tx)
                .await?;
        if taken {
            return Err(SetupError::Validation("email_unavailable"));
        }
        let handle = crate::users::free_handle(tx, email).await?;
        let display = crate::users::display_name(name, email);
        let user_id = UserId::new();
        let inserted = query(
            "INSERT INTO identity.\"user\" \
             (id, email, handle, display_name, role, status, onboarded_at, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, 'admin', 'active', $5, $5, $5) ON CONFLICT (email) DO NOTHING",
        )
        .bind(user_id.as_uuid())
        .bind(email)
        .bind(&handle)
        .bind(&display)
        .bind(now)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if inserted != 1 {
            return Err(SetupError::Validation("email_unavailable"));
        }
        if let Some(provider) = identity.projects_provider() {
            provider.on_user_created(tx, user_id, &[]).await?;
        }
        identity
            .sink()
            .record(
                tx,
                IdentityEvent::UserProvisioned {
                    user_id,
                    role: Role::Admin,
                },
            )
            .await?;
        Ok(user_id)
    }

    /// Creates the first admin with a setup session (the cookie of [`exchange`](Self::exchange)).
    /// One transaction takes the instance row, rechecks that no admin exists and that the session
    /// is live, creates the admin (onboarded, with the project membership hook), stores the
    /// password credential (policy checked, hash made before the transaction) and turns the
    /// password provider on, burns every setup token, records the preset and, for a password
    /// admin, starts their session. A password policy refusal creates nothing and keeps the token
    /// usable. A provider choice (`password: None`) needs an enabled provider that is trusted for
    /// email and creates no credential and no session. When the recorded preset puts the instance
    /// in single-user mode, the admin gets every class in the same transaction (plan
    /// 2026-12-17-admin-menu-groups D5).
    ///
    /// # Errors
    /// [`SetupError::Invalid`] for a session that is not live (including after a bootstrap admin
    /// appeared), [`SetupError::Policy`], [`SetupError::Validation`], or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn create_first_admin(
        &self,
        proof: SetupProof<'_>,
        new: NewFirstAdmin<'_>,
        request: &SessionRequest<'_>,
    ) -> Result<FirstAdmin, SetupError> {
        let identity = self.identity;
        let cx = identity.system_cx();
        let now = cx.now();
        // The session first, so a stranger costs no hash and learns nothing about the input. A
        // proven-local request (checked by the caller) has no session to look up.
        if let SetupProof::Session(secret) = proof
            && !self.session_open(secret, now).await?
        {
            return Err(SetupError::Invalid);
        }
        let email = normalize_email(new.email)?;
        let name = clean_name(new.display_name)?;
        let hash = match new.password {
            Some(password) => {
                policy::check_min(
                    password,
                    &email,
                    identity.config().password.min_length as usize,
                )
                .map_err(SetupError::Policy)?;
                Some(identity.password_hasher().hash(password).await?)
            }
            None => {
                let trusted = identity
                    .effective_providers()
                    .await?
                    .iter()
                    .any(|p| p.enabled && p.kind == ProviderKind::Oidc && p.trusted_for_email);
                if !trusted {
                    return Err(SetupError::Validation("no_trusted_provider"));
                }
                None
            }
        };

        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        if !pending(lock_instance(&mut tx).await?) || admin_exists(&mut tx).await? {
            tx.rollback().await?;
            return Err(SetupError::Invalid);
        }
        if let SetupProof::Session(secret) = proof {
            let token: Option<Uuid> = query_scalar(
                "SELECT id FROM identity.setup_token \
                 WHERE session_hash = $1 AND used_at IS NULL AND session_expires_at > $2 AND expires_at > $2 \
                 FOR UPDATE",
            )
            .bind(sha256(secret.as_bytes()).to_vec())
            .bind(now)
            .fetch_optional(&mut *tx)
            .await?;
            if token.is_none() {
                tx.rollback().await?;
                return Err(SetupError::Invalid);
            }
        }
        let user_id = match self
            .insert_admin(&mut tx, now, &email, name.as_deref())
            .await
        {
            Ok(id) => id,
            Err(e) => {
                tx.rollback().await?;
                return Err(e);
            }
        };
        let mut session = None;
        if let Some(hash) = hash {
            query(
                "INSERT INTO identity.credential (user_id, kind, hash, version, created_at) \
                 VALUES ($1, 'password', $2, 1, $3)",
            )
            .bind(user_id.as_uuid())
            .bind(&hash)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            if !self.password_on_in(&mut tx).await? {
                let provider_id = self.enable_password_row(&mut tx, now).await?;
                identity
                    .sink()
                    .record(
                        &mut tx,
                        IdentityEvent::AuthProviderEnabled {
                            provider_id,
                            slug: "password".to_owned(),
                            by: user_id,
                        },
                    )
                    .await?;
            }
            let tier = Tier::of(&Principal::new(
                user_id,
                Role::Admin,
                PrincipalKind::Session,
            ));
            let (started, _) = identity
                .start_session_in(
                    &mut tx,
                    StartSession {
                        user_id,
                        method: SignInMethod::Password,
                        auth_time: Some(now),
                        presented: request.presented,
                        ip: request.ip,
                        user_agent: request.user_agent,
                        provider_id: None,
                    },
                    tier,
                )
                .await?;
            session = Some(started);
        }
        burn_tokens(&mut tx, now).await?;
        if let Some(preset) = new.preset {
            query("UPDATE identity.instance SET preset = $1 WHERE id")
                .bind(preset.as_str())
                .execute(&mut *tx)
                .await?;
        }
        // "Just me, on this computer" on a loopback Wrapt: the first admin is the one person and
        // holds every class from this request on, as `set_preset` and `create_local_owner` do.
        // Outside single-user mode this writes nothing.
        let granted = grant_every_class_if_single_user(identity, &mut tx, now).await?;
        tx.commit().await?;
        if let Some((person, n)) = granted
            && n > 0
        {
            identity.evict_user(person);
        }
        Ok(FirstAdmin { user_id, session })
    }

    /// The local owner while local mode holds: the owner is set, active and the only active
    /// non-system user (OV1b D6). A read, not a lock: a writer that acts on the answer calls
    /// [`lock_local_mode`] inside its own transaction.
    ///
    /// # Errors
    /// A database failure.
    pub async fn local_mode(&self) -> Result<Option<UserId>, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let owner = local_mode_in(&mut tx).await;
        tx.rollback().await?;
        owner
    }

    /// The one person while single-user mode holds: the
    /// preset `local`, a loopback public origin and exactly one active person. A read, not a lock.
    ///
    /// # Errors
    /// A database failure.
    pub async fn single_user(&self) -> Result<Option<UserId>, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let loopback = self.identity.local_access().public_origin_loopback();
        let person = single_user_in(&mut tx, loopback).await;
        tx.rollback().await?;
        person
    }

    /// In single-user mode, writes the permanent `single_user` grants the one person lacks (plan
    /// 2026-12-17-admin-menu-groups D5) and returns how many it wrote; outside it, writes nothing
    /// and returns 0. Locks `identity.instance` first, so it cannot race an admission. The server
    /// calls it at start, which covers instances from before this rule and plugin classes
    /// registered since.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all)]
    pub async fn ensure_single_user_grants(&self) -> Result<u32, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        lock_instance(&mut tx).await?;
        let granted = grant_every_class_if_single_user(self.identity, &mut tx, cx.now()).await?;
        tx.commit().await?;
        let Some((person, n)) = granted else {
            return Ok(0);
        };
        if n > 0 {
            self.identity.evict_user(person);
        }
        Ok(n)
    }

    /// Creates the local owner for a proven-local request (the caller checked
    /// [`crate::local_access::proven_local`] and same origin): one transaction locks the instance
    /// row, rechecks "pending and no admin", creates an active admin with no credential (address
    /// `owner@local.invalid`, name "Owner", onboarded now, the projects hook and `UserProvisioned`),
    /// sets `local_owner_id`, records the preset `local`, gives the owner every data class
    /// (single-user mode), burns every setup token, records
    /// `LocalOwnerCreated` and starts a `local` session (`auth_time` now).
    ///
    /// # Errors
    /// [`SetupError::Complete`] when setup is complete, [`SetupError::AdminExists`] when an admin
    /// exists, or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn create_local_owner(
        &self,
        request: &SessionRequest<'_>,
    ) -> Result<FirstAdmin, SetupError> {
        let identity = self.identity;
        let cx = identity.system_cx();
        let now = cx.now();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        if !pending(lock_instance(&mut tx).await?) {
            tx.rollback().await?;
            return Err(SetupError::Complete);
        }
        if admin_exists(&mut tx).await? {
            tx.rollback().await?;
            return Err(SetupError::AdminExists);
        }
        let user_id = match self
            .insert_admin(&mut tx, now, LOCAL_OWNER_EMAIL, Some("Owner"))
            .await
        {
            Ok(id) => id,
            Err(e) => {
                tx.rollback().await?;
                return Err(e);
            }
        };
        query("UPDATE identity.instance SET local_owner_id = $1, preset = $2 WHERE id")
            .bind(user_id.as_uuid())
            .bind(InstancePreset::Local.as_str())
            .execute(&mut *tx)
            .await?;
        // A single-user Wrapt starts here: its one person holds every data class (plan
        // 2026-12-17-admin-menu-groups D5). The person is new, so no principal is cached yet.
        grant_every_class_if_single_user(identity, &mut tx, now).await?;
        burn_tokens(&mut tx, now).await?;
        identity
            .sink()
            .record(&mut tx, IdentityEvent::LocalOwnerCreated { user_id })
            .await?;
        let tier = Tier::of(&Principal::new(
            user_id,
            Role::Admin,
            PrincipalKind::Session,
        ));
        let (started, _) = identity
            .start_session_in(
                &mut tx,
                StartSession {
                    user_id,
                    method: SignInMethod::Local,
                    auth_time: Some(now),
                    presented: request.presented,
                    ip: request.ip,
                    user_agent: request.user_agent,
                    provider_id: None,
                },
                tier,
            )
            .await?;
        tx.commit().await?;
        Ok(FirstAdmin {
            user_id,
            session: Some(started),
        })
    }

    /// Starts a `local` session for the local owner (the caller checked proven local and same
    /// origin). One transaction locks the instance row and rechecks local mode, so a sign-in that
    /// waited behind a change that ended local mode creates nothing; the session the request
    /// presented is revoked in the same transaction (rotation). `None` when local mode does not
    /// hold.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all)]
    pub async fn local_sign_in(
        &self,
        request: &SessionRequest<'_>,
    ) -> Result<Option<NewSession>, IdentityError> {
        let identity = self.identity;
        // The tier needs its own connection: read the owner and the tier before the transaction.
        let Some(owner) = self.local_mode().await? else {
            return Ok(None);
        };
        let tier = identity.session_tier(owner).await?;
        let cx = identity.system_cx();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        if lock_local_mode(&mut tx).await? != Some(owner) {
            tx.rollback().await?;
            return Ok(None);
        }
        let (session, rotated) = identity
            .start_session_in(
                &mut tx,
                StartSession {
                    user_id: owner,
                    method: SignInMethod::Local,
                    auth_time: Some(cx.now()),
                    presented: request.presented,
                    ip: request.ip,
                    user_agent: request.user_agent,
                    provider_id: None,
                },
                tier,
            )
            .await?;
        tx.commit().await?;
        if let Some(user) = rotated {
            identity.evict_user(user);
        }
        Ok(Some(session))
    }

    /// Completes setup (the wizard's last step). Admin with a recent sign-in; a token never
    /// passes. Burns every setup token and records who completed it.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for a non-admin or when setup is already complete,
    /// [`IdentityError::Authz`] without a recent sign-in, or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn complete_setup(&self, cx: &Ctx) -> Result<(), IdentityError> {
        require_admin(cx.principal()).map_err(|_| IdentityError::NotFound)?;
        require_step_up(cx.principal(), cx.now())?;
        let identity = self.identity;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        if !pending(lock_instance(&mut tx).await?) {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        }
        let now = cx.now();
        let by = cx.principal().user_id;
        mark_complete(&mut tx, now, Some(by)).await?;
        burn_tokens(&mut tx, now).await?;
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::InstanceSetupCompleted {
                    by: Some(by),
                    via: "admin",
                },
            )
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Creates an admin for the operator's `admin create` (no session is needed: the operator at
    /// the console is the authority) and issues a one-day link to choose a password.
    ///
    /// On a pending instance with no admin it turns password sign-in on when it is off (D5).
    /// Otherwise it refuses a second admin without `force_additional`, and refuses when password
    /// sign-in is off unless `enable_password` is given (D13).
    ///
    /// # Errors
    /// [`SetupError::AdminExists`], [`SetupError::PasswordOff`], [`SetupError::Validation`], or a
    /// database failure.
    #[tracing::instrument(skip_all)]
    pub async fn admin_cli_create(
        &self,
        new: NewCliAdmin<'_>,
    ) -> Result<CliAdminCreated, SetupError> {
        let identity = self.identity;
        let cx = identity.host_cx();
        let now = cx.now();
        let email = normalize_email(new.email)?;
        let name = clean_name(new.display_name)?;
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        let locked = lock_instance(&mut tx).await?;
        // Local mode first, forced or not: the owner creates their account before anyone is added.
        if local_mode_in(&mut tx).await?.is_some() {
            tx.rollback().await?;
            return Err(IdentityError::AccountRequired.into());
        }
        let is_pending = pending(locked);
        let has_admin = admin_exists(&mut tx).await?;
        if has_admin && !new.force_additional {
            tx.rollback().await?;
            return Err(SetupError::AdminExists);
        }
        let mut password_enabled = false;
        if !self.password_on_in(&mut tx).await? {
            if (is_pending && !has_admin) || new.enable_password {
                password_enabled = true;
            } else {
                tx.rollback().await?;
                return Err(SetupError::PasswordOff);
            }
        }
        let user_id = match self
            .insert_admin(&mut tx, now, &email, name.as_deref())
            .await
        {
            Ok(id) => id,
            Err(e) => {
                tx.rollback().await?;
                return Err(e);
            }
        };
        if password_enabled {
            let provider_id = self.enable_password_row(&mut tx, now).await?;
            identity
                .sink()
                .record(
                    &mut tx,
                    IdentityEvent::AdminCliPasswordEnabled { provider_id },
                )
                .await?;
        }
        burn_tokens(&mut tx, now).await?;
        let mut setup_completed = false;
        if new.complete_setup && is_pending {
            setup_completed = mark_complete(&mut tx, now, Some(user_id)).await?;
            if setup_completed {
                identity
                    .sink()
                    .record(
                        &mut tx,
                        IdentityEvent::InstanceSetupCompleted {
                            by: Some(user_id),
                            via: "cli",
                        },
                    )
                    .await?;
            }
        }
        let (id, token, expires_at) = identity
            .passwords()
            .insert_token(
                &mut tx,
                user_id.as_uuid(),
                "admin",
                None,
                now,
                crate::password::ADMIN_TTL_SECS,
            )
            .await?;
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::AdminCliAdminCreated {
                    user_id,
                    setup_completed,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(CliAdminCreated {
            user_id,
            reset: IssuedReset {
                id,
                link: identity.reset_link(&token),
                expires_at,
            },
            password_enabled,
            setup_completed,
        })
    }

    /// Issues a one-day reset link for the person with `email`, for the operator's
    /// `admin reset-password`. With password sign-in off it refuses unless `enable_password` is
    /// given (D13), which turns it on as an audited step.
    ///
    /// # Errors
    /// [`SetupError::NotFound`] for an unknown address or the system user,
    /// [`SetupError::PasswordOff`], or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn admin_cli_reset_password(
        &self,
        email: &str,
        enable_password: bool,
    ) -> Result<IssuedReset, SetupError> {
        let identity = self.identity;
        let cx = identity.host_cx();
        let now = cx.now();
        let email = email.trim().to_lowercase();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        let target: Option<(Uuid, String, bool)> = query_as(
            "SELECT id, status, is_system FROM identity.\"user\" WHERE email = $1 FOR SHARE",
        )
        .bind(&email)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((user, status, false)) = target else {
            tx.rollback().await?;
            return Err(SetupError::NotFound);
        };
        if status != "active" {
            tx.rollback().await?;
            return Err(IdentityError::Conflict("the person cannot sign in").into());
        }
        if !self.password_on_in(&mut tx).await? {
            if !enable_password {
                tx.rollback().await?;
                return Err(SetupError::PasswordOff);
            }
            let provider_id = self.enable_password_row(&mut tx, now).await?;
            identity
                .sink()
                .record(
                    &mut tx,
                    IdentityEvent::AdminCliPasswordEnabled { provider_id },
                )
                .await?;
        }
        let (id, token, expires_at) = identity
            .passwords()
            .insert_token(
                &mut tx,
                user,
                "admin",
                None,
                now,
                crate::password::ADMIN_TTL_SECS,
            )
            .await?;
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::AdminCliPasswordResetIssued {
                    user_id: UserId::from_uuid(user),
                },
            )
            .await?;
        tx.commit().await?;
        Ok(IssuedReset {
            id,
            link: identity.reset_link(&token),
            expires_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{matching_index, normalize_email};

    #[test]
    fn the_comparison_looks_at_every_row_and_finds_the_match() {
        let a = [1_u8; 32];
        let b = [2_u8; 32];
        let rows = vec![a.to_vec(), b.to_vec()];
        assert_eq!(matching_index(&b, &rows), Some(1));
        assert_eq!(matching_index(&a, &rows), Some(0));
        assert_eq!(matching_index(&[3_u8; 32], &rows), None);
        assert_eq!(matching_index(&a, &[]), None);
        // A stored value of the wrong length never matches.
        assert_eq!(matching_index(&a, &[vec![1_u8; 31]]), None);
    }

    #[test]
    fn addresses_are_trimmed_lowercased_and_checked() {
        assert_eq!(
            normalize_email("  Ada@Wrapt.Example ").ok().as_deref(),
            Some("ada@wrapt.example")
        );
        for bad in [
            "",
            "ada",
            "@x.example",
            "a@b",
            "a b@x.example",
            "a@@x.example",
            "a@.x",
        ] {
            assert!(normalize_email(bad).is_err(), "{bad}");
        }
    }
}
