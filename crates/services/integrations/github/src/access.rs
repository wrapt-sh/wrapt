//! What other modules use GitHub for (D3, D16): per-thread repository tokens (ADR-0055 G2) and
//! reading a pull request for a manual link (ADR-0035).

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_db::{Db, Schema, Tx};
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::domain::{
    GithubApi, GithubRepoAccess, RepoListOutcome, RepoListQuery, RepoSummary, RepoTokenOutcome,
    RepoTokenRequest, RevokeReason, RevokeThreadTokens, ThreadTokens,
};
use wrapt_integrations_api::dto::{ScopeKind, Status};
use wrapt_integrations_api::events::{GithubCheckSuiteSyncedV1, GithubPullRequestSyncedV1, Origin};
use wrapt_integrations_api::sdk::{
    ConnCtx, ConnSelector, ConnectionInfo, ConnectorError, Host, NewTrackedToken,
    RevocationSummary, TrackedToken, TrackedTokenQuery, TrackedTokenState,
};

use crate::connector::GithubConnector;
use crate::model::{
    ApiPull, Provenance, RepoMeta, check_suite_payload, find_by_name, installation_of,
    pull_payload, repos_of,
};

/// The permissions of a per-thread token, exactly (ADR-0055 §6). Never `workflows`
/// (ADR-0057 control 2): a thread cannot change CI.
pub const THREAD_PERMISSIONS: &[(&str, &str)] = &[
    ("contents", "write"),
    ("pull_requests", "write"),
    ("metadata", "read"),
    ("checks", "read"),
    ("actions", "read"),
];

/// How a token mint ended, for the audit record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MintOutcome {
    /// A token was issued.
    Issued,
    /// No installation covers the repositories, or GitHub refused them.
    Denied,
    /// The mint failed with this code.
    Failed(String),
}

/// What is audited for one per-thread token: never the token.
#[derive(Debug, Clone)]
pub struct MintRecord {
    /// Why: a thread key such as `TH-12`.
    pub purpose: String,
    /// The installation the token was asked of (empty when none covers the repositories).
    pub installation_id: String,
    /// The repositories the token covers (or was asked for).
    pub repositories: Vec<String>,
    /// The requested repositories left out.
    pub denied: Vec<String>,
    /// The requested repositories left out of the token because they are public and the
    /// thread's grant carries a restricted class (ADR-0057 control 6).
    pub public_read_only: Vec<String>,
    /// Whether the request blocked public writes.
    pub block_public_writes: bool,
    /// The outcome.
    pub outcome: MintOutcome,
}

/// Where per-mint audit records go (D16).
#[async_trait]
pub trait MintAudit: Send + Sync {
    /// Records one mint. A failure to record is logged by the implementation and never turns a
    /// finished mint into an error.
    async fn minted(&self, cx: &Ctx, record: MintRecord);
}

/// Writes mint records to `audit.entry` in the `integrations` schema.
pub struct DbMintAudit {
    db: Db,
}

impl DbMintAudit {
    /// An auditor over the integrations service's database handle.
    #[must_use]
    pub fn new(db: Db) -> Arc<Self> {
        Arc::new(Self { db })
    }
}

#[async_trait]
impl MintAudit for DbMintAudit {
    async fn minted(&self, cx: &Ctx, record: MintRecord) {
        let (outcome, error) = match &record.outcome {
            MintOutcome::Issued => (AuditOutcome::Success, None),
            MintOutcome::Denied => (AuditOutcome::Denied, None),
            MintOutcome::Failed(code) => (AuditOutcome::Failed, Some(code.clone())),
        };
        let mut draft = AuditDraft::new(
            AuditCategory::Security,
            "integrations.github.thread_token",
            outcome,
        )
        .details(json!({
            "purpose": record.purpose,
            "installation_id": record.installation_id,
            "repositories": record.repositories,
            "denied": record.denied,
            "public_read_only": record.public_read_only,
            "block_public_writes": record.block_public_writes,
            "error": error,
        }));
        draft.request_id = Some(cx.request_id());
        let written = async {
            let mut tx = Tx::begin(&self.db, Schema::new("integrations"), cx)
                .await
                .map_err(|e| e.to_string())?;
            audit::record(&mut tx, draft)
                .await
                .map_err(|e| e.to_string())?;
            tx.commit().await.map_err(|e| e.to_string())
        }
        .await;
        if let Err(error) = written {
            tracing::error!(%error, "integrations: the thread token audit write failed");
        }
    }
}

