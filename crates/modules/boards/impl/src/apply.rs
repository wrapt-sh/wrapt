//! The `boards.edit` and `boards.create` [`ApplyHandler`]s (ADR-0103, plan BD6 task 5, module
//! author guide section 5): an agent's write that the board's policy or the agent's write policy
//! holds back is applied, and reverted, when a person approves it.
//!
//! The document changes only in the board's actor ([`crate::BoardDocs::handler_apply`] and
//! [`crate::BoardDocs::handler_revert`]), which runs the call exactly once per proposal through
//! the `boards.apply_ledger` fence and **revalidates every `expect` hash** against the live
//! document: a proposal whose items changed since it was made is not applied, it becomes a
//! conflict ([`ApplyError::Stale`], with the conflicting items). `settle` needs no actor, only
//! the ledger. `boards.create` is the only handler that writes outside the actor: it creates the
//! board row in the ledger's transaction and then its first items (see [`crate::agent::create`]).
//!
//! `validate`, `render_diff` and the errors carry only what the caller may read.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_boards_api::{
    AddedItem, AgentBatch, AgentPolicy, BoardRole, BoardVisibility, BoardsError,
};
use wrapt_core::actor::{Actor, ActorKind};
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, ErrorCode, Version};
use wrapt_db::Tx;
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, DiffField, DiffRow,
    DiffValueType, Operation, PolicyFloor, ProposalAcl, ProposalClass, ProposalId, ProposalView,
    RevertCall, Reverted, SettleError, Settled, Validated,
};

use crate::agent::arrange;
use crate::agent::batch::{plan_update, resolve_batch};
use crate::agent::create::{Content, Writer};
use crate::agent::gate::{CREATE_KIND, EDIT_KIND};
use crate::agent::{AgentWrite, HandlerApplyCall, HandlerRevertCall, ledger, preview};
use crate::boards::{Spec, check_description, check_title};
use crate::docs::DocsError;
use crate::service::Service;
use crate::{BoardsDeps, ENABLED, SCHEMA};

/// The platform handles of the handlers, bound after the platform exists (the composition root
/// fills them in every process role; the document operations are `deps.docs`, which is the
/// collaboration runtime where the process runs it and the request queue elsewhere).
#[derive(Clone, Default)]
pub struct LateEditHandler(Arc<OnceLock<BoardsDeps>>);

impl LateEditHandler {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the platform handles; the first binding wins. Returns whether this one was
    /// installed.
    pub fn set_deps(&self, deps: BoardsDeps) -> bool {
        self.0.set(deps).is_ok()
    }
}

impl std::fmt::Debug for LateEditHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateEditHandler")
            .field("deps", &self.0.get().is_some())
            .finish()
    }
}

/// The two handlers, `boards.edit` and `boards.create`, filled through `late`.
#[must_use]
pub fn apply_handlers(late: LateEditHandler) -> Vec<Arc<dyn ApplyHandler>> {
    vec![
        Arc::new(EditHandler { late: late.clone() }),
        Arc::new(CreateHandler { late }),
    ]
}

fn refused(code: ErrorCode, message: &str) -> ApplyError {
    ApplyError::Refused {
        code,
        message: message.to_owned(),
    }
}

fn unknown(error: impl std::fmt::Display) -> ApplyError {
    tracing::warn!(%error, "a boards handler could not finish");
    ApplyError::Unknown(error.to_string())
}

