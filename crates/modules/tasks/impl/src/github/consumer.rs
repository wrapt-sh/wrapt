//! The `tasks.github` consumer (plan D6, ADR-0035): links pull requests and branches to the
//! tasks named by their keys and moves tasks along the status rules.
//!
//! One transaction per event: dedupe, plan without locks, lock (rank columns, then task rows in
//! id order), re-read and restart when the plan changed, then write links, events and moves.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::{Actor, Ctx, Principal, id::UserId, principal::SYSTEM_USER_ID, time::Timestamp};
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_integrations_api::events::{GITHUB_BRANCH_SYNCED, GITHUB_PULL_REQUEST_SYNCED};
use wrapt_tasks_api::{
    CodeLinkAddedV1, CodeLinkChanges, CodeLinkRemoval, CodeLinkRemovedV1, CodeLinkSnapshot,
    CodeLinkStateChangedV1, CodeLinkUpdatedV1, StatusCause, TaskPatch, TaskStatus,
};

use super::{
    attention,
    keys::{self, TaskKey},
    payload::{BranchItem, Origin, PullRequestItem, PullState},
    rules::{self, Decision, Input, PrAction, PrState, Trigger},
    settings::{GITHUB, GithubSettings},
    store::{self, LinkRow, RemovedReason},
};
use crate::{
    LateTasks, TasksDeps,
    repo::{self, TaskRow, Which},
    service::{Failure, Service},
};

/// Reacts to synced GitHub pull requests and branches (ADR-0035 Decision 2 to 8).
#[must_use]
pub fn github_consumer(late: LateTasks) -> ConsumerSpec {
    ConsumerSpec::new(
        "tasks.github",
        EventFilter::Types(vec![GITHUB_PULL_REQUEST_SYNCED, GITHUB_BRANCH_SYNCED]),
        Arc::new(Github(late)),
    )
}

struct Github(LateTasks);

/// A test seam: a future run once between the unlocked first read and the locked re-read, so a
/// test can commit a concurrent write at exactly that point. Always `None` in production.
type Pause = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

static AFTER_FIRST_READ: std::sync::Mutex<Option<Pause>> = std::sync::Mutex::new(None);

/// Installs (or clears) the hook run after the consumer's unlocked read. Test support only.
#[doc(hidden)]
pub fn set_after_first_read(hook: Option<Pause>) {
    *AFTER_FIRST_READ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
}

async fn after_first_read() {
    let hook = AFTER_FIRST_READ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(hook) = hook {
        hook().await;
    }
}

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the tasks GitHub store is unavailable")
}

/// A synced item, reduced to what the rules need.
#[derive(Debug, Clone)]
pub(crate) struct Item {
    pub(crate) is_pr: bool,
    pub(crate) repo_id: i64,
    pub(crate) repo_full_name: String,
    pub(crate) default_branch: String,
    pub(crate) number: Option<i32>,
    /// The head branch of a pull request, or the branch itself.
    pub(crate) branch: String,
    pub(crate) url: String,
    pub(crate) title: Option<String>,
    pub(crate) body: Option<String>,
    /// `draft`, `open`, `merged`, `closed`, `active` or `deleted`.
    pub(crate) state: &'static str,
    pub(crate) base_ref: Option<String>,
    pub(crate) author_login: Option<String>,
    pub(crate) merged_at: Option<Timestamp>,
    /// GitHub's `updated_at`; branches have none.
    pub(crate) version: Option<Timestamp>,
    pub(crate) origin: Origin,
    pub(crate) action: Option<String>,
    pub(crate) delivery_id: Option<String>,
    pub(crate) sender_login: Option<String>,
}

fn pr_state(item: &PullRequestItem) -> &'static str {
    match (item.state, item.merged, item.draft) {
        (PullState::Closed, true, _) => "merged",
        (PullState::Closed, false, _) => "closed",
        (PullState::Open, _, true) => "draft",
        (PullState::Open, _, false) => "open",
    }
}

