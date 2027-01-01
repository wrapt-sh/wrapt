//! Authorized Threads operations. Row content, locks, graph changes and events share a
//! transaction (plan D2, D3, D9, D11, D16).

/// Runs `work` in a retried threads transaction. The macro clones what the closure needs.
macro_rules! in_tx {
    ($svc:expr, $cx:expr, [$($v:ident $(= $e:expr)?),* $(,)?], |$s:ident, $tx:ident, $c:ident| $body:expr) => {{
        $( $(let $v = $e;)? )*
        let svc_outer = $svc.clone();
        let cx_outer = $cx.clone();
        $svc.run($cx, move |$tx| {
            let $s = svc_outer.clone();
            let $c = cx_outer.clone();
            $( let $v = $v.clone(); )*
            Box::pin(async move { $body })
        })
        .await
    }};
}

mod branches;
pub mod catalog;
mod chat;
mod commands;
mod context;
mod continue_runner;
pub(crate) mod create;
pub(crate) mod first_input;
mod handover;
mod list;
mod loop_run;
mod members;
pub mod migrate_projects;
mod options;
mod patch;
pub(crate) mod projects;
mod prs;
pub(crate) use prs::pr_state;
pub(crate) mod scope;
mod skills;
pub(crate) mod skillset;
mod skillsets;
pub(crate) mod tools;
pub(crate) mod transition;
mod waiting;

pub use handover::complete_scrubbing;
pub(crate) use list::cursor_is_valid;
pub use loop_run::{LoopRunError, LoopRunSpec, LoopRunThread, create_loop_run, render_prompt};
pub(crate) use loop_run::{
    integration_blocked, mark_session_started, pending_first_input, session_started, skills_of,
};

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde::Serialize;
use serde_json::{Map, json};
use uuid::Uuid;
use wrapt_authz::{Action, AuthzError};
use wrapt_core::{
    Ctx, FieldError, Version,
    actor::ActorKind,
    id::UserId,
    principal::{DataClass, Principal, PrincipalKind, Role},
    refs::Ref,
};
use wrapt_db::{DbError, RetryPolicy, Transient, Tx, retry_tx};
use wrapt_events::{EventDraft, Subject};
use wrapt_graph::EntityMetaPatch;
use wrapt_threads_api::*;

use crate::acl::can_read;
use crate::repo::{self, ThreadRow};
use crate::{ENABLED, SCHEMA, ThreadsDeps, view};

/// Dependency errors never log their supplied text, which can contain row content.
pub(crate) fn unavailable<T>(_error: T) -> ThreadsError {
    tracing::error!("threads dependency failed");
    ThreadsError::Unavailable
}

pub(crate) fn invalid(pointer: &str, message: &str) -> ThreadsError {
    ThreadsError::Invalid(vec![FieldError::new(pointer, "invalid_value", message)])
}

pub(crate) fn denied(e: AuthzError) -> ThreadsError {
    match e {
        AuthzError::NotFound => ThreadsError::NotFound,
        AuthzError::Forbidden(_) => ThreadsError::Forbidden,
        AuthzError::StepUpRequired => ThreadsError::StepUpRequired,
        AuthzError::InvalidIdentifier => unavailable(e),
    }
}

/// Keeps database failures until `retry_tx` has classified them.
#[derive(Debug)]
pub(crate) enum Failure {
    Error(ThreadsError),
    Db(DbError),
}
impl From<ThreadsError> for Failure {
    fn from(e: ThreadsError) -> Self {
        Self::Error(e)
    }
}
impl From<DbError> for Failure {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}
impl From<sqlx::Error> for Failure {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e.into())
    }
}
impl From<wrapt_events::EventsError> for Failure {
    fn from(e: wrapt_events::EventsError) -> Self {
        match e {
            wrapt_events::EventsError::Db(e) => Self::Db(e),
            other => Self::Error(unavailable(other)),
        }
    }
}
impl From<wrapt_graph::GraphError> for Failure {
    fn from(e: wrapt_graph::GraphError) -> Self {
        match e {
            wrapt_graph::GraphError::Db(e) => Self::Db(e),
            wrapt_graph::GraphError::Events(e) => e.into(),
            other => Self::Error(unavailable(other)),
        }
    }
}
impl Transient for Failure {
    fn transient_sqlstate(&self) -> Option<&str> {
        match self {
            Self::Db(e) => e.transient_sqlstate(),
            Self::Error(_) => None,
        }
    }
}
impl From<Failure> for ThreadsError {
    fn from(e: Failure) -> Self {
        match e {
            Failure::Error(e) => e,
            Failure::Db(DbError::Conflict { .. }) => {
                Self::Conflict("The thread changed concurrently; retry the operation.".into())
            }
            Failure::Db(e) => unavailable(e),
        }
    }
}

/// What the caller is to a thread.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Caps {
    pub(crate) role: Option<MemberRole>,
    pub(crate) admin: bool,
}
impl Caps {
    pub(crate) fn owner(self) -> bool {
        self.role == Some(MemberRole::Owner)
    }
    /// Owner, collaborator or administrator: may suspend, resume and add context.
    pub(crate) fn drives(self) -> bool {
        matches!(
            self.role,
            Some(MemberRole::Owner | MemberRole::Collaborator)
        ) || self.admin
    }
    /// Owner or administrator: may finish, retry, stop, edit, hand over, manage members.
    pub(crate) fn manages(self) -> bool {
        self.owner() || self.admin
    }
}

