//! Pull-request links (plan D15): stored once per repository and number, announced, shown as a
//! chat card and handed to the task linker.

use serde_json::json;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::Timestamp;
use wrapt_core::{
    Ctx,
    refs::{Prefix, Ref},
};
use wrapt_db::Tx;
use wrapt_graph::{LinkDirection, LinksQuery};
use wrapt_integrations_api::events::{GithubPullRequestSyncedV1, PullRequestState};
use wrapt_threads_api::{LinkPr, PrLinkView, PrLinkedV1, PrState, ThreadsError};

use super::{Caps, Failure, Service, invalid, unavailable};
use crate::chat::{self, Appended, NewChatEvent};
use crate::pr_checks::{self, PrChecksArgs};
use crate::pr_refresh::{self, PrRefreshArgs};
use crate::repo::ThreadRow;
use crate::view;

const MAX_URL: usize = 2000;

/// The state a link starts with: what GitHub reported when the link was made, or the defaults
/// (open, not a draft, nothing known) when it could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Live {
    state: PrState,
    draft: bool,
    head_sha: Option<String>,
    /// GitHub's head branch, stored in place of the caller's when GitHub answered.
    head_branch: Option<String>,
    /// The branch it merges into (TC9b).
    base_ref: Option<String>,
    updated_at: Option<Timestamp>,
}

impl Default for Live {
    fn default() -> Self {
        Self {
            state: PrState::Open,
            draft: false,
            head_sha: None,
            head_branch: None,
            base_ref: None,
            updated_at: None,
        }
    }
}

impl Live {
    fn of(pr: &GithubPullRequestSyncedV1) -> Self {
        Self {
            state: pr_state(pr),
            draft: pr.draft,
            head_sha: Some(pr.head_sha.clone()),
            head_branch: Some(pr.head_ref.clone()).filter(|b| !b.is_empty()),
            base_ref: Some(pr.base_ref.clone()).filter(|b| !b.is_empty()),
            updated_at: Some(pr.updated_at),
        }
    }
}

/// `merged` for a merged pull request, `closed` for another closed one, else `open`.
pub(crate) fn pr_state(pr: &GithubPullRequestSyncedV1) -> PrState {
    match (pr.state, pr.merged) {
        (PullRequestState::Closed, true) => PrState::Merged,
        (PullRequestState::Closed, false) => PrState::Closed,
        (PullRequestState::Open, _) => PrState::Open,
    }
}

/// A link's input once checked.
struct LinkInput {
    url: String,
    head_branch: Option<String>,
}

/// What a committed link leaves to do after the transaction.
#[derive(Debug)]
pub(crate) struct Linked {
    pub(crate) view: PrLinkView,
    /// Set when the link is new: the chat card to publish and the tasks the linker is told.
    pub(crate) fresh: Option<Fresh>,
}

#[derive(Debug)]
pub(crate) struct Fresh {
    pub(crate) key: String,
    pub(crate) card: Appended,
    pub(crate) tasks: Vec<String>,
    /// Set when no jobs handle took the refresh: it runs after the commit instead.
    pub(crate) refresh: Option<PrRefreshArgs>,
    /// Set when no jobs handle took the read of the head's check suites (TC9b): it runs after
    /// the commit instead.
    pub(crate) checks: Option<PrChecksArgs>,
}

impl Service {
    /// Reads the pull request once from GitHub. A failure or an unknown pull request gives the
    /// defaults: the link is still made.
    pub(crate) async fn live_pr(&self, cx: &Ctx, input: &LinkPr) -> Live {
        let Ok(number) = u64::try_from(input.number) else {
            return Live::default();
        };
        if number < 1 {
            return Live::default();
        }
        match self
            .deps
            .github_api
            .pull_request(cx, &input.repo, number)
            .await
        {
            Ok(Some(pr)) => Live::of(&pr),
            Ok(None) => Live::default(),
            Err(error) => {
                tracing::warn!(%error, "GitHub could not be read for a pull request link");
                Live::default()
            }
        }
    }

