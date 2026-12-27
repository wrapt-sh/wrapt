//! The password service (OS6a, ADR-0120 section 3): sign-in, step-up, set and change.
//!
//! A sign-in has two steps so a change that lands between them is caught deterministically:
//! [`Passwords::verify`] checks the throttle, runs the hash and returns a snapshot of the credential
//! it verified (its `version`); [`Passwords::start_session`] locks the credential row `FOR SHARE`
//! and refuses with the uniform failure when the version moved. A change locks the row `FOR UPDATE`
//! and bumps the version in the transaction that revokes the other sessions. Passwords and hashes
//! are never logged, never put in an error and never in an event.

use std::fmt;
use std::net::IpAddr;

use http::HeaderMap;
use sqlx::{query, query_as, query_scalar};
use uuid::Uuid;
use wrapt_authz::require_step_up;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::PasswordError;
use super::policy;
use super::throttle::ThrottleKey;
use crate::events::IdentityEvent;
use crate::invites::hex;
use crate::model::SignInMethod;
use crate::secrets::sha256;
use crate::sessions::StartSession;
use crate::{Identity, IdentityError, NewSession, SCHEMA};

/// The longest email accepted by a sign-in; anything longer cannot be an address on file.
const EMAIL_MAX: usize = 320;
/// The longest password a sign-in will hash. The policy caps a stored password at 256 characters
/// (up to 4 bytes each); a longer attempt is refused without hashing it.
const SIGN_IN_PASSWORD_MAX: usize = 1024;

/// One sign-in or re-entry attempt. The password is never formatted.
#[derive(Clone, Copy)]
pub struct PasswordAttempt<'a> {
    /// The address the person typed (trimmed and lowercased here).
    pub email: &'a str,
    /// The password the person typed.
    pub password: &'a str,
    /// The client address, for the per-address throttle.
    pub ip: Option<IpAddr>,
}

impl fmt::Debug for PasswordAttempt<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordAttempt").finish_non_exhaustive()
    }
}

/// The request context a session is started with.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionRequest<'a> {
    /// The request's headers; the session whose cookie they carry is revoked (rotation).
    pub presented: Option<&'a HeaderMap>,
    /// The client address.
    pub ip: Option<IpAddr>,
    /// The `User-Agent` header.
    pub user_agent: Option<&'a str>,
}

/// A password sign-in that did not produce a session. Every wrong-credential cause is [`Failed`]:
/// the caller cannot tell an unknown address from a wrong password, a suspended person or a person
/// with no password.
///
/// [`Failed`]: SignInFailure::Failed
#[derive(Debug)]
pub enum SignInFailure {
    /// The address or the password is not right (or the person cannot sign in).
    Failed,
    /// Too many failures: nothing was checked.
    Throttled {
        /// Seconds until the lock ends (at least 1).
        retry_after_secs: i64,
    },
    /// The session is not a password session, so a password cannot confirm it.
    Unsupported,
    /// Anything else (a database failure, password sign-in off).
    Error(IdentityError),
}

impl From<IdentityError> for SignInFailure {
    fn from(error: IdentityError) -> Self {
        Self::Error(error)
    }
}

impl From<wrapt_db::DbError> for SignInFailure {
    fn from(error: wrapt_db::DbError) -> Self {
        Self::Error(error.into())
    }
}

impl From<sqlx::Error> for SignInFailure {
    fn from(error: sqlx::Error) -> Self {
        Self::Error(error.into())
    }
}

/// What [`Passwords::verify`] checked: the person and the credential version it saw.
#[derive(Clone)]
pub struct VerifiedPassword {
    user_id: UserId,
    version: i64,
    hash: String,
    needs_upgrade: bool,
    account: ThrottleKey,
}

impl VerifiedPassword {
    /// The person whose password matched.
    #[must_use]
    pub const fn user_id(&self) -> UserId {
        self.user_id
    }

    /// The credential version the password was verified against.
    #[must_use]
    pub const fn version(&self) -> i64 {
        self.version
    }

    /// Whether the stored hash has weaker parameters than the configured ones.
    #[must_use]
    pub const fn needs_upgrade(&self) -> bool {
        self.needs_upgrade
    }
}