/// A module error as the handler's: what is certain before any change is a refusal, a board that
/// moved under the proposal is stale.
fn from_boards_error(error: BoardsError) -> ApplyError {
    match error {
        BoardsError::NotFound => refused(
            ErrorCode::NotFound,
            "the board does not exist or cannot be read",
        ),
        BoardsError::Forbidden | BoardsError::Denied(_) => {
            refused(ErrorCode::Forbidden, "you may not edit this board")
        }
        BoardsError::EditConflict(conflicts) => ApplyError::Stale {
            current: json!({ "conflicts": conflicts }),
        },
        // A batch that no longer resolves (its frame or an anchor item is gone) is stale too.
        BoardsError::Invalid(problems) => ApplyError::Stale {
            current: json!({ "invalid": problems }),
        },
        BoardsError::Conflict(message) => refused(ErrorCode::Conflict, &message),
        BoardsError::RateLimited { .. } => refused(
            ErrorCode::RateLimited,
            "at most 30 write batches per minute per agent source; retry in 60 seconds",
        ),
        BoardsError::Disabled => refused(ErrorCode::ServiceUnavailable, "Boards is turned off"),
        BoardsError::ProjectRequired => {
            refused(ErrorCode::ProjectRequired, "the proposal names no project")
        }
        BoardsError::ProjectModuleDisabled => refused(
            ErrorCode::ProjectModuleDisabled,
            "Boards is turned off in the project",
        ),
        BoardsError::ProjectArchived => {
            refused(ErrorCode::ProjectArchived, "the project was archived")
        }
        BoardsError::PreconditionRequired
        | BoardsError::IdempotencyKeyReused
        | BoardsError::VersionConflict { .. }
        | BoardsError::CursorMismatch => refused(
            ErrorCode::ValidationFailed,
            "the proposal does not hold a valid board change",
        ),
        BoardsError::Unavailable => {
            ApplyError::Unknown("the board store is unavailable".to_owned())
        }
    }
}

fn from_docs_error(error: DocsError) -> ApplyError {
    match error {
        DocsError::Agent(error) => from_boards_error(error),
        DocsError::Denied => refused(ErrorCode::Forbidden, "you may not edit this board"),
        DocsError::Fenced => ApplyError::Fenced,
        DocsError::RevertConflict(conflicts) => ApplyError::Conflict {
            current: json!({ "conflicts": conflicts }),
        },
        DocsError::Limit(message) => refused(ErrorCode::ValidationFailed, &message),
        DocsError::Invalid(message) => refused(ErrorCode::ValidationFailed, &message),
        DocsError::Unavailable => ApplyError::Unknown("the board document is unavailable".into()),
    }
}

fn no_reviewer_edits(edits: Option<&Value>) -> Result<(), ApplyError> {
    if edits.is_some() {
        return Err(refused(
            ErrorCode::ValidationFailed,
            "a board change is approved as proposed, or rejected and proposed again",
        ));
    }
    Ok(())
}

fn generation(attempt: Attempt) -> i64 {
    i64::try_from(attempt.0).unwrap_or(i64::MAX)
}

fn board_of(view: &ProposalView) -> Result<Uuid, ApplyError> {
    view.target.as_ref().map(|t| t.id).ok_or_else(|| {
        refused(
            ErrorCode::ValidationFailed,
            "a board edit needs the board it edits",
        )
    })
}

/// The proposal's `ops` as the actor's write.
fn write_of(view: &ProposalView) -> Result<AgentWrite, ApplyError> {
    serde_json::from_value(view.payload["ops"].clone()).map_err(|_| {
        refused(
            ErrorCode::ValidationFailed,
            "the proposal does not hold a board edit",
        )
    })
}

fn now_ms(cx: &Ctx) -> i64 {
    cx.now().as_jiff().as_millisecond()
}

// ---------------------------------------------------------------- boards.edit

struct EditHandler {
    late: LateEditHandler,
}

impl EditHandler {
    fn deps(&self) -> Result<&BoardsDeps, ApplyError> {
        self.late
            .0
            .get()
            .ok_or_else(|| unknown("the boards.edit handler is not bound yet"))
    }
}

fn enabled(deps: &BoardsDeps, cx: &Ctx) -> Result<(), ApplyError> {
    if deps.settings.is_on(&ENABLED, cx.principal()) {
        Ok(())
    } else {
        Err(refused(
            ErrorCode::ServiceUnavailable,
            "Boards is turned off",
        ))
    }
}