impl Service {
    /// [`ThreadsService::link_pr`]; `by_tool` is set by the agent's MCP tool.
    pub(crate) async fn link_pr_tool(
        &self,
        cx: &Ctx,
        key: &str,
        input: LinkPr,
        by_tool: bool,
    ) -> Result<PrLinkView, ThreadsError> {
        // The link's checks first, so GitHub is read only for an allowed, valid link; then GitHub's
        // own state of the pull request, read once and before the transaction: a link never waits
        // on, or fails because of, GitHub (TC9a).
        in_tx!(
            self,
            cx,
            [key = key.to_owned(), input = input.clone()],
            |s, tx, c| s.link_pr_allowed(tx, &c, &key, &input, by_tool).await
        )?;
        let live = self.live_pr(cx, &input).await;
        let linked = in_tx!(self, cx, [key = key.to_owned(), input, live], |s, tx, c| s
            .link_pr_in(tx, &c, &key, input, live, by_tool)
            .await)?;
        self.finish_link(&linked).await;
        Ok(linked.view)
    }
}

/// Whether `principal` is one of `allowed`, by name or through a membership set.
fn reaches(principal: &Principal, allowed: &[Uuid]) -> bool {
    principal.principal_ids.iter().any(|p| allowed.contains(p))
}

pub(crate) fn is_agent(cx: &Ctx) -> bool {
    cx.principal().kind == PrincipalKind::Agent
        || cx.principal().plugin_id.is_some()
        || cx.principal().agent.is_some()
        || cx.actor().kind() == ActorKind::Agent
}

#[derive(Clone)]
pub(crate) struct Service {
    pub(crate) deps: ThreadsDeps,
}

impl Service {
    pub(crate) fn new(deps: ThreadsDeps) -> Self {
        Self { deps }
    }

