//! The token of a service-tier plugin (PL8, amendment A1, ADR-0115).
//!
//! A plugin account is a service account (`identity.service_account`) with a plugin marker, a
//! stored data-class set and a stored project set. Core creates it when an admin installs the
//! plugin and replaces or narrows it on upgrade, rotation, disable and enable; the plugin never
//! names itself in a request. Its token has the prefix `hrn_plg_` and is accepted on the public
//! listener only.
//!
//! The principal it resolves to is [`PrincipalKind::ServiceAccount`] with a plugin marker, the
//! system user as accountable user and the member role, so it never passes an admin check. It is
//! under the agent ceiling (writes are held for review, never applied; no delete, share or
//! admin; never the `secrets` class). Nothing about it is cached: each request reads the account
//! again, so a narrowing or a revocation is effective at once.

use std::fmt;

use sqlx::{query, query_as, query_scalar};
use uuid::Uuid;
use wrapt_authz::require_admin;
use wrapt_core::Ctx;
use wrapt_core::principal::{
    DataClass, DataClassSet, Principal, PrincipalKind, ProjectSet, Role, SYSTEM_USER_ID, Scope,
    ScopeSet,
};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::agents::parse_classes;
use crate::events::IdentityEvent;
use crate::secrets::{plus, random};
use crate::tokens::{PLUGIN_PREFIX, assemble, parse_scopes, pat_hash, plugin_token_is_well_formed};
use crate::{Identity, IdentityError, SCHEMA};

const DAY: i64 = 86_400;
const EXPIRY_DAYS: i64 = 365;
/// How many leading characters of a token identify it (`hrn_plg_` and twelve random ones, so the
/// prefix is unique among every token ever minted): shown in lists and kept next to the
/// credential, a small part of the 43 random characters, never enough to use it.
pub const TOKEN_PREFIX_LEN: usize = 20;

/// What a plugin's token may do: exactly what the admin approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginAccountSpec {
    /// The plugin id.
    pub plugin_id: String,
    /// Module scopes (`tasks:read`). No `plugins:*`, no admin, no `dc:` and no `sandbox` scope.
    pub scopes: Vec<Scope>,
    /// The data classes it may read. `secrets` is refused.
    pub data_classes: Vec<DataClass>,
    /// The projects it reaches while project isolation is on.
    pub projects: Vec<Uuid>,
}

/// A new account and its token. The token is shown once and never stored.
#[derive(Clone, PartialEq, Eq)]
pub struct CreatedPluginAccount {
    /// The account's id.
    pub account_id: Uuid,
    /// The token's id.
    pub token_id: Uuid,
    /// The secret (`hrn_plg_...`).
    pub token: String,
    /// The first characters of the token.
    pub token_prefix: String,
    /// When the token expires.
    pub expires_at: Timestamp,
}

impl fmt::Debug for CreatedPluginAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedPluginAccount")
            .field("account_id", &self.account_id)
            .field("token_id", &self.token_id)
            .field("token_prefix", &self.token_prefix)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl Identity {
    /// The plugin account functions.
    #[must_use]
    pub fn plugin_accounts(&self) -> PluginAccounts<'_> {
        PluginAccounts { identity: self }
    }
}

/// The plugin account functions. The caller is the system or a workspace admin (the plugins
/// service has already required `plugins:admin` of the caller).
#[derive(Debug, Clone, Copy)]
pub struct PluginAccounts<'a> {
    identity: &'a Identity,
}

fn require_manager(cx: &Ctx) -> Result<(), IdentityError> {
    let p = cx.principal();
    if p.is_system() {
        return Ok(());
    }
    require_admin(p)?;
    Ok(())
}

