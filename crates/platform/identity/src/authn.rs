//! Credential resolution (plan D10): session cookie, then Bearer PAT, then anonymous.

use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;

use http::HeaderMap;
use http::header::AUTHORIZATION;
use sha2::{Digest, Sha256};
use sqlx::{query, query_as};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::auth::{Authorization, Credentials};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{Principal, PrincipalKind, ScopeSet};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::cache::{Entry, Resolved};
use crate::secrets::{b64, plus};
use crate::sessions::{Tier, effective_expiry, session_hash};
use crate::tokens::{
    AGENT_PREFIX, PAT_PREFIX, PLUGIN_PREFIX, SERVICE_ACCOUNT_PREFIX, implicit_scopes, parse_scopes,
    pat_hash, pat_is_well_formed,
};
use crate::{Identity, IdentityError, SCHEMA};

pub use wrapt_core::auth::Listener;

/// How often `last_seen_at` and `last_used_at` are written.
const WRITE_EVERY_SECS: i64 = 60;

/// What credential resolution looks at.
#[derive(Debug, Clone, Copy)]
pub struct CredentialRequest<'a> {
    /// The request headers.
    pub headers: &'a HeaderMap,
    /// The listener.
    pub listener: Listener,
    /// The client address, recorded as a token's `last_used_ip`.
    pub peer_ip: Option<IpAddr>,
}

/// A resolved browser session.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionInfo {
    /// The session's id.
    pub id: Uuid,
    /// The synchronizer token the SPA sends as `X-CSRF-Token`.
    pub csrf_token: String,
    /// When the person last proved who they are.
    pub auth_time: Option<Timestamp>,
}

impl fmt::Debug for SessionInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionInfo")
            .field("id", &self.id)
            .field("auth_time", &self.auth_time)
            .finish_non_exhaustive()
    }
}

/// Who a request is, by credential.
#[derive(Debug, Clone)]
pub enum Authentication {
    /// No credential.
    Anonymous,
    /// A browser session.
    Session {
        /// The principal (`kind = Session`).
        principal: Arc<Principal>,
        /// The session.
        session: SessionInfo,
    },
    /// A personal access token.
    Pat {
        /// The principal (`kind = Pat`, scoped by the token).
        principal: Arc<Principal>,
        /// The token's id.
        token_id: Uuid,
    },
    /// A service-account token on the sandbox listener (AG3 plan D7).
    ServiceAccount {
        /// The principal (`kind = ServiceAccount`: the system user, the account's scopes, no data
        /// class).
        principal: Arc<Principal>,
        /// The account.
        account_id: Uuid,
        /// The token's id.
        token_id: Uuid,
    },
    /// An agent token on the sandbox listener (ADR-0012 plan D6).
    Agent {
        /// The principal (`kind = Agent`, with its [`AgentScope`](wrapt_core::principal::AgentScope)).
        principal: Arc<Principal>,
        /// The grant the token belongs to.
        grant_id: GrantId,
        /// The token's id.
        token_id: Uuid,
        /// The agent epoch of the grant.
        epoch: u32,
    },
}

impl Authentication {
    /// The principal, unless anonymous.
    #[must_use]
    pub fn principal(&self) -> Option<&Principal> {
        match self {
            Self::Anonymous => None,
            Self::Session { principal, .. }
            | Self::Pat { principal, .. }
            | Self::ServiceAccount { principal, .. }
            | Self::Agent { principal, .. } => Some(principal),
        }
    }

    /// The actor, unless anonymous.
    #[must_use]
    pub fn actor(&self) -> Option<Actor> {
        if let Self::ServiceAccount { principal, .. } = self {
            return Some(Actor::Integration {
                user_id: principal.user_id,
                integration: principal
                    .plugin_id
                    .as_ref()
                    .map_or_else(|| "service_account".to_owned(), |id| format!("plugin:{id}")),
            });
        }
        if let Self::Agent { principal, .. } = self
            && let Some(scope) = &principal.agent
        {
            return Some(Actor::Agent {
                user_id: principal.user_id,
                agent: AgentInfo {
                    kind: AgentKind::of_subject(&scope.subject),
                    reference: scope.subject.clone(),
                    grant_id: scope.grant_id,
                    provider: "unknown".to_owned(),
                },
            });
        }
        self.principal().map(|p| Actor::User { user_id: p.user_id })
    }

    /// The accountable user's id, unless anonymous.
    #[must_use]
    pub fn subject(&self) -> Option<Uuid> {
        self.principal().map(|p| p.user_id.as_uuid())
    }