    /// The reads that belong to no single thread: Threads is on, and a token with scopes opens this
    /// module (ADR-0009). Thread rows need no such check; their visibility covers it.
    pub(crate) fn scoped_reader(&self, cx: &Ctx) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        if wrapt_authz::module_readable(cx.principal(), "threads") {
            Ok(())
        } else {
            Err(ThreadsError::Forbidden)
        }
    }

    pub(crate) fn enabled(&self, cx: &Ctx) -> Result<(), ThreadsError> {
        if self.deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(ThreadsError::Disabled)
        }
    }

    pub(crate) async fn run<T, F>(&self, cx: &Ctx, work: F) -> Result<T, ThreadsError>
    where
        T: Send + 'static,
        F: for<'t> FnMut(&'t mut Tx) -> BoxFuture<'t, Result<T, Failure>> + Send,
    {
        let result = retry_tx(&self.deps.db, SCHEMA, cx, &RetryPolicy::default(), work)
            .await
            .map_err(ThreadsError::from)?;
        // A mutation may have opened a grant intent (admission, resume, handover): issue the
        // grant now that the transaction has committed (plan D8). A failure is retried by the
        // reconcile job; the sandbox is not started before the grant exists.
        if let Err(error) = crate::grants::settle(&self.deps).await {
            tracing::warn!(%error, "settling agent grants failed");
        }
        Ok(result)
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, ThreadsError> {
        Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)
    }

    /// Reads and locks a thread the caller can see, with the caller's capabilities.
    pub(crate) async fn locked(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
    ) -> Result<(ThreadRow, Caps), Failure> {
        let which = repo::parse_key(key).ok_or(ThreadsError::NotFound)?;
        let row = repo::read(tx, cx.principal(), which, true).await?;
        let caps = self.caps(tx, cx, &row).await?;
        Ok((row, caps))
    }

    /// As [`locked`](Self::locked) without the lock.
    pub(crate) async fn visible(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
    ) -> Result<(ThreadRow, Caps), Failure> {
        let which = repo::parse_key(key).ok_or(ThreadsError::NotFound)?;
        let row = repo::read(tx, cx.principal(), which, false).await?;
        let caps = self.caps(tx, cx, &row).await?;
        Ok((row, caps))
    }

    pub(crate) async fn caps(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &ThreadRow,
    ) -> Result<Caps, Failure> {
        let role: Option<String> = sqlx::query_scalar(
            "SELECT role FROM threads.thread_member WHERE thread_id = $1 AND user_id = $2",
        )
        .bind(row.id)
        .bind(cx.principal().user_id.as_uuid())
        .fetch_optional(&mut **tx)
        .await?;
        Ok(Caps {
            role: role.as_deref().and_then(MemberRole::parse),
            admin: cx.principal().role == Role::Admin && !is_agent(cx),
        })
    }

    /// Authorizes `action` on the thread through the one ACL function's resource.
    pub(crate) fn require_row(
        &self,
        cx: &Ctx,
        action: Action,
        row: &ThreadRow,
    ) -> Result<(), ThreadsError> {
        // Every class first (plan D5): a credential narrowed below the thread's classes sees a
        // hidden thread, not a forbidden one.
        if !can_read(cx.principal(), row) {
            return Err(ThreadsError::NotFound);
        }
        let acl = row.acl()?;
        // The project rules of ADR-0112 beside the existing ones (the thread already started, so
        // an archived project does not stop its own writes).
        scope::authorize_row(cx.principal(), action, &acl.resource(row.id), row.project())
    }

    /// The common preamble of a mutation: no agents, a write the caller's scopes allow, and the
    /// `If-Match` version.
    pub(crate) fn writable(
        &self,
        cx: &Ctx,
        row: &ThreadRow,
        expected: Option<Version>,
    ) -> Result<(), ThreadsError> {
        self.writable_by(cx, row, expected, false)
    }

    /// As [`writable`](Self::writable); `by_tool` lets an agent through. It is set only by the
    /// `threads-write` MCP tools, which act on the agent's own thread (plan D8); the thread was
    /// read through the agent's `resource_limit`, so another thread is already a `NotFound`.
    pub(crate) fn writable_by(
        &self,
        cx: &Ctx,
        row: &ThreadRow,
        expected: Option<Version>,
        by_tool: bool,
    ) -> Result<(), ThreadsError> {
        if is_agent(cx) && !by_tool {
            return Err(ThreadsError::Forbidden);
        }
        self.require_row(cx, Action::Write, row)?;
        if let Some(expected) = expected.filter(|e| *e != row.version) {
            let _ = expected;
            return Err(ThreadsError::VersionConflict {
                current: row.version,
            });
        }
        Ok(())
    }

    /// The members as ids, and which of them are guests.
    pub(crate) async fn member_ids(
        &self,
        tx: &mut Tx,
        thread_id: Uuid,
    ) -> Result<(Vec<Uuid>, Vec<Uuid>), Failure> {
        let ids: Vec<Uuid> =
            sqlx::query_scalar("SELECT user_id FROM threads.thread_member WHERE thread_id = $1")
                .bind(thread_id)
                .fetch_all(&mut **tx)
                .await?;
        let mut guests = Vec::new();
        for id in &ids {
            let user = self
                .deps
                .identity
                .user(UserId::from_uuid(*id))
                .await
                .map_err(unavailable)?;
            if user.is_some_and(|u| u.role == Role::Guest) {
                guests.push(*id);
            }
        }
        Ok((ids, guests))
    }

    /// Which members hold every class of the thread (plan D5) and which reach its restricted
    /// sources, read from identity. Only a thread with two or more classes needs the first: one
    /// class is gated by the platform's own data-class check. Only one with restricted sources
    /// needs the second: a source names people, and membership sets (a space, a page share, a
    /// group) that only a person's principal holds. `kept` are the people the thread is open to by
    /// name under the same sources: they keep it, because its transcript is the thread's content.
    async fn member_access(
        &self,
        row: &ThreadRow,
        members: &[Uuid],
        kept: &[Uuid],
    ) -> Result<(Vec<Uuid>, Vec<Uuid>), Failure> {
        let classes = row.class_set()?;
        let source = row.source_principals.as_deref();
        if classes.len() < 2 && source.is_none() {
            return Ok((Vec::new(), Vec::new()));
        }
        let principals = self.member_principals(members).await?;
        let (mut holders, mut reaching) = (Vec::new(), Vec::new());
        for (id, principal) in &principals {
            if classes.iter().all(|c| principal.data_classes.contains(*c)) {
                holders.push(*id);
            }
            if source.is_some_and(|s| reaches(principal, s) || kept.contains(id)) {
                reaching.push(*id);
            }
        }
        Ok((holders, reaching))
    }

    /// The active members' principals with their membership sets, in one identity call.
    async fn member_principals(&self, members: &[Uuid]) -> Result<Vec<(Uuid, Principal)>, Failure> {
        let users: Vec<UserId> = members.iter().copied().map(UserId::from_uuid).collect();
        let mut principals = self
            .deps
            .identity
            .principals_for(&users, PrincipalKind::Session)
            .await
            .map_err(unavailable)?;
        Ok(members
            .iter()
            .filter_map(|id| {
                let principal = principals.remove(&UserId::from_uuid(*id)).flatten()?;
                Some((*id, principal))
            })
            .collect())
    }

    /// The thread's `source_principals` after it also uses a source that allows `new`: those both
    /// allow. The members who reach the old sources and the new one are added by name, because two
    /// sources rarely name the same set although the same person can be in both.
    async fn narrowed(
        &self,
        row: &ThreadRow,
        members: &[Uuid],
        new: &[Uuid],
    ) -> Result<Option<Vec<Uuid>>, Failure> {
        let mut sources = row.source_principals.clone();
        let mut both = Vec::new();
        if let Some(old) = &sources {
            for (id, principal) in self.member_principals(members).await? {
                let reached = reaches(&principal, old) || row.acl_principals.contains(&id);
                if reached && reaches(&principal, new) {
                    both.push(id);
                }
            }
        }
        create::narrow(&mut sources, new, &both);
        Ok(sources)
    }

    /// Raises the thread's classification by `new` (plan D5): the classes never drop. When the
    /// set grows, the ACL is recomputed from the members who hold every class, the row is
    /// saved, the graph entity follows and `threads.thread.updated` announces `classes`, all in
    /// the caller's transaction. Returns whether the set grew.
    pub(crate) async fn raise_classes(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        new: &[DataClass],
    ) -> Result<bool, Failure> {
        let before = row.classes.clone();
        if !row.raise_classes(new)? {
            return Ok(false);
        }
        self.recompute_acl(tx, row).await?;
        repo::save(tx, cx, row).await?;
        self.graph_update(tx, row).await?;
        let mut changes = std::collections::BTreeMap::new();
        diff(&mut changes, "classes", &before, &row.classes)?;
        self.emit_updated(tx, row, changes).await?;
        Ok(true)
    }

    /// Recomputes the ACL columns from the members; returns whether they changed. The caller
    /// saves the row and calls [`push_acl`](Self::push_acl).
    pub(crate) async fn recompute_acl(
        &self,
        tx: &mut Tx,
        row: &mut ThreadRow,
    ) -> Result<bool, Failure> {
        let (members, guests) = self.member_ids(tx, row.id).await?;
        let kept = row.acl_principals.clone();
        let (holders, reaching) = self.member_access(row, &members, &kept).await?;
        Ok(row.recompute_acl(&members, &guests, &holders, &reaching)?)
    }

    /// [`recompute_acl`](Self::recompute_acl) when the thread starts to use a source that allows
    /// `new` principals: only the members who reach it keep the thread.
    pub(crate) async fn use_source(
        &self,
        tx: &mut Tx,
        row: &mut ThreadRow,
        new: &[Uuid],
    ) -> Result<bool, Failure> {
        let (members, guests) = self.member_ids(tx, row.id).await?;
        row.source_principals = self.narrowed(row, &members, new).await?;
        let (holders, reaching) = self.member_access(row, &members, &[]).await?;
        Ok(row.recompute_acl(&members, &guests, &holders, &reaching)?)
    }

    /// Mirrors title, status chip and ACL into the graph entity. The title and chip go through
    /// `update_entity` with no ACL; the ACL and the class set go through the atomic
    /// `Graph::set_acl`, so a raise emits exactly one complete `acl_changed` (D3, D7).
    pub(crate) async fn graph_update(&self, tx: &mut Tx, row: &ThreadRow) -> Result<(), Failure> {
        self.deps
            .graph
            .update_entity(
                tx,
                row.id,
                EntityMetaPatch {
                    title: Some(row.title.clone()),
                    chip_state: Some(Some(row.status.as_str().to_owned())),
                    acl: None,
                },
            )
            .await?;
        let acl = row.acl()?;
        self.deps
            .graph
            .set_acl(tx, row.id, &acl.to_graph(), acl.class_set())
            .await?;
        Ok(())
    }

    /// Emits a domain event with the thread's ACL snapshot (plan D18).
    pub(crate) async fn emit(
        &self,
        tx: &mut Tx,
        row: &ThreadRow,
        kind: &str,
        payload: &impl Serialize,
    ) -> Result<(), Failure> {
        emit_for(&self.deps.events, tx, row, kind, payload).await
    }

    /// Emits `threads.thread.updated` with the changed fields. A subscriber to the thread's
    /// entity re-authorizes on every one of these (plan D9).
    pub(crate) async fn emit_updated(
        &self,
        tx: &mut Tx,
        row: &ThreadRow,
        changes: std::collections::BTreeMap<String, FieldChange>,
    ) -> Result<(), Failure> {
        self.emit(
            tx,
            row,
            "threads.thread.updated",
            &ThreadUpdatedV1 { changes },
        )
        .await
    }

    pub(crate) async fn detail(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &ThreadRow,
    ) -> Result<Thread, Failure> {
        Ok(view::detail(tx, &self.deps, cx.principal(), row).await?)
    }
}

