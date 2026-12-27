//! Resolution of `hrn_agt_` tokens (ADR-0012 plan D6) and the agent principal of a grant, which
//! the jobs hook (`jobs.rs`) builds the same way.

use std::sync::Arc;

use serde_json::Value;
use sqlx::query_as;
use uuid::Uuid;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, Principal, PrincipalKind, ResourceLimit, Role, Scope,
    ScopeSet, WritePolicies,
};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::agents::{GrantRow, parse_classes};
use crate::cache::{Entry, Resolved};
use crate::secrets::sha256;
use crate::tokens::{agent_token_is_well_formed, parse_scopes};
use crate::{Identity, IdentityError, SCHEMA};

/// The token and its grant, from one statement.
struct AgentAuthRow {
    token_id: Uuid,
    token_expires_at: Timestamp,
    id: Uuid,
    on_behalf_of: Uuid,
    subject_ref: String,
    scopes: Vec<String>,
    data_classes: Vec<String>,
    resource_limit: Option<Value>,
    toolsets: Vec<String>,
    tools: Option<Vec<String>>,
    policies: Value,
    binding: String,
    sandbox_id: Option<String>,
    epoch: i64,
    created_at: Timestamp,
    expires_at: Timestamp,
    revoked_at: Option<Timestamp>,
    revoked_reason: Option<String>,
    project_id: Option<Uuid>,
}

impl AgentAuthRow {
    fn split(self) -> (Uuid, Timestamp, GrantRow) {
        (
            self.token_id,
            self.token_expires_at,
            GrantRow {
                id: self.id,
                on_behalf_of: self.on_behalf_of,
                subject_ref: self.subject_ref,
                scopes: self.scopes,
                data_classes: self.data_classes,
                resource_limit: self.resource_limit,
                toolsets: self.toolsets,
                tools: self.tools,
                policies: self.policies,
                binding: self.binding,
                sandbox_id: self.sandbox_id,
                epoch: self.epoch,
                created_at: self.created_at,
                expires_at: self.expires_at,
                revoked_at: self.revoked_at,
                revoked_reason: self.revoked_reason,
                project_id: self.project_id,
            },
        )
    }
}

impl Identity {
    /// The agent principal of a grant: the user's current principal (active, not the system user,
    /// not a guest) narrowed by the grant's scopes, classes, policies and limit. `None` when the
    /// user cannot act any more.
    pub(crate) async fn agent_principal(
        &self,
        row: &GrantRow,
    ) -> Result<Option<Principal>, IdentityError> {
        let user = UserId::from_uuid(row.on_behalf_of);
        let Some(held) = self.principal_for(user, PrincipalKind::Agent).await? else {
            return Ok(None);
        };
        if held.role == Role::Guest {
            return Ok(None);
        }
        // The agent ceiling: never `secrets`, whatever the row says.
        let classes: Vec<DataClass> = parse_classes(&row.data_classes)?
            .into_iter()
            .filter(|c| *c != DataClass::Secrets)
            .collect();
        let granted: DataClassSet = classes.iter().copied().collect();
        let scopes: ScopeSet = parse_scopes(&row.scopes)?
            .into_iter()
            .filter(|s| matches!(s, Scope::Module { .. } | Scope::Project(_)))
            .chain(classes.into_iter().map(Scope::DataClass))
            .collect();
        let policies: WritePolicies = serde_json::from_value(row.policies.clone())
            .map_err(|_| IdentityError::Internal("malformed write policies in the database"))?;
        let subject = row
            .subject_ref
            .parse()
            .map_err(|_| IdentityError::Internal("malformed subject in the database"))?;
        let mut agent = AgentScope::new(GrantId::from_uuid(row.id), subject, row.expires_at)
            .with_toolsets(row.toolsets.iter().cloned())
            .with_policies(policies)
            .with_tools(row.tools.clone())
            .with_project(row.project_id);
        if let Some(limit) = &row.resource_limit {
            let limit: ResourceLimit = serde_json::from_value(limit.clone())
                .map_err(|_| IdentityError::Internal("malformed resource limit in the database"))?;
            agent = agent.with_resource_limit(limit);
        }
        if let Some(sandbox) = &row.sandbox_id {
            agent = agent.with_sandbox(sandbox.clone());
        }
        let data = held.data_classes.intersection(granted);
        let principal = held
            .with_data_classes(data)
            .with_scopes(scopes)
            .with_agent(agent);
        let principal = self.narrow_to_token_projects(principal).await?;
        Ok(Some(match row.project_id {
            // a bound grant reaches exactly its project: the intersection with what the user and
            // the `prj:` scopes allow, so a `prj:` scope for another project leaves nothing.
            // While isolation is off the principal stays `Unscoped` (nothing is applied).
            Some(project) => {
                let bound = principal.projects.restrict_to(&[project]);
                principal.with_projects(bound)
            }
            None => principal,
        }))
    }