    /// The session's or the token's id, or an agent's grant id (idempotency keys and rate limits
    /// belong to the grant); `None` when anonymous.
    #[must_use]
    pub fn credential_id(&self) -> Option<Uuid> {
        match self {
            Self::Anonymous => None,
            Self::Session { session, .. } => Some(session.id),
            Self::Pat { token_id, .. } | Self::ServiceAccount { token_id, .. } => Some(*token_id),
            Self::Agent { grant_id, .. } => Some(grant_id.as_uuid()),
        }
    }

    /// The session's synchronizer token; sessions only.
    #[must_use]
    pub fn csrf_token(&self) -> Option<&str> {
        match self {
            Self::Session { session, .. } => Some(&session.csrf_token),
            Self::Anonymous
            | Self::Pat { .. }
            | Self::ServiceAccount { .. }
            | Self::Agent { .. } => None,
        }
    }

    /// An opaque hex SHA-256 over the principal's kind, role, sorted principal ids, effective
    /// data classes and sorted scopes (for an agent also the grant id, toolsets, write policies,
    /// resource limit and epoch): it changes exactly when what the credential may read or do
    /// changes. `None` for anonymous.
    #[must_use]
    pub fn access_fingerprint(&self) -> Option<String> {
        let epoch = match self {
            Self::Agent { epoch, .. } => Some(*epoch),
            _ => None,
        };
        self.principal().map(|p| fingerprint(p, epoch))
    }
}

/// Feeds a length-prefixed field, so that field boundaries cannot shift.
fn field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn fingerprint(p: &Principal, agent_epoch: Option<u32>) -> String {
    let mut h = Sha256::new();
    field(&mut h, format!("{:?}", p.kind).as_bytes());
    field(&mut h, format!("{:?}", p.role).as_bytes());
    let mut ids = p.principal_ids.clone();
    ids.sort_unstable();
    for id in ids {
        field(&mut h, id.as_bytes());
    }
    field(&mut h, b"onboarding");
    field(&mut h, &[u8::from(p.onboarding_pending)]);
    field(&mut h, b"classes");
    for class in wrapt_authz::effective_classes(p).iter() {
        field(&mut h, format!("{class:?}").as_bytes());
    }
    field(&mut h, b"scopes");
    match &p.scopes {
        // `None` (every right of the user) differs from `Some` of nothing (no right).
        None => field(&mut h, b"all"),
        Some(set) => {
            let mut scopes: Vec<String> = set.iter().map(ToString::to_string).collect();
            scopes.sort_unstable();
            for scope in scopes {
                field(&mut h, scope.as_bytes());
            }
        }
    }
    // projects (ADR-0112, plan decision 15): only while isolation is on, so a fingerprint taken
    // with isolation off is the one of before projects existed
    if p.projects.is_scoped() {
        field(&mut h, b"projects");
        match &p.projects {
            wrapt_core::principal::ProjectSet::All => field(&mut h, b"all"),
            wrapt_core::principal::ProjectSet::List(ids) => {
                let mut ids = ids.clone();
                ids.sort_unstable();
                for id in ids {
                    field(&mut h, id.as_bytes());
                }
            }
            wrapt_core::principal::ProjectSet::Unscoped => {}
        }
        field(&mut h, b"modules_off");
        let mut off = p.modules_off.clone();
        off.sort();
        for o in off {
            field(&mut h, o.module.as_bytes());
            field(&mut h, o.project.as_bytes());
        }
    }
    // which plugins are off decides which contacts open (ADR-0126 section 9); not known is none
    if let Some(off) = &p.sources_off {
        field(&mut h, b"sources_off");
        for plugin in off {
            field(&mut h, plugin.as_bytes());
        }
    }
    if let (Some(epoch), Some(agent)) = (agent_epoch, &p.agent) {
        field(&mut h, b"agent");
        field(&mut h, agent.grant_id.as_uuid().as_bytes());
        for toolset in &agent.toolsets {
            field(&mut h, toolset.as_bytes());
        }
        field(&mut h, b"tools");
        match &agent.tools {
            None => field(&mut h, b"none"),
            Some(tools) => {
                field(&mut h, b"list");
                for tool in tools {
                    field(&mut h, tool.as_bytes());
                }
            }
        }
        field(&mut h, b"policies");
        field(
            &mut h,
            serde_json::to_string(&agent.policies)
                .unwrap_or_default()
                .as_bytes(),
        );
        field(&mut h, b"limit");
        field(
            &mut h,
            serde_json::to_string(&agent.resource_limit)
                .unwrap_or_default()
                .as_bytes(),
        );
        field(&mut h, &epoch.to_be_bytes());
    }
    h.finalize().iter().fold(String::new(), |mut out, b| {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
        out
    })
}