/// Builds the domain event of a thread with its ACL snapshot (plan D18), from the row as it is
/// now. [`emit_for`] writes it at once; the ingest path queues several and writes them with one
/// `Events::emit_many` (plan F5).
pub(crate) fn draft_for(
    row: &ThreadRow,
    kind: &str,
    payload: &impl Serialize,
) -> Result<EventDraft, Failure> {
    let subject = Subject {
        reference: row.key().parse::<Ref>().map_err(unavailable)?,
        id: row.id,
        version: Some(row.version),
    };
    let mut facets = Map::new();
    for (key, value) in [
        ("status", json!(row.status.as_str())),
        ("agent", json!(row.agent.as_str())),
        ("owner_id", json!(row.owner_id)),
        ("kind", json!(row.kind.as_str())),
    ] {
        facets.insert(key.into(), value);
    }
    Ok(
        EventDraft::new(kind, subject, payload, row.acl()?.to_snapshot())
            .map_err(unavailable)?
            .facets(facets),
    )
}

/// Emits a domain event of a thread with its ACL snapshot (plan D18).
pub(crate) async fn emit_for(
    events: &wrapt_events::Events,
    tx: &mut Tx,
    row: &ThreadRow,
    kind: &str,
    payload: &impl Serialize,
) -> Result<(), Failure> {
    events.emit(tx, draft_for(row, kind, payload)?).await?;
    Ok(())
}