/// [`GithubRepoAccess`] for a server without a GitHub App: always `NotConfigured`.
struct NoGithub;

#[async_trait]
impl GithubRepoAccess for NoGithub {
    async fn thread_token(
        &self,
        _cx: &Ctx,
        _req: &RepoTokenRequest,
    ) -> Result<RepoTokenOutcome, IntegrationsError> {
        Ok(RepoTokenOutcome::NotConfigured)
    }
}

/// The repository access of a server without GitHub (and the default in tests).
#[must_use]
pub fn no_github() -> Arc<dyn GithubRepoAccess> {
    Arc::new(NoGithub)
}

fn to_integrations_error(error: ConnectorError) -> IntegrationsError {
    match error {
        ConnectorError::Unauthorized
        | ConnectorError::InvalidGrant(_)
        | ConnectorError::Revoked(_)
        | ConnectorError::RateLimited { .. }
        | ConnectorError::Unavailable { .. }
        | ConnectorError::Transient(_) => IntegrationsError::ProviderUnavailable,
        ConnectorError::Permanent { code, message } => {
            tracing::error!(%code, %message, "integrations: GitHub refused a request");
            IntegrationsError::Internal
        }
        _ => IntegrationsError::Internal,
    }
}

fn error_code(error: &ConnectorError) -> String {
    match error {
        ConnectorError::Permanent { code, .. } => code.clone(),
        ConnectorError::RateLimited { .. } => "rate_limited".to_owned(),
        ConnectorError::Unavailable { .. } => "unavailable".to_owned(),
        ConnectorError::Transient(_) => "transient".to_owned(),
        ConnectorError::Unauthorized => "unauthorized".to_owned(),
        ConnectorError::InvalidGrant(_) => "invalid_grant".to_owned(),
        ConnectorError::Revoked(_) => "revoked".to_owned(),
        _ => "error".to_owned(),
    }
}

/// The requested repositories (deduplicated, in order) an installation covers, as the
/// installation spells them.
fn covered_by(info: &ConnectionInfo, requested: &[String]) -> Vec<RepoMeta> {
    let repos = repos_of(info);
    requested
        .iter()
        .filter_map(|r| find_by_name(&repos, r).cloned())
        .collect()
}

/// Builds the audit record of one mint from (installation, repositories, denied, public, outcome).
type MintRecorder<'a> =
    dyn Fn(&str, Vec<String>, Vec<String>, Vec<String>, MintOutcome) -> MintRecord + Sync + 'a;

/// The requested repositories an installation covers, split by the installation's own view of
/// them: the ones a token may cover, and (when `block_public_writes`) the public ones it may not.
struct Partition {
    /// Repositories the token covers.
    covered: Vec<RepoMeta>,
    /// Covered by the installation but public, left out (always empty when not blocking).
    public: Vec<String>,
}

/// Partitions after every read of the installation's repositories, so a retry never rebuilds
/// the token's list from an unfiltered listing. A repository whose visibility is unknown counts
/// as public.
fn partition(info: &ConnectionInfo, requested: &[String], block_public_writes: bool) -> Partition {
    let all = covered_by(info, requested);
    if !block_public_writes {
        return Partition {
            covered: all,
            public: Vec::new(),
        };
    }
    let (covered, public): (Vec<RepoMeta>, Vec<RepoMeta>) =
        all.into_iter().partition(|r| r.private);
    Partition {
        covered,
        public: public.into_iter().map(|r| r.full_name).collect(),
    }
}

/// How long a discovery refresh may take before the cached list is answered instead (OV4h).
const REFRESH_DEADLINE: Duration = Duration::from_secs(3);

/// The most repositories one discovery page holds.
const MAX_PAGE: u16 = 200;