impl Item {
    fn from_event(event: &Event) -> Result<Self, HandlerError> {
        let invalid = |_| HandlerError::permanent("the GitHub item payload is invalid");
        match event.event_type.as_str() {
            GITHUB_PULL_REQUEST_SYNCED => {
                let p: PullRequestItem =
                    serde_json::from_value(event.payload.clone()).map_err(invalid)?;
                Self::from_pr(&p).map_err(HandlerError::permanent)
            }
            GITHUB_BRANCH_SYNCED => {
                let b: BranchItem =
                    serde_json::from_value(event.payload.clone()).map_err(invalid)?;
                let repo_id = i64::try_from(b.repository.id)
                    .map_err(|_| HandlerError::permanent("the repository id is too large"))?;
                Ok(Self {
                    is_pr: false,
                    repo_id,
                    url: format!(
                        "https://github.com/{}/tree/{}",
                        b.repository.full_name, b.branch
                    ),
                    repo_full_name: b.repository.full_name.clone(),
                    default_branch: b.repository.default_branch.clone(),
                    number: None,
                    branch: b.branch.clone(),
                    title: None,
                    body: None,
                    state: if b.exists { "active" } else { "deleted" },
                    base_ref: None,
                    author_login: None,
                    merged_at: None,
                    version: None,
                    origin: b.origin,
                    action: b.action.clone(),
                    delivery_id: b.delivery_id.clone(),
                    sender_login: b.sender_login.clone(),
                })
            }
            _ => Err(HandlerError::unsupported(
                "the GitHub event type is unknown",
            )),
        }
    }

    /// A pull-request item, however it arrived (an event or a direct fetch).
    pub(crate) fn from_pr(p: &PullRequestItem) -> Result<Self, &'static str> {
        let number = i32::try_from(p.number).map_err(|_| "the pull request number is too large")?;
        let repo_id =
            i64::try_from(p.repository.id).map_err(|_| "the repository id is too large")?;
        Ok(Self {
            is_pr: true,
            repo_id,
            repo_full_name: p.repository.full_name.clone(),
            default_branch: p.repository.default_branch.clone(),
            number: Some(number),
            branch: p.head_ref.clone(),
            url: p.url.clone(),
            title: Some(p.title.clone()),
            body: Some(p.body.clone()),
            state: pr_state(p),
            base_ref: Some(p.base_ref.clone()),
            author_login: p.author_login.clone(),
            merged_at: p.merged_at,
            version: Some(p.updated_at),
            origin: p.origin,
            action: p.action.clone(),
            delivery_id: p.delivery_id.clone(),
            sender_login: p.sender_login.clone(),
        })
    }

    fn exists(&self) -> bool {
        self.state != "deleted"
    }

    /// Copies the provider's current facts onto a stored row.
    pub(crate) fn project(&self, row: &mut LinkRow, now: Timestamp) {
        row.repo_full_name.clone_from(&self.repo_full_name);
        row.branch = Some(self.branch.clone());
        row.url.clone_from(&self.url);
        if self.is_pr {
            row.title.clone_from(&self.title);
            row.base_ref.clone_from(&self.base_ref);
            row.merged_at = self.merged_at;
            row.provider_updated_at = self.version;
            if self.author_login.is_some() {
                row.author_login.clone_from(&self.author_login);
            }
        }
        row.state = self.state.to_owned();
        row.updated_at = now;
    }

    /// A new row for `task_id` from the item's facts.
    pub(crate) fn fresh_row(
        &self,
        task_id: Uuid,
        closing: bool,
        source: &str,
        now: Timestamp,
    ) -> LinkRow {
        let mut row = LinkRow {
            id: Uuid::now_v7(),
            task_id,
            repo_id: self.repo_id,
            repo_full_name: self.repo_full_name.clone(),
            kind: if self.is_pr { "pr" } else { "branch" }.into(),
            number: self.number,
            branch: Some(self.branch.clone()),
            url: self.url.clone(),
            title: None,
            state: self.state.into(),
            closing,
            source: source.into(),
            author_login: None,
            merged_at: None,
            base_ref: None,
            provider_updated_at: None,
            explicit: false,
            removed_at: None,
            removed_reason: None,
            attention: false,
            created_at: now,
            updated_at: now,
            generation: 0,
        };
        self.project(&mut row, now);
        row
    }

    fn pr_action(&self) -> PrAction {
        match self.action.as_deref() {
            Some("opened") => PrAction::Opened,
            Some("ready_for_review") => PrAction::ReadyForReview,
            Some("review_requested") => PrAction::ReviewRequested,
            Some("closed") => PrAction::Closed,
            _ => PrAction::Other,
        }
    }
}