pub(crate) fn diff<T: Serialize>(
    changes: &mut std::collections::BTreeMap<String, FieldChange>,
    key: &str,
    from: &T,
    to: &T,
) -> Result<(), ThreadsError> {
    let from = serde_json::to_value(from).map_err(unavailable)?;
    let to = serde_json::to_value(to).map_err(unavailable)?;
    if from != to {
        changes.insert(key.to_owned(), FieldChange { from, to });
    }
    Ok(())
}

/// `ts` plus `hours` hours.
pub(crate) fn plus_hours(ts: wrapt_core::Timestamp, hours: i64) -> wrapt_core::Timestamp {
    wrapt_core::Timestamp::from_jiff(ts.as_jiff() + jiff::SignedDuration::from_hours(hours))
}

#[async_trait]
impl ThreadsService for Service {
    async fn home_machines(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<wrapt_threads_api::HomeMachine>, ThreadsError> {
        self.home_machines_impl(cx).await
    }

    async fn home_install(
        &self,
        cx: &Ctx,
        input: wrapt_threads_api::HomeInstallInput,
    ) -> Result<wrapt_threads_api::HomeInstallOutcome, ThreadsError> {
        self.home_install_impl(cx, input).await
    }

    async fn home_install_status(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        grant: Uuid,
    ) -> Result<wrapt_threads_api::HomeInstallStatus, ThreadsError> {
        self.home_install_status_impl(cx, pairing, grant).await
    }

    async fn home_remove(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        server: Uuid,
        install: Uuid,
    ) -> Result<wrapt_threads_api::HomeRemoveOutcome, ThreadsError> {
        self.home_remove_impl(cx, pairing, server, install).await
    }

    async fn home_remove_status(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        server: Uuid,
        grant: Uuid,
    ) -> Result<wrapt_threads_api::HomeRemoveOutcome, ThreadsError> {
        self.home_remove_status_impl(cx, pairing, server, grant)
            .await
    }

    async fn home_reservations(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<wrapt_threads_api::HomeReservation>, ThreadsError> {
        self.home_reservations_impl(cx).await
    }

    async fn release_left_homes(
        &self,
        cx: &Ctx,
        homes: &[wrapt_threads_api::LeftHome],
    ) -> Result<u32, ThreadsError> {
        self.release_left_homes_impl(cx, homes).await
    }

    async fn home_clear_ended(
        &self,
        cx: &Ctx,
        homes: &[wrapt_threads_api::LeftHome],
    ) -> Result<u32, ThreadsError> {
        self.home_clear_ended_impl(cx, homes).await
    }

    fn home_channel_here(&self, pairing: Uuid) -> bool {
        self.deps
            .pairing
            .link_hub()
            .is_some_and(|hub| hub.agent_channel(pairing).is_some())
    }

    async fn home_link_elsewhere(&self, cx: &Ctx, pairing: Uuid) -> Result<bool, ThreadsError> {
        self.home_link_elsewhere_impl(cx, pairing).await
    }

    async fn home_machine_count(&self, cx: &Ctx) -> Result<usize, ThreadsError> {
        self.home_machine_count_impl(cx).await
    }

    async fn home_agent_request(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        request: wrapt_threads_api::HomeAgentRequest,
    ) -> Result<wrapt_threads_api::HomeAgentAnswer, ThreadsError> {
        self.home_agent_request_impl(cx, pairing, request).await
    }

    async fn stop_all_for_move(&self, cx: &Ctx) -> Result<u32, ThreadsError> {
        self.stop_all_for_move_impl(cx).await
    }

    async fn sandboxes_settling_for_move(&self, cx: &Ctx) -> Result<u32, ThreadsError> {
        self.sandboxes_settling_for_move_impl(cx).await
    }

    async fn after_move_restore(&self, cx: &Ctx) -> Result<u32, ThreadsError> {
        self.after_move_restore_impl(cx).await
    }

    async fn paired_runner_links(&self, cx: &Ctx) -> Result<Vec<PairedRunnerLink>, ThreadsError> {
        self.paired_runner_links_impl(cx).await
    }

    async fn runners_without_address(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<PairedRunnerLink>, ThreadsError> {
        self.runners_without_address_impl(cx).await
    }

    async fn runner_follow(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<wrapt_threads_api::RunnerFollow>, ThreadsError> {
        self.runner_follow_impl(cx).await
    }

    async fn host_threads_open(&self, cx: &Ctx) -> Result<Vec<HostThreadOpen>, ThreadsError> {
        self.host_threads_open_impl(cx).await
    }

    async fn end_threads_for_move(&self, cx: &Ctx, keys: &[String]) -> Result<u32, ThreadsError> {
        self.end_threads_for_move_impl(cx, keys).await
    }

    async fn options(&self, cx: &Ctx) -> Result<ThreadOptions, ThreadsError> {
        self.scoped_reader(cx)?;
        self.options_for(cx).await
    }

    async fn check_agent(&self, cx: &Ctx, agent: ThreadAgent) -> Result<(), ThreadsError> {
        self.scoped_reader(cx)?;
        if agent != ThreadAgent::Opencode {
            return Err(invalid(
                "/check",
                "Only OpenCode's models can be checked again.",
            ));
        }
        // A guest never starts a thread on this computer.
        if cx.principal().role != Role::Guest {
            catalog::start_check(&self.deps, agent, cx.now()).await;
        }
        Ok(())
    }

    async fn runner_choices(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<wrapt_threads_api::RunnerChoices, ThreadsError> {
        self.scoped_reader(cx)?;
        self.runner_choices_for(cx, project).await
    }

    async fn branches(
        &self,
        cx: &Ctx,
        project: Option<&str>,
        q: Option<&str>,
    ) -> Result<wrapt_threads_api::ThreadBranches, ThreadsError> {
        self.scoped_reader(cx)?;
        self.branches_for(cx, project, q).await
    }

    async fn create(&self, cx: &Ctx, input: CreateThread) -> Result<Thread, ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [input], |s, tx, c| s
            .create_in(tx, &c, input)
            .await)
    }

    async fn get(&self, cx: &Ctx, key: &str) -> Result<Thread, ThreadsError> {
        self.enabled(cx)?;
        let mut tx = self.begin(cx).await?;
        let (row, _) = self.visible(&mut tx, cx, key).await?;
        self.require_row(cx, Action::Read, &row)?;
        Ok(self.detail(&mut tx, cx, &row).await?)
    }

    async fn list(&self, cx: &Ctx, query: ListThreads) -> Result<ThreadPage, ThreadsError> {
        self.enabled(cx)?;
        self.list_for(cx, query).await
    }

    async fn counts(
        &self,
        cx: &Ctx,
        query: wrapt_threads_api::CountThreads,
    ) -> Result<wrapt_threads_api::ThreadCounts, ThreadsError> {
        self.enabled(cx)?;
        self.counts_for(cx, query).await
    }

    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: ThreadPatch,
        expected: Option<Version>,
    ) -> Result<Thread, ThreadsError> {
        self.enabled(cx)?;
        let expected = expected.or(patch.expected_version);
        in_tx!(self, cx, [key = key.to_owned(), patch], |s, tx, c| s
            .update_in(tx, &c, &key, patch, expected)
            .await)
    }

    async fn suspend(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Thread, ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned()], |s, tx, c| s
            .suspend_in(tx, &c, &key, expected)
            .await)
    }