/// The ceiling on what a plugin account may hold.
fn check_spec(spec: &PluginAccountSpec) -> Result<(), IdentityError> {
    if spec.plugin_id.is_empty() || spec.plugin_id.len() > 64 {
        return Err(IdentityError::Invalid(
            "the plugin id is 1 to 64 characters",
        ));
    }
    for scope in &spec.scopes {
        match scope {
            Scope::Module { module, level } => {
                let m = module.as_str();
                if m == "plugins"
                    || m == "sandbox"
                    || matches!(level, wrapt_core::principal::ScopeLevel::Admin)
                {
                    return Err(IdentityError::Invalid(
                        "a plugin token holds no plugins, sandbox or admin scope",
                    ));
                }
            }
            _ => {
                return Err(IdentityError::Invalid(
                    "a plugin token holds module scopes only",
                ));
            }
        }
    }
    if spec.data_classes.contains(&DataClass::Secrets) {
        return Err(IdentityError::Invalid(
            "a plugin token never holds the secrets class",
        ));
    }
    Ok(())
}

fn stored(spec: &PluginAccountSpec) -> (Vec<String>, Vec<String>, Vec<Uuid>) {
    let mut scopes: Vec<Scope> = spec.scopes.clone();
    scopes.sort();
    scopes.dedup();
    let mut classes = spec.data_classes.clone();
    classes.sort();
    classes.dedup();
    let mut projects = spec.projects.clone();
    projects.sort();
    projects.dedup();
    (
        scopes.iter().map(ToString::to_string).collect(),
        classes.iter().map(|c| c.as_str().to_owned()).collect(),
        projects,
    )
}