    /// Whether the grant row may act now: unrevoked, unexpired and of the current epoch.
    pub(crate) async fn grant_is_live(
        &self,
        row: &GrantRow,
        now: Timestamp,
    ) -> Result<bool, IdentityError> {
        if row.revoked_at.is_some() || now >= row.expires_at {
            return Ok(false);
        }
        let state = self.agent_epoch().await?;
        Ok(!state.frozen && state.epoch == row.epoch)
    }

    /// Resolves an `hrn_agt_` bearer on the sandbox listener. Every resolution, a cache hit
    /// included, checks the sandbox binding and the epoch (at most 5 seconds old).
    pub(crate) async fn resolve_agent(
        &self,
        token: &str,
        sandbox: Option<&str>,
    ) -> Result<Resolved, IdentityError> {
        let Some(sandbox) = sandbox else {
            return Err(IdentityError::Unauthenticated);
        };
        if !agent_token_is_well_formed(token) {
            return Err(IdentityError::Unauthenticated);
        }
        let hash = sha256(token.as_bytes());
        let cx = self.system_cx();
        let now = cx.now();
        let cached = self
            .cache()
            .get(&hash, now)
            .await
            .filter(|hit| matches!(hit.resolved, Resolved::Agent { .. }));
        let resolved = if let Some(hit) = cached {
            hit.resolved.clone()
        } else {
            self.load_agent(hash, now).await?
        };
        let Resolved::Agent {
            principal,
            epoch,
            grant_id,
            ..
        } = &resolved
        else {
            return Err(IdentityError::Unauthenticated);
        };
        let bound = principal
            .agent
            .as_ref()
            .and_then(|a| a.sandbox.as_deref())
            .is_some_and(|s| s == sandbox);
        let state = self.agent_epoch().await?;
        if state.frozen || state.epoch != i64::from(*epoch) {
            return Err(IdentityError::Unauthenticated);
        }
        if !bound {
            // A live token (grant, epoch and user all current) from a sandbox it is not bound
            // to: refused as always, and reported (ADR-0057 control 14).
            self.token_sandbox_mismatch(*grant_id, principal.user_id, sandbox, now)
                .await;
            return Err(IdentityError::Unauthenticated);
        }
        Ok(resolved)
    }

    async fn load_agent(&self, hash: [u8; 32], now: Timestamp) -> Result<Resolved, IdentityError> {
        let cx = self.system_cx();
        let counter = self.cache().epoch();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let row = query_as!(
            AgentAuthRow,
            r#"SELECT t.id AS token_id, t.expires_at AS token_expires_at,
                      g.id, g.on_behalf_of, g.subject_ref, g.scopes, g.data_classes, g.resource_limit,
                      g.toolsets, g.tools, g.policies, g.binding, g.sandbox_id, g.epoch, g.created_at,
                      g.expires_at, g.revoked_at, g.revoked_reason, g.project_id
               FROM identity.agent_token t JOIN identity.agent_grant g ON g.id = t.grant_id
               WHERE t.token_hash = $1 AND t.revoked_at IS NULL AND g.revoked_at IS NULL"#,
            hash.as_slice()
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let (token_id, token_expires_at, grant) =
            row.ok_or(IdentityError::Unauthenticated)?.split();
        if now >= token_expires_at || !self.grant_is_live(&grant, now).await? {
            return Err(IdentityError::Unauthenticated);
        }
        let principal = self
            .agent_principal(&grant)
            .await?
            .ok_or(IdentityError::Unauthenticated)?;
        let epoch = u32::try_from(grant.epoch).unwrap_or_default();
        let resolved = Resolved::Agent {
            principal: Arc::new(principal),
            grant_id: GrantId::from_uuid(grant.id),
            token_id,
            epoch,
        };
        self.cache()
            .put(
                hash,
                Entry {
                    user: grant.on_behalf_of,
                    epoch: counter,
                    loaded: now,
                    valid_until: token_expires_at.min(grant.expires_at),
                    resolved: resolved.clone(),
                },
            )
            .await;
        Ok(resolved)
    }
}