/// Whether `write` still applies to `items` (every `expect` holds, every anchor exists); the
/// board's actor checks again, in its transaction, at apply.
fn resolves(
    write: &AgentWrite,
    items: &[wrapt_boards_api::BoardItem],
    at: i64,
) -> Result<(), BoardsError> {
    match write {
        AgentWrite::Update(update) => plan_update(update, items, at).map(|_| ()),
        AgentWrite::Layout(layout) => {
            let planned = arrange::plan(layout, items)?;
            if planned.update.patches.is_empty() {
                return Ok(());
            }
            plan_update(&planned.update, items, at).map(|_| ())
        }
        AgentWrite::Add(batch) => {
            let mut n = 0_u32;
            resolve_batch(batch, items, "agent:preview", at, || {
                n += 1;
                format!("pv{n:010}")
            })
            .map(|_| ())
        }
    }
}

#[async_trait]
impl ApplyHandler for EditHandler {
    fn kind(&self) -> &'static str {
        EDIT_KIND
    }

    fn class(&self) -> ProposalClass {
        ProposalClass::EntityPatch
    }

    async fn validate(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        no_reviewer_edits(edits)?;
        let deps = self.deps()?;
        enabled(deps, cx)?;
        let board = board_of(view)?;
        let write = write_of(view)?;
        let service = Service::new(deps.clone());
        let loaded = match service.agent_board(cx, &board.to_string(), true).await {
            Ok(loaded) => loaded,
            // A caller who cannot see the board learns nothing: the proposal is stale for them.
            Err(BoardsError::NotFound) => return Err(ApplyError::Stale { current: json!({}) }),
            Err(error) => return Err(from_boards_error(error)),
        };
        let snapshot = deps
            .docs
            .load_snapshot(board)
            .await
            .map_err(from_docs_error)?;
        if let Err(error) = resolves(&write, &snapshot.items, now_ms(cx)) {
            return Err(from_boards_error(error));
        }
        let seq = snapshot.seq.unwrap_or(loaded.row.doc_seq);
        let policy_floor = if view.proposer.kind() == ActorKind::Agent {
            match loaded.row.agent_policy {
                AgentPolicy::Direct => None,
                AgentPolicy::Review => Some(PolicyFloor::Review),
                AgentPolicy::ReadOnly => Some(PolicyFloor::Deny),
            }
        } else {
            None
        };
        let mut current = Map::new();
        current.insert("items".to_owned(), json!(snapshot.items.len()));
        Ok(Validated {
            version: Version::try_from(seq).ok(),
            fields: vec!["items".to_owned()],
            field_classes: loaded
                .row
                .data_class
                .as_deref()
                .and_then(|c| c.parse::<DataClass>().ok())
                .into_iter()
                .collect(),
            current,
            policy_floor,
            acl: None,
        })
    }

    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        no_reviewer_edits(call.edits)?;
        let deps = self.deps()?;
        let view = call.view;
        let board = board_of(view)?;
        let write = write_of(view)?;
        let applied = deps
            .docs
            .handler_apply(
                board,
                HandlerApplyCall {
                    proposal: view.id.as_uuid(),
                    attempt: generation(call.attempt),
                    proposer: view.proposer.clone(),
                    write: write.clone(),
                    proposal_key: Some(view.key.to_string()),
                },
                cx,
            )
            .await
            .map_err(from_docs_error)?;
        // The board's own record of the change (edit time, editor and the agent edit event) was
        // committed with the document write; only the projection is left.
        if applied.inverse["agent_edit_id"].as_str().is_some() {
            Service::new(deps.clone()).after_actor(board).await;
        }
        Ok(applied)
    }

    async fn revert(&self, cx: &Ctx, call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        let deps = self.deps()?;
        let view = call.view;
        let board = board_of(view)?;
        let inverse = &call.applied.inverse;
        let edit = match inverse["agent_edit_id"].as_str() {
            Some(id) => Some(Uuid::parse_str(id).map_err(unknown)?),
            // An apply that changed nothing has nothing to undo.
            None if inverse["noop"] == Value::Bool(true) => None,
            None => return Err(ApplyError::Unsupported),
        };
        deps.docs
            .handler_revert(
                board,
                HandlerRevertCall {
                    proposal: view.id.as_uuid(),
                    attempt: generation(call.attempt),
                    edit,
                },
                cx,
            )
            .await
            .map_err(from_docs_error)
    }

    async fn settle(
        &self,
        proposal_id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        settle(
            self.deps().map_err(|e| SettleError(e.to_string()))?,
            proposal_id,
            op,
            through,
        )
        .await
    }

    async fn render_diff(&self, cx: &Ctx, view: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let deps = self.deps()?;
        enabled(deps, cx)?;
        let board = board_of(view)?;
        let service = Service::new(deps.clone());
        service
            .agent_board(cx, &board.to_string(), false)
            .await
            .map_err(from_boards_error)?;
        let write = write_of(view)?;
        let items = deps.docs.load_items(board).await.map_err(from_docs_error)?;
        Ok(DiffDoc::EntityPatch {
            rows: edit_rows(&write, &items, now_ms(cx), view.applied.is_some()),
        })
    }
}