    async fn resume(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Thread, ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned()], |s, tx, c| s
            .resume_in(tx, &c, &key, expected)
            .await)
    }

    async fn finish(
        &self,
        cx: &Ctx,
        key: &str,
        input: FinishThread,
        expected: Option<Version>,
    ) -> Result<Thread, ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned(), input], |s, tx, c| s
            .finish_in(tx, &c, &key, input, expected)
            .await)
    }

    async fn continue_on_runner(
        &self,
        cx: &Ctx,
        key: &str,
        input: ContinueOnRunner,
        expected: Option<Version>,
    ) -> Result<ContinueOnRunnerResult, ThreadsError> {
        self.enabled(cx)?;
        let expected = expected.or(input.expected_version);
        let (result, appended) = in_tx!(self, cx, [key = key.to_owned(), input], |s, tx, c| s
            .continue_in(tx, &c, &key, input, expected)
            .await)?;
        crate::chat::publish(&self.deps, &appended).await;
        Ok(result)
    }

    async fn retry(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Thread, ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned()], |s, tx, c| s
            .retry_in(tx, &c, &key, expected)
            .await)
    }

    async fn stop(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Thread, ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned()], |s, tx, c| s
            .stop_in(tx, &c, &key, expected)
            .await)
    }

    async fn members(&self, cx: &Ctx, key: &str) -> Result<Vec<MemberView>, ThreadsError> {
        self.enabled(cx)?;
        let mut tx = self.begin(cx).await?;
        let (row, _) = self.visible(&mut tx, cx, key).await?;
        self.require_row(cx, Action::Read, &row)?;
        view::members(&mut tx, row.id).await
    }

    async fn add_member(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddMember,
    ) -> Result<Vec<MemberView>, ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned(), input], |s, tx, c| s
            .add_member_in(tx, &c, &key, input)
            .await)
    }

    async fn remove_member(&self, cx: &Ctx, key: &str, user: UserId) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned()], |s, tx, c| s
            .remove_member_in(tx, &c, &key, user)
            .await)
    }

    async fn context(&self, cx: &Ctx, key: &str) -> Result<Vec<ContextRefView>, ThreadsError> {
        self.enabled(cx)?;
        let mut tx = self.begin(cx).await?;
        let (row, _) = self.visible(&mut tx, cx, key).await?;
        self.require_row(cx, Action::Read, &row)?;
        view::context(&mut tx, &self.deps, cx.principal(), row.id).await
    }

    async fn add_context(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddContext,
    ) -> Result<ContextRefView, ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned(), input], |s, tx, c| s
            .add_context_in(tx, &c, &key, input, false)
            .await)
    }

    async fn remove_context(&self, cx: &Ctx, key: &str, id: Uuid) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned()], |s, tx, c| s
            .remove_context_in(tx, &c, &key, id)
            .await)
    }

    async fn prs(&self, cx: &Ctx, key: &str) -> Result<Vec<PrLinkView>, ThreadsError> {
        self.enabled(cx)?;
        let mut tx = self.begin(cx).await?;
        Ok(self.prs_in(&mut tx, cx, key).await?)
    }

    async fn link_pr(
        &self,
        cx: &Ctx,
        key: &str,
        input: LinkPr,
    ) -> Result<PrLinkView, ThreadsError> {
        self.enabled(cx)?;
        self.link_pr_tool(cx, key, input, false).await
    }

    async fn request_handover(
        &self,
        cx: &Ctx,
        key: &str,
        input: RequestHandover,
    ) -> Result<Thread, ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned(), input], |s, tx, c| s
            .request_handover_in(tx, &c, &key, input)
            .await)
    }

    async fn accept_handover(&self, cx: &Ctx, key: &str) -> Result<Thread, ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned()], |s, tx, c| s
            .accept_handover_in(tx, &c, &key)
            .await)
    }

    async fn decline_handover(&self, cx: &Ctx, key: &str) -> Result<Thread, ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned()], |s, tx, c| s
            .decline_handover_in(tx, &c, &key)
            .await)
    }

    async fn events(
        &self,
        cx: &Ctx,
        key: &str,
        from: u64,
        limit: Option<u16>,
    ) -> Result<EventPage, ThreadsError> {
        self.enabled(cx)?;
        let mut tx = self.begin(cx).await?;
        Ok(self.events_in(&mut tx, cx, key, from, limit).await?)
    }

    async fn subagent_events(
        &self,
        cx: &Ctx,
        key: &str,
        id: &str,
        from: u64,
        limit: Option<u16>,
    ) -> Result<EventPage, ThreadsError> {
        self.enabled(cx)?;
        let mut tx = self.begin(cx).await?;
        Ok(self
            .subagent_events_in(&mut tx, cx, key, id, from, limit)
            .await?)
    }

    async fn blob(&self, cx: &Ctx, key: &str, id: Uuid) -> Result<BlobContent, ThreadsError> {
        self.enabled(cx)?;
        let mut tx = self.begin(cx).await?;
        Ok(self.blob_in(&mut tx, cx, key, id).await?)
    }

    async fn post_message(
        &self,
        cx: &Ctx,
        key: &str,
        input: PostMessage,
    ) -> Result<MessagePosted, ThreadsError> {
        self.enabled(cx)?;
        // The files are read before the thread is locked; whose they are is checked inside.
        let facts = self.attachment_facts(&input.attachments).await?;
        let (posted, appended) = in_tx!(
            self,
            cx,
            [key = key.to_owned(), input, facts],
            |s, tx, c| s.post_message_in(tx, &c, &key, input, &facts).await
        )?;
        crate::chat::publish(&self.deps, &appended).await;
        Ok(posted)
    }

    async fn resend_message(
        &self,
        cx: &Ctx,
        key: &str,
        seq: u64,
    ) -> Result<MessagePosted, ThreadsError> {
        self.enabled(cx)?;
        let (posted, appended) = in_tx!(self, cx, [key = key.to_owned(), seq], |s, tx, c| s
            .resend_in(tx, &c, &key, seq)
            .await)?;
        crate::chat::publish(&self.deps, &appended).await;
        Ok(posted)
    }

    async fn first_input(
        &self,
        cx: &Ctx,
        key: &str,
        input: ReleaseFirstInput,
    ) -> Result<MessagePosted, ThreadsError> {
        self.enabled(cx)?;
        let facts = self.attachment_facts(&input.attachments).await?;
        let (posted, appended) = in_tx!(self, cx, [key = key.to_owned(), facts], |s, tx, c| s
            .first_input_in(tx, &c, &key, &facts)
            .await)?;
        crate::chat::publish(&self.deps, &appended).await;
        Ok(posted)
    }

    async fn interrupt(&self, cx: &Ctx, key: &str) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned()], |s, tx, c| s
            .interrupt_in(tx, &c, &key)
            .await)
    }

    async fn switch_driver(
        &self,
        cx: &Ctx,
        key: &str,
        input: SwitchDriver,
    ) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        let appended = in_tx!(self, cx, [key = key.to_owned(), input], |s, tx, c| s
            .switch_driver_in(tx, &c, &key, input)
            .await)?;
        crate::chat::publish(&self.deps, &appended).await;
        Ok(())
    }

    async fn presence(
        &self,
        cx: &Ctx,
        key: &str,
        signal: PresenceSignal,
    ) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned(), signal], |s, tx, c| s
            .presence_in(tx, &c, &key, signal)
            .await)
    }

    async fn approvals(&self, cx: &Ctx, key: &str) -> Result<Vec<ApprovalView>, ThreadsError> {
        self.enabled(cx)?;
        let mut tx = self.begin(cx).await?;
        Ok(self.approvals_in(&mut tx, cx, key).await?)
    }

    async fn resolve_approval(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        input: ResolveApproval,
    ) -> Result<ApprovalView, ThreadsError> {
        self.enabled(cx)?;
        let (view, appended) = in_tx!(self, cx, [key = key.to_owned(), input], |s, tx, c| s
            .resolve_approval_in(tx, &c, &key, id, input)
            .await)?;
        crate::chat::publish(&self.deps, &appended).await;
        Ok(view)
    }
}

