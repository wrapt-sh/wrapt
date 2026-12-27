//! Tasks' own minimal view of the integrations events (plan D1). Only the fields Tasks reads
//! are named; unknown fields are ignored, so SV3 can add fields without breaking Tasks. The
//! contract test in `tests/tasks/github_payload.rs` serializes SV3's payload types and parses
//! them with these structs, so a rename or removal upstream fails the build.

use serde::Deserialize;
use wrapt_core::time::Timestamp;

/// The repository part of an item.
#[derive(Debug, Clone, Deserialize)]
pub struct Repository {
    /// GitHub's numeric repository id.
    pub id: u64,
    /// `owner/name`.
    pub full_name: String,
    /// The default branch.
    pub default_branch: String,
}

/// Where an item came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// A webhook delivery.
    Webhook,
    /// A backfill run.
    Backfill,
    /// The daily reconcile.
    Reconcile,
    /// A direct fetch for a manual link.
    Fetch,
    /// An origin a later version of the event adds; handled like a fetch.
    #[serde(other)]
    Other,
}

/// State of a pull request on GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullState {
    /// Open.
    Open,
    /// Closed, merged or not.
    Closed,
}

/// `integrations.github_pull_request.synced` v1, the fields Tasks reads.
#[derive(Debug, Clone, Deserialize)]
pub struct PullRequestItem {
    /// The repository.
    pub repository: Repository,
    /// The pull request number.
    pub number: u64,
    /// Web URL.
    pub url: String,
    /// Title.
    pub title: String,
    /// Description.
    #[serde(default)]
    pub body: String,
    /// Open or closed.
    pub state: PullState,
    /// Draft flag.
    #[serde(default)]
    pub draft: bool,
    /// Merged flag.
    #[serde(default)]
    pub merged: bool,
    /// When it was merged.
    #[serde(default)]
    pub merged_at: Option<Timestamp>,
    /// Head branch.
    pub head_ref: String,
    /// Base branch.
    pub base_ref: String,
    /// Author's login.
    #[serde(default)]
    pub author_login: Option<String>,
    /// GitHub's `updated_at`, the item's version.
    pub updated_at: Timestamp,
    /// The delivery's action; none for backfill and reconcile.
    #[serde(default)]
    pub action: Option<String>,
    /// Where it came from.
    pub origin: Origin,
    /// `X-GitHub-Delivery`.
    #[serde(default)]
    pub delivery_id: Option<String>,
    /// Who caused a webhook.
    #[serde(default)]
    pub sender_login: Option<String>,
}

/// `integrations.github_branch.synced` v1, the fields Tasks reads.
#[derive(Debug, Clone, Deserialize)]
pub struct BranchItem {
    /// The repository.
    pub repository: Repository,
    /// The branch name.
    pub branch: String,
    /// Whether it exists now.
    pub exists: bool,
    /// `created` or `deleted`; none for backfill and reconcile.
    #[serde(default)]
    pub action: Option<String>,
    /// Where it came from.
    pub origin: Origin,
    /// `X-GitHub-Delivery`.
    #[serde(default)]
    pub delivery_id: Option<String>,
    /// Who caused a webhook.
    #[serde(default)]
    pub sender_login: Option<String>,
}