/// Who caused the item, as far as Wrapt knows (plan D9).
#[derive(Debug, Clone, Default)]
pub(crate) struct Who {
    pub(crate) login: Option<String>,
    pub(crate) handle: Option<String>,
    pub(crate) user: Option<UserId>,
    /// The user the automation acts as: the sender's, else the author's, else the system user.
    pub(crate) actor: Option<UserId>,
}

/// The own connections (plan D5) of the logins, one batched read; `login -> user`, lower-cased.
/// A failing read is retryable: attribution must not silently change on a blip.
async fn own_connections(
    deps: &TasksDeps,
    cx: &Ctx,
    logins: &[Option<&str>],
) -> Result<BTreeMap<String, Uuid>, HandlerError> {
    let mut all: Vec<String> = logins.iter().flatten().map(|l| (*l).to_owned()).collect();
    all.sort_unstable_by_key(|l| l.to_ascii_lowercase());
    all.dedup_by_key(|l| l.to_ascii_lowercase());
    if all.is_empty() {
        return Ok(BTreeMap::new());
    }
    deps.github
        .users_by_login(cx, &all)
        .await
        .map_err(retryable)
}

/// The person behind a login (plan D6): their own connection wins, else the admin mapping.
async fn mapped(
    deps: &TasksDeps,
    settings: &GithubSettings,
    own: &BTreeMap<String, Uuid>,
    login: Option<&str>,
) -> Result<Option<(String, UserId)>, HandlerError> {
    let Some(login) = login else {
        return Ok(None);
    };
    if let Some(id) = own.get(&login.to_ascii_lowercase()) {
        let id = UserId::from_uuid(*id);
        if let Some(user) = deps.identity.user(id).await.map_err(retryable)? {
            return Ok(Some((user.handle, id)));
        }
    }
    let Some(handle) = settings.handle_for(login) else {
        return Ok(None);
    };
    let found = deps
        .identity
        .users_by_handle(&[handle])
        .await
        .map_err(retryable)?;
    Ok(found.get(handle).map(|u| (handle.to_owned(), *u)))
}

async fn who(
    deps: &TasksDeps,
    cx: &Ctx,
    settings: &GithubSettings,
    item: &Item,
) -> Result<Who, HandlerError> {
    let own = own_connections(
        deps,
        cx,
        &[item.sender_login.as_deref(), item.author_login.as_deref()],
    )
    .await?;
    let sender = mapped(deps, settings, &own, item.sender_login.as_deref()).await?;
    let author = if sender.is_none() {
        mapped(deps, settings, &own, item.author_login.as_deref()).await?
    } else {
        None
    };
    let login = item
        .sender_login
        .clone()
        .or_else(|| item.author_login.clone());
    // `by_*` describe the login shown; the actor falls back from sender to author.
    let shown = if item.sender_login.is_some() {
        sender.clone()
    } else {
        author.clone()
    };
    Ok(Who {
        login,
        handle: shown.as_ref().map(|(h, _)| h.clone()),
        user: shown.as_ref().map(|(_, u)| *u),
        actor: sender.or(author).map(|(_, u)| u),
    })
}

/// The context the consumer writes under: actor `integration`/`github` on behalf of the mapped
/// user (or the system user), authorized as the system principal, same correlation id as the
/// event being handled.
fn automation_ctx(base: &Ctx, who: &Who) -> Result<Ctx, HandlerError> {
    let user = who.actor.unwrap_or(SYSTEM_USER_ID);
    let mut principal = Principal::system();
    // The actor names the person; authorization stays the system principal's (rights come from
    // its role, kind and groups, not from this field).
    principal.user_id = user;
    Ctx::builder(
        Actor::Integration {
            user_id: user,
            integration: "github".into(),
        },
        principal,
        base.clock().clone(),
    )
    .correlation_id(base.correlation_id())
    .build()
    .map_err(|_| HandlerError::permanent("the automation context is invalid"))
}