impl From<Resolved> for Authentication {
    fn from(r: Resolved) -> Self {
        match r {
            Resolved::Session { principal, info } => Self::Session {
                principal,
                session: info,
            },
            Resolved::Pat {
                principal,
                token_id,
            } => Self::Pat {
                principal,
                token_id,
            },
            Resolved::ServiceAccount {
                principal,
                account_id,
                token_id,
            } => Self::ServiceAccount {
                principal,
                account_id,
                token_id,
            },
            Resolved::Agent {
                principal,
                grant_id,
                token_id,
                epoch,
            } => Self::Agent {
                principal,
                grant_id,
                token_id,
                epoch,
            },
        }
    }
}

struct SessionRow {
    id: Uuid,
    user_id: Uuid,
    created_at: Timestamp,
    last_seen_at: Timestamp,
    idle_expires_at: Timestamp,
    expires_at: Timestamp,
    auth_time: Option<Timestamp>,
    csrf_secret: Vec<u8>,
}

struct PatAuthRow {
    id: Uuid,
    user_id: Uuid,
    scopes: Vec<String>,
    expires_at: Timestamp,
    last_used_at: Option<Timestamp>,
}

impl Identity {
    /// Drops every cached credential of `user` (this process only; others converge within the
    /// cache's 30 seconds).
    pub(crate) fn evict_user(&self, user: UserId) {
        self.cache().evict_user(user.as_uuid());
    }

    /// Drops every cached credential.
    pub(crate) fn evict_all(&self) {
        self.cache().evict_all();
    }

    /// Drops every cached credential of `user` in this process. For a change made by another
    /// process (the worker, another server instance), which this process learns of from the
    /// event feed: without it the change shows only when the cache entry expires (30 seconds).
    pub fn evict_cached_user(&self, user: UserId) {
        self.evict_user(user);
    }

    /// Drops every cached credential in this process, for a change whose users are not known
    /// (a group's grants, the agent freeze).
    pub fn evict_cached_all(&self) {
        self.evict_all();
    }

    /// Resolves the request's credentials from its headers: extracts the session cookie (named by
    /// [`Identity::session_cookie_name`]), the `Authorization` header and the peer address, then
    /// calls [`Identity::resolve`], whose rules apply.
    ///
    /// # Errors
    /// As [`Identity::resolve`].
    pub async fn authenticate(
        &self,
        request: &CredentialRequest<'_>,
    ) -> Result<Authentication, IdentityError> {
        let headers = request.headers;
        let credentials = Credentials {
            listener: request.listener,
            session: self.session_cookie_value(headers).map(str::to_owned),
            authorization: headers.get(AUTHORIZATION).map(|v| {
                v.to_str()
                    .map_or(Authorization::Other, Authorization::parse)
            }),
            client_ip: request.peer_ip,
            sandbox: None,
        };
        self.resolve(&credentials).await
    }