/// Whether any of `resources` is unsafe for a restricted token against a fresh listing: a
/// repository the listing shows as public, or one it does not show under that name (case
/// ignored). Tokens record names, so a renamed, transferred or removed repository cannot be
/// told from a publicized one and counts as unsafe.
pub(crate) fn covers_unsafe_repository(repos: &[RepoMeta], resources: &[String]) -> bool {
    resources
        .iter()
        .any(|r| find_by_name(repos, r).is_none_or(|m| !m.private))
}

/// The ids of the live restricted tokens among `tokens` that cover an unsafe repository.
pub(crate) fn unsafe_restricted_ids(repos: &[RepoMeta], tokens: &[TrackedToken]) -> Vec<Uuid> {
    tokens
        .iter()
        .filter(|t| t.restricted && covers_unsafe_repository(repos, &t.resources))
        .map(|t| t.id)
        .collect()
}

fn github_query() -> TrackedTokenQuery {
    TrackedTokenQuery::provider("github")
}

fn require_system(cx: &Ctx) -> Result<(), IntegrationsError> {
    if matches!(
        cx.principal().kind,
        PrincipalKind::System | PrincipalKind::ServiceAccount
    ) {
        Ok(())
    } else {
        Err(IntegrationsError::Forbidden)
    }
}

fn dedupe(requested: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in requested {
        if !out.iter().any(|o| o.eq_ignore_ascii_case(r)) {
            out.push(r.clone());
        }
    }
    out
}

fn is_unprocessable(error: &ConnectorError) -> bool {
    matches!(error, ConnectorError::Permanent { code, .. } if code == "unprocessable")
}

impl GithubConnector {
    /// Re-reads the installation's repositories and stores them (a repository left it).
    pub(crate) async fn refresh_repositories(
        &self,
        cx: &Ctx,
        conn: &ConnCtx,
    ) -> Result<ConnectionInfo, ConnectorError> {
        let installation = self.installation_id(conn)?;
        let token = conn.tokens.access_token().await?;
        let repos = match self
            .list_repositories(&*conn.gate, installation, &token, conn.now)
            .await
        {
            Err(ConnectorError::Unauthorized) => {
                conn.tokens.rejected(&token).await;
                return Err(ConnectorError::Unauthorized);
            }
            other => other?,
        };
        let mut metadata = conn.connection.metadata.clone();
        if let Some(map) = metadata.as_object_mut() {
            map.insert("repositories".to_owned(), json!(repos));
        }
        if let Some(host) = self.host.get()
            && let Err(error) = host
                .update_metadata(cx, conn.connection.id, metadata.clone())
                .await
        {
            tracing::warn!(%error, "integrations: the installation's repositories could not be stored");
        }
        let mut info = conn.connection.clone();
        info.metadata = metadata;
        Ok(info)
    }

    /// Whether a revocation of the holder's tokens is still pending (ADR-0057 control 6): lists
    /// its unexpired `revoking` tokens, re-attempts the due ones and reports whether any is left.
    /// A token being revoked keeps the reason it was first revoked for.
    async fn pending_for(
        &self,
        cx: &Ctx,
        host: &Arc<dyn Host>,
        holder: &str,
    ) -> Result<bool, IntegrationsError> {
        let rows = host
            .tracked_tokens(
                cx,
                &TrackedTokenQuery {
                    holder: Some(holder.to_owned()),
                    states: vec![TrackedTokenState::Revoking],
                    ..github_query()
                },
            )
            .await?;
        let Some(first) = rows.first() else {
            return Ok(false);
        };
        let reason = first.revoke_reason.unwrap_or(RevokeReason::ThreadEnded);
        let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let summary = host.revoke_tracked_tokens(cx, &ids, reason).await?;
        Ok(summary.pending > 0)
    }

    /// After a fresh visibility read: revokes every live restricted token of the connection
    /// (any holder) that covers a repository the listing shows as public, then reports whether
    /// the holder still has a revocation pending.
    async fn pending_after_visibility_read(
        &self,
        cx: &Ctx,
        host: &Arc<dyn Host>,
        info: &ConnectionInfo,
        holder: &str,
    ) -> Result<bool, IntegrationsError> {
        let repos = repos_of(info);
        let live = host
            .tracked_tokens(
                cx,
                &TrackedTokenQuery {
                    connection: Some(info.id),
                    restricted: Some(true),
                    states: vec![TrackedTokenState::Live],
                    ..github_query()
                },
            )
            .await?;
        let stale = unsafe_restricted_ids(&repos, &live);
        if !stale.is_empty() {
            host.revoke_tracked_tokens(cx, &stale, RevokeReason::RepositoryPublic)
                .await?;
        }
        self.pending_for(cx, host, holder).await
    }