impl fmt::Debug for VerifiedPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifiedPassword")
            .field("user_id", &self.user_id)
            .field("version", &self.version)
            .field("needs_upgrade", &self.needs_upgrade)
            .finish_non_exhaustive()
    }
}

/// A request to set or change the caller's password. The passwords are never formatted.
#[derive(Clone, Copy)]
pub struct ChangePassword<'a> {
    /// The password now set; required when one is.
    pub current: Option<&'a str>,
    /// The new password.
    pub new: &'a str,
}

impl fmt::Debug for ChangePassword<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChangePassword").finish_non_exhaustive()
    }
}

/// Whether the caller has a password, and since when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasswordStatus {
    /// Whether a password is set.
    pub set: bool,
    /// When the current password was set (set or last changed).
    pub changed_at: Option<Timestamp>,
}

/// The password service functions.
#[derive(Debug, Clone, Copy)]
pub struct Passwords<'a> {
    pub(super) identity: &'a Identity,
}

impl Identity {
    /// The password service: sign-in, step-up, set and change.
    #[must_use]
    pub fn passwords(&self) -> Passwords<'_> {
        Passwords { identity: self }
    }
}

#[derive(sqlx::FromRow)]
struct LookupRow {
    id: Uuid,
    status: String,
    is_system: bool,
    hash: Option<String>,
    version: Option<i64>,
}

fn seconds_until(now: Timestamp, until: Timestamp) -> i64 {
    let nanos = until.as_nanosecond() - now.as_nanosecond();
    i64::try_from((nanos + 999_999_999) / 1_000_000_000)
        .unwrap_or(i64::MAX)
        .max(1)
}

/// Takes the person's row `FOR NO KEY UPDATE`: the first lock of every password writer and of
/// sign-in. The one lock order is user row, then credential row, then reset tokens, then throttle
/// rows. The same lock is the one a suspension holds while it revokes credentials, and the one
/// `PAT` creation takes `FOR SHARE` against, so a credential change and a token issue serialize.
/// Returns the person's status and whether they are the system user, or `None` for no such row.
pub(crate) async fn lock_user(
    tx: &mut Tx,
    user: Uuid,
) -> Result<Option<(String, bool)>, IdentityError> {
    Ok(
        query_as("SELECT status, is_system FROM identity.\"user\" WHERE id = $1 FOR NO KEY UPDATE")
            .bind(user)
            .fetch_optional(&mut **tx)
            .await?,
    )
}