/// Commands that would change a loop run are refused for people (plan D6): the thread is driven
/// by its run. Stop, interrupt and finish stay.
pub(crate) fn not_a_loop_run(row: &repo::ThreadRow) -> Result<(), ThreadsError> {
    if row.kind == wrapt_threads_api::ThreadKind::LoopRun {
        return Err(conflict(
            "A loop run thread is driven by its run; take-over arrives with PRD-05 Phase 3.",
        ));
    }
    Ok(())
}

/// Whether the thread's sandbox can take model, effort, fast and Approve-for-me changes
/// (threads-composer E6). A machine that has announced must list both the guest's
/// `model_controls_v1` and the control plane's `relay_model_controls_v1`. A machine has announced
/// when its record carries a capabilities list, or when it is ready without one (an older control
/// plane). No sandbox, no record, or a record from claim and attach before the guest's `hello` is
/// fine: the binding carries the settings, and the command poll (`sandbox/driver.rs`)
/// skips the queued `set_model` and `auto` commands for a sandbox that turns out to lack them.
pub(crate) async fn model_controls_ok(tx: &mut Tx, thread_id: Uuid) -> Result<bool, ThreadsError> {
    use wrapt_threads_api::internal::{
        CAPABILITY_MODEL_CONTROLS_V1, CAPABILITY_RELAY_MODEL_CONTROLS_V1,
    };
    let ok: Option<bool> = sqlx::query_scalar(
        "SELECT COALESCE(machine -> 'capabilities' ? $2 AND machine -> 'capabilities' ? $3, false)
         FROM threads.sandbox
         WHERE thread_id = $1 AND (machine ? 'capabilities' OR (machine IS NOT NULL AND state = 'ready'))",
    )
    .bind(thread_id)
    .bind(CAPABILITY_MODEL_CONTROLS_V1)
    .bind(CAPABILITY_RELAY_MODEL_CONTROLS_V1)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(ok.unwrap_or(true))
}

