//! GitHub's JSON objects and their mapping to the events' payloads (D17, ADR-0035).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::events::{
    BranchAction, GithubBranchSyncedV1, GithubCheckSuiteSyncedV1, GithubHeadRepository,
    GithubPullRequestSyncedV1, GithubRepository, Origin, PullRequestState,
};
use wrapt_integrations_api::sdk::ConnectionInfo;

/// The longest pull request body kept.
pub const MAX_BODY_BYTES: usize = 32 * 1024;

/// A repository as the connection's metadata keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoMeta {
    /// GitHub's numeric id.
    pub id: u64,
    /// `owner/name`.
    pub full_name: String,
    /// Whether it is private.
    #[serde(default)]
    pub private: bool,
    /// The default branch.
    #[serde(default)]
    pub default_branch: String,
}

impl RepoMeta {
    /// The repository as the events name it.
    #[must_use]
    pub fn event_repository(&self) -> GithubRepository {
        GithubRepository {
            id: self.id,
            full_name: self.full_name.clone(),
            default_branch: self.default_branch.clone(),
            private: self.private,
        }
    }

    /// The repository's name without the owner.
    #[must_use]
    pub fn name(&self) -> &str {
        self.full_name
            .split_once('/')
            .map_or(self.full_name.as_str(), |(_, name)| name)
    }
}

/// The repositories a connection's metadata lists.
#[must_use]
pub fn repos_of(info: &ConnectionInfo) -> Vec<RepoMeta> {
    info.metadata
        .get("repositories")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

/// The repository `full_name` (any case) in `repos`.
#[must_use]
pub fn find_by_name<'a>(repos: &'a [RepoMeta], full_name: &str) -> Option<&'a RepoMeta> {
    repos
        .iter()
        .find(|r| r.full_name.eq_ignore_ascii_case(full_name))
}

/// The installation id of a connection.
#[must_use]
pub fn installation_of(info: &ConnectionInfo) -> Option<u64> {
    info.external_account_id.trim().parse().ok()
}

/// The metadata the connection keeps (D14): installation, account, suspension, repositories.
#[must_use]
pub fn build_metadata(
    installation_id: u64,
    login: &str,
    account_type: &str,
    suspended_at: Option<&str>,
    repos: &[RepoMeta],
) -> Value {
    json!({
        "installation_id": installation_id.to_string(),
        "account": {"login": login, "type": account_type},
        "suspended_at": suspended_at,
        "repositories": repos,
    })
}

/// `GET /app/installations/{id}`.
#[derive(Debug, Deserialize)]
pub struct ApiInstallation {
    /// The account the App is installed on.
    pub account: ApiAccount,
    /// When it was suspended.
    #[serde(default)]
    pub suspended_at: Option<String>,
    /// The permissions granted.
    #[serde(default)]
    pub permissions: serde_json::Map<String, Value>,
}

/// An account.
#[derive(Debug, Deserialize)]
pub struct ApiAccount {
    /// The login.
    pub login: String,
    /// `Organization` or `User`.
    #[serde(rename = "type", default)]
    pub kind: String,
}

/// `GET /installation/repositories`.
#[derive(Debug, Deserialize)]
pub struct ApiRepositories {
    /// One page of repositories.
    #[serde(default)]
    pub repositories: Vec<RepoMeta>,
}

/// `POST /app/installations/{id}/access_tokens`.
#[derive(Debug, Deserialize)]
pub struct ApiAccessToken {
    /// The installation token.
    pub token: String,
    /// When it stops working.
    pub expires_at: Timestamp,
    /// The repositories it covers (when the request limited them).
    #[serde(default)]
    pub repositories: Option<Vec<ApiRepoName>>,
}

/// A repository in an access token response.
#[derive(Debug, Deserialize)]
pub struct ApiRepoName {
    /// `owner/name`.
    pub full_name: String,
}

#[derive(Debug, Deserialize)]
struct ApiRef {
    #[serde(rename = "ref")]
    name: String,
    #[serde(default)]
    sha: String,
    /// The repository the head branch lives in: `null` once a fork is deleted.
    #[serde(default)]
    repo: Option<ApiHeadRepo>,
}

/// The two fields of a head repository the event carries; GitHub always sends both.
#[derive(Debug, Deserialize)]
struct ApiHeadRepo {
    id: u64,
    full_name: String,
}

#[derive(Debug, Deserialize)]
struct ApiBase {
    #[serde(rename = "ref")]
    name: String,
}

#[derive(Debug, Deserialize)]
struct ApiUser {
    login: String,
}

/// A pull request from `GET /repos/{r}/pulls` or `.../pulls/{n}`.
#[derive(Debug, Deserialize)]
pub struct ApiPull {
    number: u64,
    html_url: String,
    title: String,
    #[serde(default)]
    body: Option<String>,
    state: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    merged: Option<bool>,
    #[serde(default)]
    merged_at: Option<Timestamp>,
    #[serde(default)]
    closed_at: Option<Timestamp>,
    head: ApiRef,
    base: ApiBase,
    #[serde(default)]
    user: Option<ApiUser>,
    updated_at: Timestamp,
}

impl ApiPull {
    /// When GitHub last changed it: the item's version.
    #[must_use]
    pub const fn updated_at(&self) -> Timestamp {
        self.updated_at
    }