    pub(crate) async fn prs_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
    ) -> Result<Vec<PrLinkView>, Failure> {
        let (row, _) = self.visible(tx, cx, key).await?;
        self.require_row(cx, Action::Read, &row)?;
        Ok(view::pr_links(tx, row.id).await?)
    }

    /// Whether `cx` may link `input` to the thread, and `input` checked. The link's transaction
    /// runs these checks again; [`link_pr_allowed`](Self::link_pr_allowed) runs them first, so
    /// GitHub is read only for an allowed, valid link (TC9a).
    async fn link_checked(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &ThreadRow,
        caps: Caps,
        input: &LinkPr,
        by_tool: bool,
    ) -> Result<LinkInput, Failure> {
        self.writable_by(cx, row, None, by_tool)?;
        if !caps.drives() {
            return Err(ThreadsError::Forbidden.into());
        }
        if input.number < 1 {
            return Err(invalid("/number", "The number is at least 1.").into());
        }
        let url = input.url.trim().to_owned();
        if url.chars().count() > MAX_URL
            || !(url.starts_with("https://") || url.starts_with("http://"))
            || url.chars().any(char::is_whitespace)
        {
            return Err(invalid("/url", "A web address of at most 2,000 characters.").into());
        }
        let head_branch = input
            .head_branch
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(str::to_owned);
        if head_branch
            .as_ref()
            .is_some_and(|b| b.chars().count() > 255)
        {
            return Err(invalid("/head_branch", "At most 255 characters.").into());
        }
        let known: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM threads.thread_repo WHERE thread_id = $1 AND repo = $2)",
        )
        .bind(row.id)
        .bind(&input.repo)
        .fetch_one(&mut **tx)
        .await?;
        if !known && !self.deps.repos.contains(&input.repo) {
            return Err(invalid("/repo", "That is not one of the configured repositories.").into());
        }
        Ok(LinkInput { url, head_branch })
    }

    /// The link's checks, without the lock and before GitHub is read.
    pub(crate) async fn link_pr_allowed(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: &LinkPr,
        by_tool: bool,
    ) -> Result<(), Failure> {
        let (row, caps) = self.visible(tx, cx, key).await?;
        self.link_checked(tx, cx, &row, caps, input, by_tool)
            .await
            .map(|_| ())
    }

    /// Links a pull request. `by_tool` is set for the agent's own `threads.link_pr` tool: the
    /// only path on which an agent may write (plan D8); the REST path refuses agents.
    pub(crate) async fn link_pr_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: LinkPr,
        live: Live,
        by_tool: bool,
    ) -> Result<Linked, Failure> {
        let (row, caps) = self.locked(tx, cx, key).await?;
        let LinkInput { url, head_branch } = self
            .link_checked(tx, cx, &row, caps, &input, by_tool)
            .await?;
        let head_branch = live.head_branch.clone().or(head_branch);
        let by = cx.principal().user_id.as_uuid();
        let id = Uuid::now_v7();
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO threads.pr_link (id, thread_id, repo, number, url, head_branch, state, draft,
                                          head_sha, provider_updated_at, linked_by, linked_at,
                                          base_ref)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
             ON CONFLICT (thread_id, repo, number) DO NOTHING RETURNING id",
        )
        .bind(id)
        .bind(row.id)
        .bind(&input.repo)
        .bind(input.number)
        .bind(&url)
        .bind(&head_branch)
        .bind(live.state.as_str())
        .bind(live.draft)
        .bind(&live.head_sha)
        .bind(live.updated_at)
        .bind(by)
        .bind(cx.now())
        .bind(&live.base_ref)
        .fetch_optional(&mut **tx)
        .await?;
        let links = view::pr_links(tx, row.id).await?;
        let view = links
            .into_iter()
            .find(|l| l.repo == input.repo && l.number == input.number)
            .ok_or_else(|| unavailable("pr link"))?;
        if inserted.is_none() {
            return Ok(Linked { view, fresh: None });
        }
        self.emit(
            tx,
            &row,
            "threads.pr.linked",
            &PrLinkedV1 {
                pr_id: view.id,
                repo: view.repo.clone(),
                number: view.number,
                url: view.url.clone(),
                head_branch: view.head_branch.clone(),
                state: view.state,
                by: Some(by),
            },
        )
        .await?;
        // GitHub is read once more after the commit: an event consumed between this link's read
        // and its commit found no link (TC9a).
        let refresh = PrRefreshArgs {
            repo: view.repo.clone(),
            number: view.number,
        };
        let refresh = (!pr_refresh::enqueue(&self.deps, tx, &refresh).await?).then_some(refresh);
        // Every check suite of the head GitHub named is read after the commit (TC9b); without a
        // head, the refresh names it and enqueues the read.
        let checks = match live.head_sha.as_deref().filter(|sha| !sha.is_empty()) {
            Some(sha) => {
                let checks = PrChecksArgs {
                    pr_id: view.id,
                    head_sha: sha.to_owned(),
                };
                (!pr_checks::enqueue(&self.deps, tx, &checks).await?).then_some(checks)
            }
            None => None,
        };
        let generation: i64 =
            sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = $1")
                .bind(row.id)
                .fetch_optional(&mut **tx)
                .await?
                .unwrap_or(0);
        let card = chat::append(
            tx,
            row.id,
            row.number,
            generation,
            NewChatEvent {
                parent: None,
                event_id: Uuid::now_v7(),
                at: cx.now(),
                turn: None,
                origin: wrapt_threads_api::EventOrigin::System,
                kind: "system".to_owned(),
                data: json!({
                    "code": "pr.linked",
                    "text": format!("Pull request {}#{} linked", view.repo, view.number),
                    "repo": view.repo,
                    "number": view.number,
                    "url": view.url,
                    "state": view.state,
                }),
            },
        )
        .await?;
        // The tasks the thread works on, as its owner reads them: a system-derived step that must
        // not name what the owner cannot see.
        let tasks: Vec<String> = match crate::view::owner_principal(&self.deps, row.owner_id)
            .await?
        {
            Some(owner) => {
                let page = self
                    .deps
                    .graph
                    .links(
                        tx,
                        &owner,
                        row.id,
                        &LinksQuery {
                            direction: LinkDirection::Out,
                            kind: Some("works_on".to_owned()),
                            prefix: Some(Prefix::new("T")),
                            limit: LinksQuery::MAX_LIMIT,
                            ..LinksQuery::default()
                        },
                    )
                    .await
                    .map_err(unavailable)?;
                let mut numbered: Vec<(u64, String)> = page
                    .items
                    .iter()
                    .filter_map(|i| match &i.other.canonical_ref {
                        Ref::Key(k) => Some((k.key.number(), i.other.canonical_ref.to_string())),
                        Ref::External(_) => None,
                    })
                    .collect();
                numbered.sort();
                numbered.into_iter().map(|(_, key)| key).collect()
            }
            None => Vec::new(),
        };
        Ok(Linked {
            view,
            fresh: Some(Fresh {
                key: row.key(),
                card,
                tasks,
                refresh,
                checks,
            }),
        })
    }

    /// After the commit: publishes the card and tells the task linker. A linker failure is
    /// logged; the thread's link stays (the linker is retried by whoever replaces it, WK3).
    pub(crate) async fn finish_link(&self, linked: &Linked) {
        let Some(fresh) = &linked.fresh else { return };
        chat::publish(&self.deps, std::slice::from_ref(&fresh.card)).await;
        if let Err(error) = self
            .deps
            .pr_linker
            .link(&fresh.key, &linked.view, &fresh.tasks)
            .await
        {
            tracing::warn!(%error, "the task linker failed for a pull request link");
        }
        if let Some(refresh) = &fresh.refresh
            && let Err(error) = pr_refresh::run(&self.deps, refresh).await
        {
            tracing::warn!(?error, "a linked pull request could not be refreshed");
        }
        if let Some(checks) = &fresh.checks
            && let Err(error) = pr_checks::run(&self.deps, checks).await
        {
            tracing::warn!(?error, "a linked pull request's checks could not be read");
        }
    }
}