    async fn audit_mint(&self, cx: &Ctx, record: MintRecord) {
        self.audit.minted(cx, record).await;
    }

    /// Audits and answers a mint that has nothing to cover: `Denied` when no requested
    /// repository is covered at all, `NoWriteToken` when the rest are public.
    async fn no_token(
        &self,
        cx: &Ctx,
        installation: &str,
        requested: &[String],
        public_read_only: Vec<String>,
        record: &MintRecorder<'_>,
    ) -> RepoTokenOutcome {
        let denied: Vec<String> = requested
            .iter()
            .filter(|r| !public_read_only.iter().any(|p| p.eq_ignore_ascii_case(r)))
            .cloned()
            .collect();
        self.audit_mint(
            cx,
            record(
                installation,
                Vec::new(),
                denied.clone(),
                public_read_only.clone(),
                MintOutcome::Denied,
            ),
        )
        .await;
        if public_read_only.is_empty() {
            RepoTokenOutcome::Denied {
                denied: requested.to_vec(),
            }
        } else {
            RepoTokenOutcome::NoWriteToken {
                public_read_only,
                denied,
            }
        }
    }
}

#[async_trait]
impl GithubRepoAccess for GithubConnector {
    async fn thread_token(
        &self,
        cx: &Ctx,
        req: &RepoTokenRequest,
    ) -> Result<RepoTokenOutcome, IntegrationsError> {
        require_system(cx)?;
        let Some(host) = self.host.get() else {
            return Ok(RepoTokenOutcome::NotConfigured);
        };
        let connections = host.active_connections(cx, "github").await?;
        if connections.is_empty() {
            return Ok(RepoTokenOutcome::NotConfigured);
        }
        // No new token while a revocation of this thread's tokens is pending (check 1).
        if self.pending_for(cx, host, &req.purpose).await? {
            return Ok(RepoTokenOutcome::RevocationPending);
        }
        let requested = dedupe(&req.repositories);
        // The installation covering the most repositories; ties go to the oldest.
        let mut best: Option<(&ConnectionInfo, usize)> = None;
        for connection in &connections {
            let n = covered_by(connection, &requested).len();
            if n > best.map_or(0, |(_, most)| most) {
                best = Some((connection, n));
            }
        }
        let block = req.block_public_writes;
        let record = |installation: &str,
                      repositories: Vec<String>,
                      denied: Vec<String>,
                      public_read_only: Vec<String>,
                      outcome: MintOutcome| MintRecord {
            purpose: req.purpose.clone(),
            installation_id: installation.to_owned(),
            repositories,
            denied,
            public_read_only,
            block_public_writes: block,
            outcome,
        };
        let Some((connection, _)) = best else {
            self.audit_mint(
                cx,
                record(
                    "",
                    Vec::new(),
                    requested.clone(),
                    Vec::new(),
                    MintOutcome::Denied,
                ),
            )
            .await;
            return Ok(RepoTokenOutcome::Denied { denied: requested });
        };
        let Some(conn) = host
            .conn_ctx(cx, "github", ConnSelector::Id(connection.id))
            .await?
        else {
            return Ok(RepoTokenOutcome::NotConfigured);
        };
        let installation = installation_of(&conn.connection).ok_or(IntegrationsError::Internal)?;
        let installation_text = installation.to_string();

        // A restricted thread never trusts the cached visibility: read it fresh before the
        // first mint, and fail closed when GitHub cannot be read.
        let mut current = conn.connection.clone();
        if block {
            match self.refresh_repositories(cx, &conn).await {
                Ok(info) => {
                    // A repository may have turned public since other tokens were minted
                    // (check 2).
                    if self
                        .pending_after_visibility_read(cx, host, &info, &req.purpose)
                        .await?
                    {
                        return Ok(RepoTokenOutcome::RevocationPending);
                    }
                    current = info;
                }
                Err(refresh_error) => {
                    self.audit_mint(
                        cx,
                        record(
                            &installation_text,
                            Vec::new(),
                            requested.clone(),
                            Vec::new(),
                            MintOutcome::Failed(error_code(&refresh_error)),
                        ),
                    )
                    .await;
                    return Err(to_integrations_error(refresh_error));
                }
            }
        }
        let mut parts = partition(&current, &requested, block);
        let mut refreshed = false;
        let minted = loop {
            if block && parts.covered.is_empty() {
                // Nothing the token may cover: mint nothing.
                return Ok(self
                    .no_token(cx, &installation_text, &requested, parts.public, &record)
                    .await);
            }
            let names: Vec<String> = parts.covered.iter().map(|r| r.name().to_owned()).collect();
            match self
                .mint(
                    &*conn.gate,
                    installation,
                    Some(&names),
                    THREAD_PERMISSIONS,
                    cx.now(),
                )
                .await
            {
                Ok(minted) => break minted,
                // A repository left the installation: refresh its repositories and try once more.
                Err(error) if is_unprocessable(&error) && !refreshed => {
                    refreshed = true;
                    match self.refresh_repositories(cx, &conn).await {
                        Ok(info) => {
                            if block
                                && self
                                    .pending_after_visibility_read(cx, host, &info, &req.purpose)
                                    .await?
                            {
                                return Ok(RepoTokenOutcome::RevocationPending);
                            }
                            parts = partition(&info, &requested, block);
                        }
                        Err(refresh_error) => {
                            self.audit_mint(
                                cx,
                                record(
                                    &installation_text,
                                    Vec::new(),
                                    requested.clone(),
                                    Vec::new(),
                                    MintOutcome::Failed(error_code(&refresh_error)),
                                ),
                            )
                            .await;
                            return Err(to_integrations_error(refresh_error));
                        }
                    }
                    if parts.covered.is_empty() {
                        return Ok(self
                            .no_token(cx, &installation_text, &requested, parts.public, &record)
                            .await);
                    }
                }
                Err(error) if is_unprocessable(&error) => {
                    self.audit_mint(
                        cx,
                        record(
                            &installation_text,
                            Vec::new(),
                            requested.clone(),
                            parts.public.clone(),
                            MintOutcome::Denied,
                        ),
                    )
                    .await;
                    return Ok(RepoTokenOutcome::Denied { denied: requested });
                }
                Err(error) => {
                    self.audit_mint(
                        cx,
                        record(
                            &installation_text,
                            Vec::new(),
                            requested.clone(),
                            parts.public.clone(),
                            MintOutcome::Failed(error_code(&error)),
                        ),
                    )
                    .await;
                    return Err(to_integrations_error(error));
                }
            }
        };

        // What GitHub granted is the truth; fall back to what was asked for.
        let granted: Vec<String> = minted
            .repositories
            .unwrap_or_else(|| parts.covered.iter().map(|r| r.full_name.clone()).collect());
        let public_read_only = parts.public;
        let denied: Vec<String> = requested
            .iter()
            .filter(|r| {
                !granted.iter().any(|g| g.eq_ignore_ascii_case(r))
                    && !public_read_only.iter().any(|p| p.eq_ignore_ascii_case(r))
            })
            .cloned()
            .collect();
        // A token is never returned untracked: without a record nothing could revoke it.
        let tracked = host
            .record_tracked_token(
                cx,
                "github",
                NewTrackedToken {
                    connection: conn.connection.id,
                    holder: req.purpose.clone(),
                    account: installation_text.clone(),
                    resources: granted.clone(),
                    permissions: THREAD_PERMISSIONS
                        .iter()
                        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                        .collect(),
                    restricted: block,
                    expires_at: minted.expires_at,
                    token: SecretString::from(minted.token.expose_secret().to_owned()),
                },
            )
            .await;
        let tracked_id = match tracked {
            Ok(id) => id,
            Err(error) => {
                tracing::error!(%error, "integrations: a minted thread token could not be tracked");
                if let Err(revoke_error) = self
                    .revoke_token(&*conn.gate, installation, &minted.token, cx.now())
                    .await
                {
                    tracing::warn!(error = %revoke_error, "integrations: the untracked thread token could not be revoked");
                }
                self.audit_mint(
                    cx,
                    record(
                        &installation_text,
                        Vec::new(),
                        requested.clone(),
                        public_read_only,
                        MintOutcome::Failed("untracked".to_owned()),
                    ),
                )
                .await;
                return Err(IntegrationsError::ProviderUnavailable);
            }
        };
        self.audit_mint(
            cx,
            record(
                &installation_text,
                granted.clone(),
                denied.clone(),
                public_read_only.clone(),
                MintOutcome::Issued,
            ),
        )
        .await;
        // A revocation requested while the mint was in flight covers this token only if it
        // was recorded before; the new token stays recorded and is not returned (check 3).
        if self.pending_for(cx, host, &req.purpose).await? {
            return Ok(RepoTokenOutcome::RevocationPending);
        }
        // That revocation may have covered the new token itself and settled it: only a token
        // that is still live is returned.
        let own = host
            .tracked_tokens(
                cx,
                &TrackedTokenQuery {
                    holder: Some(req.purpose.clone()),
                    ..github_query()
                },
            )
            .await?;
        if !own
            .iter()
            .any(|t| t.id == tracked_id && t.state == TrackedTokenState::Live)
        {
            return Ok(RepoTokenOutcome::RevocationPending);
        }
        Ok(RepoTokenOutcome::Issued {
            token: minted.token,
            expires_at: minted.expires_at,
            repositories: granted,
            denied,
            public_read_only,
        })
    }

