//! Agent grants (ADR-0009 agent grants and broker, ADR-0012 plan D5): issue in the caller's
//! transaction, revoke, mint tokens, the sandbox session for the broker, and the global freeze.
//!
//! Locks: `issue` takes the user's row `FOR SHARE` (as PAT creation does), which conflicts with the
//! `FOR NO KEY UPDATE` that `set_role` and `set_status` hold while they revoke the user's
//! credentials. `revoke` and `mint_token` lock the grant row (`FOR UPDATE` and `FOR SHARE`), so a
//! token minted concurrently with a revoke is revoked by it or not minted.

use std::fmt;

use serde_json::Value;
use sqlx::{query, query_as, query_scalar};
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{DataClass, PrincipalKind, ResourceLimit, Role, Scope, WritePolicies};
use wrapt_core::refs::Ref;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::epoch::{self, EpochState};
use crate::events::IdentityEvent;
use crate::secrets::{plus, random, sha256};
use crate::tokens::{AGENT_PREFIX, assemble, parse_scopes};
use crate::{Identity, IdentityError, SCHEMA};

/// How long an agent token lives (ADR-0009 lifetimes).
const TOKEN_TTL_SECS: i64 = 30 * 60;
/// The longest a grant may live.
const MAX_GRANT_SECS: i64 = 7 * 24 * 3_600;
const REASON_MAX: usize = 1_000;
const SANDBOX_ID_MAX: usize = 128;

/// What a grant is bound to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding {
    /// A sandbox (`sandbox_id` names it).
    Sandbox,
    /// A probe: needs a service account owner, so [`AgentGrants::issue`] refuses it for now.
    Probe,
    /// Held in the worker for a Loops run (AG7 D3): no sandbox id, never a bearer token (minting
    /// refuses it); used through [`Identity::worker_context`] or as a job actor.
    Worker,
}

impl Binding {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Sandbox => "sandbox",
            Self::Probe => "probe",
            Self::Worker => "worker",
        }
    }

    fn parse(s: &str) -> Result<Self, IdentityError> {
        match s {
            "sandbox" => Ok(Self::Sandbox),
            "probe" => Ok(Self::Probe),
            "worker" => Ok(Self::Worker),
            _ => Err(IdentityError::Internal("unknown binding in the database")),
        }
    }
}

/// What [`AgentGrants::issue`] takes.
#[derive(Debug, Clone, PartialEq)]
pub struct NewAgentGrant {
    /// The user the agent acts for.
    pub on_behalf_of: UserId,
    /// The thread or loop-run reference.
    pub subject: Ref,
    /// Module scopes only (`dc:` scopes come from `data_classes`).
    pub scopes: Vec<Scope>,
    /// The data classes the agent may see, within the user's own (never `secrets`).
    pub data_classes: Vec<DataClass>,
    /// Optional entity limit; the issuing module resolves its refs to ids.
    pub resource_limit: Option<ResourceLimit>,
    /// Toolset ids (see `TOOLSET_IDS`).
    pub toolsets: Vec<String>,
    /// An exact tool list (`toolset:<id>`, `tool:<name>`); `None` means no list (AG6d D7).
    pub tools: Option<Vec<String>>,
    /// ADR-0009's write policies; stored as given, guards included.
    pub policies: Value,
    /// What the grant is bound to.
    pub binding: Binding,
    /// The sandbox (required for [`Binding::Sandbox`]).
    pub sandbox_id: Option<String>,
    /// When the grant expires: after now, at most 7 days ahead.
    pub expires_at: Timestamp,
    /// The project the grant is bound to (ADR-0112 "Agents and tokens"), if any. The agent then
    /// reaches exactly that project and nothing else; the user must be a member of it (a workspace
    /// admin may bind any). Brokers that do not bind a project pass `None`.
    pub project_id: Option<Uuid>,
}

/// What [`AgentGrants::amend`] replaces on a live grant. Everything else (subject, sandbox,
/// resource limit, binding, epoch, creation time) stays.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentAmendment {
    /// Module scopes only, as in [`NewAgentGrant::scopes`].
    pub scopes: Vec<Scope>,
    /// The data classes the agent may see (never `secrets`).
    pub data_classes: Vec<DataClass>,
    /// Toolset ids (see `TOOLSET_IDS`).
    pub toolsets: Vec<String>,
    /// ADR-0009's write policies.
    pub policies: Value,
    /// The new expiry: after now and at most 7 days after the grant was **created**.
    pub expires_at: Timestamp,
}

/// The access part of an amendment: scopes, data classes, toolsets and policies.
type AccessChange = (Vec<Scope>, Vec<DataClass>, Vec<String>, Value);

/// A grant as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentGrant {
    /// The grant.
    pub id: GrantId,
    /// The user the agent acts for.
    pub on_behalf_of: UserId,
    /// The thread or loop-run reference.
    pub subject: Ref,
    /// Module scopes.
    pub scopes: Vec<Scope>,
    /// Data classes.
    pub data_classes: Vec<DataClass>,
    /// The entity limit.
    pub resource_limit: Option<ResourceLimit>,
    /// Toolset ids.
    pub toolsets: Vec<String>,
    /// The exact tool list, if any.
    pub tools: Option<Vec<String>>,
    /// The write policies as stored.
    pub policies: Value,
    /// The binding.
    pub binding: Binding,
    /// The sandbox.
    pub sandbox_id: Option<String>,
    /// The agent epoch it was issued in.
    pub epoch: u32,
    /// When it was issued.
    pub created_at: Timestamp,
    /// When it expires.
    pub expires_at: Timestamp,
    /// When it was revoked.
    pub revoked_at: Option<Timestamp>,
    /// Why.
    pub revoked_reason: Option<String>,
    /// The project the grant is bound to, if any.
    pub project_id: Option<Uuid>,
}

