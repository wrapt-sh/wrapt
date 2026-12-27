//! Password reset (OS6a, ADR-0120 section 3): the mailed link, the admin-issued link and the
//! completion that sets a new password.
//!
//! A token is `wpr_` and 32 random bytes in base64url; only its SHA-256 is stored. A mailed token
//! lasts an hour, an admin-issued one a day. A person has at most five live tokens: the sixth
//! request drops the oldest. Completing a reset takes the credential row `FOR UPDATE` (creating it
//! when the person has none), bumps its `version`, revokes every session and personal access token
//! of the person and closes their other open tokens in one transaction. The request answers the
//! same whether the address is known or not and whether mail is on or not. Tokens, passwords and
//! addresses are never logged and never put in an event.

use std::fmt;
use std::net::IpAddr;

use futures_core::future::BoxFuture;
use sqlx::{query, query_as, query_scalar};
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::policy::{self, PolicyViolation};
use super::service::{Passwords, lock_user};
use super::throttle::ThrottleKey;
use crate::events::IdentityEvent;
use crate::secrets::{b64, b64_32, plus, random, sha256};
use crate::{Identity, IdentityError, SCHEMA};

/// The prefix of a reset token.
pub const RESET_PREFIX: &str = "wpr_";
/// How long a mailed link works.
const MAIL_TTL_SECS: i64 = 3_600;
/// How long an admin-issued link works.
pub(crate) const ADMIN_TTL_SECS: i64 = 24 * 3_600;
/// The most live tokens one person has.
const LIVE_MAX: i64 = 5;
/// The longest address a request will look up.
const EMAIL_MAX: usize = 320;

/// What a [`PasswordResetNotifier`] is given. `Debug` omits the address and the link.
#[derive(Clone)]
pub struct ResetNotice {
    /// The reset row's id (a stable idempotency key for the mail).
    pub reset_id: Uuid,
    /// Where to send it: the person's address on file.
    pub to: String,
    /// The link with the token in its fragment. Never log it.
    pub link: String,
    /// When the link stops working.
    pub expires_at: Timestamp,
}

