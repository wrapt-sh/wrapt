//! Minimal service accounts (AG3 plan D7, ADR-0009 "PATs, CLI login and service accounts"): a
//! named, non-human holder of scopes with `hrn_sat_` tokens of at most a year. The first user is
//! the egress tier, which calls the internal sandbox API (`sandbox:admin`).
//!
//! An account acts as the system user (`Actor::Integration "service_account"`) and holds exactly
//! its scopes and no data class. Only the system or an admin with a recent sign-in creates,
//! lists or revokes; the token is shown once and only its hash is stored.
//!
//! Resolution of the token is in `authn.rs`; the sweep that deletes old tokens is
//! [`Identity::prune_tokens`].

use std::fmt;
use std::sync::Arc;

use serde::Serialize;
use sqlx::{query, query_as, query_scalar};
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, PrincipalKind, Role, SYSTEM_USER_ID, Scope, ScopeSet};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::cache::{Entry, Resolved};
use crate::events::IdentityEvent;
use crate::secrets::{plus, random};
use crate::tokens::{
    SERVICE_ACCOUNT_PREFIX, assemble, is_sandbox_scope, parse_scopes, pat_hash,
    service_account_token_is_well_formed,
};
use crate::{Identity, IdentityError, SCHEMA};

const NAME_MAX: usize = 100;
const MAX_EXPIRY_DAYS: u16 = 365;
const DAY: i64 = 86_400;

/// What [`ServiceAccounts::create`] takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateServiceAccount {
    /// A label, 1 to 100 characters, unique among live accounts.
    pub name: String,
    /// The scopes the account holds: at least one, module scopes only (no `dc:` scope).
    pub scopes: Vec<Scope>,
    /// Days until the first token expires; `None` means 365, which is also the most.
    pub expires_in_days: Option<u16>,
}

/// A new account and its first token. The token is shown once and never stored.
#[derive(Clone, PartialEq, Eq)]
pub struct CreatedServiceAccount {
    /// The account's id.
    pub id: Uuid,
    /// The token's id.
    pub token_id: Uuid,
    /// The secret (`hrn_sat_...`).
    pub token: String,
    /// The label.
    pub name: String,
    /// The scopes, sorted.
    pub scopes: Vec<Scope>,
    /// When the token expires.
    pub expires_at: Timestamp,
}

impl fmt::Debug for CreatedServiceAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedServiceAccount")
            .field("id", &self.id)
            .field("token_id", &self.token_id)
            .field("name", &self.name)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// A live account as listed: metadata only, never a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceAccountSummary {
    /// The account's id.
    pub id: Uuid,
    /// The label.
    pub name: String,
    /// The scopes, sorted.
    pub scopes: Vec<Scope>,
    /// When it was created.
    pub created_at: Timestamp,
    /// The latest expiry among its live tokens; `None` when it has none.
    pub token_expires_at: Option<Timestamp>,
}

impl Identity {
    /// The service account functions.
    #[must_use]
    pub fn service_accounts(&self) -> ServiceAccounts<'_> {
        ServiceAccounts { identity: self }
    }
}

/// The service account functions.
#[derive(Debug, Clone, Copy)]
pub struct ServiceAccounts<'a> {
    identity: &'a Identity,
}

/// The system, or an admin with a recent sign-in.
fn require_manager(cx: &Ctx) -> Result<(), IdentityError> {
    let p = cx.principal();
    if p.is_system() {
        return Ok(());
    }
    require_admin(p)?;
    require_step_up(p, cx.now())?;
    Ok(())
}

struct AccountRow {
    id: Uuid,
    name: String,
    scopes: Vec<String>,
    created_at: Timestamp,
    token_expires_at: Option<Timestamp>,
}