/// `settle`: the recorded result, or the durable fence through `through` (the ledger only).
async fn settle(
    deps: &BoardsDeps,
    proposal_id: ProposalId,
    op: Operation,
    through: Attempt,
) -> Result<Settled, SettleError> {
    let unavailable = |error: &dyn std::fmt::Display| SettleError(error.to_string());
    let operation = match op {
        Operation::Apply => ledger::APPLY,
        Operation::Revert => ledger::REVERT,
    };
    let system = Ctx::system("boards.apply", Arc::clone(&deps.clock));
    let mut tx = Tx::begin(&deps.db, SCHEMA, &system)
        .await
        .map_err(|e| unavailable(&e))?;
    // The plugin purge's fence: nothing is settled while it is set; the proposal stays pending.
    if crate::fence::is_set(&mut tx)
        .await
        .map_err(|e| unavailable(&e))?
    {
        let _ = tx.rollback().await;
        return Err(SettleError("the boards plugin is being purged".to_owned()));
    }
    let id = proposal_id.as_uuid();
    let row = match ledger::lock(&mut tx, id, operation, None).await {
        Ok(row) => row,
        Err(error) => {
            let _ = tx.rollback().await;
            return Err(unavailable(&error));
        }
    };
    if let Some(result) = row.result {
        let _ = tx.rollback().await;
        return match op {
            Operation::Apply => serde_json::from_value(result).map(Settled::Applied),
            Operation::Revert => serde_json::from_value(result).map(Settled::Reverted),
        }
        .map_err(|e| unavailable(&e));
    }
    if let Err(error) = ledger::fence(&mut tx, id, operation, generation(through)).await {
        let _ = tx.rollback().await;
        return Err(unavailable(&error));
    }
    tx.commit().await.map_err(|e| unavailable(&e))?;
    Ok(Settled::NotApplied)
}

fn text_row(field: &str, label: &str, before: &str, after: &str) -> DiffRow {
    DiffRow {
        field: field.to_owned(),
        label: label.to_owned(),
        value_type: DiffValueType::Text,
        before: json!(before),
        after: json!(after),
        source: None,
        confidence: None,
        edited: None,
        proposed: None,
    }
}

fn list_row(field: &str, label: &str, before: &[String], after: &[String]) -> DiffRow {
    DiffRow {
        field: field.to_owned(),
        label: label.to_owned(),
        value_type: DiffValueType::List,
        before: json!(before),
        after: json!(after),
        source: None,
        confidence: None,
        edited: None,
        proposed: None,
    }
}

