//! The local owner's account (OV1b plan D8): the one write that ends local mode.
//!
//! Local mode is one person on this computer with no credential and a placeholder address
//! (`owner@local.invalid`). [`Identity::create_local_account`] gives that person a real address, a
//! name and a password in one transaction, turns password sign-in on, clears `local_owner_id`,
//! revokes every `local` session and starts a `password` session. [`refuse_in_local_mode`] is the
//! guard every path that admits a person calls under the instance lock, so a second person never
//! ends local mode and leaves the owner without a credential.
//!
//! Lock order, as in `setup.rs`: the instance row, then the setup tokens, then the identity mutex,
//! then the user rows.

use std::fmt;

use sqlx::{query, query_scalar};
use wrapt_authz::require_step_up;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_db::Tx;

use crate::events::IdentityEvent;
use crate::model::SignInMethod;
use crate::password::SessionRequest;
use crate::password::policy;
use crate::sessions::StartSession;
use crate::setup::{clean_name, lock_local_mode, normalize_email};
use crate::{Identity, IdentityError, NewSession, SCHEMA, SetupError};

/// What the local owner gives to create their account. `Debug` is written by hand so a password
/// never reaches a log.
#[derive(Clone, Copy)]
pub struct NewLocalAccount<'a> {
    /// The address; trimmed and lowercased, unique among people.
    pub email: &'a str,
    /// The name to show; the placeholder "Owner" stays when none is given.
    pub display_name: Option<&'a str>,
    /// The password; the instance's policy applies.
    pub password: &'a str,
}

impl fmt::Debug for NewLocalAccount<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewLocalAccount").finish_non_exhaustive()
    }
}

/// The guard of every admission path (OV1b D8): refuses while local mode holds. The caller has
/// locked `identity.instance` `FOR UPDATE` first ([`lock_local_mode`] does), so the answer holds
/// until its transaction ends.
///
/// # Errors
/// [`IdentityError::AccountRequired`] in local mode; a database failure.
pub(crate) async fn refuse_in_local_mode(tx: &mut Tx) -> Result<(), IdentityError> {
    match lock_local_mode(tx).await? {
        Some(_) => Err(IdentityError::AccountRequired),
        None => Ok(()),
    }
}

impl Identity {
    /// Creates the local owner's account (D8), in the nine steps of one transaction:
    /// 1. lock `identity.instance`, 2. recheck the caller is the local owner, 3. set the address
    /// (normalized, unique) and the name, 4. store the password credential (an upsert on the
    /// credential's `(user, kind)` with `version + 1`; the hash is made before the transaction),
    /// 5. turn the password provider on when it is off, 6. clear `local_owner_id`, 7. revoke every
    /// `local` session of the owner, 8. start a `password` session (`auth_time` now),
    /// 9. record `LocalAccountCreated`.
    ///
    /// Only the local owner, from a browser session that signed in within 15 minutes.
    ///
    /// # Errors
    /// [`SetupError::Error`] with [`IdentityError::Forbidden`] for a token or a service account,
    /// [`SetupError::NotFound`] for anyone but the owner or when local mode is off,
    /// [`SetupError::Error`] with `step_up_required` for a stale session,
    /// [`SetupError::Policy`], [`SetupError::Validation`] (`invalid_email`, `invalid_name`,
    /// `email_unavailable`), or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn create_local_account(
        &self,
        cx: &Ctx,
        request: &SessionRequest<'_>,
        new: NewLocalAccount<'_>,
    ) -> Result<NewSession, SetupError> {
        if cx.principal().kind != PrincipalKind::Session {
            return Err(
                IdentityError::Forbidden("the account is created from a browser session").into(),
            );
        }
        let caller = cx.principal().user_id;
        let instance = self.instance();
        // A cheap read first, so a stranger or a stale session costs no hash.
        if instance.local_mode().await? != Some(caller) {
            return Err(SetupError::NotFound);
        }
        require_step_up(cx.principal(), cx.now()).map_err(IdentityError::from)?;
        let email = normalize_email(new.email)?;
        let name = clean_name(new.display_name)?;
        policy::check_min(
            new.password,
            &email,
            self.config().password.min_length as usize,
        )
        .map_err(SetupError::Policy)?;
        let hash = self.password_hasher().hash(new.password).await?;
        // The tier needs its own connection: read it before the transaction.
        let tier = self.session_tier(caller).await?;

        let system = self.system_cx();
        let now = system.now();
        let mut tx = Tx::begin(self.db(), SCHEMA, &system).await?;
        if lock_local_mode(&mut tx).await? != Some(caller) {
            tx.rollback().await?;
            return Err(SetupError::NotFound);
        }
        let taken: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM identity.\"user\" WHERE email = $1 AND id <> $2)",
        )
        .bind(&email)
        .bind(caller.as_uuid())
        .fetch_one(&mut *tx)
        .await?;
        if taken {
            tx.rollback().await?;
            return Err(SetupError::Validation("email_unavailable"));
        }
        let updated = query(
            "UPDATE identity.\"user\" SET email = $2, display_name = COALESCE($3, display_name), \
             updated_at = $4 WHERE id = $1",
        )
        .bind(caller.as_uuid())
        .bind(&email)
        .bind(name.as_deref())
        .bind(now)
        .execute(&mut *tx)
        .await;
        if let Err(e) = updated {
            let e = IdentityError::from(e);
            tx.rollback().await?;
            return Err(if e.is_unique_violation() {
                SetupError::Validation("email_unavailable")
            } else {
                e.into()
            });
        }
        query(
            "INSERT INTO identity.credential (user_id, kind, hash, version, created_at) \
             VALUES ($1, 'password', $2, 1, $3) \
             ON CONFLICT (user_id, kind) DO UPDATE \
             SET hash = EXCLUDED.hash, version = identity.credential.version + 1, \
                 created_at = EXCLUDED.created_at",
        )
        .bind(caller.as_uuid())
        .bind(&hash)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        if !instance.password_on_in(&mut tx).await? {
            let provider_id = instance.enable_password_row(&mut tx, now).await?;
            self.sink()
                .record(
                    &mut tx,
                    IdentityEvent::AuthProviderEnabled {
                        provider_id,
                        slug: "password".to_owned(),
                        by: caller,
                    },
                )
                .await?;
        }
        query("UPDATE identity.instance SET local_owner_id = NULL WHERE id")
            .execute(&mut *tx)
            .await?;
        let revoked: Vec<uuid::Uuid> = query_scalar(
            "UPDATE identity.session SET revoked_at = $2, revoked_reason = 'local_account_created' \
             WHERE user_id = $1 AND sign_in_method = 'local' AND revoked_at IS NULL RETURNING id",
        )
        .bind(caller.as_uuid())
        .bind(now)
        .fetch_all(&mut *tx)
        .await?;
        for session_id in revoked {
            self.sink()
                .record(
                    &mut tx,
                    IdentityEvent::SessionRevoked {
                        user_id: caller,
                        session_id,
                        reason: "local_account_created".to_owned(),
                        by: caller,
                    },
                )
                .await?;
        }
        let (session, _) = self
            .start_session_in(
                &mut tx,
                StartSession {
                    user_id: caller,
                    method: SignInMethod::Password,
                    auth_time: Some(now),
                    presented: None,
                    ip: request.ip,
                    user_agent: request.user_agent,
                    provider_id: None,
                },
                tier,
            )
            .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::LocalAccountCreated { user_id: caller },
            )
            .await?;
        tx.commit().await?;
        self.evict_user(caller);
        Ok(session)
    }
}