    async fn installation_repositories(
        &self,
        cx: &Ctx,
        query: &RepoListQuery,
    ) -> Result<RepoListOutcome, IntegrationsError> {
        let Some(host) = self.host.get() else {
            return Ok(RepoListOutcome::NotConfigured);
        };
        let mut connections = host.active_connections(cx, "github").await?;
        if connections.is_empty() {
            return Ok(RepoListOutcome::NotConfigured);
        }
        let refreshed = query.refresh && self.refresh_all(cx, &mut connections).await;

        // One entry per repository (any case); the oldest connection (first) wins.
        let mut merged: BTreeMap<String, RepoSummary> = BTreeMap::new();
        for connection in &connections {
            for repo in repos_of(connection) {
                merged
                    .entry(repo.full_name.to_lowercase())
                    .or_insert_with(|| RepoSummary {
                        full_name: repo.full_name,
                        private: repo.private,
                        default_branch: repo.default_branch,
                        connection_id: connection.id,
                    });
            }
        }
        let needle = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_lowercase);
        let start = query
            .after
            .as_deref()
            .map_or(Bound::Unbounded, |a| Bound::Excluded(a.to_lowercase()));
        let limit = usize::from(query.limit.clamp(1, MAX_PAGE));
        let mut items: Vec<RepoSummary> = merged
            .range((start, Bound::Unbounded))
            .filter(|(lower, _)| needle.as_ref().is_none_or(|n| lower.contains(n.as_str())))
            .map(|(_, summary)| summary.clone())
            .take(limit + 1)
            .collect();
        let next = if items.len() > limit {
            items.truncate(limit);
            items.last().map(|r| r.full_name.to_lowercase())
        } else {
            None
        };
        Ok(RepoListOutcome::Listed {
            items,
            next,
            refreshed,
        })
    }

    async fn covers(
        &self,
        cx: &Ctx,
        repos: &[String],
    ) -> Result<BTreeSet<String>, IntegrationsError> {
        let Some(host) = self.host.get() else {
            return Ok(BTreeSet::new());
        };
        let connections = host.active_connections(cx, "github").await?;
        let known: BTreeSet<String> = connections
            .iter()
            .flat_map(repos_of)
            .map(|r| r.full_name.to_lowercase())
            .collect();
        Ok(repos
            .iter()
            .filter(|r| known.contains(&r.to_lowercase()))
            .cloned()
            .collect())
    }

    async fn thread_tokens(&self, cx: &Ctx) -> Result<Vec<ThreadTokens>, IntegrationsError> {
        require_system(cx)?;
        let Some(host) = self.host.get() else {
            return Ok(Vec::new());
        };
        let rows = host.tracked_tokens(cx, &github_query()).await?;
        let mut by_holder: BTreeMap<String, ThreadTokens> = BTreeMap::new();
        for row in rows {
            let entry = by_holder
                .entry(row.holder.clone())
                .or_insert_with(|| ThreadTokens {
                    purpose: row.holder.clone(),
                    live: 0,
                    live_unrestricted: 0,
                    revoking: 0,
                    last_change_at: None,
                });
            match row.state {
                TrackedTokenState::Live => {
                    entry.live += 1;
                    if !row.restricted {
                        entry.live_unrestricted += 1;
                    }
                }
                TrackedTokenState::Revoking => entry.revoking += 1,
                TrackedTokenState::Revoked | TrackedTokenState::Expired => {}
            }
            entry.last_change_at = [
                entry.last_change_at,
                row.revoke_requested_at,
                row.revoked_at,
            ]
            .into_iter()
            .flatten()
            .max();
        }
        Ok(by_holder.into_values().collect())
    }

    async fn revoke_thread_tokens(
        &self,
        cx: &Ctx,
        req: &RevokeThreadTokens,
    ) -> Result<RevocationSummary, IntegrationsError> {
        require_system(cx)?;
        let Some(host) = self.host.get() else {
            return Ok(RevocationSummary::default());
        };
        let live = host
            .tracked_tokens(
                cx,
                &TrackedTokenQuery {
                    holder: Some(req.purpose.clone()),
                    restricted: req.only_unrestricted.then_some(false),
                    states: vec![TrackedTokenState::Live],
                    ..github_query()
                },
            )
            .await?;
        if live.is_empty() {
            return Ok(RevocationSummary::default());
        }
        let ids: Vec<Uuid> = live.iter().map(|t| t.id).collect();
        host.revoke_tracked_tokens(cx, &ids, req.reason).await
    }
}