impl fmt::Debug for ResetNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResetNotice")
            .field("reset_id", &self.reset_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Delivers a reset link to a person. Identity cannot depend on the mail crate, so the
/// composition root implements this over the platform mail service. A failure is the
/// implementation's to log (without the address or the link): the request's answer never changes.
pub trait PasswordResetNotifier: Send + Sync {
    /// Whether links can be delivered right now. Identity treats an unavailable notifier as no
    /// notifier (mail off), so the answer may change at run time without a restart.
    fn available(&self) -> bool {
        true
    }

    /// Sends the link to `notice.to`.
    fn notify<'a>(&'a self, notice: &'a ResetNotice) -> BoxFuture<'a, ()>;
}

/// An issued link, shown once. `Debug` omits the link.
#[derive(Clone)]
pub struct IssuedReset {
    /// The reset row's id.
    pub id: Uuid,
    /// The link with the token in its fragment.
    pub link: String,
    /// When the link stops working.
    pub expires_at: Timestamp,
}

impl fmt::Debug for IssuedReset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedReset")
            .field("id", &self.id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// A reset that did not set a password.
#[derive(Debug)]
pub enum ResetFailure {
    /// The token is malformed, unknown, used, expired or of a person who cannot sign in: one
    /// answer for every cause.
    Invalid,
    /// The new password does not meet the policy; the token is still good.
    Policy(PolicyViolation),
    /// Password sign-in is off, or anything else.
    Error(IdentityError),
}

impl<E: Into<IdentityError>> From<E> for ResetFailure {
    fn from(error: E) -> Self {
        Self::Error(error.into())
    }
}

#[derive(sqlx::FromRow)]
struct TargetRow {
    id: Uuid,
    email: String,
    status: String,
    is_system: bool,
}

impl Identity {
    /// The link a token is delivered as: the token travels in the URL fragment, which no server,
    /// log or `Referer` ever sees.
    pub(crate) fn reset_link(&self, token: &str) -> String {
        let origin = self.config().public_origin.as_str().trim_end_matches('/');
        format!("{origin}/auth/password/reset#token={token}")
    }
}

fn new_token() -> Result<String, IdentityError> {
    Ok(format!("{RESET_PREFIX}{}", b64(&random::<32>()?)))
}

/// The SHA-256 of a well-formed token, or `None` for anything else.
fn token_hash(token: &str) -> Option<[u8; 32]> {
    let rest = token.strip_prefix(RESET_PREFIX)?;
    b64_32(rest)?;
    Some(sha256(token.as_bytes()))
}

impl Passwords<'_> {
    /// Stores a new token for `user` in `tx`, dropping the oldest live ones beyond five, and
    /// returns the row id, the token and its expiry.
    pub(crate) async fn insert_token(
        &self,
        tx: &mut Tx,
        user: Uuid,
        kind: &str,
        created_by: Option<Uuid>,
        now: Timestamp,
        ttl_secs: i64,
    ) -> Result<(Uuid, String, Timestamp), IdentityError> {
        let token = new_token()?;
        let id = Uuid::now_v7();
        let expires = plus(now, ttl_secs);
        // Keep the newest four live tokens; the one inserted below makes five.
        query(
            "DELETE FROM identity.password_reset WHERE id IN ( \
               SELECT id FROM identity.password_reset \
               WHERE user_id = $1 AND used_at IS NULL AND expires_at > $2 \
               ORDER BY created_at DESC, id DESC OFFSET $3)",
        )
        .bind(user)
        .bind(now)
        .bind(LIVE_MAX - 1)
        .execute(&mut **tx)
        .await?;
        query(
            "INSERT INTO identity.password_reset \
             (id, user_id, token_hash, kind, created_by, created_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(user)
        .bind(sha256(token.as_bytes()).to_vec())
        .bind(kind)
        .bind(created_by)
        .bind(now)
        .bind(expires)
        .execute(&mut **tx)
        .await?;
        Ok((id, token, expires))
    }

    /// Answers a request for a reset link. Always `Ok` for a well-formed call, whether the address
    /// is known or not and whether a notifier is set or not. For an active person, with a notifier
    /// set, it stores a one-hour token and hands the link to the notifier after the answer is
    /// ready (in a detached task, so the answer's timing does not tell a known address from an
    /// unknown one). Without a notifier (mail off) nothing is made or sent.
    ///
    /// # Errors
    /// [`PasswordError::Disabled`] or a database failure (the same for every address).
    #[tracing::instrument(skip_all)]
    pub async fn request_reset(
        &self,
        email: &str,
        _ip: Option<IpAddr>,
    ) -> Result<(), IdentityError> {
        self.ensure_enabled().await?;
        let identity = self.identity;
        let email = email.trim().to_lowercase();
        if email.is_empty() || email.len() > EMAIL_MAX {
            return Ok(());
        }
        let notifier = identity.reset_notifier();
        let cx = identity.system_cx();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        let target: Option<TargetRow> = query_as(
            "SELECT id, email, status, is_system FROM identity.\"user\" WHERE email = $1 \
                 FOR NO KEY UPDATE",
        )
        .bind(&email)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(target) = target.filter(|t| t.status == "active" && !t.is_system) else {
            tx.rollback().await?;
            return Ok(());
        };
        let user_id = UserId::from_uuid(target.id);
        // Lock order: the user row, then the throttle row, then the tokens. A request the
        // per-account key does not admit is answered the same and issues nothing.
        let admitted = notifier.is_some()
            && identity
                .throttle()
                .admit(&mut tx, &ThrottleKey::reset(&email))
                .await?;
        let issued = if admitted {
            Some(
                self.insert_token(&mut tx, target.id, "mail", None, cx.now(), MAIL_TTL_SECS)
                    .await?,
            )
        } else {
            None
        };
        identity
            .sink()
            .record(&mut tx, IdentityEvent::PasswordResetRequested { user_id })
            .await?;
        tx.commit().await?;
        if let (Some(notifier), Some((reset_id, token, expires_at))) = (notifier, issued) {
            let notice = ResetNotice {
                reset_id,
                to: target.email,
                link: identity.reset_link(&token),
                expires_at,
            };
            tokio::spawn(async move {
                notifier.notify(&notice).await;
            });
        }
        Ok(())
    }

    /// Sets a new password with a reset token: the token must be well-formed, live and unused and
    /// its person active; the password must meet the policy (a refusal keeps the token). One
    /// transaction marks the token used, writes the credential (creating the first one when the
    /// person has none) with `version + 1`, revokes the person's sessions and personal access
    /// tokens, closes their other open tokens and clears the account's failure counter.
    ///
    /// # Errors
    /// [`ResetFailure`].
    #[tracing::instrument(skip_all)]
    pub async fn complete_reset(
        &self,
        token: &str,
        new_password: &str,
    ) -> Result<UserId, ResetFailure> {
        self.ensure_enabled().await?;
        let identity = self.identity;
        let Some(hash) = token_hash(token) else {
            return Err(ResetFailure::Invalid);
        };
        let cx = identity.system_cx();
        let now = cx.now();

        // Read first, so a policy refusal costs no hash and keeps the token.
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        let found: Option<TargetRow> = query_as(
            "SELECT u.id, u.email, u.status, u.is_system \
             FROM identity.password_reset r JOIN identity.\"user\" u ON u.id = r.user_id \
             WHERE r.token_hash = $1 AND r.used_at IS NULL AND r.expires_at > $2",
        )
        .bind(hash.to_vec())
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let Some(target) = found.filter(|t| t.status == "active" && !t.is_system) else {
            return Err(ResetFailure::Invalid);
        };
        policy::check_min(
            new_password,
            &target.email,
            identity.config().password.min_length as usize,
        )
        .map_err(ResetFailure::Policy)?;
        let fresh = identity.password_hasher().hash(new_password).await?;

        let user_id = UserId::from_uuid(target.id);
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        // The lock order: the person's row, then the credential row, then the tokens. Two resets
        // of one person serialize on the first lock, so the second finds every token closed.
        match lock_user(&mut tx, target.id).await? {
            Some((status, false)) if status == "active" => {}
            _ => {
                tx.rollback().await?;
                return Err(ResetFailure::Invalid);
            }
        }
        query(
            "SELECT 1 FROM identity.credential WHERE user_id = $1 AND kind = 'password' FOR UPDATE",
        )
        .bind(target.id)
        .fetch_optional(&mut *tx)
        .await?;
        // Single use: only the request that flips `used_at` goes on.
        let used = query(
            "UPDATE identity.password_reset SET used_at = $2 \
             WHERE token_hash = $1 AND used_at IS NULL AND expires_at > $2",
        )
        .bind(hash.to_vec())
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if used != 1 {
            tx.rollback().await?;
            return Err(ResetFailure::Invalid);
        }
        // Create the credential row or bump its version.
        query(
            "INSERT INTO identity.credential (user_id, kind, hash, version, created_at) \
             VALUES ($1, 'password', $2, 1, $3) \
             ON CONFLICT (user_id, kind) DO UPDATE \
             SET hash = EXCLUDED.hash, version = identity.credential.version + 1, \
                 created_at = EXCLUDED.created_at",
        )
        .bind(target.id)
        .bind(&fresh)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        query(
            "UPDATE identity.password_reset SET used_at = $2 \
             WHERE user_id = $1 AND used_at IS NULL",
        )
        .bind(target.id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        self.revoke_all(&mut tx, user_id, now, "password_reset")
            .await?;
        identity
            .throttle()
            .clear(&mut tx, &ThrottleKey::account(&target.email))
            .await?;
        identity
            .throttle()
            .clear(&mut tx, &ThrottleKey::reset(&target.email))
            .await?;
        identity
            .sink()
            .record(&mut tx, IdentityEvent::PasswordResetUsed { user_id })
            .await?;
        tx.commit().await?;
        identity.evict_user(user_id);
        Ok(user_id)
    }

    /// Issues a one-day link for `user` (admin, with a recent sign-in; a token never passes). The
    /// link is returned once and is not stored.
    ///
    /// # Errors
    /// [`PasswordError::Disabled`], [`IdentityError::Authz`], [`IdentityError::NotFound`] for the
    /// system user or an unknown person, [`IdentityError::Conflict`] for a person who cannot sign
    /// in, or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn issue_reset_link(
        &self,
        cx: &Ctx,
        user: UserId,
    ) -> Result<IssuedReset, IdentityError> {
        self.ensure_enabled().await?;
        require_admin(cx.principal())?;
        require_step_up(cx.principal(), cx.now())?;
        self.issue_admin(cx, user.as_uuid(), cx.principal().user_id)
            .await
    }

    /// Issues the one-time link of a move for `user` (OV4f plan D6 step 10, D7): the admin
    /// reset-link kind, 24 hours, built with this server's own origin, working only while
    /// password sign-in is on. The target calls it at `ready` for the people whose way in is a
    /// one-time link; the operator at the console is the authority, so the system issues it.
    ///
    /// # Errors
    /// [`PasswordError::Disabled`], [`IdentityError::NotFound`], [`IdentityError::Conflict`] for a
    /// person who cannot sign in, or a database failure.
    #[tracing::instrument(skip_all, fields(user_id = %user))]
    pub async fn issue_move_link(&self, user: UserId) -> Result<IssuedReset, IdentityError> {
        self.ensure_enabled().await?;
        let identity = self.identity;
        let cx = identity.system_cx();
        self.issue_admin(&cx, user.as_uuid(), cx.principal().user_id)
            .await
    }

    /// Revokes the links `ids` (the `id` of each [`IssuedReset`]); a link already used or revoked
    /// is left as it is. Returns how many it revoked.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all)]
    pub async fn revoke_links(&self, ids: &[Uuid]) -> Result<u64, IdentityError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let identity = self.identity;
        let cx = identity.system_cx();
        let mut tx = Tx::begin(identity.db(), SCHEMA, &cx).await?;
        let done = query(
            "UPDATE identity.password_reset SET used_at = $2 \
             WHERE id = ANY($1) AND used_at IS NULL",
        )
        .bind(ids)
        .bind(cx.now())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(done)
    }

    /// Issues a one-day link for the person with `email`, for the `wrapt-server admin` CLI
    /// (OS6c): the operator at the console is the authority, so no session is needed. The event
    /// names the system user as the issuer.
    ///
    /// # Errors
    /// [`PasswordError::Disabled`], [`IdentityError::NotFound`] for an unknown address,
    /// [`IdentityError::Conflict`] for a person who cannot sign in, or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn issue_reset_for_cli(&self, email: &str) -> Result<IssuedReset, IdentityError> {
        self.ensure_enabled().await?;
        let identity = self.identity;
        let cx = identity.system_cx();
        let user = identity
            .user_by_email(email)
            .await?
            .ok_or(IdentityError::NotFound)?;
        self.issue_admin(&cx, user.id.as_uuid(), cx.principal().user_id)
            .await
    }

    async fn issue_admin(
        &self,
        cx: &Ctx,
        user: Uuid,
        issuer: UserId,
    ) -> Result<IssuedReset, IdentityError> {
        let identity = self.identity;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let status: Option<(String, bool)> =
            query_as("SELECT status, is_system FROM identity.\"user\" WHERE id = $1 FOR SHARE")
                .bind(user)
                .fetch_optional(&mut *tx)
                .await?;
        let (status, is_system) = status.ok_or(IdentityError::NotFound)?;
        if is_system {
            return Err(IdentityError::NotFound);
        }
        if status != "active" {
            return Err(IdentityError::Conflict("the person cannot sign in"));
        }
        let (id, token, expires_at) = self
            .insert_token(
                &mut tx,
                user,
                "admin",
                Some(issuer.as_uuid()),
                cx.now(),
                ADMIN_TTL_SECS,
            )
            .await?;
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::PasswordResetLinkIssued {
                    user_id: UserId::from_uuid(user),
                    admin_id: issuer,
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

    /// Revokes every session and personal access token of `user` with `reason`, and records one
    /// event for each.
    async fn revoke_all(
        &self,
        tx: &mut Tx,
        user: UserId,
        now: Timestamp,
        reason: &str,
    ) -> Result<(), IdentityError> {
        let identity = self.identity;
        let sessions: Vec<Uuid> = query_scalar(
            "UPDATE identity.session SET revoked_at = $2, revoked_reason = $3 \
             WHERE user_id = $1 AND revoked_at IS NULL RETURNING id",
        )
        .bind(user.as_uuid())
        .bind(now)
        .bind(reason)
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
                        reason: reason.to_owned(),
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
                        reason: reason.to_owned(),
                    },
                )
                .await?;
        }
        Ok(())
    }
}