    /// Resolves extracted credentials (ADR-0009 implementation notes): on the public listener a
    /// session cookie that resolves wins (one that does not is ignored, and the `Authorization`
    /// header is then not consulted when it did), then `Authorization: Bearer` must resolve a
    /// personal access token or the request is `unauthenticated` (an [`Authorization::Other`]
    /// alone is `unauthenticated`), then the request is anonymous. On the sandbox listener a session
    /// cookie, an `Authorization` header that is not a well-formed `hrn_agt_` or `hrn_sat_`
    /// bearer, or an agent token that is revoked, expired, of an old epoch, bound to another
    /// sandbox (`Credentials.sandbox`) or of a user who cannot act, or a service-account token
    /// that is revoked, expired or of a revoked account, is `unauthenticated`; on the public
    /// listener neither is accepted.
    ///
    /// The `wrapt_core::auth::Authenticator` implementation for `Identity` (module
    /// `authenticator`) is a field-for-field adapter over this function.
    ///
    /// # Errors
    /// [`IdentityError::Unauthenticated`] for a Bearer that does not resolve, an `Other`
    /// authorization header, or a human credential on the sandbox listener; a database failure.
    #[tracing::instrument(skip_all, fields(listener = ?credentials.listener))]
    pub async fn resolve(
        &self,
        credentials: &Credentials,
    ) -> Result<Authentication, IdentityError> {
        if credentials.listener == Listener::Sandbox {
            if credentials.session.is_some() {
                return Err(IdentityError::Unauthenticated);
            }
            return match &credentials.authorization {
                None => Ok(Authentication::Anonymous),
                Some(Authorization::Bearer(token)) if token.starts_with(AGENT_PREFIX) => self
                    .resolve_agent(token, credentials.sandbox.as_deref())
                    .await
                    .map(Into::into),
                Some(Authorization::Bearer(token)) if token.starts_with(SERVICE_ACCOUNT_PREFIX) => {
                    self.resolve_service_account(token).await.map(Into::into)
                }
                Some(_) => Err(IdentityError::Unauthenticated),
            };
        }
        if let Some(hash) = credentials.session.as_deref().and_then(session_hash)
            && let Some(resolved) = self.resolve_session(hash).await?
        {
            return Ok(resolved.into());
        }
        match &credentials.authorization {
            // A service-tier plugin token (PL8): its own prefix, accepted on the public listener
            // only, never cached (every request re-reads the account, so narrowing is immediate).
            Some(Authorization::Bearer(token)) if token.starts_with(PLUGIN_PREFIX) => {
                self.resolve_plugin_account(token).await.map(Into::into)
            }
            Some(Authorization::Bearer(token)) => self
                .resolve_pat(token, credentials.client_ip)
                .await
                .map(Into::into),
            Some(Authorization::Other) => Err(IdentityError::Unauthenticated),
            None => Ok(Authentication::Anonymous),
        }
    }