impl GithubConnector {
    /// Re-reads each connection's repositories under [`REFRESH_DEADLINE`]. The connections as
    /// far as they were read replace the cached ones; whether every one was read is the answer.
    async fn refresh_all(&self, cx: &Ctx, connections: &mut [ConnectionInfo]) -> bool {
        let Some(host) = self.host.get() else {
            return false;
        };
        let work = async {
            let mut all = true;
            for connection in connections.iter_mut() {
                let Ok(Some(conn)) = host
                    .conn_ctx(cx, "github", ConnSelector::Id(connection.id))
                    .await
                else {
                    all = false;
                    continue;
                };
                match self.refresh_repositories(cx, &conn).await {
                    Ok(info) => *connection = info,
                    Err(error) => {
                        tracing::warn!(%error, "integrations: the repository list could not be refreshed");
                        all = false;
                    }
                }
            }
            all
        };
        tokio::time::timeout(REFRESH_DEADLINE, work)
            .await
            .unwrap_or_else(|_| {
                tracing::warn!("integrations: the repository refresh timed out");
                false
            })
    }
}

#[async_trait]
impl GithubApi for GithubConnector {
    async fn users_by_login(
        &self,
        cx: &Ctx,
        logins: &[String],
    ) -> Result<BTreeMap<String, Uuid>, IntegrationsError> {
        let wanted: BTreeSet<String> = logins.iter().map(|l| l.to_lowercase()).collect();
        let Some(host) = self.host.get().filter(|_| !wanted.is_empty()) else {
            return Ok(BTreeMap::new());
        };
        // `None` marks a login two different people connected: withheld.
        let mut found: BTreeMap<String, Option<Uuid>> = BTreeMap::new();
        for c in host.active_connections(cx, crate::user::PROVIDER).await? {
            let Some(owner) = c.owner_user_id else {
                continue;
            };
            if c.provider != crate::user::PROVIDER
                || c.status != Status::Active
                || c.scope_kind != ScopeKind::User
            {
                continue;
            }
            let Some(login) = c
                .metadata
                .get("login")
                .and_then(Value::as_str)
                .map(str::to_lowercase)
                .filter(|l| wanted.contains(l))
            else {
                continue;
            };
            match found.entry(login) {
                Entry::Vacant(slot) => {
                    slot.insert(Some(owner));
                }
                Entry::Occupied(mut slot) => {
                    if *slot.get() != Some(owner) {
                        slot.insert(None);
                    }
                }
            }
        }
        Ok(found
            .into_iter()
            .filter_map(|(login, owner)| owner.map(|o| (login, o)))
            .collect())
    }