    /// The head commit.
    #[must_use]
    pub fn head_sha(&self) -> &str {
        &self.head.sha
    }
}

/// Where a synced item came from.
pub struct Provenance {
    /// Webhook, backfill, reconcile or fetch.
    pub origin: Origin,
    /// The delivery's action.
    pub action: Option<String>,
    /// `X-GitHub-Delivery`.
    pub delivery_id: Option<String>,
    /// Who caused the webhook.
    pub sender_login: Option<String>,
}

/// Cuts `text` to [`MAX_BODY_BYTES`] at a character boundary.
#[must_use]
pub fn truncate_body(text: String) -> (String, bool) {
    if text.len() <= MAX_BODY_BYTES {
        return (text, false);
    }
    let mut end = MAX_BODY_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

/// The event payload for a pull request read through connection `info`.
#[must_use]
pub fn pull_payload(
    info: &ConnectionInfo,
    installation_id: u64,
    repo: &RepoMeta,
    pull: ApiPull,
    from: Provenance,
) -> GithubPullRequestSyncedV1 {
    let (body, body_truncated) = truncate_body(pull.body.unwrap_or_default());
    let merged = pull.merged.unwrap_or(pull.merged_at.is_some());
    GithubPullRequestSyncedV1 {
        connection_id: info.id.as_uuid(),
        installation_id,
        repository: repo.event_repository(),
        number: pull.number,
        url: pull.html_url,
        title: pull.title,
        body,
        body_truncated,
        state: if pull.state == "open" {
            PullRequestState::Open
        } else {
            PullRequestState::Closed
        },
        draft: pull.draft,
        merged,
        merged_at: pull.merged_at,
        closed_at: pull.closed_at,
        head_ref: pull.head.name,
        head_sha: pull.head.sha,
        head_repo: pull.head.repo.map(|r| GithubHeadRepository {
            id: r.id,
            full_name: r.full_name,
        }),
        base_ref: pull.base.name,
        author_login: pull.user.map(|u| u.login).unwrap_or_default(),
        updated_at: pull.updated_at,
        action: from.action,
        origin: from.origin,
        delivery_id: from.delivery_id,
        sender_login: from.sender_login,
    }
}

/// A branch from `GET /repos/{r}/branches` or `.../branches/{b}`.
#[derive(Debug, Deserialize)]
pub struct ApiBranch {
    /// The name.
    pub name: String,
    commit: ApiCommit,
}

#[derive(Debug, Deserialize)]
struct ApiCommit {
    sha: String,
}

/// The event payload for a branch.
#[must_use]
pub fn branch_payload(
    info: &ConnectionInfo,
    installation_id: u64,
    repo: &RepoMeta,
    branch: &str,
    head_sha: Option<String>,
    action: Option<BranchAction>,
    from: Provenance,
) -> GithubBranchSyncedV1 {
    GithubBranchSyncedV1 {
        connection_id: info.id.as_uuid(),
        installation_id,
        repository: repo.event_repository(),
        branch: branch.to_owned(),
        exists: head_sha.is_some(),
        head_sha,
        action,
        origin: from.origin,
        delivery_id: from.delivery_id,
        sender_login: from.sender_login,
    }
}

impl ApiBranch {
    /// The head commit.
    #[must_use]
    pub fn head_sha(&self) -> String {
        self.commit.sha.clone()
    }
}

/// A check suite from `GET /repos/{r}/commits/{sha}/check-suites`.
#[derive(Debug, Deserialize)]
pub struct ApiCheckSuite {
    /// GitHub's id.
    pub id: u64,
    /// The commit.
    pub head_sha: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    app: Option<ApiSuiteApp>,
    #[serde(default)]
    latest_check_runs_count: u64,
    #[serde(default)]
    updated_at: Option<Timestamp>,
    #[serde(default)]
    created_at: Option<Timestamp>,
}

#[derive(Debug, Deserialize)]
struct ApiSuiteApp {
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

/// The envelope of the commit's check suite listing.
#[derive(Debug, Deserialize)]
pub struct ApiCheckSuites {
    /// One page of suites.
    #[serde(default)]
    pub check_suites: Vec<ApiCheckSuite>,
}

/// The event payload for a check suite. `now` stands in when GitHub dates the suite not at all.
#[must_use]
pub fn check_suite_payload(
    info: &ConnectionInfo,
    installation_id: u64,
    repo: &RepoMeta,
    suite: ApiCheckSuite,
    origin: Origin,
    delivery_id: Option<String>,
    now: Timestamp,
) -> GithubCheckSuiteSyncedV1 {
    GithubCheckSuiteSyncedV1 {
        connection_id: info.id.as_uuid(),
        installation_id: Some(installation_id),
        repository: repo.event_repository(),
        head_sha: suite.head_sha,
        suite_id: suite.id,
        app: suite.app.and_then(|a| a.slug.or(a.name)),
        status: suite.status.unwrap_or_else(|| "queued".to_owned()),
        conclusion: suite.conclusion,
        latest_check_runs_count: suite.latest_check_runs_count,
        updated_at: suite.updated_at.or(suite.created_at).unwrap_or(now),
        origin,
        delivery_id,
    }
}