impl EventHandler for Github {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the GitHub item event version is unknown",
                ));
            }
            let item = Item::from_event(event)?;
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("tasks are not wired yet"))?;
            let settings = deps.settings.get(&GITHUB);
            let who = who(deps, cx.ctx(), &settings, &item).await?;
            let acx = automation_ctx(cx.ctx(), &who)?;
            let run = Arc::new(Run {
                consumer: cx.consumer().to_owned(),
                event_id: event.id,
                causation: cx.causation_id().as_uuid(),
                item,
                settings,
                who,
            });
            let service = Service::new(deps.clone());
            let caller = acx.clone();
            crate::fence::retry_tx(&deps.db, &acx, move |tx| {
                let (service, acx, run) = (service.clone(), caller.clone(), run.clone());
                Box::pin(async move { Box::pin(run.apply(&service, tx, &acx)).await })
            })
            .await
            .or_else(|failure| {
                // A purge is running: acknowledge the event and write nothing.
                if failure.is_fenced() {
                    return Ok(());
                }
                tracing::warn!(?failure, "the tasks GitHub consumer failed an attempt");
                Err(retryable(failure))
            })
        })
    }
}

/// Everything one delivery needs, fixed before the transaction.
struct Run {
    consumer: String,
    event_id: wrapt_events::EventId,
    causation: Uuid,
    item: Item,
    settings: GithubSettings,
    who: Who,
}

/// The inputs a plan is a function of, compared before and after locking.
#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    rows: Vec<LinkRow>,
    /// Per task: id, status, whether another closing PR link of it is draft or open, whether
    /// another closing PR link of it already raised the R4 notice.
    tasks: Vec<(Uuid, String, bool, bool)>,
}

/// What to do to one task's link, computed from a snapshot.
#[derive(Debug)]
pub(crate) struct Outcome {
    pub(crate) task_id: Uuid,
    pub(crate) change: Change,
    pub(crate) row: Option<LinkRow>,
    pub(crate) prev: Option<LinkRow>,
    pub(crate) decision: Decision,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Change {
    None,
    Insert,
    Revive,
    Update,
    Tombstone,
    /// A tombstone kept up to date with the provider; no events.
    Silent,
}

impl Run {
    fn project(&self, row: &mut LinkRow, now: Timestamp) {
        self.item.project(row, now);
    }

    fn fresh(&self, task_id: Uuid, key: &TaskKey, now: Timestamp) -> LinkRow {
        self.item
            .fresh_row(task_id, key.closing, key.source.as_str(), now)
    }