    async fn logins_of(&self, cx: &Ctx, users: &[Uuid]) -> Result<Vec<String>, IntegrationsError> {
        let Some(host) = self.host.get().filter(|_| !users.is_empty()) else {
            return Ok(Vec::new());
        };
        let mut out = BTreeSet::new();
        for c in host.active_connections(cx, crate::user::PROVIDER).await? {
            if c.provider != crate::user::PROVIDER
                || c.status != Status::Active
                || c.scope_kind != ScopeKind::User
                || !c.owner_user_id.is_some_and(|o| users.contains(&o))
            {
                continue;
            }
            if let Some(login) = c.metadata.get("login").and_then(Value::as_str) {
                out.insert(login.to_owned());
            }
        }
        Ok(out.into_iter().collect())
    }

    async fn pull_request(
        &self,
        cx: &Ctx,
        repository: &str,
        number: u64,
    ) -> Result<Option<GithubPullRequestSyncedV1>, IntegrationsError> {
        let Some((conn, repo)) = self.covering(cx, repository).await? else {
            return Ok(None);
        };
        let installation = installation_of(&conn.connection).ok_or(IntegrationsError::Internal)?;
        let Some((owner, name)) = repo.full_name.split_once('/') else {
            return Ok(None);
        };
        let pull: ApiPull = match self
            .get(
                &conn,
                &["repos", owner, name, "pulls", &number.to_string()],
                &[],
            )
            .await
        {
            Ok(reply) => reply.json().map_err(to_integrations_error)?,
            Err(ConnectorError::NotFound) => return Ok(None),
            Err(error) => return Err(to_integrations_error(error)),
        };
        Ok(Some(pull_payload(
            &conn.connection,
            installation,
            &repo,
            pull,
            Provenance {
                origin: Origin::Fetch,
                action: None,
                delivery_id: None,
                sender_login: None,
            },
        )))
    }