impl Passwords<'_> {
    pub(super) async fn ensure_enabled(&self) -> Result<(), IdentityError> {
        // The registry row's explicit value, else `[identity.password] enabled` (OS6b).
        if self.identity.password_enabled().await? {
            Ok(())
        } else {
            Err(PasswordError::Disabled.into())
        }
    }

    /// Whether the caller has a password. Readable with the feature off.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all)]
    pub async fn status(&self, cx: &Ctx) -> Result<PasswordStatus, IdentityError> {
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        let at: Option<Timestamp> = query_scalar(
            "SELECT created_at FROM identity.credential WHERE user_id = $1 AND kind = 'password'",
        )
        .bind(cx.principal().user_id.as_uuid())
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(PasswordStatus {
            set: at.is_some(),
            changed_at: at,
        })
    }

    /// Whether `session` is a live session of `user` that signed in with a password.
    ///
    /// # Errors
    /// A database failure.
    pub(crate) async fn is_password_session(
        &self,
        user: UserId,
        session: Uuid,
    ) -> Result<bool, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let method: Option<String> = query_scalar(
            "SELECT sign_in_method FROM identity.session \
             WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL",
        )
        .bind(session)
        .bind(user.as_uuid())
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(method.as_deref() == Some(SignInMethod::Password.as_str()))
    }

    /// Signs a person in with their email and password, and returns the session and the person:
    /// [`verify`](Self::verify), then
    /// [`start_session`](Self::start_session), then the hash upgrade when the parameters were
    /// raised since the password was set.
    ///
    /// # Errors
    /// [`SignInFailure`].
    #[tracing::instrument(skip_all)]
    pub async fn sign_in(
        &self,
        attempt: &PasswordAttempt<'_>,
        request: &SessionRequest<'_>,
    ) -> Result<(NewSession, UserId), SignInFailure> {
        let verified = self.verify(attempt).await?;
        let session = self.start_session(&verified, request).await?;
        if let Err(e) = self.upgrade_hash(&verified, attempt.password).await {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: the password hash could not be upgraded");
        }
        Ok((session, verified.user_id))
    }

    /// Re-enters the password of the signed-in person: the step-up of ADR-0009 for a password
    /// session. Starts a new session with `auth_time = now` and revokes the one the request
    /// presented (rotation). Only a password session may step up this way.
    ///
    /// # Errors
    /// [`SignInFailure::Unsupported`] for another method's session; otherwise as
    /// [`sign_in`](Self::sign_in).
    #[tracing::instrument(skip_all)]
    pub async fn step_up(
        &self,
        user: UserId,
        session_id: Uuid,
        password: &str,
        request: &SessionRequest<'_>,
    ) -> Result<NewSession, SignInFailure> {
        self.ensure_enabled().await?;
        if !self.is_password_session(user, session_id).await? {
            return Err(SignInFailure::Unsupported);
        }
        let email = self
            .identity
            .user(user)
            .await?
            .map(|u| u.email)
            .ok_or(SignInFailure::Failed)?;
        let attempt = PasswordAttempt {
            email: &email,
            password,
            ip: request.ip,
        };
        let verified = self
            .verify_inner(&attempt, Some(user), "bad_password")
            .await?;
        let session = self.start_session(&verified, request).await?;
        if let Err(e) = self.upgrade_hash(&verified, password).await {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: the password hash could not be upgraded");
        }
        Ok(session)
    }

    /// Checks the throttle, then the password, and returns what it verified. A failure is counted
    /// against the address and the client address and answered with [`SignInFailure::Failed`]
    /// whatever the cause; an address with no usable credential still costs one hash.
    ///
    /// # Errors
    /// [`SignInFailure`].
    #[tracing::instrument(skip_all)]
    pub async fn verify(
        &self,
        attempt: &PasswordAttempt<'_>,
    ) -> Result<VerifiedPassword, SignInFailure> {
        self.verify_inner(attempt, None, "bad_password").await
    }

    async fn verify_inner(
        &self,
        attempt: &PasswordAttempt<'_>,
        expect: Option<UserId>,
        bad_reason: &'static str,
    ) -> Result<VerifiedPassword, SignInFailure> {
        self.ensure_enabled().await?;
        let identity = self.identity;
        let email = attempt.email.trim().to_lowercase();
        let account = ThrottleKey::account(&email);
        let ip_key = attempt.ip.map(|ip| ThrottleKey::ip(&ip.to_string()));
        let throttle = identity.throttle();
        let cx = identity.system_cx();

        // The lock is checked before anything is hashed.
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        let mut locked: Option<Timestamp> = None;
        for key in std::iter::once(&account).chain(ip_key.as_ref()) {
            if let Some(until) = throttle.locked_until(&mut tx, key).await? {
                locked = Some(locked.map_or(until, |l| l.max(until)));
            }
        }
        let usable = !email.is_empty()
            && email.len() <= EMAIL_MAX
            && attempt.password.len() <= SIGN_IN_PASSWORD_MAX;
        let row: Option<LookupRow> = if locked.is_none() && usable {
            query_as(
                "SELECT u.id, u.status, u.is_system, c.hash, c.version \
                 FROM identity.\"user\" u \
                 LEFT JOIN identity.credential c ON c.user_id = u.id AND c.kind = 'password' \
                 WHERE u.email = $1",
            )
            .bind(&email)
            .fetch_optional(&mut *tx)
            .await?
        } else {
            None
        };
        tx.rollback().await?;
        if let Some(until) = locked {
            return Err(SignInFailure::Throttled {
                retry_after_secs: seconds_until(cx.now(), until),
            });
        }

        let reason = match row {
            Some(LookupRow {
                id,
                status,
                is_system: false,
                hash: Some(hash),
                version: Some(version),
            }) if status == "active" && expect.is_none_or(|e| e.as_uuid() == id) => {
                let checked = identity
                    .password_hasher()
                    .verify(attempt.password, &hash)
                    .await?;
                if checked.ok {
                    return Ok(VerifiedPassword {
                        user_id: UserId::from_uuid(id),
                        version,
                        hash,
                        needs_upgrade: checked.needs_upgrade,
                        account,
                    });
                }
                bad_reason
            }
            other => {
                identity
                    .password_hasher()
                    .dummy_verify(attempt.password)
                    .await;
                match other {
                    None => "unknown_user",
                    Some(r) if r.is_system || r.status != "active" => "inactive",
                    Some(r) if r.hash.is_none() => "no_credential",
                    Some(_) => "inactive",
                }
            }
        };
        self.record_failure(&email, &account, ip_key.as_ref(), attempt.ip, reason)
            .await?;
        Err(SignInFailure::Failed)
    }

    /// Counts one failure against both keys and records it, in one transaction.
    async fn record_failure(
        &self,
        email: &str,
        account: &ThrottleKey,
        ip_key: Option<&ThrottleKey>,
        ip: Option<IpAddr>,
        reason: &str,
    ) -> Result<(), IdentityError> {
        let identity = self.identity;
        let throttle = identity.throttle();
        let cx = identity.system_cx();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        let mut engaged = Vec::new();
        let state = throttle.record_failure(&mut tx, account).await?;
        if state.locked_until.is_some() {
            engaged.push(("account", state.failures));
        }
        if let Some(key) = ip_key {
            let state = throttle.record_failure(&mut tx, key).await?;
            if state.locked_until.is_some() {
                engaged.push(("ip", state.failures));
            }
        }
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::SignInFailed {
                    reason: reason.to_owned(),
                    email_sha256: hex(&sha256(email.as_bytes())),
                    ip_hash: ip.map(|ip| hex(&sha256(format!("ip:{ip}").as_bytes()))),
                },
            )
            .await?;
        for (scope, failures) in engaged {
            identity
                .sink()
                .record(
                    &mut tx,
                    IdentityEvent::ThrottleEngaged {
                        failures: u32::try_from(failures).unwrap_or(0),
                        scope: scope.to_owned(),
                    },
                )
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Starts the session of a verified password, in one transaction that locks the credential row
    /// `FOR SHARE` and refuses with [`SignInFailure::Failed`] when its version is no longer the one
    /// that was verified (a change or a reset landed in between). Clears the account's failure
    /// counter. The session records `sign_in_method = 'password'` and `auth_time = now`.
    ///
    /// # Errors
    /// [`SignInFailure::Failed`] for a moved credential or a person who may no longer sign in.
    #[tracing::instrument(skip_all, fields(user_id = %verified.user_id))]
    pub async fn start_session(
        &self,
        verified: &VerifiedPassword,
        request: &SessionRequest<'_>,
    ) -> Result<NewSession, SignInFailure> {
        self.ensure_enabled().await?;
        let identity = self.identity;
        let tier = match identity.session_tier(verified.user_id).await {
            Ok(tier) => tier,
            Err(IdentityError::Unauthenticated) => return Err(SignInFailure::Failed),
            Err(e) => return Err(e.into()),
        };
        let cx = identity.system_cx();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        // The lock order: the person's row, then the credential row, both exclusive from the
        // start, so two sign-ins never hold a shared lock that the other must wait on.
        lock_user(&mut tx, verified.user_id.as_uuid()).await?;
        let current: Option<i64> = query_scalar(
            "SELECT version FROM identity.credential \
             WHERE user_id = $1 AND kind = 'password' FOR UPDATE",
        )
        .bind(verified.user_id.as_uuid())
        .fetch_optional(&mut *tx)
        .await?;
        if current != Some(verified.version) {
            tx.rollback().await?;
            return Err(SignInFailure::Failed);
        }
        let now = cx.now();
        let started = identity
            .start_session_in(
                &mut tx,
                StartSession {
                    user_id: verified.user_id,
                    method: SignInMethod::Password,
                    auth_time: Some(now),
                    presented: request.presented,
                    ip: request.ip,
                    user_agent: request.user_agent,
                    provider_id: None,
                },
                tier,
            )
            .await;
        let (session, rotated) = match started {
            Ok(done) => done,
            Err(IdentityError::Unauthenticated) => {
                tx.rollback().await?;
                return Err(SignInFailure::Failed);
            }
            Err(e) => return Err(e.into()),
        };
        query(
            "UPDATE identity.credential SET last_used_at = $2 \
             WHERE user_id = $1 AND kind = 'password'",
        )
        .bind(verified.user_id.as_uuid())
        .bind(now)
        .execute(&mut *tx)
        .await?;
        identity
            .throttle()
            .clear(&mut tx, &verified.account)
            .await?;
        tx.commit().await?;
        if let Some(user) = rotated {
            identity.evict_user(user);
        }
        Ok(session)
    }

    /// Rewrites the stored hash with the configured parameters after a sign-in with a hash that
    /// was made with weaker ones. Conditional: it writes only while the credential still has the
    /// version and hash that were verified, so a change that landed since is never overwritten.
    /// Returns whether a row was written. Does not bump the version.
    ///
    /// # Errors
    /// A database or hashing failure.
    #[tracing::instrument(skip_all, fields(user_id = %verified.user_id))]
    pub async fn upgrade_hash(
        &self,
        verified: &VerifiedPassword,
        password: &str,
    ) -> Result<bool, IdentityError> {
        if !verified.needs_upgrade {
            return Ok(false);
        }
        let identity = self.identity;
        let fresh = identity.password_hasher().hash(password).await?;
        let cx = identity.system_cx();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        lock_user(&mut tx, verified.user_id.as_uuid()).await?;
        let done = query(
            "UPDATE identity.credential SET hash = $4 \
             WHERE user_id = $1 AND kind = 'password' AND version = $2 AND hash = $3",
        )
        .bind(verified.user_id.as_uuid())
        .bind(verified.version)
        .bind(&verified.hash)
        .bind(&fresh)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    /// Sets the caller's first password (a browser session that signed in within 15 minutes, no
    /// current password) or changes it (the current password is required). A change revokes the
    /// caller's other sessions and every personal access token, in the same transaction that bumps
    /// the credential version; service-account tokens and the session of the request stay.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] for anything but a browser session;
    /// [`IdentityError::Authz`] (`step_up_required`) for a first password without a recent
    /// sign-in; [`PasswordError`] for a policy violation, a missing or wrong current password, a
    /// throttled caller or the feature being off; [`IdentityError::Conflict`] when the password
    /// changed while this call ran.
    #[tracing::instrument(skip_all)]
    pub async fn change(
        &self,
        cx: &Ctx,
        current_session: Option<Uuid>,
        request: &ChangePassword<'_>,
    ) -> Result<(), IdentityError> {
        let identity = self.identity;
        // The local owner's first password goes through `account:create`, which also sets a real
        // address and ends local mode (OV1b D8). Asked before the feature flag: local mode has no
        // password method on, and the Settings form still needs this answer.
        if cx.principal().kind == PrincipalKind::Session
            && identity.instance().local_mode().await? == Some(cx.principal().user_id)
        {
            return Err(IdentityError::AccountRequired);
        }
        self.ensure_enabled().await?;
        if cx.principal().kind != PrincipalKind::Session {
            return Err(IdentityError::Forbidden(
                "a password is set from a browser session",
            ));
        }
        let user_id = cx.principal().user_id;
        let user = identity
            .user(user_id)
            .await?
            .ok_or(IdentityError::Unauthenticated)?;
        policy::check_min(
            request.new,
            &user.email,
            identity.config().password.min_length as usize,
        )
        .map_err(PasswordError::Policy)?;

        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let snapshot: Option<(String, i64)> = query_as(
            "SELECT hash, version FROM identity.credential WHERE user_id = $1 AND kind = 'password'",
        )
        .bind(user_id.as_uuid())
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;

        let mut account = None;
        let expected = match snapshot {
            None => {
                require_step_up(cx.principal(), cx.now())?;
                None
            }
            Some((_, version)) => {
                let current = request.current.ok_or(PasswordError::CurrentRequired)?;
                let attempt = PasswordAttempt {
                    email: &user.email,
                    password: current,
                    ip: None,
                };
                match self
                    .verify_inner(&attempt, Some(user_id), "bad_current_password")
                    .await
                {
                    Ok(verified) if verified.version == version => {
                        account = Some(verified.account);
                    }
                    Ok(_) => return Err(IdentityError::Conflict("the password changed meanwhile")),
                    Err(SignInFailure::Failed) => {
                        return Err(PasswordError::CurrentIncorrect.into());
                    }
                    Err(SignInFailure::Throttled { retry_after_secs }) => {
                        return Err(PasswordError::Throttled { retry_after_secs }.into());
                    }
                    Err(SignInFailure::Unsupported) => {
                        return Err(IdentityError::Internal("unexpected step-up refusal"));
                    }
                    Err(SignInFailure::Error(e)) => return Err(e),
                }
                Some(version)
            }
        };
        let fresh = identity.password_hasher().hash(request.new).await?;

        let now = cx.now();
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        // The instance row first (OV1b D8): a password stored for the local owner here would end
        // local mode's invariant (no credential). The early check above is the quick answer; this
        // one is the authority.
        if crate::setup::lock_local_mode(&mut tx).await? == Some(user_id) {
            tx.rollback().await?;
            return Err(IdentityError::AccountRequired);
        }
        // The lock order: the person's row, then the credential row. A personal access token
        // being issued holds the person's row `FOR SHARE`, so it either lands before this and is
        // revoked below, or waits and finds its session revoked.
        lock_user(&mut tx, user_id.as_uuid()).await?;
        let locked: Option<i64> = query_scalar(
            "SELECT version FROM identity.credential \
             WHERE user_id = $1 AND kind = 'password' FOR UPDATE",
        )
        .bind(user_id.as_uuid())
        .fetch_optional(&mut *tx)
        .await?;
        match (expected, locked) {
            (None, None) => {
                query(
                    "INSERT INTO identity.credential (user_id, kind, hash, version, created_at) \
                     VALUES ($1, 'password', $2, 1, $3)",
                )
                .bind(user_id.as_uuid())
                .bind(&fresh)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    let e = IdentityError::from(e);
                    if e.is_unique_violation() {
                        IdentityError::Conflict("the password changed meanwhile")
                    } else {
                        e
                    }
                })?;
            }
            (Some(seen), Some(now_version)) if seen == now_version => {
                query(
                    "UPDATE identity.credential \
                     SET hash = $2, version = version + 1, created_at = $3 \
                     WHERE user_id = $1 AND kind = 'password'",
                )
                .bind(user_id.as_uuid())
                .bind(&fresh)
                .bind(now)
                .execute(&mut *tx)
                .await?;
                self.revoke_others(&mut tx, cx, current_session).await?;
            }
            _ => {
                tx.rollback().await?;
                return Err(IdentityError::Conflict("the password changed meanwhile"));
            }
        }
        if let Some(key) = &account {
            identity.throttle().clear(&mut tx, key).await?;
        }
        identity
            .sink()
            .record(&mut tx, IdentityEvent::PasswordChanged { user_id })
            .await?;
        tx.commit().await?;
        identity.evict_user(user_id);
        Ok(())
    }

    /// Revokes every session of the caller except `keep` and every personal access token.
    async fn revoke_others(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        keep: Option<Uuid>,
    ) -> Result<(), IdentityError> {
        let identity = self.identity;
        let user = cx.principal().user_id;
        let now = cx.now();
        let sessions: Vec<Uuid> = query_scalar(
            "UPDATE identity.session SET revoked_at = $2, revoked_reason = 'password_changed' \
             WHERE user_id = $1 AND revoked_at IS NULL AND id IS DISTINCT FROM $3 \
             RETURNING id",
        )
        .bind(user.as_uuid())
        .bind(now)
        .bind(keep)
        .fetch_all(&mut **tx)
        .await?;
        for session_id in sessions {
            identity
                .sink()
                .record(
                    tx,
                    IdentityEvent::SessionRevoked {
                        user_id: user,
                        session_id,
                        reason: "password_changed".to_owned(),
                        by: user,
                    },
                )
                .await?;
        }
        let tokens: Vec<Uuid> = query_scalar(
            "UPDATE identity.pat SET revoked_at = $2 \
             WHERE user_id = $1 AND revoked_at IS NULL RETURNING id",
        )
        .bind(user.as_uuid())
        .bind(now)
        .fetch_all(&mut **tx)
        .await?;
        for token_id in tokens {
            identity
                .sink()
                .record(
                    tx,
                    IdentityEvent::PatRevoked {
                        user_id: user,
                        token_id,
                        reason: "password_changed".to_owned(),
                    },
                )
                .await?;
        }
        Ok(())
    }
}
