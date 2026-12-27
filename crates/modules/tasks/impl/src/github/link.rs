//! Manual code links (plan D10, TSK-FR-53): link a pull request by URL, unlink, and read the
//! links of a task. Threads' hand-off (`tasks.thread_prs`) uses the same write path.
//!
//! GitHub is read **before** the transaction. The write follows the lock order of the
//! `tasks.github` consumer (plan D6 step 4): plan without locks, the rank-column locks of the
//! decided target statuses, the task rows in id order, then a re-read; a changed plan restarts
//! the transaction. [`attention::settle`] runs after every write.

use std::collections::{BTreeMap, HashMap};

use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, Version, id::UserId, principal::SYSTEM_USER_ID, time::Timestamp};
use wrapt_db::Tx;
use wrapt_integrations_api::IntegrationsError;
use wrapt_tasks_api::{
    CodeLink, CodeLinkAuthor, CodeLinkKind, CodeLinkRepository, CodeLinkSource, CodeLinkState,
    CodeLinkUser, LinkOrigin, LinkPullRequest, StatusCause, TaskPatch, TaskStatus, TasksError,
};

use super::{
    attention,
    consumer::{Change, Item, Outcome, write_outcome},
    payload::PullRequestItem,
    rules::{self, Decision, Input, PrState, Trigger},
    settings::{GITHUB, GithubSettings},
    store::{self, LinkRow, RemovedReason},
};
use crate::{
    repo::{self, Record, TaskRow, Which},
    service::{Failure, Service, require_row, retry_rank_tx, unavailable},
};

/// What a plan is a function of for one task, compared before and after locking.
#[derive(Debug, Clone, PartialEq)]
struct TaskSnap {
    id: Uuid,
    status: String,
    prev: Option<LinkRow>,
    other_open: bool,
}

/// The pull request's rows over all tasks (tombstones included) and the per-task inputs.
#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    watermark: Option<Timestamp>,
    /// The row that carries the watermark: the newest facts stored for the pull request.
    newest: Option<LinkRow>,
    tasks: Vec<TaskSnap>,
}

/// What a snapshot write did.
pub(crate) struct PrLinked {
    /// The row after the write, as stored.
    pub(crate) link: LinkRow,
    /// The task's row for this pull request before the write: live, or a tombstone.
    pub(crate) before: Option<LinkRow>,
}

/// The caller-visible choices on a link that an undo restores.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Facets {
    pub(crate) closing: bool,
    pub(crate) source: String,
    pub(crate) explicit: bool,
}

impl Facets {
    pub(crate) fn of(row: &LinkRow) -> Self {
        Self {
            closing: row.closing,
            source: row.source.clone(),
            explicit: row.explicit,
        }
    }
}

/// What reverting a manual add needs: the row as the add left it, and as it was before.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct AddUndo {
    /// The row's lifecycle generation after the add.
    pub(crate) generation: i64,
    /// `closing`, `source` and `explicit` after the add.
    pub(crate) written: Facets,
    /// The same before the add; `None` when the add created the row.
    pub(crate) prev: Option<Facets>,
    /// Whether the row was live before the add.
    pub(crate) prev_live: bool,
    /// The tombstone's reason when the add revived one.
    pub(crate) prev_reason: Option<String>,
}

impl AddUndo {
    pub(crate) fn new(before: Option<&LinkRow>, after: &LinkRow) -> Self {
        Self {
            generation: after.generation,
            written: Facets::of(after),
            prev: before.map(Facets::of),
            prev_live: before.is_some_and(LinkRow::live),
            prev_reason: before
                .and_then(|b| b.removed_reason)
                .map(|r| r.as_str().to_owned()),
        }
    }

    /// Whether the add changed nothing an undo would restore.
    pub(crate) fn is_noop(&self) -> bool {
        self.prev_live && self.prev.as_ref() == Some(&self.written)
    }
}