/// Whether the thread's sandbox returns to the model's own effort on a `set_model` without one
/// (OS5b-1 D5): as [`model_controls_ok`], with the guest's `effort_default_v1` alone
/// (the control plane relays `set_model` unchanged). An older Claude driver would keep the earlier
/// effort.
pub(crate) async fn effort_default_ok(tx: &mut Tx, thread_id: Uuid) -> Result<bool, ThreadsError> {
    use wrapt_threads_api::internal::CAPABILITY_EFFORT_DEFAULT_V1;
    let ok: Option<bool> = sqlx::query_scalar(
        "SELECT COALESCE(machine -> 'capabilities' ? $2, false)
         FROM threads.sandbox
         WHERE thread_id = $1 AND (machine ? 'capabilities' OR (machine IS NOT NULL AND state = 'ready'))",
    )
    .bind(thread_id)
    .bind(CAPABILITY_EFFORT_DEFAULT_V1)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(ok.unwrap_or(true))
}

/// Whether the thread's sandbox can run a message in plan mode (threads-composer TC5, E6): as
/// [`model_controls_ok`], with the guest's `plan_mode_v1` and the control plane's
/// `relay_plan_mode_v1`. An older control plane would drop the `send`'s `plan` flag, so the agent
/// would act instead of planning.
pub(crate) async fn plan_mode_ok(tx: &mut Tx, thread_id: Uuid) -> Result<bool, ThreadsError> {
    Ok(plan_mode_state(tx, thread_id).await?.unwrap_or(true))
}

/// What the machine says about plan mode: `None` while it has not announced (no capabilities list
/// and not ready; a plan `send` is held back then), else whether it declares both capabilities.
pub(crate) async fn plan_mode_state(
    tx: &mut Tx,
    thread_id: Uuid,
) -> Result<Option<bool>, ThreadsError> {
    use wrapt_threads_api::internal::{CAPABILITY_PLAN_MODE_V1, CAPABILITY_RELAY_PLAN_MODE_V1};
    let ok: Option<bool> = sqlx::query_scalar(
        "SELECT COALESCE(machine -> 'capabilities' ? $2 AND machine -> 'capabilities' ? $3, false)
         FROM threads.sandbox
         WHERE thread_id = $1 AND (machine ? 'capabilities' OR (machine IS NOT NULL AND state = 'ready'))",
    )
    .bind(thread_id)
    .bind(CAPABILITY_PLAN_MODE_V1)
    .bind(CAPABILITY_RELAY_PLAN_MODE_V1)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(ok)
}

/// A short reason string for errors that name a state.
pub(crate) fn conflict(message: &str) -> ThreadsError {
    ThreadsError::Conflict(message.to_owned())
}