impl ServiceAccounts<'_> {
    /// The name of the live account that owns the live service-account token `token_id` (the
    /// `credential_id` of a service-account request), or `None` for an unknown or revoked token
    /// or account. The name is how the static `[threads] control_plane_accounts` list identifies
    /// an account: it is unique among live accounts and chosen by the admin who created it. System
    /// only: it serves the internal routes' guards, which run under a system context.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] (not the system) or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn name_of_token(
        &self,
        cx: &Ctx,
        token_id: Uuid,
    ) -> Result<Option<String>, IdentityError> {
        if !cx.principal().is_system() {
            return Err(IdentityError::Forbidden("only the platform does this"));
        }
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        let name: Option<String> = sqlx::query_scalar(
            "SELECT a.name FROM identity.service_account_token t
             JOIN identity.service_account a ON a.id = t.account_id
             WHERE t.id = $1 AND t.revoked_at IS NULL AND t.expires_at > $2
               AND a.revoked_at IS NULL",
        )
        .bind(token_id)
        .bind(cx.now())
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(name)
    }

    /// The id and name of the live account that owns the live service-account token `token_id`,
    /// or `None` for an unknown, revoked or expired token or a revoked account. System only; it
    /// serves guards that accept an account by its id (the managed local runner).
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] (not the system) or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn account_of_token(
        &self,
        cx: &Ctx,
        token_id: Uuid,
    ) -> Result<Option<(Uuid, String)>, IdentityError> {
        if !cx.principal().is_system() {
            return Err(IdentityError::Forbidden("only the platform does this"));
        }
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        let found: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT a.id, a.name FROM identity.service_account_token t
             JOIN identity.service_account a ON a.id = t.account_id
             WHERE t.id = $1 AND t.revoked_at IS NULL AND t.expires_at > $2
               AND a.revoked_at IS NULL",
        )
        .bind(token_id)
        .bind(cx.now())
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(found)
    }

    /// Issues a new token for the live account `id` and revokes its earlier tokens, in one
    /// transaction: afterwards exactly the new token works. The new token expires in 365 days.
    /// System only (the supervisor of the managed local runner issues a fresh token at each
    /// start); an admin goes through [`create`](Self::create) and [`revoke`](Self::revoke).
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] (not the system), [`IdentityError::NotFound`] (no live
    /// account with this id) or a database failure.
    #[tracing::instrument(skip_all, fields(account_id = %id))]
    pub async fn issue_replacing(
        &self,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<CreatedServiceAccount, IdentityError> {
        let identity = self.identity;
        if !cx.principal().is_system() {
            return Err(IdentityError::Forbidden("only the platform does this"));
        }
        let now = cx.now();
        let token = assemble(SERVICE_ACCOUNT_PREFIX, random::<32>()?);
        let hash = pat_hash(&token);
        let expires_at = plus(now, i64::from(MAX_EXPIRY_DAYS) * DAY);
        let token_id = Uuid::now_v7();

        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        // The row lock serializes two issues for one account.
        let account: Option<(String, Vec<String>)> = sqlx::query_as(
            "SELECT name, scopes FROM identity.service_account
             WHERE id = $1 AND revoked_at IS NULL FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((name, stored)) = account else {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        };
        let scopes = parse_scopes(&stored)?;
        query!(
            "UPDATE identity.service_account_token SET revoked_at = $2
             WHERE account_id = $1 AND revoked_at IS NULL",
            id,
            now
        )
        .execute(&mut *tx)
        .await?;
        query!(
            "INSERT INTO identity.service_account_token (id, account_id, token_hash, created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
            token_id,
            id,
            hash.as_slice(),
            now,
            expires_at
        )
        .execute(&mut *tx)
        .await?;
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::ServiceAccountCreated {
                    account_id: id,
                    token_id,
                    scopes: scopes.clone(),
                    expires_at,
                },
            )
            .await?;
        tx.commit().await?;
        // Service-account credentials are all cached under the system user.
        identity.evict_user(SYSTEM_USER_ID);
        Ok(CreatedServiceAccount {
            id,
            token_id,
            token,
            name,
            scopes,
            expires_at,
        })
    }

    /// Creates an account and its first token.
    ///
    /// # Errors
    /// [`IdentityError::Authz`] (not the system or an admin with a recent sign-in),
    /// [`IdentityError::Invalid`] (name, scopes, expiry), [`IdentityError::Conflict`] (a live
    /// account has the name) or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn create(
        &self,
        cx: &Ctx,
        request: CreateServiceAccount,
    ) -> Result<CreatedServiceAccount, IdentityError> {
        let identity = self.identity;
        require_manager(cx)?;
        let name = request.name.trim().to_owned();
        if name.is_empty() || name.chars().count() > NAME_MAX {
            return Err(IdentityError::Invalid(
                "the name must be between 1 and 100 characters",
            ));
        }
        let days = request.expires_in_days.unwrap_or(MAX_EXPIRY_DAYS);
        if days == 0 || days > MAX_EXPIRY_DAYS {
            return Err(IdentityError::Invalid(
                "the expiry must be between 1 and 365 days",
            ));
        }
        let mut scopes = request.scopes;
        scopes.sort();
        scopes.dedup();
        if scopes.is_empty() {
            return Err(IdentityError::Invalid(
                "a service account needs at least one scope",
            ));
        }
        if scopes.iter().any(|s| matches!(s, Scope::DataClass(_))) {
            return Err(IdentityError::Invalid(
                "a service account holds no data class",
            ));
        }
        crate::tokens::refuse_directory_scopes(&scopes)?;
        if scopes.iter().any(is_sandbox_scope) && scopes.len() > 1 {
            return Err(IdentityError::Invalid(
                "a sandbox scope must be the account's only scope",
            ));
        }
        let stored: Vec<String> = scopes.iter().map(ToString::to_string).collect();
        let now = cx.now();
        let token = assemble(SERVICE_ACCOUNT_PREFIX, random::<32>()?);
        let hash = pat_hash(&token);
        let expires_at = plus(now, i64::from(days) * DAY);
        let account_id = Uuid::now_v7();
        let token_id = Uuid::now_v7();
        let created_by = serde_json::to_value(cx.actor())
            .map_err(|_| IdentityError::Internal("the actor cannot be stored"))?;

        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let inserted = query!(
            "INSERT INTO identity.service_account (id, name, scopes, created_at, created_by)
             VALUES ($1, $2, $3, $4, $5)",
            account_id,
            name,
            &stored,
            now,
            created_by
        )
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            let e = IdentityError::from(e);
            return Err(if e.is_unique_violation() {
                IdentityError::Conflict("a service account with this name exists")
            } else {
                e
            });
        }
        query!(
            "INSERT INTO identity.service_account_token (id, account_id, token_hash, created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
            token_id,
            account_id,
            hash.as_slice(),
            now,
            expires_at
        )
        .execute(&mut *tx)
        .await?;
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::ServiceAccountCreated {
                    account_id,
                    token_id,
                    scopes: scopes.clone(),
                    expires_at,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(CreatedServiceAccount {
            id: account_id,
            token_id,
            token,
            name,
            scopes,
            expires_at,
        })
    }

    /// The live accounts, oldest first. Metadata only.
    ///
    /// # Errors
    /// [`IdentityError::Authz`] or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn list(&self, cx: &Ctx) -> Result<Vec<ServiceAccountSummary>, IdentityError> {
        require_manager(cx)?;
        let now = cx.now();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        let rows = sqlx::query_as!(
            AccountRow,
            r#"SELECT a.id, a.name, a.scopes, a.created_at,
                      (SELECT max(t.expires_at) FROM identity.service_account_token t
                       WHERE t.account_id = a.id AND t.revoked_at IS NULL AND t.expires_at > $1)
                          AS token_expires_at
               FROM identity.service_account a WHERE a.revoked_at IS NULL
               ORDER BY a.created_at, a.id"#,
            now
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.into_iter()
            .map(|r| {
                Ok(ServiceAccountSummary {
                    id: r.id,
                    name: r.name,
                    scopes: parse_scopes(&r.scopes)?,
                    created_at: r.created_at,
                    token_expires_at: r.token_expires_at,
                })
            })
            .collect()
    }

    /// Revokes every live token of the live account `id` and keeps the account, so a later
    /// [`issue_replacing`](Self::issue_replacing) gives it a token again. System only (the
    /// supervisor of the managed local runner, once its controller is gone). Revoking when no
    /// token is live changes nothing.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] (not the system), [`IdentityError::NotFound`] (no live
    /// account with this id) or a database failure.
    #[tracing::instrument(skip_all, fields(account_id = %id))]
    pub async fn revoke_tokens(&self, cx: &Ctx, id: Uuid) -> Result<(), IdentityError> {
        let identity = self.identity;
        if !cx.principal().is_system() {
            return Err(IdentityError::Forbidden("only the platform does this"));
        }
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM identity.service_account
             WHERE id = $1 AND revoked_at IS NULL)",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if !live {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        }
        sqlx::query(
            "UPDATE identity.service_account_token SET revoked_at = $2
             WHERE account_id = $1 AND revoked_at IS NULL",
        )
        .bind(id)
        .bind(cx.now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        // Service-account credentials are all cached under the system user.
        identity.evict_user(wrapt_core::principal::SYSTEM_USER_ID);
        Ok(())
    }

    /// Revokes an account and its tokens at once. Revoking a revoked account is a no-op.
    ///
    /// # Errors
    /// [`IdentityError::Authz`], [`IdentityError::NotFound`] (no such account) or a database
    /// failure.
    #[tracing::instrument(skip_all, fields(account_id = %id))]
    pub async fn revoke(&self, cx: &Ctx, id: Uuid) -> Result<(), IdentityError> {
        let identity = self.identity;
        require_manager(cx)?;
        let now = cx.now();
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let revoked = query_scalar!(
            "UPDATE identity.service_account SET revoked_at = $2
             WHERE id = $1 AND revoked_at IS NULL RETURNING id",
            id,
            now
        )
        .fetch_optional(&mut *tx)
        .await?;
        if revoked.is_none() {
            let exists = query_scalar!(
                r#"SELECT EXISTS (SELECT 1 FROM identity.service_account WHERE id = $1) AS "exists!""#,
                id
            )
            .fetch_one(&mut *tx)
            .await?;
            tx.rollback().await?;
            return if exists {
                Ok(())
            } else {
                Err(IdentityError::NotFound)
            };
        }
        query!(
            "UPDATE identity.service_account_token SET revoked_at = $2
             WHERE account_id = $1 AND revoked_at IS NULL",
            id,
            now
        )
        .execute(&mut *tx)
        .await?;
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::ServiceAccountRevoked {
                    account_id: id,
                    reason: "revoked".to_owned(),
                },
            )
            .await?;
        tx.commit().await?;
        // Service-account credentials are all cached under the system user.
        identity.evict_user(wrapt_core::principal::SYSTEM_USER_ID);
        Ok(())
    }
}