    async fn resolve_session(&self, hash: [u8; 32]) -> Result<Option<Resolved>, IdentityError> {
        let cx = self.system_cx();
        let now = cx.now();
        if let Some(hit) = self.cache().get(&hash, now).await
            && matches!(hit.resolved, Resolved::Session { .. })
        {
            return Ok(Some(hit.resolved.clone()));
        }
        let epoch = self.cache().epoch();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let row = query_as!(
            SessionRow,
            r#"SELECT id, user_id, created_at, last_seen_at, idle_expires_at, expires_at, auth_time,
                      csrf_secret
               FROM identity.session WHERE id_hash = $1 AND revoked_at IS NULL"#,
            hash.as_slice()
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let user = UserId::from_uuid(row.user_id);
        let Some(mut principal) = self.principal_for(user, PrincipalKind::Session).await? else {
            return Ok(None);
        };
        if let Some(t) = row.auth_time {
            principal = principal.with_auth_time(t);
        }

        // The tier of the current principal applies at every resolution.
        let tier = Tier::of(&principal);
        let (absolute, mut idle) = effective_expiry(
            tier,
            row.created_at,
            row.last_seen_at,
            row.expires_at,
            row.idle_expires_at,
        );
        if now >= absolute || now >= idle {
            return Ok(None);
        }
        if now >= plus(row.last_seen_at, WRITE_EVERY_SECS) {
            let new_idle = plus(now, tier.idle);
            let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
            let done = query!(
                r#"UPDATE identity.session SET last_seen_at = $2, idle_expires_at = $3
                   WHERE id = $1 AND revoked_at IS NULL AND last_seen_at <= $4"#,
                row.id,
                now,
                new_idle,
                plus(now, -WRITE_EVERY_SECS)
            )
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            if done.rows_affected() > 0 {
                idle = new_idle;
            }
        }
        let resolved = Resolved::Session {
            principal: Arc::new(principal),
            info: crate::authn::SessionInfo {
                id: row.id,
                csrf_token: b64(&row.csrf_secret),
                auth_time: row.auth_time,
            },
        };
        self.cache()
            .put(
                hash,
                Entry {
                    user: row.user_id,
                    epoch,
                    loaded: now,
                    valid_until: absolute.min(idle),
                    resolved: resolved.clone(),
                },
            )
            .await;
        Ok(Some(resolved))
    }

    /// What `user` may do now through a personal access token with these scopes; `None` when the
    /// user cannot act.
    pub(crate) async fn pat_principal(
        &self,
        user: UserId,
        scopes: ScopeSet,
    ) -> Result<Option<Principal>, IdentityError> {
        let Some(held) = self.principal_for(user, PrincipalKind::Pat).await? else {
            return Ok(None);
        };
        let classes = held.data_classes.intersection(scopes.data_classes());
        self.narrow_to_token_projects(held.with_data_classes(classes).with_scopes(scopes))
            .await
            .map(Some)
    }

    async fn resolve_pat(
        &self,
        token: &str,
        peer_ip: Option<IpAddr>,
    ) -> Result<Resolved, IdentityError> {
        // `hrn_sat_`, `hrn_agt_` and anything else are not personal access tokens here, and a
        // mistyped token never costs a query.
        if !token.starts_with(PAT_PREFIX) || !pat_is_well_formed(token) {
            return Err(IdentityError::Unauthenticated);
        }
        let hash = pat_hash(token);
        let cx = self.system_cx();
        let now = cx.now();
        if let Some(hit) = self.cache().get(&hash, now).await
            && matches!(hit.resolved, Resolved::Pat { .. })
        {
            return Ok(hit.resolved.clone());
        }
        let epoch = self.cache().epoch();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let row = query_as!(
            PatAuthRow,
            r#"SELECT id, user_id, scopes, expires_at, last_used_at
               FROM identity.pat WHERE token_hash = $1 AND revoked_at IS NULL"#,
            hash.as_slice()
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let row = row
            .filter(|r| now < r.expires_at)
            .ok_or(IdentityError::Unauthenticated)?;
        let user = UserId::from_uuid(row.user_id);
        let scopes: ScopeSet = parse_scopes(&row.scopes)?
            .into_iter()
            .chain(implicit_scopes())
            .collect();
        let principal = self
            .pat_principal(user, scopes)
            .await?
            .ok_or(IdentityError::Unauthenticated)?;

        if row
            .last_used_at
            .is_none_or(|t| now >= plus(t, WRITE_EVERY_SECS))
        {
            let ip = peer_ip.map(|ip| ip.to_string());
            let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
            query!(
                r#"UPDATE identity.pat
                   SET last_used_at = $2, last_used_ip = COALESCE($3::text::inet, last_used_ip)
                   WHERE id = $1 AND (last_used_at IS NULL OR last_used_at <= $4)"#,
                row.id,
                now,
                ip,
                plus(now, -WRITE_EVERY_SECS)
            )
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        let resolved = Resolved::Pat {
            principal: Arc::new(principal),
            token_id: row.id,
        };
        self.cache()
            .put(
                hash,
                Entry {
                    user: row.user_id,
                    epoch,
                    loaded: now,
                    valid_until: row.expires_at,
                    resolved: resolved.clone(),
                },
            )
            .await;
        Ok(resolved)
    }
}

#[cfg(test)]
mod fingerprint_tests {
    use uuid::Uuid;
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{ModuleOff, PrincipalKind, ProjectSet, Role};

    use super::fingerprint;

    fn base() -> wrapt_core::principal::Principal {
        wrapt_core::principal::Principal::new(
            UserId::from_uuid(Uuid::from_u128(9)),
            Role::Member,
            PrincipalKind::Session,
        )
    }

    #[test]
    fn projects_and_modules_off_change_the_fingerprint_only_while_scoped() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let plain = fingerprint(&base(), None);
        // an unscoped principal is unchanged by any modules_off noise: nothing is applied
        let off = ModuleOff {
            module: "tasks".to_owned(),
            project: a,
        };
        assert_eq!(
            fingerprint(&base().with_modules_off([off.clone()]), None),
            plain,
            "isolation off: identical to before projects"
        );
        let in_a = fingerprint(&base().with_projects(ProjectSet::list([a])), None);
        let in_ab = fingerprint(&base().with_projects(ProjectSet::list([b, a])), None);
        let in_ba = fingerprint(&base().with_projects(ProjectSet::list([a, b])), None);
        assert_ne!(in_a, plain);
        assert_ne!(in_a, in_ab, "a removed membership changes it");
        assert_eq!(in_ab, in_ba, "the order does not");
        let all = fingerprint(&base().with_projects(ProjectSet::All), None);
        assert_ne!(all, in_ab);
        let disabled = fingerprint(
            &base()
                .with_projects(ProjectSet::list([a]))
                .with_modules_off([off]),
            None,
        );
        assert_ne!(disabled, in_a, "a module switched off changes it");
    }

    #[test]
    fn a_plugin_that_is_off_changes_the_fingerprint() {
        let with = |off: &[&str]| {
            let off = off.iter().map(|s| (*s).to_owned());
            fingerprint(&base().with_sources_off(off), None)
        };
        let not_known = fingerprint(&base(), None);
        assert_ne!(with(&[]), not_known);
        assert_ne!(with(&["crm"]), with(&[]));
        assert_eq!(
            with(&["crm", "web-analytics"]),
            with(&["web-analytics", "crm"])
        );
        assert_ne!(with(&["crm"]), with(&["web-analytics"]));
    }
}