impl AgentGrant {
    /// The actor of the agent this grant belongs to: the user it acts for, the thread, loop run or
    /// Ask turn by the reference (`TH-` is a thread, an `ask:` external ref an Ask turn,
    /// ADR-0129; [`AgentKind::of_subject`]), the grant, provider `unknown`. The same actor an agent
    /// token resolves to.
    #[must_use]
    pub fn actor(&self) -> Actor {
        Actor::Agent {
            user_id: self.on_behalf_of,
            agent: AgentInfo {
                kind: AgentKind::of_subject(&self.subject),
                reference: self.subject.clone(),
                grant_id: self.id,
                provider: "unknown".to_owned(),
            },
        }
    }
}

/// A minted token. The secret is shown once and never stored.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentToken {
    /// The secret (`hrn_agt_...`).
    pub token: String,
    /// The token's id.
    pub token_id: Uuid,
    /// When it expires.
    pub expires_at: Timestamp,
    /// The agent epoch.
    pub epoch: u32,
}

impl fmt::Debug for AgentToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentToken")
            .field("token_id", &self.token_id)
            .field("expires_at", &self.expires_at)
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

/// What the broker gets for a sandbox.
#[derive(Clone, PartialEq)]
pub struct SandboxSession {
    /// The secret token.
    pub token: String,
    /// The token's id.
    pub token_id: Uuid,
    /// When the token expires.
    pub expires_at: Timestamp,
    /// The agent epoch.
    pub epoch: u32,
    /// The sandbox.
    pub sandbox: String,
    /// The write policies as stored.
    pub policies: Value,
    /// Toolset ids.
    pub toolsets: Vec<String>,
    /// The exact tool list, if any.
    pub tools: Option<Vec<String>>,
    /// The grant.
    pub grant_id: GrantId,
    /// The thread or loop-run reference the grant is for.
    pub subject: String,
}

impl fmt::Debug for SandboxSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SandboxSession")
            .field("token_id", &self.token_id)
            .field("expires_at", &self.expires_at)
            .field("epoch", &self.epoch)
            .field("sandbox", &self.sandbox)
            .field("grant_id", &self.grant_id)
            .finish_non_exhaustive()
    }
}

/// The agent epoch and the freeze flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentEpoch {
    /// The epoch every live grant must carry.
    pub epoch: u32,
    /// Whether agents are frozen.
    pub frozen: bool,
}

impl From<EpochState> for AgentEpoch {
    fn from(s: EpochState) -> Self {
        Self {
            epoch: u32::try_from(s.epoch).unwrap_or_default(),
            frozen: s.frozen,
        }
    }
}

/// A grant row; shared by resolution, the job hook and the broker.
pub(crate) struct GrantRow {
    pub id: Uuid,
    pub on_behalf_of: Uuid,
    pub subject_ref: String,
    pub scopes: Vec<String>,
    pub data_classes: Vec<String>,
    pub resource_limit: Option<Value>,
    pub toolsets: Vec<String>,
    pub tools: Option<Vec<String>>,
    pub policies: Value,
    pub binding: String,
    pub sandbox_id: Option<String>,
    pub epoch: i64,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
    pub revoked_reason: Option<String>,
    pub project_id: Option<Uuid>,
}

impl GrantRow {
    pub fn into_grant(self) -> Result<AgentGrant, IdentityError> {
        Ok(AgentGrant {
            id: GrantId::from_uuid(self.id),
            on_behalf_of: UserId::from_uuid(self.on_behalf_of),
            subject: self
                .subject_ref
                .parse()
                .map_err(|_| IdentityError::Internal("unknown subject in the database"))?,
            scopes: parse_scopes(&self.scopes)?,
            data_classes: parse_classes(&self.data_classes)?,
            resource_limit: self
                .resource_limit
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| IdentityError::Internal("malformed resource limit in the database"))?,
            toolsets: self.toolsets,
            tools: self.tools,
            policies: self.policies,
            binding: Binding::parse(&self.binding)?,
            sandbox_id: self.sandbox_id,
            epoch: u32::try_from(self.epoch).unwrap_or_default(),
            created_at: self.created_at,
            expires_at: self.expires_at,
            revoked_at: self.revoked_at,
            revoked_reason: self.revoked_reason,
            project_id: self.project_id,
        })
    }
}

