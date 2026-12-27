//! Managing passkeys (OS6h, ADR-0120 section 3, plan P7): list, rename and remove, for the signed-in
//! person only. Another person's passkey is `not_found`, the admin included.
//!
//! Removing a person's only passkey is refused (`last_sign_in_method`) unless they have another
//! usable way in: a password while the password provider is enabled, or an identity linked through
//! a provider that is enabled and configured. The check and the delete run in one transaction that
//! holds the person's row lock, so two removals cannot both take the last credential.
//!
//! Nothing here logs or records a name's content, a credential id or a key.

use std::collections::HashSet;

use sqlx::{query, query_as, query_scalar};
use uuid::Uuid;
use wrapt_authz::require_step_up;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::PasskeyError;
use super::service::{PasskeyView, Passkeys, valid_name};
use crate::events::IdentityEvent;
use crate::password::lock_user;
use crate::providers::{AuthProvider, Preset, ProviderKind};
use crate::{IdentityError, SCHEMA};

/// What `GET /me/passkeys` shows: whether the method is on and usable here, and the caller's
/// passkeys, oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyList {
    /// Whether the method is on (the release flag and the admin's registry row).
    pub enabled: bool,
    /// Whether this instance's public origin can be used for WebAuthn at all.
    pub supported: bool,
    /// The caller's passkeys.
    pub items: Vec<PasskeyView>,
}

type Row = (Uuid, String, Timestamp, Option<Timestamp>);

fn view((id, name, created_at, last_used_at): Row) -> PasskeyView {
    PasskeyView {
        id,
        name,
        created_at,
        last_used_at,
    }
}

/// Management is for a browser session, never a token.
fn require_session(cx: &Ctx) -> Result<(), IdentityError> {
    if cx.principal().kind == PrincipalKind::Session {
        Ok(())
    } else {
        Err(IdentityError::Forbidden(
            "passkeys are managed from a browser session",
        ))
    }
}

/// Whether a provider can sign people in right now: enabled and configured.
fn usable(p: &AuthProvider) -> bool {
    p.enabled && p.has_secret
}

impl Passkeys<'_> {
    /// The caller's passkeys and the state of the method. Always available to the signed-in person
    /// (like the password status), so retained credentials stay visible and removable while the
    /// method is off.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all)]
    pub async fn list(&self, cx: &Ctx) -> Result<PasskeyList, IdentityError> {
        let identity = self.identity;
        let enabled = identity.passkey_enabled().await?;
        let supported = identity.passkey_relying_party().is_some();
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let rows: Vec<Row> = query_as(
            "SELECT id, name, created_at, last_used_at FROM identity.passkey \
             WHERE user_id = $1 ORDER BY created_at, id",
        )
        .bind(cx.principal().user_id.as_uuid())
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(PasskeyList {
            enabled,
            supported,
            items: rows.into_iter().map(view).collect(),
        })
    }

    /// Renames the caller's passkey. The name is checked as at registration; the audit event holds
    /// its length, never its content. Available while the method is off.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] for anything but a browser session; [`PasskeyError::InvalidName`];
    /// [`IdentityError::NotFound`] for an unknown passkey or another person's; a database failure.
    #[tracing::instrument(skip_all, fields(passkey_id = %id))]
    pub async fn rename(
        &self,
        cx: &Ctx,
        id: Uuid,
        name: &str,
    ) -> Result<PasskeyView, IdentityError> {
        require_session(cx)?;
        let name = valid_name(name)?;
        let identity = self.identity;
        let user_id = cx.principal().user_id;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let row: Option<Row> = query_as(
            "UPDATE identity.passkey SET name = $3 WHERE id = $1 AND user_id = $2 \
             RETURNING id, name, created_at, last_used_at",
        )
        .bind(id)
        .bind(user_id.as_uuid())
        .bind(&name)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        };
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::PasskeyRenamed {
                    user_id,
                    passkey_id: id,
                    name_len: name.chars().count(),
                },
            )
            .await?;
        tx.commit().await?;
        Ok(view(row))
    }

    /// Removes the caller's passkey. Needs a browser session that signed in within 15 minutes.
    /// Refused with `last_sign_in_method` when it is the person's only passkey and they have no
    /// other usable way to sign in. Available while the method is off.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] for a token; [`IdentityError::Authz`] (`step_up_required`);
    /// [`IdentityError::NotFound`]; [`PasskeyError::LastSignInMethod`]; a database failure.
    #[tracing::instrument(skip_all, fields(passkey_id = %id))]
    pub async fn remove(&self, cx: &Ctx, id: Uuid) -> Result<(), IdentityError> {
        require_session(cx)?;
        require_step_up(cx.principal(), cx.now())?;
        let identity = self.identity;
        let user_id = cx.principal().user_id;
        // The registry is read before the row lock is taken; a provider switched in between is the
        // same race any sign-in has with an admin.
        let providers = identity.effective_providers().await?;
        let password_on = providers
            .iter()
            .find(|p| p.kind == ProviderKind::Password)
            .map_or(identity.config().password.enabled, |p| p.enabled);

        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        if lock_user(&mut tx, user_id.as_uuid()).await?.is_none() {
            tx.rollback().await?;
            return Err(IdentityError::Unauthenticated);
        }
        let owned: Option<Uuid> =
            query_scalar("SELECT id FROM identity.passkey WHERE id = $1 AND user_id = $2")
                .bind(id)
                .bind(user_id.as_uuid())
                .fetch_optional(&mut *tx)
                .await?;
        if owned.is_none() {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        }
        let held: i64 = query_scalar("SELECT count(*) FROM identity.passkey WHERE user_id = $1")
            .bind(user_id.as_uuid())
            .fetch_one(&mut *tx)
            .await?;
        if held <= 1 {
            let has_password: bool = query_scalar(
                "SELECT EXISTS (SELECT 1 FROM identity.credential \
                 WHERE user_id = $1 AND kind = 'password')",
            )
            .bind(user_id.as_uuid())
            .fetch_one(&mut *tx)
            .await?;
            let google_linked: bool =
                query_scalar(r#"SELECT google_sub IS NOT NULL FROM identity."user" WHERE id = $1"#)
                    .bind(user_id.as_uuid())
                    .fetch_one(&mut *tx)
                    .await?;
            let linked: HashSet<Uuid> =
                query_scalar("SELECT provider_id FROM identity.user_identity WHERE user_id = $1")
                    .bind(user_id.as_uuid())
                    .fetch_all(&mut *tx)
                    .await?
                    .into_iter()
                    .collect();
            // The emailed link (OS6i) reaches every person with an address; it is a way in while
            // the method is on (its row exists and a mail notifier is installed, which `enabled`
            // already says).
            let magic_link_on = providers
                .iter()
                .any(|p| p.kind == ProviderKind::MagicLink && p.enabled);
            let other_method = (has_password && password_on)
                || magic_link_on
                || providers.iter().any(|p| {
                    p.kind == ProviderKind::Oidc
                        && usable(p)
                        && ((google_linked && p.preset == Some(Preset::Google))
                            || p.id.is_some_and(|pid| linked.contains(&pid)))
                });
            if !other_method {
                tx.rollback().await?;
                return Err(PasskeyError::LastSignInMethod.into());
            }
        }
        query("DELETE FROM identity.passkey WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::PasskeyRemoved {
                    user_id,
                    passkey_id: id,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