/// What the caller asked for, fixed before the transaction.
#[derive(Clone)]
pub(crate) struct Request {
    pub(crate) item: Item,
    pub(crate) closing: Option<bool>,
    pub(crate) origin: LinkOrigin,
    pub(crate) settings: GithubSettings,
}

impl Request {
    const fn source(&self) -> &'static str {
        match self.origin {
            LinkOrigin::Api => "api",
            LinkOrigin::Thread => "thread",
        }
    }

    /// The pure plan for one task.
    fn plan(&self, snap: &Snapshot, task: &TaskSnap, now: Timestamp) -> Option<Outcome> {
        let status = task.status.parse::<TaskStatus>().ok()?;
        let item = &self.item;
        let stale = item
            .version
            .zip(snap.watermark)
            .is_some_and(|(version, mark)| version < mark);
        let (change, mut row) = match &task.prev {
            None => {
                let mut row =
                    item.fresh_row(task.id, self.closing.unwrap_or(true), self.source(), now);
                // Facts older than the stored ones never start a new row.
                if let Some(newest) = snap.newest.as_ref().filter(|_| stale) {
                    row.state.clone_from(&newest.state);
                    row.title.clone_from(&newest.title);
                    row.base_ref.clone_from(&newest.base_ref);
                    row.branch.clone_from(&newest.branch);
                    row.author_login.clone_from(&newest.author_login);
                    row.merged_at = newest.merged_at;
                    row.provider_updated_at = newest.provider_updated_at;
                }
                (Change::Insert, row)
            }
            Some(prev) => {
                let mut row = prev.clone();
                if stale {
                    row.updated_at = now;
                } else {
                    item.project(&mut row, now);
                }
                // A caller's earlier choice stands when this call makes none.
                if !(prev.live() && prev.explicit && self.closing.is_none()) {
                    row.closing = self.closing.unwrap_or(true);
                    row.source = self.source().into();
                }
                row.removed_at = None;
                row.removed_reason = None;
                let change = if prev.live() {
                    Change::Update
                } else {
                    Change::Revive
                };
                (change, row)
            }
        };
        row.explicit = true;
        let decision = PrState::parse(&row.state).map_or(Decision::Nothing, |state| {
            rules::decide(&Input {
                settings: &self.settings,
                repo: &row.repo_full_name,
                default_branch: &item.default_branch,
                status,
                closing: row.closing,
                other_open_closing: task.other_open,
                trigger: Trigger::ManualLink {
                    state,
                    base_ref: row.base_ref.as_deref().unwrap_or(""),
                },
            })
        });
        Some(Outcome {
            task_id: task.id,
            change,
            row: Some(row),
            prev: task.prev.clone(),
            decision,
        })
    }
}

fn source_of(text: &str) -> Result<CodeLinkSource, Failure> {
    Ok(match text {
        "branch_name" => CodeLinkSource::BranchName,
        "title" => CodeLinkSource::Title,
        "body" => CodeLinkSource::Body,
        "api" => CodeLinkSource::Api,
        "thread" => CodeLinkSource::Thread,
        other => return Err(unavailable(other).into()),
    })
}

fn state_of(text: &str) -> Result<CodeLinkState, Failure> {
    Ok(match text {
        "active" => CodeLinkState::Active,
        "deleted" => CodeLinkState::Deleted,
        "draft" => CodeLinkState::Draft,
        "open" => CodeLinkState::Open,
        "merged" => CodeLinkState::Merged,
        "closed" => CodeLinkState::Closed,
        other => return Err(unavailable(other).into()),
    })
}

impl Service {
    /// Reads one pull request through the integrations API, as the JSON of its synced event.
    /// The body is dropped: manual links never read it, and a proposal carries this value.
    pub(crate) async fn read_pull_request_snapshot(
        &self,
        cx: &Ctx,
        repository: &str,
        number: u64,
    ) -> Result<serde_json::Value, Failure> {
        let found = self
            .deps
            .github
            .pull_request(cx, repository, number)
            .await
            .map_err(|error| match error {
                IntegrationsError::ProviderUnavailable => TasksError::ProviderUnavailable,
                other => {
                    tracing::warn!(code = other.code(), "the GitHub read failed");
                    TasksError::Unavailable
                }
            })?;
        let synced = found.ok_or(TasksError::PullRequestNotFound)?;
        let mut value = serde_json::to_value(&synced).map_err(unavailable)?;
        if let Some(object) = value.as_object_mut() {
            object.insert("body".into(), serde_json::Value::String(String::new()));
        }
        Ok(value)
    }