impl PluginAccounts<'_> {
    /// The principal a plugin holding exactly `spec` has now, the same one its token resolves
    /// to on a request. The webhook delivery uses it to judge what a plugin may be told about
    /// (PL8 A7).
    ///
    /// # Errors
    /// A database failure.
    pub async fn principal_for(
        &self,
        spec: &PluginAccountSpec,
    ) -> Result<Principal, IdentityError> {
        self.identity
            .plugin_principal(
                spec.plugin_id.clone(),
                spec.scopes.clone(),
                spec.data_classes.clone(),
                spec.projects.clone(),
            )
            .await
    }

    /// The person who created the live account of `plugin_id`, the admin who installed the
    /// plugin: the default reviewer of a proposal the plugin files, since the plugin itself acts
    /// as the system user and the system user is no reviewer. `None` when there is no live
    /// account or it was not created by a person.
    ///
    /// # Errors
    /// A database failure.
    pub async fn installing_admin(&self, plugin_id: &str) -> Result<Option<Uuid>, IdentityError> {
        let cx = self.identity.system_cx();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, &cx).await?;
        let who: Option<String> = query_scalar(
            "SELECT created_by->>'user_id' FROM identity.service_account
              WHERE plugin_id = $1 AND revoked_at IS NULL AND created_by->>'type' = 'user'",
        )
        .bind(plugin_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(who.and_then(|w| w.parse().ok()))
    }

    /// Creates the plugin's account and its token, replacing nothing: a live account of the same
    /// plugin is a conflict (revoke it first).
    ///
    /// # Errors
    /// [`IdentityError::Authz`] (not the system or an admin), [`IdentityError::Invalid`] (the
    /// ceiling), [`IdentityError::Conflict`] (a live account of this plugin exists) or a database
    /// failure.
    #[tracing::instrument(skip_all, fields(plugin = %spec.plugin_id))]
    pub async fn create(
        &self,
        cx: &Ctx,
        spec: &PluginAccountSpec,
    ) -> Result<CreatedPluginAccount, IdentityError> {
        require_manager(cx)?;
        check_spec(spec)?;
        let (scopes, classes, projects) = stored(spec);
        let now = cx.now();
        let token = assemble(PLUGIN_PREFIX, random::<32>()?);
        let hash = pat_hash(&token);
        let expires_at = plus(now, EXPIRY_DAYS * DAY);
        let account_id = Uuid::now_v7();
        let token_id = Uuid::now_v7();
        let created_by = serde_json::to_value(cx.actor())
            .map_err(|_| IdentityError::Internal("the actor cannot be stored"))?;
        let name = format!("plugin:{}", spec.plugin_id);
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        // A service account needs one scope at least; a plugin that asks for none still gets a
        // token (it can publish events and use its own data), so the stored list may be empty.
        let inserted = query(
            "INSERT INTO identity.service_account
                 (id, name, scopes, created_at, created_by, plugin_id, data_classes, project_ids)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(account_id)
        .bind(&name)
        .bind(&scopes)
        .bind(now)
        .bind(created_by)
        .bind(&spec.plugin_id)
        .bind(&classes)
        .bind(&projects)
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            let e = IdentityError::from(e);
            return Err(if e.is_unique_violation() {
                IdentityError::Conflict("a live account of this plugin exists")
            } else {
                e
            });
        }
        query(
            "INSERT INTO identity.service_account_token
                 (id, account_id, token_hash, created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(token_id)
        .bind(account_id)
        .bind(hash.as_slice())
        .bind(now)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        self.identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::ServiceAccountCreated {
                    account_id,
                    token_id,
                    scopes: spec.scopes.clone(),
                    expires_at,
                },
            )
            .await?;
        tx.commit().await?;
        let token_prefix = token.chars().take(TOKEN_PREFIX_LEN).collect();
        Ok(CreatedPluginAccount {
            account_id,
            token_id,
            token,
            token_prefix,
            expires_at,
        })
    }

    /// Replaces what a live account holds (a narrowing upgrade keeps the token). Effective on the
    /// next request.
    ///
    /// # Errors
    /// As [`create`](Self::create), plus [`IdentityError::NotFound`] (no live account).
    #[tracing::instrument(skip_all, fields(account_id = %account_id))]
    pub async fn renarrow(
        &self,
        cx: &Ctx,
        account_id: Uuid,
        spec: &PluginAccountSpec,
    ) -> Result<(), IdentityError> {
        require_manager(cx)?;
        check_spec(spec)?;
        let (scopes, classes, projects) = stored(spec);
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        let updated: Option<Uuid> = query_scalar(
            "UPDATE identity.service_account
                SET scopes = $2, data_classes = $3, project_ids = $4
              WHERE id = $1 AND plugin_id = $5 AND revoked_at IS NULL RETURNING id",
        )
        .bind(account_id)
        .bind(&scopes)
        .bind(&classes)
        .bind(&projects)
        .bind(&spec.plugin_id)
        .fetch_optional(&mut *tx)
        .await?;
        if updated.is_none() {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        }
        tx.commit().await?;
        Ok(())
    }

    /// Revokes the account and its tokens at once (a no-op for a revoked or unknown account).
    ///
    /// # Errors
    /// [`IdentityError::Authz`] or a database failure.
    #[tracing::instrument(skip_all, fields(account_id = %account_id))]
    pub async fn revoke(&self, cx: &Ctx, account_id: Uuid) -> Result<(), IdentityError> {
        require_manager(cx)?;
        let now = cx.now();
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        let revoked: Option<Uuid> = query_scalar(
            "UPDATE identity.service_account SET revoked_at = $2
              WHERE id = $1 AND plugin_id IS NOT NULL AND revoked_at IS NULL RETURNING id",
        )
        .bind(account_id)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        if revoked.is_none() {
            tx.rollback().await?;
            return Ok(());
        }
        query(
            "UPDATE identity.service_account_token SET revoked_at = $2
              WHERE account_id = $1 AND revoked_at IS NULL",
        )
        .bind(account_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        self.identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::ServiceAccountRevoked {
                    account_id,
                    reason: "revoked".to_owned(),
                },
            )
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

struct PluginTokenRow {
    token_id: Uuid,
    token_expires_at: Timestamp,
    account_id: Uuid,
    plugin_id: String,
    scopes: Vec<String>,
    data_classes: Vec<String>,
    project_ids: Vec<Uuid>,
}

impl Identity {
    /// The principal of a plugin that holds `scopes`, `classes` and `projects`: module scopes
    /// only, never `secrets`, the system user as accountable user, the member role and the
    /// agent ceiling. While isolation is on it reaches exactly `projects`; while it is off
    /// nothing is applied (the principal stays `Unscoped`). The provider's `off` pairs, restricted to
    /// `projects`, apply while isolation is on (D7), and a project where the plugin itself is off
    /// is dropped from its set.
    async fn plugin_principal(
        &self,
        plugin_id: String,
        scopes: Vec<Scope>,
        classes: Vec<DataClass>,
        projects: Vec<Uuid>,
    ) -> Result<Principal, IdentityError> {
        let mut classes: DataClassSet = classes.into_iter().collect();
        // The agent ceiling: never `secrets`, whatever the row says.
        classes.remove(DataClass::Secrets);
        let scopes: ScopeSet = scopes
            .into_iter()
            .filter(|s| matches!(s, Scope::Module { .. }))
            .chain(classes.iter().map(Scope::DataClass))
            .collect();
        let mut principal =
            Principal::new(SYSTEM_USER_ID, Role::Member, PrincipalKind::ServiceAccount)
                .with_data_classes(classes)
                .with_scopes(scopes)
                .with_plugin(plugin_id.clone());
        if let Some(provider) = self.projects_provider() {
            let view = provider.projects_for(SYSTEM_USER_ID).await?;
            if view.isolation_on {
                // The off pairs of the plugin's own projects only: a plugin token in a project
                // where the plugin (or a core module) is off is refused like a person's.
                let off: Vec<_> = view
                    .off
                    .into_iter()
                    .filter(|o| projects.contains(&o.project))
                    .collect();
                // A project where the plugin itself is off is not reachable at all: core
                // modules check only the resource's module, so keeping it would let the plugin's
                // `tasks:read` through there.
                let projects: Vec<Uuid> = projects
                    .into_iter()
                    .filter(|p| !off.iter().any(|o| o.module == plugin_id && o.project == *p))
                    .collect();
                principal = principal
                    .with_projects(ProjectSet::list(projects))
                    .with_modules_off(off);
            }
        }
        Ok(self.with_sources_off(principal))
    }

    /// Resolves an `hrn_plg_` bearer on the public listener. Every request reads the token and
    /// its account again (nothing is cached), so a revoked token, a revoked account and a
    /// narrowed set take effect at once.
    pub(crate) async fn resolve_plugin_account(
        &self,
        token: &str,
    ) -> Result<crate::cache::Resolved, IdentityError> {
        // A mistyped or retagged token never costs a query.
        if !plugin_token_is_well_formed(token) {
            return Err(IdentityError::Unauthenticated);
        }
        self.load_plugin_account(Some(pat_hash(token)), None).await
    }

    /// The account of a live token, found by the token's hash or by its id.
    pub(crate) async fn load_plugin_account(
        &self,
        hash: Option<[u8; 32]>,
        token: Option<Uuid>,
    ) -> Result<crate::cache::Resolved, IdentityError> {
        let cx = self.system_cx();
        let now = cx.now();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let row: Option<PluginTokenRow> = query_as::<
            _,
            (
                Uuid,
                Timestamp,
                Uuid,
                String,
                Vec<String>,
                Vec<String>,
                Vec<Uuid>,
            ),
        >(
            "SELECT t.id, t.expires_at, a.id, a.plugin_id, a.scopes, a.data_classes, a.project_ids
               FROM identity.service_account_token t
               JOIN identity.service_account a ON a.id = t.account_id
              WHERE (t.token_hash = $1 OR t.id = $2) AND t.revoked_at IS NULL
                AND a.revoked_at IS NULL AND a.plugin_id IS NOT NULL",
        )
        .bind(hash.as_ref().map(<[u8; 32]>::as_slice))
        .bind(token)
        .fetch_optional(&mut *tx)
        .await?
        .map(
            |(
                token_id,
                token_expires_at,
                account_id,
                plugin_id,
                scopes,
                data_classes,
                project_ids,
            )| {
                PluginTokenRow {
                    token_id,
                    token_expires_at,
                    account_id,
                    plugin_id,
                    scopes,
                    data_classes,
                    project_ids,
                }
            },
        );
        tx.rollback().await?;
        let row = row
            .filter(|r| now < r.token_expires_at)
            .ok_or(IdentityError::Unauthenticated)?;
        let principal = self
            .plugin_principal(
                row.plugin_id,
                parse_scopes(&row.scopes)?,
                parse_classes(&row.data_classes)?,
                row.project_ids,
            )
            .await?;
        Ok(crate::cache::Resolved::ServiceAccount {
            principal: std::sync::Arc::new(principal),
            account_id: row.account_id,
            token_id: row.token_id,
        })
    }
}