    async fn check_suites(
        &self,
        cx: &Ctx,
        repository: &str,
        head_sha: &str,
    ) -> Result<Option<Vec<GithubCheckSuiteSyncedV1>>, IntegrationsError> {
        // Only a commit SHA goes into the request path.
        if !is_commit_sha(head_sha) {
            return Ok(None);
        }
        let Some((conn, repo)) = self.covering(cx, repository).await? else {
            return Ok(None);
        };
        let installation = installation_of(&conn.connection).ok_or(IntegrationsError::Internal)?;
        let Some((owner, name)) = repo.full_name.split_once('/') else {
            return Ok(None);
        };
        let Some(suites) = self
            .commit_check_suites(&conn, owner, name, head_sha)
            .await
            .map_err(to_integrations_error)?
        else {
            return Ok(None);
        };
        Ok(Some(
            suites
                .into_iter()
                .map(|suite| {
                    check_suite_payload(
                        &conn.connection,
                        installation,
                        &repo,
                        suite,
                        Origin::Fetch,
                        None,
                        conn.now,
                    )
                })
                .collect(),
        ))
    }
}

/// Whether `text` is a commit SHA: 7 to 64 hexadecimal digits (SHA-1 or SHA-256, or a prefix).
fn is_commit_sha(text: &str) -> bool {
    (7..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

impl GithubConnector {
    /// The connection whose installation covers `repository` (`owner/name`), as a context for
    /// its calls, with the repository as the connection lists it; `None` when GitHub is not
    /// bound or no active connection covers it.
    async fn covering(
        &self,
        cx: &Ctx,
        repository: &str,
    ) -> Result<Option<(ConnCtx, RepoMeta)>, IntegrationsError> {
        let Some(host) = self.host.get() else {
            return Ok(None);
        };
        let connections = host.active_connections(cx, "github").await?;
        let Some((connection, repo)) = connections.iter().find_map(|c| {
            find_by_name(&repos_of(c), repository)
                .cloned()
                .map(|r| (c, r))
        }) else {
            return Ok(None);
        };
        Ok(host
            .conn_ctx(cx, "github", ConnSelector::Id(connection.id))
            .await?
            .map(|conn| (conn, repo)))
    }
}