struct TokenRow {
    token_id: Uuid,
    token_expires_at: Timestamp,
    account_id: Uuid,
    scopes: Vec<String>,
}

impl Identity {
    /// Resolves an `hrn_sat_` bearer on the sandbox listener: the token and its account must be
    /// live. The principal is the system user as a `ServiceAccount` holding exactly the account's
    /// scopes and no data class; its role is `member`, so it can never pass an admin check.
    pub(crate) async fn resolve_service_account(
        &self,
        token: &str,
    ) -> Result<Resolved, IdentityError> {
        // A mistyped or retagged token never costs a query.
        if !service_account_token_is_well_formed(token) {
            return Err(IdentityError::Unauthenticated);
        }
        let hash = pat_hash(token);
        let cx = self.system_cx();
        let now = cx.now();
        if let Some(hit) = self.cache().get(&hash, now).await
            && matches!(hit.resolved, Resolved::ServiceAccount { .. })
        {
            return Ok(hit.resolved.clone());
        }
        let counter = self.cache().epoch();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let row = query_as!(
            TokenRow,
            r#"SELECT t.id AS token_id, t.expires_at AS token_expires_at, a.id AS account_id, a.scopes
               FROM identity.service_account_token t
               JOIN identity.service_account a ON a.id = t.account_id
               WHERE t.token_hash = $1 AND t.revoked_at IS NULL AND a.revoked_at IS NULL"#,
            hash.as_slice()
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let row = row
            .filter(|r| now < r.token_expires_at)
            .ok_or(IdentityError::Unauthenticated)?;
        let scopes: ScopeSet = parse_scopes(&row.scopes)?
            .into_iter()
            .filter(|s| matches!(s, Scope::Module { .. }))
            .collect();
        let principal = Principal::new(SYSTEM_USER_ID, Role::Member, PrincipalKind::ServiceAccount)
            .with_scopes(scopes);
        let resolved = Resolved::ServiceAccount {
            principal: Arc::new(principal),
            account_id: row.account_id,
            token_id: row.token_id,
        };
        self.cache()
            .put(
                hash,
                Entry {
                    user: SYSTEM_USER_ID.as_uuid(),
                    epoch: counter,
                    loaded: now,
                    valid_until: row.token_expires_at,
                    resolved: resolved.clone(),
                },
            )
            .await;
        Ok(resolved)
    }
}