/// The preview rows of a `boards.edit` proposal against the live `items`: counts by type, the
/// items added with their text or the before and after of the changed ones, and a layout sketch.
/// When the proposal no longer resolves against the board, the rows describe what it asks for
/// (`applied` proposals always do: they are shown as they were made).
fn edit_rows(
    write: &AgentWrite,
    items: &[wrapt_boards_api::BoardItem],
    at: i64,
    applied: bool,
) -> Vec<DiffRow> {
    match write {
        AgentWrite::Layout(layout) => match arrange::plan(layout, items) {
            Ok(planned) if !planned.update.patches.is_empty() => {
                let mut rows = edit_rows(&AgentWrite::Update(planned.update), items, at, applied);
                if !planned.skipped.is_empty() {
                    rows.push(text_row(
                        "skipped",
                        "Locked, left alone",
                        "",
                        &planned.skipped.join(", "),
                    ));
                }
                rows
            }
            Ok(planned) => vec![text_row(
                "summary",
                "Changes",
                "",
                &format!(
                    "Changes 0 items; every item is locked ({}).",
                    planned.skipped.join(", ")
                ),
            )],
            Err(_) => vec![text_row(
                "summary",
                "Changes",
                "",
                &format!(
                    "Lays out {} items; some of them changed since the proposal was made.",
                    layout.refs().len()
                ),
            )],
        },
        AgentWrite::Add(batch) => {
            let mut n = 0_u32;
            let resolved = resolve_batch(batch, items, "agent:preview", at, || {
                n += 1;
                format!("pv{n:010}")
            });
            let (planned, sketch): (Vec<wrapt_boards_api::BoardItem>, String) = match resolved {
                Ok(resolved) => {
                    let sketch = preview::layout_sketch(items, &resolved.items);
                    (resolved.items, sketch)
                }
                Err(_) => (
                    batch
                        .items
                        .iter()
                        .map(|i| wrapt_boards_api::BoardItem {
                            id: i.id.clone().unwrap_or_default(),
                            t: i.t.clone(),
                            x: i.x.unwrap_or(0.0),
                            y: i.y.unwrap_or(0.0),
                            w: i.w.unwrap_or(0.0),
                            h: i.h.unwrap_or(0.0),
                            text: i.text.clone(),
                            ..Default::default()
                        })
                        .collect(),
                    "(the board changed; the layout is decided when it is applied)".to_owned(),
                ),
            };
            let refs: Vec<&wrapt_boards_api::BoardItem> = planned.iter().collect();
            let verb = if applied { "Added" } else { "Adds" };
            vec![
                text_row("summary", "Changes", "", &preview::counts_line(verb, &refs)),
                list_row(
                    "added",
                    "Items added",
                    &[],
                    &planned.iter().map(preview::describe).collect::<Vec<_>>(),
                ),
                text_row("layout", "Layout", "", &sketch),
            ]
        }
        AgentWrite::Update(update) => {
            let plan = plan_update(update, items, at);
            match plan {
                Ok(plan) => {
                    let after: Vec<&wrapt_boards_api::BoardItem> = plan.after.iter().collect();
                    let before: Vec<String> = plan
                        .edits
                        .iter()
                        .filter_map(|e| e.before.as_ref().map(preview::describe))
                        .collect();
                    let verb = if applied { "Changed" } else { "Changes" };
                    vec![
                        text_row(
                            "summary",
                            "Changes",
                            "",
                            &preview::counts_line(verb, &after),
                        ),
                        list_row(
                            "changed",
                            "Items changed",
                            &before,
                            &plan.after.iter().map(preview::describe).collect::<Vec<_>>(),
                        ),
                        text_row(
                            "layout",
                            "Layout",
                            "",
                            &preview::layout_sketch(items, &plan.after),
                        ),
                    ]
                }
                Err(_) => vec![text_row(
                    "summary",
                    "Changes",
                    "",
                    &format!(
                        "Changes {} items; some of them changed since the proposal was made.",
                        update.patches.len()
                    ),
                )],
            }
        }
    }
}