    /// A snapshot as an item the rules understand.
    pub(crate) fn item_of_snapshot(value: &serde_json::Value) -> Result<Item, Failure> {
        let parsed: PullRequestItem = serde_json::from_value(value.clone()).map_err(unavailable)?;
        Item::from_pr(&parsed).map_err(|_| unavailable("pull request").into())
    }

    /// Reads one pull request through the integrations API, as an item the rules understand.
    pub(crate) async fn read_pull_request(
        &self,
        cx: &Ctx,
        repository: &str,
        number: u64,
    ) -> Result<Item, Failure> {
        let value = self
            .read_pull_request_snapshot(cx, repository, number)
            .await?;
        Self::item_of_snapshot(&value)
    }

    /// Checks that the caller may write the task, before anything is read from GitHub.
    pub(crate) async fn authorize_link(
        &self,
        cx: &Ctx,
        which: Which,
        expected: Option<Version>,
    ) -> Result<(), Failure> {
        let mut tx = self.begin(cx).await?;
        let row = repo::read(
            &mut tx,
            &self.deps.graph,
            cx.principal(),
            which,
            false,
            false,
        )
        .await?
        .row;
        require_row(cx, Action::Write, &row)?;
        self.agent_write(cx, expected)?;
        Ok(())
    }

    /// Links a pull request to the task named by `key` (REST, MCP and the service call).
    #[tracing::instrument(skip_all)]
    pub(crate) async fn link_pull_request_cmd(
        &self,
        cx: &Ctx,
        key: &str,
        input: LinkPullRequest,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<(CodeLink, Vec<Uuid>), Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        self.authorize_link(cx, which, expected).await?;
        let item = self
            .read_pull_request(cx, &input.repository, input.number)
            .await?;
        let request = Request {
            item,
            closing: input.closing,
            origin: input.source,
            settings: self.deps.settings.get(&GITHUB),
        };
        let (s, caller, client_key) = (self.clone(), cx.clone(), client_key.map(str::to_owned));
        let done = retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, request, client_key) = (
                s.clone(),
                caller.clone(),
                request.clone(),
                client_key.clone(),
            );
            Box::pin(async move {
                Box::pin(s.link_pr_in(
                    tx,
                    &cx,
                    &[which],
                    true,
                    &request,
                    expected,
                    client_key.as_deref(),
                    None,
                ))
                .await
            })
        })
        .await?;
        let (task, row) = done.into_iter().next().ok_or(TasksError::NotFound)?;
        let link = self
            .link_dtos(cx, std::slice::from_ref(&row))
            .await?
            .remove(0);
        Ok((link, vec![task.id]))
    }

    async fn snapshot(&self, tx: &mut Tx, ids: &[Uuid], item: &Item) -> Result<Snapshot, Failure> {
        let rows = store::pr_rows(tx, item.repo_id, item.number.unwrap_or_default()).await?;
        let found: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id,status FROM tasks.task WHERE id = ANY($1) AND deleted_at IS NULL ORDER BY id",
        )
        .bind(ids)
        .fetch_all(&mut **tx)
        .await?;
        let mut tasks = Vec::new();
        for (id, status) in found {
            let other_open = store::other_open_closing(tx, id, item.repo_id, item.number).await?;
            tasks.push(TaskSnap {
                id,
                status,
                prev: rows.iter().find(|r| r.task_id == id).cloned(),
                other_open,
            });
        }
        let newest = rows
            .iter()
            .filter(|r| r.provider_updated_at.is_some())
            .max_by_key(|r| r.provider_updated_at)
            .cloned();
        Ok(Snapshot {
            watermark: store::watermark(&rows),
            newest,
            tasks,
        })
    }

    /// Links the request's pull request to every task in `targets`, in one transaction.
    ///
    /// `strict` makes a task the caller cannot read an error (a single, named task); otherwise
    /// such tasks are skipped (Threads' `works_on` set). `causation` is the event that caused the
    /// call, if any.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn link_pr_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        targets: &[Which],
        strict: bool,
        request: &Request,
        expected: Option<Version>,
        client_key: Option<&str>,
        causation: Option<Uuid>,
    ) -> Result<Vec<(TaskRow, LinkRow)>, Failure> {
        let item = &request.item;
        // 1. Resolve and plan without locks.
        let mut ids = Vec::new();
        for which in targets {
            match repo::read(tx, &self.deps.graph, cx.principal(), *which, false, false).await {
                Ok(record) => ids.push(record.row.id),
                Err(Failure::Error(TasksError::NotFound)) if !strict => {}
                Err(other) => return Err(other),
            }
        }
        ids.sort_unstable();
        ids.dedup();
        let now = cx.now();
        let before = self.snapshot(tx, &ids, item).await?;
        let planned: Vec<Outcome> = before
            .tasks
            .iter()
            .filter_map(|task| request.plan(&before, task, now))
            .collect();
        let statuses: Vec<TaskStatus> = planned
            .iter()
            .filter_map(|o| match o.decision {
                Decision::Move { to, .. } => Some(to),
                _ => None,
            })
            .collect();
        // 2. Lock: rank columns, then the task rows in id order.
        repo::column_locks(tx, &statuses).await?;
        let mut records: Vec<Record> = Vec::new();
        for id in &ids {
            match repo::read(
                tx,
                &self.deps.graph,
                cx.principal(),
                Which::Id(*id),
                false,
                true,
            )
            .await
            {
                Ok(record) => records.push(record),
                Err(Failure::Error(TasksError::NotFound)) if !strict => {}
                Err(other) => return Err(other),
            }
        }
        for record in &records {
            require_row(cx, Action::Write, &record.row)?;
            self.check_version(record, expected).await?;
        }
        if !records.is_empty() {
            self.agent_write(cx, expected)?;
        }
        // 3. Re-read; a changed plan restarts the transaction.
        let after = self.snapshot(tx, &ids, item).await?;
        if after != before {
            return Err(Failure::Restart);
        }
        // 4. Write links and events, move, then settle the R4 predicate.
        let writer = self.with_automation(causation, None);
        let mut out = Vec::new();
        for task in &after.tasks {
            let Some(record) = records.iter().find(|r| r.row.id == task.id) else {
                continue;
            };
            let Some(outcome) = request.plan(&after, task, now) else {
                continue;
            };
            write_outcome(&writer, tx, &record.row, &outcome, None, None, client_key).await?;
            let Some(row) = outcome.row.clone() else {
                continue;
            };
            if let Decision::Move { to, rule, event } = outcome.decision {
                let cause = self
                    .manual_cause(cx, &row, rule.as_str(), event.as_str())
                    .await?;
                let mover = self.with_automation(causation, Some(cause));
                mover
                    .update_in(
                        tx,
                        cx,
                        Which::Id(task.id),
                        TaskPatch {
                            status: Some(to),
                            ..TaskPatch::default()
                        },
                        expected,
                        None,
                    )
                    .await?;
            }
            out.push((record.row.clone(), row));
        }
        for (task, _) in &out {
            attention::settle(&writer, tx, cx, task.id).await?;
        }
        Ok(out)
    }

    /// The cause of a status move made by a manual link: the caller, by id and handle.
    async fn manual_cause(
        &self,
        cx: &Ctx,
        row: &LinkRow,
        rule: &str,
        event: &str,
    ) -> Result<StatusCause, Failure> {
        let by = cx.actor().user_id();
        let (by_user_id, by_handle) = if by == SYSTEM_USER_ID {
            (None, None)
        } else {
            let handle = self
                .deps
                .identity
                .user(by)
                .await
                .map_err(unavailable)?
                .map(|u| u.handle);
            (Some(by.as_uuid()), handle)
        };
        Ok(StatusCause {
            kind: "github".into(),
            rule: rule.into(),
            event: event.into(),
            repo_full_name: row.repo_full_name.clone(),
            number: row.number.map(i64::from),
            branch: None,
            url: row.url.clone(),
            by_login: None,
            by_user_id,
            by_handle,
            delivery_id: None,
        })
    }

    /// Unlinks one link of the task named by `key`.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn unlink_code_cmd(
        &self,
        cx: &Ctx,
        key: &str,
        link_id: Uuid,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<Vec<Uuid>, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let (s, caller, client_key) = (self.clone(), cx.clone(), client_key.map(str::to_owned));
        retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, client_key) = (s.clone(), caller.clone(), client_key.clone());
            Box::pin(async move {
                s.unlink_in(tx, &cx, which, link_id, expected, client_key.as_deref())
                    .await
            })
        })
        .await
    }

    pub(crate) async fn unlink_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        link_id: Uuid,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<Vec<Uuid>, Failure> {
        // No status can move, so no column lock: the task row lock comes first.
        let record = repo::read(tx, &self.deps.graph, cx.principal(), which, false, true).await?;
        require_row(cx, Action::Write, &record.row)?;
        self.agent_write(cx, expected)?;
        self.check_version(&record, expected).await?;
        let prev = store::live_link(tx, record.row.id, link_id)
            .await?
            .ok_or(TasksError::NotFound)?;
        let mut row = prev.clone();
        row.removed_at = Some(cx.now());
        row.removed_reason = Some(RemovedReason::Unlinked);
        row.updated_at = cx.now();
        let outcome = Outcome {
            task_id: record.row.id,
            change: Change::Tombstone,
            row: Some(row),
            prev: Some(prev),
            decision: Decision::Nothing,
        };
        let writer = self.with_automation(None, None);
        write_outcome(&writer, tx, &record.row, &outcome, None, None, client_key).await?;
        attention::settle(&writer, tx, cx, record.row.id).await?;
        Ok(vec![record.row.id])
    }

    /// Links the snapshot's pull request to the task named by `key` inside the caller's
    /// transaction (MCP and C8). The snapshot was read before the transaction opened; the rules
    /// and the watermark guard decide what it changes.
    pub(crate) async fn link_pr_snapshot_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        snapshot: &serde_json::Value,
        closing: Option<bool>,
        expected: Option<Version>,
    ) -> Result<PrLinked, Failure> {
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let request = Request {
            item: Self::item_of_snapshot(snapshot)?,
            closing,
            origin: LinkOrigin::Api,
            settings: self.deps.settings.get(&GITHUB),
        };
        let record = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false).await?;
        let number = request.item.number.unwrap_or_default();
        let before = store::pr_rows(tx, request.item.repo_id, number)
            .await?
            .into_iter()
            .find(|r| r.task_id == record.row.id);
        // A changed plan restarts the transaction; nothing is written before that check, so the
        // retry can happen here when the caller has no retry loop (C8).
        let mut attempts = 0;
        let done = loop {
            match Box::pin(self.link_pr_in(tx, cx, &[which], true, &request, expected, None, None))
                .await
            {
                Err(Failure::Restart) if attempts < 3 => attempts += 1,
                other => break other?,
            }
        };
        let (_, link) = done.into_iter().next().ok_or(TasksError::NotFound)?;
        // The row as stored: the plan's copy has not seen the write's generation.
        let link = store::link_by_id(tx, link.id).await?.unwrap_or(link);
        Ok(PrLinked { link, before })
    }

    /// Undoes an add that was applied through a proposal. `false` is a conflict: the row is
    /// gone, or its lifecycle or the choices the add wrote changed since.
    pub(crate) async fn undo_pr_add_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        task_id: Uuid,
        link_id: Uuid,
        undo: &AddUndo,
    ) -> Result<bool, Failure> {
        let record = repo::read(
            tx,
            &self.deps.graph,
            cx.principal(),
            Which::Id(task_id),
            false,
            true,
        )
        .await?;
        require_row(cx, Action::Write, &record.row)?;
        let Some(current) = store::link_by_id(tx, link_id).await? else {
            return Ok(false);
        };
        if current.task_id != task_id
            || !current.live()
            || current.generation != undo.generation
            || Facets::of(&current) != undo.written
        {
            return Ok(false);
        }
        let now = cx.now();
        let mut row = current.clone();
        if let Some(prev) = &undo.prev {
            row.closing = prev.closing;
            row.source.clone_from(&prev.source);
            row.explicit = prev.explicit;
        }
        row.updated_at = now;
        let change = if undo.prev_live {
            Change::Update
        } else {
            row.removed_at = Some(now);
            row.removed_reason = Some(match undo.prev_reason.as_deref() {
                Some("key_removed") => RemovedReason::KeyRemoved,
                _ => RemovedReason::Unlinked,
            });
            Change::Tombstone
        };
        let outcome = Outcome {
            task_id,
            change,
            row: Some(row),
            prev: Some(current),
            decision: Decision::Nothing,
        };
        let writer = self.with_automation(None, None);
        write_outcome(&writer, tx, &record.row, &outcome, None, None, None).await?;
        attention::settle(&writer, tx, cx, task_id).await?;
        Ok(true)
    }

    /// The live pull-request link of a task for `repository` (any case) and `number`.
    pub(crate) async fn find_live_pr(
        &self,
        tx: &mut Tx,
        task_id: Uuid,
        repository: &str,
        number: u64,
    ) -> Result<Option<LinkRow>, Failure> {
        Ok(store::task_links(tx, task_id).await?.into_iter().find(|l| {
            l.kind == "pr"
                && l.number.and_then(|n| u64::try_from(n).ok()) == Some(number)
                && l.repo_full_name.eq_ignore_ascii_case(repository)
        }))
    }

    /// Unlinks the task's live link to the pull request at `repository#number`.
    pub(crate) async fn unlink_pr_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        repository: &str,
        number: u64,
        expected: Option<Version>,
    ) -> Result<LinkRow, Failure> {
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let record = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false).await?;
        let link = self
            .find_live_pr(tx, record.row.id, repository, number)
            .await?
            .ok_or(TasksError::NotFound)?;
        self.unlink_in(tx, cx, which, link.id, expected, None)
            .await?;
        Ok(link)
    }

    /// Brings a tombstoned link back as an explicit link, with the fields it had. `false` when
    /// the row is gone or already live (the caller reports a conflict). No GitHub read.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn revive_link_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        task_id: Uuid,
        repo_id: i64,
        number: i32,
        link_id: Uuid,
        generation: i64,
    ) -> Result<bool, Failure> {
        let record = repo::read(
            tx,
            &self.deps.graph,
            cx.principal(),
            Which::Id(task_id),
            false,
            true,
        )
        .await?;
        require_row(cx, Action::Write, &record.row)?;
        let Some(prev) = store::pr_rows(tx, repo_id, number)
            .await?
            .into_iter()
            .find(|r| r.id == link_id && r.task_id == task_id)
        else {
            return Ok(false);
        };
        // A later unlink and relink (or any other lifecycle change) moved the generation on.
        if prev.live() || prev.generation != generation {
            return Ok(false);
        }
        let mut row = prev.clone();
        row.removed_at = None;
        row.removed_reason = None;
        row.explicit = true;
        row.updated_at = cx.now();
        let outcome = Outcome {
            task_id,
            change: Change::Revive,
            row: Some(row),
            prev: Some(prev),
            decision: Decision::Nothing,
        };
        let writer = self.with_automation(None, None);
        write_outcome(&writer, tx, &record.row, &outcome, None, None, None).await?;
        attention::settle(&writer, tx, cx, task_id).await?;
        Ok(true)
    }

    /// The live links of a task as the caller may read them.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn code_links_list(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<(Vec<CodeLink>, Vec<Uuid>), Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let task = repo::read(
            &mut tx,
            &self.deps.graph,
            cx.principal(),
            which,
            false,
            false,
        )
        .await?
        .row;
        require_row(cx, Action::Read, &task)?;
        let rows = store::task_links(&mut tx, task.id).await?;
        drop(tx);
        Ok((self.link_dtos(cx, &rows).await?, vec![task.id]))
    }

    /// Reader DTOs for rows, with each author's mapped Wrapt user named (never a raw id). The
    /// person's own connection wins over the admin mapping (plan D6); a failing connection read
    /// degrades to the admin mapping so a drawer opens when GitHub is unwired.
    pub(crate) async fn link_dtos(
        &self,
        cx: &Ctx,
        rows: &[LinkRow],
    ) -> Result<Vec<CodeLink>, Failure> {
        let settings = self.deps.settings.get(&GITHUB);
        let mut logins: Vec<String> = rows.iter().filter_map(|r| r.author_login.clone()).collect();
        logins.sort_unstable_by_key(|l| l.to_ascii_lowercase());
        logins.dedup_by_key(|l| l.to_ascii_lowercase());
        let own = if logins.is_empty() {
            BTreeMap::new()
        } else {
            match self.deps.github.users_by_login(cx, &logins).await {
                Ok(found) => found,
                Err(error) => {
                    tracing::warn!(%error, "the GitHub connections could not be read; using the admin mapping");
                    BTreeMap::new()
                }
            }
        };
        // login (lower-cased) -> user, own connection first, else the admin handle.
        let mut by_login: HashMap<String, UserId> = HashMap::new();
        let mut handle_of: HashMap<String, String> = HashMap::new();
        for login in &logins {
            let key = login.to_ascii_lowercase();
            if let Some(id) = own.get(&key) {
                by_login.insert(key, UserId::from_uuid(*id));
            } else if let Some(handle) = settings.handle_for(login) {
                handle_of.insert(key, handle.to_owned());
            }
        }
        let mut handles: Vec<&str> = handle_of.values().map(String::as_str).collect();
        handles.sort_unstable();
        handles.dedup();
        let found = if handles.is_empty() {
            HashMap::new()
        } else {
            self.deps
                .identity
                .users_by_handle(&handles)
                .await
                .map_err(unavailable)?
        };
        for (login, handle) in &handle_of {
            if let Some(id) = found.get(handle.as_str()) {
                by_login.insert(login.clone(), *id);
            }
        }
        let mut people: HashMap<UserId, String> = HashMap::new();
        for id in by_login.values() {
            if !people.contains_key(id)
                && let Some(user) = self.deps.identity.user(*id).await.map_err(unavailable)?
            {
                people.insert(*id, user.display_name);
            }
        }
        rows.iter()
            .map(|r| {
                let user = r
                    .author_login
                    .as_deref()
                    .and_then(|login| by_login.get(&login.to_ascii_lowercase()))
                    .and_then(|id| {
                        people.get(id).map(|name| CodeLinkUser {
                            id: *id,
                            name: name.clone(),
                        })
                    });
                Ok(CodeLink {
                    id: r.id,
                    kind: if r.kind == "pr" {
                        CodeLinkKind::Pr
                    } else {
                        CodeLinkKind::Branch
                    },
                    provider: "github".into(),
                    repository: CodeLinkRepository {
                        id: r.repo_id,
                        full_name: r.repo_full_name.clone(),
                    },
                    number: r.number.map(i64::from),
                    branch: r.branch.clone(),
                    url: r.url.clone(),
                    title: r.title.clone(),
                    state: state_of(&r.state)?,
                    closing: r.closing,
                    source: source_of(&r.source)?,
                    author: CodeLinkAuthor {
                        login: r.author_login.clone(),
                        user,
                    },
                    base_ref: r.base_ref.clone(),
                    merged_at: r.merged_at,
                    created_at: r.created_at,
                    updated_at: r.updated_at,
                })
            })
            .collect()
    }
}