    fn trigger<'a>(
        &'a self,
        is_new: bool,
        prev: Option<&LinkRow>,
        row: &'a LinkRow,
    ) -> Trigger<'a> {
        let item = &self.item;
        if !item.is_pr {
            return if item.origin == Origin::Webhook
                && item.action.as_deref() == Some("created")
                && item.exists()
            {
                Trigger::BranchCreated
            } else {
                Trigger::Backfill
            };
        }
        if item.origin == Origin::Backfill || (item.origin == Origin::Reconcile && is_new) {
            return Trigger::Backfill;
        }
        let Some(state) = PrState::parse(item.state) else {
            return Trigger::Backfill;
        };
        Trigger::PullRequest {
            action: item.pr_action(),
            state,
            stored: prev.and_then(|p| PrState::parse(&p.state)),
            base_ref: row.base_ref.as_deref().unwrap_or(""),
        }
    }

    /// The pure plan for the snapshot: what to write per task and what the rules decide.
    fn plan(&self, keys: &[TaskKey], snap: &Snapshot, now: Timestamp) -> Vec<Outcome> {
        let mut outcomes = Vec::new();
        for (task_id, status, other_open, other_flagged) in &snap.tasks {
            let key = keys.iter().find(|k| k.task_id == *task_id);
            let prev = snap.rows.iter().find(|r| r.task_id == *task_id);
            let Ok(status) = status.parse::<TaskStatus>() else {
                continue;
            };
            let mut outcome = Outcome {
                task_id: *task_id,
                change: Change::None,
                row: None,
                prev: prev.cloned(),
                decision: Decision::Nothing,
            };
            let mut live: Option<(LinkRow, bool)> = None; // row to decide on, is_new
            match (prev, key) {
                (None, Some(key)) => {
                    if self.item.exists() {
                        outcome.change = Change::Insert;
                        live = Some((self.fresh(*task_id, key, now), true));
                    }
                }
                (Some(prev), key) if prev.live() => {
                    let mut row = prev.clone();
                    self.project(&mut row, now);
                    match key {
                        Some(key) => {
                            if !row.explicit {
                                row.closing = key.closing;
                                row.source = key.source.as_str().into();
                            }
                            outcome.change = Change::Update;
                            live = Some((row, false));
                        }
                        None if row.explicit || row.source == "branch_name" => {
                            outcome.change = Change::Update;
                            live = Some((row, false));
                        }
                        None => {
                            row.removed_at = Some(now);
                            row.removed_reason = Some(RemovedReason::KeyRemoved);
                            outcome.change = Change::Tombstone;
                            outcome.row = Some(row);
                        }
                    }
                }
                (Some(prev), key) => {
                    let mut row = prev.clone();
                    self.project(&mut row, now);
                    match (prev.removed_reason, key) {
                        (Some(RemovedReason::KeyRemoved), Some(key)) => {
                            row.removed_at = None;
                            row.removed_reason = None;
                            if !row.explicit {
                                row.closing = key.closing;
                                row.source = key.source.as_str().into();
                            }
                            outcome.change = Change::Revive;
                            live = Some((row, true));
                        }
                        _ => {
                            outcome.change = Change::Silent;
                            outcome.row = Some(row);
                        }
                    }
                }
                (None, None) => {}
            }
            if let Some((mut row, is_new)) = live {
                let trigger = self.trigger(is_new, outcome.prev.as_ref(), &row);
                let mut decision = rules::decide(&Input {
                    settings: &self.settings,
                    repo: &row.repo_full_name,
                    default_branch: &self.item.default_branch,
                    status,
                    closing: row.closing,
                    other_open_closing: *other_open,
                    trigger,
                });
                if decision == Decision::ClosedUnmergedNotice {
                    // The notice needs a known link whose state really changed.
                    // A task that already holds the notice (P is true) raises no second one.
                    let changed = outcome.prev.as_ref().is_some_and(|p| p.state != row.state);
                    if changed && outcome.change != Change::Insert && !*other_flagged {
                        row.attention = true;
                    } else {
                        decision = Decision::Nothing;
                    }
                }
                outcome.decision = decision;
                outcome.row = Some(row);
            }
            outcomes.push(outcome);
        }
        outcomes
    }

    async fn snapshot(
        &self,
        tx: &mut Tx,
        task_ids: &[Uuid],
        statuses: Option<&HashMap<Uuid, String>>,
    ) -> Result<Snapshot, Failure> {
        let item = &self.item;
        let rows = if item.is_pr {
            store::pr_rows(tx, item.repo_id, item.number.unwrap_or_default()).await?
        } else {
            store::branch_rows(tx, item.repo_id, &item.branch).await?
        };
        let found: HashMap<Uuid, String> = if let Some(s) = statuses {
            s.clone()
        } else {
            let list: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT id,status FROM tasks.task WHERE id = ANY($1) AND deleted_at IS NULL",
            )
            .bind(task_ids)
            .fetch_all(&mut **tx)
            .await?;
            list.into_iter().collect()
        };
        let mut tasks = Vec::new();
        for id in task_ids {
            if let Some(status) = found.get(id) {
                let other = store::other_open_closing(tx, *id, item.repo_id, item.number).await?;
                let flagged = store::other_attention(tx, *id, item.repo_id, item.number).await?;
                tasks.push((*id, status.clone(), other, flagged));
            }
        }
        Ok(Snapshot { rows, tasks })
    }

    async fn apply(&self, service: &Service, tx: &mut Tx, cx: &Ctx) -> Result<(), Failure> {
        if !crate::fence::dedupe(tx, &self.consumer, self.event_id).await? {
            return Ok(());
        }
        let item = &self.item;
        let candidates = if item.is_pr {
            keys::extract(
                Some(&item.branch),
                item.title.as_deref(),
                item.body.as_deref(),
            )
        } else {
            keys::extract(Some(&item.branch), None, None)
        };
        let task_keys = keys::resolve_tasks(&service.deps.graph, tx, &candidates).await?;

        // 3. Plan without locks.
        let first_rows = if item.is_pr {
            store::pr_rows(tx, item.repo_id, item.number.unwrap_or_default()).await?
        } else {
            store::branch_rows(tx, item.repo_id, &item.branch).await?
        };
        if let (Some(version), Some(mark)) = (item.version, store::watermark(&first_rows))
            && version < mark
        {
            return Ok(());
        }
        after_first_read().await;
        let mut ids: Vec<Uuid> = task_keys
            .iter()
            .map(|k| k.task_id)
            .chain(first_rows.iter().map(|r| r.task_id))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Ok(());
        }
        let now = cx.now();
        let before = self.snapshot(tx, &ids, None).await?;
        let planned = self.plan(&task_keys, &before, now);
        let targets: Vec<TaskStatus> = planned
            .iter()
            .filter_map(|o| match o.decision {
                Decision::Move { to, .. } => Some(to),
                _ => None,
            })
            .collect();

        // 4. Lock in the canonical order: rank columns, task rows by id, then re-read.
        repo::column_locks(tx, &targets).await?;
        let mut rows: HashMap<Uuid, TaskRow> = HashMap::new();
        for id in &ids {
            match repo::read(
                tx,
                &service.deps.graph,
                cx.principal(),
                Which::Id(*id),
                false,
                true,
            )
            .await
            {
                Ok(record) => {
                    rows.insert(*id, record.row);
                }
                Err(Failure::Error(wrapt_tasks_api::TasksError::NotFound)) => {}
                Err(other) => return Err(other),
            }
        }
        let statuses: HashMap<Uuid, String> =
            rows.iter().map(|(id, r)| (*id, r.status.clone())).collect();
        let after = self.snapshot(tx, &ids, Some(&statuses)).await?;
        if after != before {
            return Err(Failure::Restart);
        }
        // The unlocked check can miss a newer write that landed before `before` was read; it
        // shows identically in both snapshots, so check freshness again on the locked one.
        if let (Some(version), Some(mark)) = (item.version, store::watermark(&after.rows))
            && version < mark
        {
            return Ok(());
        }
        let outcomes = self.plan(&task_keys, &after, now);

        // 5 and 6. Write links and events, then move; then settle the R4 predicate (D8).
        let mut touched = Vec::new();
        for outcome in outcomes {
            let Some(task) = rows.get(&outcome.task_id) else {
                continue;
            };
            self.write(service, tx, cx, task, &outcome).await?;
            touched.push(outcome.task_id);
            if let Decision::Move { to, rule, event } = outcome.decision {
                let Some(row) = &outcome.row else { continue };
                let cause = StatusCause {
                    kind: "github".into(),
                    rule: rule.as_str().into(),
                    event: event.as_str().into(),
                    repo_full_name: row.repo_full_name.clone(),
                    number: row.number.map(i64::from),
                    branch: if row.kind == "branch" {
                        row.branch.clone()
                    } else {
                        None
                    },
                    url: row.url.clone(),
                    by_login: self.who.login.clone(),
                    by_user_id: self.who.user.map(|u| u.as_uuid()),
                    by_handle: self.who.handle.clone(),
                    delivery_id: self.item.delivery_id.clone(),
                };
                let mover = service.with_automation(Some(self.causation), Some(cause));
                mover
                    .update_in(
                        tx,
                        cx,
                        Which::Id(outcome.task_id),
                        TaskPatch {
                            status: Some(to),
                            ..TaskPatch::default()
                        },
                        None,
                        None,
                    )
                    .await?;
            }
        }
        let settler = service.with_automation(Some(self.causation), None);
        for id in touched {
            attention::settle(&settler, tx, cx, id).await?;
        }
        Ok(())
    }

    async fn write(
        &self,
        service: &Service,
        tx: &mut Tx,
        _cx: &Ctx,
        task: &TaskRow,
        o: &Outcome,
    ) -> Result<(), Failure> {
        let service = service.with_automation(Some(self.causation), None);
        write_outcome(
            &service,
            tx,
            task,
            o,
            self.who.login.clone(),
            self.item.delivery_id.clone(),
            None,
        )
        .await
    }
}