pub(crate) fn parse_classes(stored: &[String]) -> Result<Vec<DataClass>, IdentityError> {
    stored
        .iter()
        .map(|s| {
            s.parse()
                .map_err(|_| IdentityError::Internal("unknown data class in the database"))
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Lock {
    None,
    Share,
    Update,
}

/// `GrantRow` by id, optionally locking it.
pub(crate) async fn load_grant(
    tx: &mut Tx,
    id: Uuid,
    lock: Lock,
) -> Result<Option<GrantRow>, IdentityError> {
    let row = match lock {
        Lock::None => query_as!(
            GrantRow,
            r#"SELECT id, on_behalf_of, subject_ref, scopes, data_classes, resource_limit, toolsets, tools,
                          policies, binding, sandbox_id, epoch, created_at, expires_at, revoked_at,
                          revoked_reason, project_id
                   FROM identity.agent_grant WHERE id = $1"#,
            id
        )
        .fetch_optional(&mut **tx)
        .await?,
        Lock::Share => query_as!(
            GrantRow,
            r#"SELECT id, on_behalf_of, subject_ref, scopes, data_classes, resource_limit, toolsets, tools,
                          policies, binding, sandbox_id, epoch, created_at, expires_at, revoked_at,
                          revoked_reason, project_id
                   FROM identity.agent_grant WHERE id = $1 FOR SHARE"#,
            id
        )
        .fetch_optional(&mut **tx)
        .await?,
        Lock::Update => query_as!(
            GrantRow,
            r#"SELECT id, on_behalf_of, subject_ref, scopes, data_classes, resource_limit, toolsets, tools,
                          policies, binding, sandbox_id, epoch, created_at, expires_at, revoked_at,
                          revoked_reason, project_id
                   FROM identity.agent_grant WHERE id = $1 FOR UPDATE"#,
            id
        )
        .fetch_optional(&mut **tx)
        .await?,
    };
    Ok(row)
}

fn check_reason(reason: &str) -> Result<&str, IdentityError> {
    let reason = reason.trim();
    if reason.is_empty() || reason.chars().count() > REASON_MAX {
        return Err(IdentityError::Invalid(
            "the reason must be between 1 and 1000 characters",
        ));
    }
    Ok(reason)
}

pub(crate) fn valid_sandbox_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= SANDBOX_ID_MAX
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// Whether `cx` is a human credential of `user`: a session or a personal access token.
fn is_user_credential(cx: &Ctx, user: UserId) -> bool {
    let p = cx.principal();
    p.user_id == user
        && p.agent.is_none()
        && matches!(p.kind, PrincipalKind::Session | PrincipalKind::Pat)
}

impl Identity {
    /// The agent grant functions.
    #[must_use]
    pub fn agent_grants(&self) -> AgentGrants<'_> {
        AgentGrants { identity: self }
    }

    /// Revokes every live grant of `user` and their tokens inside `tx`, with events. The caller
    /// holds the user's row lock.
    pub(crate) async fn revoke_agent_grants_of(
        &self,
        tx: &mut Tx,
        user: UserId,
        reason: &str,
        now: Timestamp,
    ) -> Result<(), IdentityError> {
        let grants = query_scalar!(
            "UPDATE identity.agent_grant SET revoked_at = $2, revoked_reason = $3
             WHERE on_behalf_of = $1 AND revoked_at IS NULL RETURNING id",
            user.as_uuid(),
            now,
            reason
        )
        .fetch_all(&mut **tx)
        .await?;
        if grants.is_empty() {
            return Ok(());
        }
        query!(
            "UPDATE identity.agent_token SET revoked_at = $2
             WHERE grant_id = ANY($1) AND revoked_at IS NULL",
            &grants,
            now
        )
        .execute(&mut **tx)
        .await?;
        for id in grants {
            self.sink()
                .record(
                    tx,
                    IdentityEvent::AgentGrantRevoked {
                        grant_id: GrantId::from_uuid(id),
                        user_id: user,
                        reason: reason.to_owned(),
                    },
                )
                .await?;
        }
        Ok(())
    }
}

/// The agent grant service functions.
#[derive(Debug, Clone, Copy)]
pub struct AgentGrants<'a> {
    identity: &'a Identity,
}

fn parse_policies(policies: &Value) -> Result<(), IdentityError> {
    serde_json::from_value::<WritePolicies>(policies.clone())
        .map(drop)
        .map_err(|_| IdentityError::Invalid("the write policies are not valid"))
}

/// What `issue` and `amend` check alike: the scopes, classes, toolsets and policies.
fn validate_access(
    scopes: &[Scope],
    data_classes: &[DataClass],
    toolsets: &[String],
    policies: &Value,
) -> Result<(), IdentityError> {
    if data_classes.contains(&DataClass::Secrets) {
        return Err(IdentityError::Forbidden(
            "an agent never holds the secrets class",
        ));
    }
    if scopes.iter().any(crate::tokens::is_sandbox_scope) {
        return Err(IdentityError::Invalid(
            "sandbox scopes belong to service accounts, not agent grants",
        ));
    }
    crate::tokens::refuse_directory_scopes(scopes)?;
    if scopes.iter().any(|s| matches!(s, Scope::DataClass(_))) {
        return Err(IdentityError::Invalid(
            "a grant's scopes are module scopes; classes go in data_classes",
        ));
    }
    if toolsets
        .iter()
        .any(|t| !wrapt_core::agent::is_known_toolset(t))
    {
        return Err(IdentityError::Invalid("unknown toolset"));
    }
    parse_policies(policies)
}

/// The expiry rule: after `now`, at most 7 days after `created_at`.
fn validate_expiry(
    expires_at: Timestamp,
    now: Timestamp,
    created_at: Timestamp,
) -> Result<(), IdentityError> {
    if expires_at <= now || expires_at > plus(created_at, MAX_GRANT_SECS) {
        return Err(IdentityError::Invalid(
            "the expiry must be after now and at most 7 days after the grant was created",
        ));
    }
    Ok(())
}

fn validate(new: &NewAgentGrant, now: Timestamp) -> Result<(), IdentityError> {
    match new.binding {
        Binding::Probe => {
            return Err(IdentityError::Invalid(
                "a probe grant needs a service account",
            ));
        }
        Binding::Sandbox => {
            if !new.sandbox_id.as_deref().is_some_and(valid_sandbox_id) {
                return Err(IdentityError::Invalid("a sandbox grant needs a sandbox id"));
            }
        }
        Binding::Worker => {
            if new.sandbox_id.is_some() {
                return Err(IdentityError::Invalid("a worker grant has no sandbox id"));
            }
        }
    }
    validate_access(&new.scopes, &new.data_classes, &new.toolsets, &new.policies)?;
    if let Some(limit) = &new.resource_limit
        && (limit.is_empty()
            || limit.entities().any(|e| {
                e.module
                    .as_str()
                    .parse::<wrapt_core::principal::ModuleName>()
                    .is_err()
            }))
    {
        return Err(IdentityError::Invalid(
            "the resource limit must name entities of known modules",
        ));
    }
    validate_expiry(new.expires_at, now, now)
}

impl AgentGrants<'_> {
    /// Issues a grant in the caller's transaction `tx` (so it commits with the thread or loop run
    /// that needs it). The caller is the on-behalf-of user (a session or a personal access
    /// token) or the system; an agent never issues. The user's row is locked `FOR SHARE` first
    /// and held until `tx` ends, so a suspension or downgrade that starts meanwhile waits and then
    /// revokes this grant too, and one that is running makes this call wait and refuse.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] (another caller, an agent, an inactive, system or guest user,
    /// `secrets`), [`IdentityError::NotFound`] (no such user), [`IdentityError::Conflict`]
    /// (frozen; the sandbox has a live grant), [`IdentityError::Invalid`] (probe, no sandbox id,
    /// scopes, toolsets, policies, limit, expiry) or a database failure. After an error the
    /// caller rolls back.
    #[tracing::instrument(skip_all, fields(user_id = %new.on_behalf_of))]
    pub async fn issue(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        new: NewAgentGrant,
    ) -> Result<AgentGrant, IdentityError> {
        let identity = self.identity;
        if !(cx.principal().is_system() || is_user_credential(cx, new.on_behalf_of)) {
            return Err(IdentityError::Forbidden(
                "a grant is issued by the user or the system",
            ));
        }
        let user = query!(
            r#"SELECT role, status, is_system FROM identity."user" WHERE id = $1 FOR SHARE"#,
            new.on_behalf_of.as_uuid()
        )
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(IdentityError::NotFound)?;
        if user.is_system || user.status != "active" {
            return Err(IdentityError::Forbidden(
                "the user cannot hold agent grants",
            ));
        }
        if user.role.parse::<Role>() == Ok(Role::Guest) {
            return Err(IdentityError::Forbidden("a guest cannot hold agent grants"));
        }
        // No credential is issued to a person the first-run gate still holds (ADR-0109 §4).
        let not_onboarded: bool =
            sqlx::query_scalar(r#"SELECT onboarded_at IS NULL FROM identity."user" WHERE id = $1"#)
                .bind(new.on_behalf_of.as_uuid())
                .fetch_one(&mut **tx)
                .await?;
        if not_onboarded {
            return Err(IdentityError::OnboardingRequired);
        }
        let now = cx.now();
        validate(&new, now)?;
        if let Some(project) = new.project_id {
            self.identity
                .check_project_member(
                    new.on_behalf_of,
                    project,
                    user.role.parse::<Role>() == Ok(Role::Admin),
                )
                .await?;
        }
        let state = epoch::read(tx).await?;
        if state.frozen {
            return Err(IdentityError::Conflict("agents are frozen"));
        }
        let sandbox_id = new.sandbox_id.as_deref();
        // An expired grant nobody revoked would hold the unique index: revoke it first.
        let lapsed = query!(
            "UPDATE identity.agent_grant SET revoked_at = $2, revoked_reason = 'expired'
             WHERE sandbox_id = $1 AND revoked_at IS NULL AND expires_at <= $2
             RETURNING id, on_behalf_of",
            sandbox_id,
            now
        )
        .fetch_all(&mut **tx)
        .await?;
        if !lapsed.is_empty() {
            let ids: Vec<Uuid> = lapsed.iter().map(|r| r.id).collect();
            query!(
                "UPDATE identity.agent_token SET revoked_at = $2
                 WHERE grant_id = ANY($1) AND revoked_at IS NULL",
                &ids,
                now
            )
            .execute(&mut **tx)
            .await?;
            for row in lapsed {
                identity
                    .sink()
                    .record(
                        tx,
                        IdentityEvent::AgentGrantRevoked {
                            grant_id: GrantId::from_uuid(row.id),
                            user_id: UserId::from_uuid(row.on_behalf_of),
                            reason: "expired".to_owned(),
                        },
                    )
                    .await?;
            }
        }
        let taken = query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM identity.agent_grant
                              WHERE sandbox_id = $1 AND revoked_at IS NULL) AS "exists!""#,
            sandbox_id
        )
        .fetch_one(&mut **tx)
        .await?;
        if taken {
            return Err(IdentityError::Conflict(
                "the sandbox already has a live grant",
            ));
        }

        let id = GrantId::new();
        let scopes: Vec<String> = new.scopes.iter().map(ToString::to_string).collect();
        let classes: Vec<String> = new
            .data_classes
            .iter()
            .map(|c| c.as_str().to_owned())
            .collect();
        let limit = new
            .resource_limit
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|_| IdentityError::Internal("the resource limit cannot be stored"))?;
        let created_by = serde_json::to_value(cx.actor())
            .map_err(|_| IdentityError::Internal("the actor cannot be stored"))?;
        let subject = new.subject.to_string();
        let inserted = query!(
            r#"INSERT INTO identity.agent_grant
                   (id, on_behalf_of, subject_ref, scopes, data_classes, resource_limit, toolsets, tools,
                    policies, binding, sandbox_id, epoch, created_at, expires_at, created_by, project_id)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)"#,
            id.as_uuid(),
            new.on_behalf_of.as_uuid(),
            subject,
            &scopes,
            &classes,
            limit,
            &new.toolsets,
            new.tools.as_deref(),
            &new.policies,
            new.binding.as_str(),
            sandbox_id,
            state.epoch,
            now,
            new.expires_at,
            created_by,
            new.project_id
        )
        .execute(&mut **tx)
        .await;
        match inserted {
            Ok(_) => {}
            Err(e) => {
                let e = IdentityError::from(e);
                return Err(if e.is_unique_violation() {
                    IdentityError::Conflict("the sandbox already has a live grant")
                } else {
                    e
                });
            }
        }
        let grant = AgentGrant {
            id,
            on_behalf_of: new.on_behalf_of,
            subject: new.subject,
            scopes: new.scopes,
            data_classes: new.data_classes,
            resource_limit: new.resource_limit,
            toolsets: new.toolsets,
            tools: new.tools,
            policies: new.policies,
            binding: new.binding,
            sandbox_id: new.sandbox_id,
            epoch: u32::try_from(state.epoch).unwrap_or_default(),
            created_at: now,
            expires_at: new.expires_at,
            revoked_at: None,
            revoked_reason: None,
            project_id: new.project_id,
        };
        identity
            .sink()
            .record(
                tx,
                IdentityEvent::AgentGrantIssued {
                    grant_id: id,
                    user_id: grant.on_behalf_of,
                    subject,
                    epoch: grant.epoch,
                    expires_at: grant.expires_at,
                },
            )
            .await?;
        Ok(grant)
    }

    /// [`issue`](Self::issue) in a transaction of its own, for a caller that records the grant
    /// later: a grant that is never recorded has no token and expires.
    ///
    /// # Errors
    /// As for [`issue`](Self::issue); nothing is stored then.
    pub async fn issue_now(
        &self,
        cx: &Ctx,
        new: NewAgentGrant,
    ) -> Result<AgentGrant, IdentityError> {
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        let grant = self.issue(&mut tx, cx, new).await?;
        tx.commit().await?;
        Ok(grant)
    }

    /// A grant as stored. The on-behalf-of user, an admin or the system may read it; anyone else
    /// sees `not_found`.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] or a database failure.
    #[tracing::instrument(skip_all, fields(grant_id = %grant_id))]
    pub async fn get(&self, cx: &Ctx, grant_id: GrantId) -> Result<AgentGrant, IdentityError> {
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        let row = load_grant(&mut tx, grant_id.as_uuid(), Lock::None).await?;
        tx.rollback().await?;
        let row = row.ok_or(IdentityError::NotFound)?;
        let user = UserId::from_uuid(row.on_behalf_of);
        if cx.principal().is_system()
            || is_user_credential(cx, user)
            || require_admin(cx.principal()).is_ok()
        {
            row.into_grant()
        } else {
            Err(IdentityError::NotFound)
        }
    }

    /// Revokes a grant and its tokens. The on-behalf-of user, an admin or the system may; anyone
    /// else sees `not_found`. Revoking a revoked grant is a no-op.
    ///
    /// # Errors
    /// [`IdentityError::Invalid`] (reason), [`IdentityError::NotFound`] or a database failure.
    #[tracing::instrument(skip_all, fields(grant_id = %grant_id))]
    pub async fn revoke(
        &self,
        cx: &Ctx,
        grant_id: GrantId,
        reason: &str,
    ) -> Result<(), IdentityError> {
        let identity = self.identity;
        let reason = check_reason(reason)?;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let Some(row) = load_grant(&mut tx, grant_id.as_uuid(), Lock::Update).await? else {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        };
        let user = UserId::from_uuid(row.on_behalf_of);
        let allowed = cx.principal().is_system()
            || is_user_credential(cx, user)
            || require_admin(cx.principal()).is_ok();
        if !allowed {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        }
        if row.revoked_at.is_some() {
            tx.rollback().await?;
            return Ok(());
        }
        let now = cx.now();
        query!(
            "UPDATE identity.agent_grant SET revoked_at = $2, revoked_reason = $3 WHERE id = $1",
            grant_id.as_uuid(),
            now,
            reason
        )
        .execute(&mut *tx)
        .await?;
        query!(
            "UPDATE identity.agent_token SET revoked_at = $2
             WHERE grant_id = $1 AND revoked_at IS NULL",
            grant_id.as_uuid(),
            now
        )
        .execute(&mut *tx)
        .await?;
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::AgentGrantRevoked {
                    grant_id,
                    user_id: user,
                    reason: reason.to_owned(),
                },
            )
            .await?;
        tx.commit().await?;
        identity.evict_user(user);
        Ok(())
    }

    /// Changes the scopes, data classes, toolsets, write policies and expiry of a **live** grant
    /// and keeps its id, so "off" in a thread's source toggles applies on the next call without
    /// the revoke-and-reissue gap (ADR-0009 "As built (AG6a)"). The caller is the on-behalf-of user
    /// (a session or a personal access token) or the system; anyone else, an agent included, sees
    /// `not_found`. The input passes the checks `issue` makes (no `secrets`, no `sandbox:*` or
    /// `dc:` scope, known toolsets, well-formed policies) and the expiry must be after now and at
    /// most 7 days after the grant was created.
    ///
    /// Own transaction, like [`revoke`](Self::revoke): an amendment is a change to an existing
    /// grant, not a part of creating a thread, and the issuer has nothing to commit with it. The
    /// user's row is locked `FOR SHARE` first (the order `issue` and the status changes use), then
    /// the grant row `FOR UPDATE`, so a concurrent `revoke`, suspension or downgrade either runs
    /// first (the amend then sees a revoked grant and is refused) or waits and revokes the amended
    /// grant: a revoke always wins, an amendment never resurrects. After the commit this process's
    /// credential cache is evicted for the user, so the next resolution sees the new principal;
    /// other instances converge within the cache's 30 seconds, as they do for a revoke. Emits
    /// `identity.grant.changed` with `change = "amended"` and the `agent.grant_amended` audit row.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] (no such grant, or not the caller's),
    /// [`IdentityError::GrantRevoked`] (revoked, expired or of an old epoch),
    /// [`IdentityError::Conflict`] (agents are frozen), [`IdentityError::Forbidden`] (the user is
    /// inactive or a guest, or `secrets`), [`IdentityError::Invalid`] (scopes, toolsets,
    /// policies, expiry) or a database failure.
    #[tracing::instrument(skip_all, fields(grant_id = %grant_id))]
    pub async fn amend(
        &self,
        cx: &Ctx,
        grant_id: GrantId,
        change: AgentAmendment,
    ) -> Result<AgentGrant, IdentityError> {
        let identity = self.identity;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let AgentAmendment {
            scopes,
            data_classes,
            toolsets,
            policies,
            expires_at,
        } = change;
        let access = Some((scopes, data_classes, toolsets, policies));
        let result = self
            .amend_in(&mut tx, cx, grant_id, access, expires_at)
            .await;
        match result {
            Ok(grant) => {
                tx.commit().await?;
                identity.evict_user(grant.on_behalf_of);
                Ok(grant)
            }
            Err(e) => {
                tx.rollback().await?;
                Err(e)
            }
        }
    }

    /// Changes only the expiry of a **live** grant, under the same checks, locks, event and
    /// audit row as [`amend`](Self::amend). Scopes, data classes, toolsets and policies are
    /// read under the grant's row lock and stay as they are, so a renewal that raced a
    /// permission change can never write back what an earlier read showed.
    ///
    /// # Errors
    /// As [`amend`](Self::amend), minus the access checks.
    #[tracing::instrument(skip_all, fields(grant_id = %grant_id))]
    pub async fn renew_expiry(
        &self,
        cx: &Ctx,
        grant_id: GrantId,
        expires_at: Timestamp,
    ) -> Result<AgentGrant, IdentityError> {
        let identity = self.identity;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let result = self.amend_in(&mut tx, cx, grant_id, None, expires_at).await;
        match result {
            Ok(grant) => {
                tx.commit().await?;
                identity.evict_user(grant.on_behalf_of);
                Ok(grant)
            }
            Err(e) => {
                tx.rollback().await?;
                Err(e)
            }
        }
    }

    async fn amend_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        grant_id: GrantId,
        access: Option<AccessChange>,
        expires_at: Timestamp,
    ) -> Result<AgentGrant, IdentityError> {
        let identity = self.identity;
        let Some(peek) = load_grant(tx, grant_id.as_uuid(), Lock::None).await? else {
            return Err(IdentityError::NotFound);
        };
        let user = UserId::from_uuid(peek.on_behalf_of);
        if !(cx.principal().is_system() || is_user_credential(cx, user)) {
            return Err(IdentityError::NotFound);
        }
        // The user first, then the grant: the order the status changes lock in.
        let owner: (String, String, bool) = sqlx::query_as(
            r#"SELECT role, status, is_system FROM identity."user" WHERE id = $1 FOR SHARE"#,
        )
        .bind(user.as_uuid())
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(IdentityError::NotFound)?;
        let Some(mut row) = load_grant(tx, grant_id.as_uuid(), Lock::Update).await? else {
            return Err(IdentityError::NotFound);
        };
        let now = cx.now();
        let state = epoch::read(tx).await?;
        if row.revoked_at.is_some() || now >= row.expires_at {
            return Err(IdentityError::GrantRevoked);
        }
        if state.frozen {
            return Err(IdentityError::Conflict("agents are frozen"));
        }
        if row.epoch != state.epoch {
            return Err(IdentityError::GrantRevoked);
        }
        let (role, status, is_system) = owner;
        if is_system || status != "active" {
            return Err(IdentityError::Forbidden(
                "the user cannot hold agent grants",
            ));
        }
        if role.parse::<Role>() == Ok(Role::Guest) {
            return Err(IdentityError::Forbidden("a guest cannot hold agent grants"));
        }
        if let Some((scopes, data_classes, toolsets, policies)) = access {
            validate_access(&scopes, &data_classes, &toolsets, &policies)?;
            row.scopes = scopes.iter().map(ToString::to_string).collect();
            row.data_classes = data_classes.iter().map(|c| c.as_str().to_owned()).collect();
            row.toolsets = toolsets;
            row.policies = policies;
        }
        validate_expiry(expires_at, now, row.created_at)?;
        row.expires_at = expires_at;
        sqlx::query(
            "UPDATE identity.agent_grant
             SET scopes = $2, data_classes = $3, toolsets = $4, policies = $5, expires_at = $6
             WHERE id = $1",
        )
        .bind(grant_id.as_uuid())
        .bind(&row.scopes)
        .bind(&row.data_classes)
        .bind(&row.toolsets)
        .bind(&row.policies)
        .bind(row.expires_at)
        .execute(&mut **tx)
        .await?;
        identity
            .sink()
            .record(
                tx,
                IdentityEvent::AgentGrantAmended {
                    grant_id,
                    user_id: user,
                    expires_at: row.expires_at,
                },
            )
            .await?;
        row.into_grant()
    }

    /// Binds a live grant that has no project to `project` (ADR-0112 "Agents and tokens"; the
    /// Threads migrate job binds the grants issued before projects). System only. A grant that
    /// already has a project, is revoked or has expired is left as it is. Returns whether the
    /// grant was bound by this call, so the pass can be run again.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] (not the system), [`IdentityError::NotFound`] (no such grant)
    /// or a database failure.
    #[tracing::instrument(skip_all, fields(grant_id = %grant_id))]
    pub async fn bind_project(
        &self,
        cx: &Ctx,
        grant_id: GrantId,
        project: Uuid,
    ) -> Result<bool, IdentityError> {
        if !cx.principal().is_system() {
            return Err(IdentityError::Forbidden("only the platform does this"));
        }
        let identity = self.identity;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let Some(owner): Option<Uuid> =
            sqlx::query_scalar("SELECT on_behalf_of FROM identity.agent_grant WHERE id = $1")
                .bind(grant_id.as_uuid())
                .fetch_optional(&mut *tx)
                .await?
        else {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        };
        let bound = sqlx::query(
            "UPDATE identity.agent_grant SET project_id = $2
             WHERE id = $1 AND project_id IS NULL AND revoked_at IS NULL AND expires_at > $3",
        )
        .bind(grant_id.as_uuid())
        .bind(project)
        .bind(cx.now())
        .execute(&mut *tx)
        .await?
        .rows_affected()
            > 0;
        tx.commit().await?;
        if bound {
            identity.evict_user(UserId::from_uuid(owner));
        }
        Ok(bound)
    }

    /// Mints a token for a live grant (the broker's call; system only): 30 minutes, capped at the
    /// grant's expiry. A [`Binding::Worker`] grant is refused: it is never a bearer token.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] (not the system, or a worker grant), [`IdentityError::NotFound`],
    /// [`IdentityError::GrantRevoked`] (revoked, expired, stale epoch or frozen) or a database
    /// failure.
    #[tracing::instrument(skip_all, fields(grant_id = %grant_id))]
    pub async fn mint_token(
        &self,
        cx: &Ctx,
        grant_id: GrantId,
    ) -> Result<AgentToken, IdentityError> {
        require_system(cx)?;
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        let (token, _) = self.mint_in(&mut tx, cx, grant_id.as_uuid()).await?;
        tx.commit().await?;
        Ok(token)
    }

    /// A fresh token for the latest grant bound to `sandbox_id` (the broker's call; system only).
    /// "Latest" is by creation time: a sandbox id can be reused by a later run, and the earlier
    /// grants of it are history.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] when no grant was ever bound to the sandbox;
    /// [`IdentityError::GrantRevoked`] when the latest one is revoked (the app answers
    /// `410 grant_revoked`), expired, of an old epoch or frozen; [`IdentityError::Forbidden`]
    /// (not the system) or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn sandbox_session(
        &self,
        cx: &Ctx,
        sandbox_id: &str,
    ) -> Result<SandboxSession, IdentityError> {
        require_system(cx)?;
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        let latest = query!(
            "SELECT id, revoked_at FROM identity.agent_grant WHERE sandbox_id = $1
             ORDER BY created_at DESC, id DESC LIMIT 1",
            sandbox_id
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(IdentityError::NotFound)?;
        if latest.revoked_at.is_some() {
            return Err(IdentityError::GrantRevoked);
        }
        let (token, row) = self.mint_in(&mut tx, cx, latest.id).await?;
        tx.commit().await?;
        Ok(SandboxSession {
            token: token.token,
            token_id: token.token_id,
            expires_at: token.expires_at,
            epoch: token.epoch,
            sandbox: row.sandbox_id.unwrap_or_default(),
            policies: row.policies,
            toolsets: row.toolsets,
            tools: row.tools,
            grant_id: GrantId::from_uuid(row.id),
            subject: row.subject_ref,
        })
    }

    /// The latest grant bound to `sandbox_id`, live or revoked (system only): who the sandbox's
    /// agent acts for, to attribute what the egress tier reports about it.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] when no grant was ever bound to the sandbox;
    /// [`IdentityError::Forbidden`] (not the system) or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn latest_for_sandbox(
        &self,
        cx: &Ctx,
        sandbox_id: &str,
    ) -> Result<AgentGrant, IdentityError> {
        require_system(cx)?;
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        let row = query_as!(
            GrantRow,
            r#"SELECT id, on_behalf_of, subject_ref, scopes, data_classes, resource_limit, toolsets, tools,
                      policies, binding, sandbox_id, epoch, created_at, expires_at, revoked_at,
                      revoked_reason, project_id
               FROM identity.agent_grant WHERE sandbox_id = $1
               ORDER BY created_at DESC, id DESC LIMIT 1"#,
            sandbox_id
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        row.ok_or(IdentityError::NotFound)?.into_grant()
    }

    async fn mint_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<(AgentToken, GrantRow), IdentityError> {
        let identity = self.identity;
        let row = load_grant(tx, id, Lock::Share)
            .await?
            .ok_or(IdentityError::NotFound)?;
        if row.binding == Binding::Worker.as_str() {
            return Err(IdentityError::Forbidden(
                "a worker grant is never turned into a token",
            ));
        }
        let now = cx.now();
        let state = epoch::read(tx).await?;
        if row.revoked_at.is_some()
            || now >= row.expires_at
            || row.epoch != state.epoch
            || state.frozen
        {
            return Err(IdentityError::GrantRevoked);
        }
        // A token for a pending person's grant is refused like the grant itself (ADR-0109 §4).
        let pending: bool = sqlx::query_scalar(
            r#"SELECT onboarded_at IS NULL AND role IN ('admin', 'member')
               FROM identity."user" WHERE id = $1"#,
        )
        .bind(row.on_behalf_of)
        .fetch_one(&mut **tx)
        .await?;
        if pending {
            return Err(IdentityError::OnboardingRequired);
        }
        let secret = assemble(AGENT_PREFIX, random::<32>()?);
        let hash = sha256(secret.as_bytes());
        let token_id = Uuid::now_v7();
        let expires_at = plus(now, TOKEN_TTL_SECS).min(row.expires_at);
        query!(
            "INSERT INTO identity.agent_token (id, grant_id, token_hash, created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
            token_id,
            id,
            hash.as_slice(),
            now,
            expires_at
        )
        .execute(&mut **tx)
        .await?;
        let epoch = u32::try_from(row.epoch).unwrap_or_default();
        identity
            .sink()
            .record(
                tx,
                IdentityEvent::AgentTokenIssued {
                    grant_id: GrantId::from_uuid(id),
                    token_id,
                    epoch,
                    expires_at,
                },
            )
            .await?;
        Ok((
            AgentToken {
                token: secret,
                token_id,
                expires_at,
                epoch,
            },
            row,
        ))
    }

    /// Freezes every agent: the epoch advances, so every existing grant fails at once. Admin with
    /// a recent sign-in. Freezing while frozen changes nothing.
    ///
    /// # Errors
    /// [`IdentityError::Authz`], [`IdentityError::Invalid`] (reason) or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn freeze(&self, cx: &Ctx, reason: &str) -> Result<AgentEpoch, IdentityError> {
        self.set_frozen(cx, reason, true).await
    }

    /// Lifts the freeze. The epoch stays, so only grants issued afterwards work. Admin with a
    /// recent sign-in. Unfreezing while not frozen changes nothing.
    ///
    /// # Errors
    /// As [`AgentGrants::freeze`].
    #[tracing::instrument(skip_all)]
    pub async fn unfreeze(&self, cx: &Ctx, reason: &str) -> Result<AgentEpoch, IdentityError> {
        self.set_frozen(cx, reason, false).await
    }

    async fn set_frozen(
        &self,
        cx: &Ctx,
        reason: &str,
        freeze: bool,
    ) -> Result<AgentEpoch, IdentityError> {
        let identity = self.identity;
        require_admin(cx.principal())?;
        require_step_up(cx.principal(), cx.now())?;
        let reason = check_reason(reason)?;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let row = query!("SELECT epoch, frozen FROM identity.agent_epoch FOR UPDATE")
            .fetch_one(&mut *tx)
            .await?;
        let current = EpochState {
            epoch: row.epoch,
            frozen: row.frozen,
        };
        if current.frozen == freeze {
            tx.rollback().await?;
            identity.epoch_cache().set(current, cx.now());
            return Ok(current.into());
        }
        let by = cx.principal().user_id;
        let next = query!(
            "UPDATE identity.agent_epoch
             SET epoch = CASE WHEN $1 THEN epoch + 1 ELSE epoch END, frozen = $1,
                 changed_at = $2, changed_by = $3, reason = $4
             RETURNING epoch",
            freeze,
            cx.now(),
            by.as_uuid(),
            reason
        )
        .fetch_one(&mut *tx)
        .await?;
        let state = EpochState {
            epoch: next.epoch,
            frozen: freeze,
        };
        let epoch = AgentEpoch::from(state).epoch;
        let event = if freeze {
            IdentityEvent::AgentsFrozen {
                epoch,
                by,
                reason: reason.to_owned(),
            }
        } else {
            IdentityEvent::AgentsUnfrozen {
                epoch,
                by,
                reason: reason.to_owned(),
            }
        };
        identity.sink().record(&mut tx, event).await?;
        tx.commit().await?;
        identity.evict_all();
        identity.epoch_cache().set(state, cx.now());
        Ok(state.into())
    }
}

fn require_system(cx: &Ctx) -> Result<(), IdentityError> {
    if cx.principal().is_system() {
        Ok(())
    } else {
        Err(IdentityError::Forbidden("only the platform does this"))
    }
}

impl Identity {
    /// Refuses a grant bound to a project the user cannot work in (ADR-0112). A workspace admin
    /// may bind any project; while isolation is off (or no projects provider is registered)
    /// nothing is enforced, as everywhere else.
    async fn check_project_member(
        &self,
        user: UserId,
        project: Uuid,
        workspace_admin: bool,
    ) -> Result<(), IdentityError> {
        let Some(provider) = self.projects_provider() else {
            return Ok(());
        };
        let view = provider.projects_for(user).await?;
        if !view.isolation_on || workspace_admin || view.member_projects.contains(&project) {
            return Ok(());
        }
        Err(IdentityError::Forbidden(
            "the user is not a member of the project",
        ))
    }
}