// ---------------------------------------------------------------- boards.create

struct CreateHandler {
    late: LateEditHandler,
}

/// A creation proposal's payload.
#[derive(Deserialize)]
struct CreatePayload {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    items: Option<AgentBatch>,
    /// The project settled when the agent proposed (absent in a proposal of an older release:
    /// the first project).
    #[serde(default)]
    project: Option<Uuid>,
}

fn create_payload(view: &ProposalView) -> Result<CreatePayload, ApplyError> {
    let payload: CreatePayload = serde_json::from_value(view.payload.clone()).map_err(|_| {
        refused(
            ErrorCode::ValidationFailed,
            "the proposal does not hold a board creation",
        )
    })?;
    if let Some(title) = &payload.title {
        check_title(title).map_err(from_boards_error)?;
    }
    if let Some(description) = &payload.description {
        check_description(description).map_err(from_boards_error)?;
    }
    if let Some(batch) = &payload.items {
        batch.validate().map_err(from_boards_error)?;
    }
    Ok(payload)
}

impl CreateHandler {
    fn deps(&self) -> Result<&BoardsDeps, ApplyError> {
        self.late
            .0
            .get()
            .ok_or_else(|| unknown("the boards.create handler is not bound yet"))
    }

    /// Writes the first items as the platform for the proposing agent (one idempotent actor
    /// operation), then records the creation as applied. The ledger result is written only
    /// after the items committed, so `settle` never reports an unfinished creation as applied
    /// and a retry finds the board by its proposal and finishes it.
    async fn finish(
        &self,
        service: &Service,
        cx: &Ctx,
        view: &ProposalView,
        board: &crate::repo::BoardRow,
        payload: &CreatePayload,
    ) -> Result<Applied, ApplyError> {
        let template_items = match &payload.template {
            Some(id) => {
                service
                    .instantiate(cx, id)
                    .await
                    .map_err(|f| from_boards_error(f.into()))?
                    .items
            }
            None => Vec::new(),
        };
        let content = Content {
            template: payload.template.as_deref(),
            batch: payload.items.as_ref().filter(|b| !b.items.is_empty()),
        };
        let added: Vec<AddedItem> = service
            .seed_board(
                board.id,
                template_items,
                content.batch,
                Writer::Platform(&view.proposer, Some(view.key.to_string())),
            )
            .await
            .map_err(from_boards_error)?;
        let mut tx = service
            .begin_write(cx)
            .await
            .map_err(|e| unknown(format!("{e:?}")))?;
        let row = ledger::lock(&mut tx, view.id.as_uuid(), ledger::APPLY, None)
            .await
            .map_err(unknown)?;
        if let Some(recorded) = row.result {
            // A concurrent attempt finished first: its result stands.
            let _ = tx.rollback().await;
            return serde_json::from_value(recorded).map_err(unknown);
        }
        let applied = Applied {
            version: Some(board.version),
            created_ref: Some(board.key().parse().map_err(unknown)?),
            created_id: Some(board.id),
            at: cx.now(),
            inverse: json!({"board": board.id, "pending": false, "added": added}),
        };
        ledger::record(
            &mut tx,
            view.id.as_uuid(),
            ledger::APPLY,
            &serde_json::to_value(&applied).map_err(unknown)?,
        )
        .await
        .map_err(unknown)?;
        tx.commit().await.map_err(unknown)?;
        service.project_after(board.id).await;
        Ok(applied)
    }
}