/// Writes one planned change of one task's link and emits its events. The task row must be
/// locked; `service` carries the causation of what is written.
pub(crate) async fn write_outcome(
    service: &Service,
    tx: &mut Tx,
    task: &TaskRow,
    o: &Outcome,
    by_login: Option<String>,
    delivery_id: Option<String>,
    client_key: Option<&str>,
) -> Result<(), Failure> {
    let Some(row) = &o.row else { return Ok(()) };
    match o.change {
        Change::None => {}
        Change::Insert => {
            store::insert(tx, row).await?;
            service
                .emit(
                    tx,
                    "tasks.code_link.added",
                    task,
                    &CodeLinkAddedV1 {
                        link: snapshot_of(row),
                        delivery_id,
                        by_login,
                    },
                    client_key,
                    None,
                )
                .await?;
        }
        Change::Revive => {
            store::save(tx, row).await?;
            service
                .emit(
                    tx,
                    "tasks.code_link.added",
                    task,
                    &CodeLinkAddedV1 {
                        link: snapshot_of(row),
                        delivery_id,
                        by_login,
                    },
                    client_key,
                    None,
                )
                .await?;
        }
        Change::Silent => {
            if o.prev.as_ref().is_none_or(|p| differs(p, row)) {
                store::save(tx, row).await?;
            }
        }
        Change::Tombstone => {
            store::save(tx, row).await?;
            service
                .emit(
                    tx,
                    "tasks.code_link.removed",
                    task,
                    &CodeLinkRemovedV1 {
                        link_id: row.id,
                        kind: row.kind.clone(),
                        repo_full_name: row.repo_full_name.clone(),
                        number: row.number.map(i64::from),
                        branch: row.branch.clone(),
                        url: row.url.clone(),
                        reason: match row.removed_reason {
                            Some(RemovedReason::Unlinked) => CodeLinkRemoval::Unlinked,
                            _ => CodeLinkRemoval::KeyRemoved,
                        },
                    },
                    None,
                    None,
                )
                .await?;
        }
        Change::Update => {
            let Some(prev) = &o.prev else { return Ok(()) };
            if differs(prev, row) {
                store::save(tx, row).await?;
            }
            let changes = CodeLinkChanges {
                title: (prev.title != row.title)
                    .then(|| row.title.clone())
                    .flatten(),
                closing: (prev.closing != row.closing).then_some(row.closing),
                source: (prev.source != row.source).then(|| row.source.clone()),
                base_ref: (prev.base_ref != row.base_ref)
                    .then(|| row.base_ref.clone())
                    .flatten(),
                author_login: (prev.author_login != row.author_login)
                    .then(|| row.author_login.clone())
                    .flatten(),
            };
            if prev.state != row.state {
                service
                    .emit(
                        tx,
                        "tasks.code_link.state_changed",
                        task,
                        &CodeLinkStateChangedV1 {
                            link_id: row.id,
                            kind: row.kind.clone(),
                            repo_full_name: row.repo_full_name.clone(),
                            number: row.number.map(i64::from),
                            branch: row.branch.clone(),
                            url: row.url.clone(),
                            title: row.title.clone(),
                            from: prev.state.clone(),
                            to: row.state.clone(),
                            base_ref: row.base_ref.clone(),
                            delivery_id,
                            by_login,
                            closed_unmerged_notice: row.attention && !prev.attention,
                        },
                        None,
                        None,
                    )
                    .await?;
            }
            if changes != CodeLinkChanges::default() {
                service
                    .emit(
                        tx,
                        "tasks.code_link.updated",
                        task,
                        &CodeLinkUpdatedV1 {
                            link_id: row.id,
                            changes,
                        },
                        None,
                        None,
                    )
                    .await?;
            }
        }
    }
    Ok(())
}

/// Whether a write would change anything but the write time.
pub(crate) fn differs(prev: &LinkRow, row: &LinkRow) -> bool {
    let mut same = row.clone();
    same.updated_at = prev.updated_at;
    same != *prev
}

pub(crate) fn snapshot_of(row: &LinkRow) -> CodeLinkSnapshot {
    CodeLinkSnapshot {
        id: row.id,
        kind: row.kind.clone(),
        provider: "github".into(),
        repo_full_name: row.repo_full_name.clone(),
        number: row.number.map(i64::from),
        branch: row.branch.clone(),
        url: row.url.clone(),
        title: row.title.clone(),
        state: row.state.clone(),
        closing: row.closing,
        source: row.source.clone(),
        author_login: row.author_login.clone(),
    }
}
