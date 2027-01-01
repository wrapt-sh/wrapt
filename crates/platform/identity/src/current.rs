//! What somebody who was let in earlier may do at this moment.
//!
//! A request is let in once, with a credential. Work for it that takes longer (a plugin that runs
//! as a program of its own answers later) asks again here, without the secret: the credential must
//! still be good and the person still active, and what comes back never reaches further than the
//! credential did.

use uuid::Uuid;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_db::Tx;

use crate::cache::Resolved;
use crate::{Identity, IdentityError, SCHEMA};

impl Identity {
    /// What `held` may do now, read from the database and not from the cache. `None`: nothing any
    /// more, because the session, token or grant ended or the person is no longer active.
    ///
    /// `credential` is the id of the session or token the request came with; an agent carries the
    /// id of its grant itself. Without it only the person is checked, and the limits of `held`
    /// stay. A service account always needs it, and a ticket is not renewed: it opens one thing
    /// once.
    ///
    /// # Errors
    /// A database failure.
    pub async fn current(
        &self,
        held: &Principal,
        credential: Option<Uuid>,
    ) -> Result<Option<Principal>, IdentityError> {
        let user = held.user_id;
        match held.kind {
            PrincipalKind::System => Ok(Some(held.clone())),
            PrincipalKind::Session => {
                if let Some(id) = credential
                    && !self
                        .lives(
                            "SELECT EXISTS (SELECT FROM identity.session WHERE id = $1 \
                             AND user_id = $2 AND revoked_at IS NULL AND expires_at > $3 \
                             AND idle_expires_at > $3)",
                            id,
                            held,
                        )
                        .await?
                {
                    return Ok(None);
                }
                let now = self.principal_for(user, PrincipalKind::Session).await?;
                Ok(now.map(|p| match held.auth_time {
                    Some(at) => p.with_auth_time(at),
                    None => p,
                }))
            }
            PrincipalKind::Pat => {
                if let Some(id) = credential
                    && !self
                        .lives(
                            "SELECT EXISTS (SELECT FROM identity.pat WHERE id = $1 \
                             AND user_id = $2 AND revoked_at IS NULL AND expires_at > $3)",
                            id,
                            held,
                        )
                        .await?
                {
                    return Ok(None);
                }
                // A token's scopes never change after it was made.
                self.pat_principal(user, held.scopes.clone().unwrap_or_default())
                    .await
            }
            PrincipalKind::Agent => {
                let Some(agent) = &held.agent else {
                    return Ok(None);
                };
                Ok(self
                    .live_grant_principal(
                        Some(user),
                        agent.grant_id.as_uuid(),
                        false,
                        self.system_cx().now(),
                    )
                    .await?
                    .ok()
                    .map(|(principal, _)| principal))
            }
            PrincipalKind::ServiceAccount => match credential {
                Some(token) if held.plugin_id.is_some() => {
                    match self.load_plugin_account(None, Some(token)).await {
                        Ok(Resolved::ServiceAccount { principal, .. }) => {
                            Ok(Some(principal.as_ref().clone()))
                        }
                        Ok(_) | Err(IdentityError::Unauthenticated) => Ok(None),
                        Err(error) => Err(error),
                    }
                }
                _ => Ok(None),
            },
            PrincipalKind::Ticket => Ok(None),
        }
    }

    async fn lives(
        &self,
        sql: &'static str,
        credential: Uuid,
        held: &Principal,
    ) -> Result<bool, IdentityError> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let lives = sqlx::query_scalar(sql)
            .bind(credential)
            .bind(held.user_id.as_uuid())
            .bind(cx.now())
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(lives)
    }
}
