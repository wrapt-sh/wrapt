//! The token sweep (AG3 plan D7): agent tokens are minted every 30 minutes per sandbox, so the
//! table grows without bound unless old rows go. [`Identity::prune_tokens`] deletes the tokens
//! that expired more than 24 hours ago, agent tokens, service-account tokens and tickets alike, and
//! the desktop sign-in rows created more than 24 hours ago and the sign-in throttle rows idle for
//! more than 24 hours; a live
//! token, a revoked token that has not yet expired and an account row are never touched.
//!
//! The composition root runs it as a daily job (`identity.tokens.prune`).

use sqlx::query;
use wrapt_core::Ctx;
use wrapt_db::Tx;

use crate::secrets::plus;
use crate::{Identity, IdentityError, SCHEMA};

/// How long after expiry a token is kept (seconds): enough for any audit of a recent incident to
/// still find the row.
const KEEP_SECS: i64 = 24 * 3_600;

/// What one sweep deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PruneReport {
    /// Agent tokens (`identity.agent_token`).
    pub agent_tokens: u64,
    /// Service-account tokens (`identity.service_account_token`).
    pub service_account_tokens: u64,
    /// Single-use gateway tickets (`identity.ticket`).
    pub tickets: u64,
    /// Desktop sign-in codes and tickets (`identity.desktop_login`), by creation time.
    pub desktop_logins: u64,
    /// Sign-in throttle counters idle for more than 24 hours (`identity.auth_throttle`).
    pub auth_throttles: u64,
    /// Password-reset tokens used or expired more than 24 hours ago (`identity.password_reset`).
    pub password_resets: u64,
    /// Magic-link sign-in links used or expired more than 24 hours ago (`identity.magic_link`).
    pub magic_links: u64,
    /// Sign-up confirmations whose link expired (`identity.signup_request`, `unconfirmed`).
    pub signup_requests: u64,
    /// Passkey ceremony state past its five minutes (`identity.passkey_challenge`).
    pub passkey_challenges: u64,
}

impl Identity {
    /// Deletes agent tokens, service-account tokens and tickets expired more than 24 hours ago, and
    /// desktop sign-in rows created more than 24 hours ago.
    /// System only. Safe to run at any time and to repeat.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] (not the system) or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn prune_tokens(&self, cx: &Ctx) -> Result<PruneReport, IdentityError> {
        if !cx.principal().is_system() {
            return Err(IdentityError::Forbidden("only the platform does this"));
        }
        let cutoff = plus(cx.now(), -KEEP_SECS);
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let agent = query!(
            "DELETE FROM identity.agent_token WHERE expires_at < $1",
            cutoff
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let service = query!(
            "DELETE FROM identity.service_account_token WHERE expires_at < $1",
            cutoff
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let tickets = query!("DELETE FROM identity.ticket WHERE expires_at < $1", cutoff)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        // A desktop login row is spent or dead after two minutes; a day keeps it for any audit of
        // a recent incident, like a token.
        let desktop_logins =
            sqlx::query("DELETE FROM identity.desktop_login WHERE created_at < $1")
                .bind(cutoff)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        // A counter nobody has touched for a day is no longer a defence, only a row.
        let auth_throttles =
            sqlx::query("DELETE FROM identity.auth_throttle WHERE updated_at < $1")
                .bind(cutoff)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        // A reset token is dead once it is used or expired; a day later even the audit has no use
        // for the row (the audit trail has the events).
        let password_resets = sqlx::query(
            "DELETE FROM identity.password_reset WHERE used_at < $1 OR expires_at < $1",
        )
        .bind(cutoff)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        // A magic link is dead once it is used or expired; a day later the row has no use.
        let magic_links =
            sqlx::query("DELETE FROM identity.magic_link WHERE used_at < $1 OR expires_at < $1")
                .bind(cutoff)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        // An emailed sign-up link lives 24 hours: a request that was never confirmed goes when it
        // expires, with the address in it (OS6d). `pending` and `denied` rows are the privacy
        // sweeper's (30 days).
        let signup_requests = sqlx::query(
            "DELETE FROM identity.signup_request WHERE status = 'unconfirmed' AND expires_at < $1",
        )
        .bind(cx.now())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        // A link intent lives ten minutes; the login and link starts sweep too (OS6g-2).
        crate::web::sweep_link_logins(&mut tx, cx.now()).await?;
        // A ceremony state is dead after its five minutes; the sweep also removes the abandoned ones.
        let passkey_challenges = self.passkey_challenges().sweep(&mut tx).await?;
        tx.commit().await?;
        Ok(PruneReport {
            agent_tokens: agent,
            service_account_tokens: service,
            tickets,
            desktop_logins,
            auth_throttles,
            password_resets,
            magic_links,
            signup_requests,
            passkey_challenges,
        })
    }
}