#[async_trait]
impl ApplyHandler for CreateHandler {
    fn kind(&self) -> &'static str {
        CREATE_KIND
    }

    fn class(&self) -> ProposalClass {
        ProposalClass::EntityCreate
    }

    /// The project the payload names (settled when the agent proposed), resolved and authorized
    /// as a direct create (ADR-0112, Projects FU2); `None` for a proposal of an older release
    /// that names none.
    async fn destination_project(
        &self,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<Option<Uuid>, ApplyError> {
        let Some(project) = create_payload(view)?.project else {
            return Ok(None);
        };
        let service = Service::new(self.deps()?.clone());
        let resolved = service
            .project_for(cx.principal(), Some(&project.to_string()), true)
            .await
            .map_err(from_boards_error)?;
        Ok(Some(resolved.project.id.as_uuid()))
    }

    async fn validate(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        no_reviewer_edits(edits)?;
        let deps = self.deps()?;
        enabled(deps, cx)?;
        if let Some(target) = &view.target
            && !view.applied.as_ref().is_some_and(|applied| {
                applied.created_id == Some(target.id)
                    && applied.created_ref.as_ref() == Some(&target.reference)
            })
        {
            return Err(refused(
                ErrorCode::ValidationFailed,
                "a creation has no target",
            ));
        }
        let payload = create_payload(view)?;
        crate::service::require_module(cx.principal(), Action::Write).map_err(from_boards_error)?;
        let service = Service::new(deps.clone());
        let mut class = None;
        if let Some(id) = &payload.template {
            let instance = service
                .instantiate(cx, id)
                .await
                .map_err(|f| from_boards_error(f.into()))?;
            class = instance
                .data_class
                .as_deref()
                .and_then(|c| c.parse::<DataClass>().ok());
        }
        Ok(Validated {
            version: None,
            fields: vec!["title".to_owned(), "items".to_owned()],
            field_classes: class.into_iter().collect(),
            current: Map::new(),
            policy_floor: None,
            // A board an agent creates is restricted to the person it acts for.
            acl: Some(ProposalAcl {
                visibility: wrapt_authz::Visibility::Restricted,
                acl_principals: vec![view.proposer.user_id().as_uuid()],
                data_class: class,
            }),
        })
    }

    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let deps = self.deps()?;
        let service = Service::new(deps.clone());
        let view = call.view;
        let mut tx = service
            .begin_write(cx)
            .await
            .map_err(|e| unknown(format!("{e:?}")))?;
        let row = ledger::lock(&mut tx, view.id.as_uuid(), ledger::APPLY, None)
            .await
            .map_err(unknown)?;
        if let Some(result) = row.result {
            // Recorded only once the first items committed: the result is final.
            let _ = tx.rollback().await;
            return serde_json::from_value(result).map_err(unknown);
        }
        if generation(call.attempt) <= row.fenced_through {
            let _ = tx.rollback().await;
            return Err(ApplyError::Fenced);
        }
        no_reviewer_edits(call.edits)?;
        enabled(deps, cx)?;
        let payload = create_payload(view)?;
        let instance = match &payload.template {
            Some(id) => Some(
                service
                    .instantiate(cx, id)
                    .await
                    .map_err(|f| from_boards_error(f.into()))?,
            ),
            None => None,
        };
        let title = check_title(
            payload
                .title
                .as_deref()
                .or_else(|| instance.as_ref().map(|i| i.title.as_str()))
                .unwrap_or("Untitled board"),
        )
        .map_err(from_boards_error)?;
        // An earlier attempt may have made the board and stopped before its items: find it.
        let earlier: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM boards.board WHERE source->>'proposal' = $1 LIMIT 1",
        )
        .bind(view.id.as_uuid().to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(unknown)?;
        let board = if let Some(id) = earlier {
            let row = crate::repo::find(&mut tx, crate::repo::Which::Id(id), false)
                .await
                .map_err(|f| from_boards_error(f.into()))?
                .ok_or_else(|| unknown("the proposal's board vanished"))?;
            let _ = tx.rollback().await;
            row
        } else {
            let owner = view.proposer.user_id().as_uuid();
            let items = instance.as_ref().map_or(0, |i| i.items.len())
                + payload.items.as_ref().map_or(0, |b| b.items.len());
            let proposal = view.id.as_uuid().to_string();
            let source = match &view.proposer {
                Actor::Agent { agent, .. } => json!({
                    "kind": "agent", "ref": agent.reference.to_string(), "proposal": proposal,
                    "template": instance.as_ref().map(|i| &i.reference),
                }),
                _ => json!({
                    "kind": "template", "ref": instance.as_ref().map(|i| &i.reference),
                    "proposal": proposal,
                }),
            };
            let board = service
                .insert_new_as(
                    &mut tx,
                    cx,
                    &Spec {
                        title,
                        description: payload.description.as_deref().unwrap_or(""),
                        visibility: BoardVisibility::Restricted,
                        org_role: BoardRole::Editor,
                        agent_policy: AgentPolicy::Direct,
                        data_class: instance.as_ref().and_then(|i| i.data_class.as_deref()),
                        source: Some(source),
                        item_count: i32::try_from(items).unwrap_or(i32::MAX),
                        members: Vec::new(),
                        template: None,
                        project_id: crate::scope::effective(payload.project),
                    },
                    None,
                    owner,
                    &view.proposer,
                )
                .await
                .map_err(|f| from_boards_error(f.into()))?;
            // The proposal's ledger row belongs to the new board from now on.
            ledger::lock(&mut tx, view.id.as_uuid(), ledger::APPLY, Some(board.id))
                .await
                .map_err(unknown)?;
            tx.commit().await.map_err(unknown)?;
            board
        };
        self.finish(&service, cx, view, &board, &payload).await
    }

    async fn revert(&self, _cx: &Ctx, _call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        // The new board is its owner's: they trash it themselves if they do not want it.
        Err(ApplyError::Unsupported)
    }

    async fn settle(
        &self,
        proposal_id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        settle(
            self.deps().map_err(|e| SettleError(e.to_string()))?,
            proposal_id,
            op,
            through,
        )
        .await
    }

    async fn render_diff(&self, cx: &Ctx, view: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let deps = self.deps()?;
        enabled(deps, cx)?;
        let payload = create_payload(view)?;
        let service = Service::new(deps.clone());
        let template_items = match &payload.template {
            Some(id) => {
                service
                    .instantiate(cx, id)
                    .await
                    .map_err(|f| from_boards_error(f.into()))?
                    .items
            }
            None => Vec::new(),
        };
        let mut fields: Vec<DiffField> = Vec::new();
        let mut field = |label: &str, value: Value, value_type: &str| {
            fields.push(DiffField {
                label: label.to_owned(),
                value,
                value_type: value_type.to_owned(),
            });
        };
        field(
            "Title",
            json!(
                payload
                    .title
                    .clone()
                    .unwrap_or_else(|| "Untitled board".to_owned())
            ),
            "text",
        );
        if let Some(description) = &payload.description {
            field("Description", json!(description), "text");
        }
        if let Some(template) = &payload.template {
            field("Template", json!(template), "text");
        }
        if let Some(batch) = payload.items.as_ref().filter(|b| !b.items.is_empty()) {
            let mut n = 0_u32;
            if let Ok(resolved) =
                resolve_batch(batch, &template_items, "agent:preview", now_ms(cx), || {
                    n += 1;
                    format!("pv{n:010}")
                })
            {
                let refs: Vec<&wrapt_boards_api::BoardItem> = resolved.items.iter().collect();
                field(
                    "Summary",
                    json!(preview::counts_line("Adds", &refs)),
                    "text",
                );
                field(
                    "First items",
                    json!(
                        resolved
                            .items
                            .iter()
                            .map(preview::describe)
                            .collect::<Vec<_>>()
                    ),
                    "list",
                );
                field(
                    "Layout",
                    json!(preview::layout_sketch(&template_items, &resolved.items)),
                    "text",
                );
            }
        }
        Ok(DiffDoc::EntityCreate {
            entity_kind: "board".to_owned(),
            fields,
        })
    }
}
