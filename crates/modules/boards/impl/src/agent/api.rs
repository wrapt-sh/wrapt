//! `impl BoardsAgent for Service`: the reads, the policy order and the write paths of agent
//! access (ADR-0103, plan BD6 task 4).
//!
//! A write goes through these steps, in this order: the kill switch; the token's write policy
//! (`deny` is refused before anything else); validation of the batch; the board (ACL, role,
//! resource limit, trash and archive); the recorded result of an earlier identical call (an
//! idempotent replay changes nothing and is not counted); the board's agent policy and the
//! token's other modes ([`super::policy`]); then either the board's actor applies the batch
//! ([`wrapt_boards_api::BoardsAgent`] direct path) or the proposal gate holds it (C8,
//! [`super::gate`]).

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_boards_api::{
    AgentBatch, AgentEditOutcome, AgentEditStatus, AgentRevertOutcome, AgentUpdate,
    AgentWriteOptions, ArrangeItems, BoardOutline, BoardPage, BoardsAgent, BoardsError,
    CreateAgentBoard, CreateBoardOutcome, FitFrame, ItemsPage, LayoutWrite, ListBoards, PlaceItem,
    ReadItems,
};
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, FieldError};
use wrapt_shell_api::ProposalDraft;

use super::gate::{EDIT_KIND, check_size, edit_outcome, gate_failure};
use super::policy::{self, RevertRoute, Route};
use super::tool_request::ToolRequest;
use super::{AgentCall, AgentWrite, RevertCall, agent_source, rate, read};
use crate::boards::to_board;
use crate::docs::DocsError;
use crate::repo::parse_key;
use crate::roles::Need;
use crate::service::{Failure, Loaded, Service, me};

pub(crate) const ADD_ITEMS: &str = "boards.add_items";
pub(crate) const UPDATE_ITEMS: &str = "boards.update_items";
pub(crate) const ARRANGE_ITEMS: &str = "boards.arrange_items";
pub(crate) const PLACE_ITEM: &str = "boards.place_item";
pub(crate) const FIT_FRAME: &str = "boards.fit_frame";
pub(crate) const REVERT_EDIT: &str = "boards.revert_edit";
pub(crate) const CREATE_BOARD: &str = "boards.create_board";

pub(crate) fn invalid(pointer: &str, code: &str, message: &str) -> BoardsError {
    BoardsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

/// A document failure as the service's.
pub(crate) fn docs_error(error: DocsError) -> BoardsError {
    Failure::from(error).into()
}

pub(crate) fn check_options(options: &AgentWriteOptions) -> Result<(), BoardsError> {
    if options
        .confidence
        .is_some_and(|c| !c.is_finite() || !(0.0..=1.0).contains(&c))
    {
        return Err(invalid(
            "/confidence",
            "invalid",
            "The confidence must be between 0 and 1.",
        ));
    }
    Ok(())
}

impl Service {
    /// The board of `key` as the caller may read (`write` false) or edit it. A trashed board
    /// does not exist; an archived one is read-only.
    pub(crate) async fn agent_board(
        &self,
        cx: &Ctx,
        key: &str,
        write: bool,
    ) -> Result<Loaded, BoardsError> {
        let which = parse_key(key).ok_or(BoardsError::NotFound)?;
        let (action, need) = if write {
            (Action::Write, Need::Write)
        } else {
            (Action::Read, Need::Read)
        };
        let hint = self.archived_hint(cx, which, action).await;
        let mut tx = self.begin(cx).await?;
        let loaded = self
            .authorize_known(&mut tx, cx, which, action, need, false, hint)
            .await;
        let _ = tx.rollback().await;
        let loaded = loaded?;
        if loaded.row.deleted_at.is_some() {
            return Err(BoardsError::NotFound);
        }
        if write && loaded.row.archived_at.is_some() {
            return Err(BoardsError::Conflict(
                "The board is archived; unarchive it first.".to_owned(),
            ));
        }
        Ok(loaded)
    }

    /// The recorded result of `request`, if an identical call was made before.
    pub(crate) async fn recorded(
        &self,
        cx: &Ctx,
        request: &ToolRequest,
    ) -> Result<Option<Value>, BoardsError> {
        let mut tx = self.begin(cx).await?;
        let recorded = request.replay(&mut tx).await;
        let _ = tx.rollback().await;
        recorded
    }

    /// Keeps `result` as the outcome of `request` unless a concurrent identical call kept one
    /// first (then that one is returned).
    pub(crate) async fn keep(
        &self,
        cx: &Ctx,
        request: &ToolRequest,
        result: Value,
    ) -> Result<Value, BoardsError> {
        let mut tx = self.begin_write(cx).await?;
        let kept = match request.replay(&mut tx).await? {
            Some(first) => first,
            None => {
                request.record(&mut tx, cx.now(), &result).await?;
                result
            }
        };
        tx.commit().await.map_err(|e| {
            tracing::warn!(error = %e, "the boards tool request cannot be kept");
            BoardsError::Unavailable
        })?;
        Ok(kept)
    }

    /// Whether one more gated batch fits the source's last minute (the atomic admission for a
    /// direct write is the actor's; a held write is admitted here, before it is submitted).
    pub(crate) async fn admit_gated(&self, cx: &Ctx) -> Result<(), BoardsError> {
        let Some(source) = agent_source(cx.principal(), cx.actor()) else {
            return Ok(());
        };
        let mut tx = self.begin(cx).await?;
        let admitted = rate::admit(&mut tx, &source, cx.now()).await;
        let _ = tx.rollback().await;
        admitted
    }

    /// Projects the board after an actor call. The edit time, editor and the agent edit event
    /// were committed in the actor's own transaction (ADR-0006); a failed projection is left to
    /// the projection sweep.
    pub(crate) async fn after_actor(&self, board: Uuid) {
        self.project_after(board).await;
    }

    async fn agent_edit_call(
        &self,
        cx: &Ctx,
        key: &str,
        tool: &'static str,
        write: AgentWrite,
        options: AgentWriteOptions,
    ) -> Result<AgentEditOutcome, BoardsError> {
        self.enabled(cx)?;
        let token = policy::check_token(cx)?;
        check_options(&options)?;
        match &write {
            AgentWrite::Add(batch) => batch.validate()?,
            AgentWrite::Update(update) => update.validate()?,
            AgentWrite::Layout(layout) => layout.validate()?,
        }
        let loaded = self.agent_board(cx, key, true).await?;
        let reference = loaded.row.key();
        let request = match &options.idempotency_key {
            Some(_) => Some(
                ToolRequest::new(
                    cx.actor(),
                    tool,
                    &json!({
                        "key": reference,
                        "write": write,
                        "idempotency_key": options.idempotency_key,
                    }),
                )?
                .for_board(loaded.row.id),
            ),
            None => None,
        };
        if let Some(request) = &request
            && let Some(value) = self.recorded(cx, request).await?
        {
            return serde_json::from_value(value).map_err(|e| {
                tracing::warn!(error = %e, "a recorded boards result cannot be read");
                BoardsError::Unavailable
            });
        }
        match policy::route(cx, token, loaded.row.agent_policy)? {
            Route::Direct => {
                let applied = self
                    .deps
                    .docs
                    .agent_apply(
                        loaded.row.id,
                        AgentCall {
                            write: write.clone(),
                            tool_request: request,
                        },
                        cx,
                    )
                    .await
                    .map_err(docs_error)?;
                if !applied.replayed && applied.edit_id.is_some() {
                    self.after_actor(loaded.row.id).await;
                }
                Ok(applied.outcome)
            }
            Route::Gate { review_required } => {
                self.gate_edit(
                    cx,
                    &reference,
                    loaded.row.doc_seq,
                    write,
                    &options,
                    request,
                    review_required,
                )
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn gate_edit(
        &self,
        cx: &Ctx,
        reference: &str,
        doc_seq: i64,
        write: AgentWrite,
        options: &AgentWriteOptions,
        request: Option<ToolRequest>,
        review_required: bool,
    ) -> Result<AgentEditOutcome, BoardsError> {
        self.admit_gated(cx).await?;
        let payload = json!({
            "ops": write,
            "base_version": doc_seq,
            "reason": write.reason(),
        });
        check_size(&payload)?;
        let target: Ref = reference.parse().map_err(|_| BoardsError::NotFound)?;
        let Some(gate) = self.deps.gate.get() else {
            tracing::error!("the proposal gate is not bound");
            return Err(BoardsError::Unavailable);
        };
        let draft = ProposalDraft {
            kind: EDIT_KIND.to_owned(),
            target_ref: Some(target),
            payload,
            rationale_md: write.reason().map(str::to_owned),
            sources: Vec::new(),
            confidence: options.confidence,
            source_ref: None,
            reviewers: Vec::new(),
            idempotency_key: options
                .idempotency_key
                .clone()
                .unwrap_or_else(|| Uuid::now_v7().to_string()),
            test: false,
            acl: None,
            review_required,
            project: None,
        };
        let outcome = edit_outcome(gate.gate(cx, draft).await.map_err(gate_failure)?)?;
        if let Some(request) = request {
            let value = serde_json::to_value(&outcome).unwrap_or(Value::Null);
            let kept = self.keep(cx, &request, value).await?;
            return serde_json::from_value(kept).map_err(|_| BoardsError::Unavailable);
        }
        Ok(outcome)
    }

    async fn agent_revert(
        &self,
        cx: &Ctx,
        key: &str,
        token: &str,
        options: AgentWriteOptions,
    ) -> Result<AgentRevertOutcome, BoardsError> {
        self.enabled(cx)?;
        let write_policy = policy::check_token(cx)?;
        let edit: Uuid = token
            .parse()
            .map_err(|_| invalid("/revert_token", "invalid", "The revert token is not valid."))?;
        let loaded = self.agent_board(cx, key, true).await?;
        // The edit must be one of this board's.
        let mut tx = self.begin_write(cx).await?;
        let known: Option<bool> = sqlx::query_scalar(
            "SELECT true FROM boards.agent_edit WHERE id = $1 AND board_id = $2",
        )
        .bind(edit)
        .bind(loaded.row.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "reading an agent edit failed");
            BoardsError::Unavailable
        })?;
        let _ = tx.rollback().await;
        if known.is_none() {
            return Err(BoardsError::NotFound);
        }
        let reference = loaded.row.key();
        let request = match &options.idempotency_key {
            Some(_) => Some(
                ToolRequest::new(
                    cx.actor(),
                    REVERT_EDIT,
                    &json!({
                        "key": reference,
                        "revert_token": token,
                        "idempotency_key": options.idempotency_key,
                    }),
                )?
                .for_board(loaded.row.id),
            ),
            None => None,
        };
        if let Some(request) = &request
            && let Some(value) = self.recorded(cx, request).await?
        {
            return revert_replay(value);
        }
        match policy::revert_route(cx, write_policy, loaded.row.agent_policy)? {
            RevertRoute::Record => {
                let value = json!({"status": "recorded"});
                if let Some(request) = &request {
                    let source = agent_source(cx.principal(), cx.actor()).unwrap_or_default();
                    let mut tx = self.begin_write(cx).await?;
                    let kept = super::tool_request::record_gated(
                        &mut tx,
                        request,
                        &source,
                        cx.now(),
                        &value,
                    )
                    .await;
                    match kept {
                        Ok(_) => tx.commit().await.map_err(|_| BoardsError::Unavailable)?,
                        Err(error) => {
                            let _ = tx.rollback().await;
                            return Err(error);
                        }
                    }
                }
                Ok(AgentRevertOutcome {
                    status: AgentEditStatus::Recorded,
                    restored: Vec::new(),
                    removed: Vec::new(),
                    conflicts: Vec::new(),
                    already_reverted: false,
                    doc_seq: None,
                })
            }
            RevertRoute::Direct => {
                let applied = self
                    .deps
                    .docs
                    .agent_revert(
                        loaded.row.id,
                        RevertCall {
                            edit,
                            tool_request: request,
                        },
                        cx,
                    )
                    .await
                    .map_err(docs_error)?;
                if !applied.replayed && applied.edit_id.is_some() {
                    self.after_actor(loaded.row.id).await;
                }
                Ok(revert_outcome(applied))
            }
        }
    }
}

fn revert_outcome(applied: super::RevertApplied) -> AgentRevertOutcome {
    AgentRevertOutcome {
        status: AgentEditStatus::Applied,
        restored: applied.outcome.restored,
        removed: applied.outcome.removed,
        conflicts: applied.outcome.conflicts,
        already_reverted: applied.already_reverted,
        doc_seq: applied.doc_seq,
    }
}

fn revert_replay(value: Value) -> Result<AgentRevertOutcome, BoardsError> {
    if value["status"] == "recorded" {
        return Ok(AgentRevertOutcome {
            status: AgentEditStatus::Recorded,
            restored: Vec::new(),
            removed: Vec::new(),
            conflicts: Vec::new(),
            already_reverted: false,
            doc_seq: None,
        });
    }
    let applied: super::RevertApplied = serde_json::from_value(value).map_err(|e| {
        tracing::warn!(error = %e, "a recorded boards revert cannot be read");
        BoardsError::Unavailable
    })?;
    Ok(revert_outcome(applied))
}

#[async_trait]
impl BoardsAgent for Service {
    async fn list(&self, cx: &Ctx, query: ListBoards) -> Result<BoardPage, BoardsError> {
        Ok(self.board_list(cx, query).await?)
    }

    async fn get(&self, cx: &Ctx, key: &str) -> Result<BoardOutline, BoardsError> {
        self.enabled(cx)?;
        let loaded = self.agent_board(cx, key, false).await?;
        let snapshot = self
            .deps
            .docs
            .load_snapshot(loaded.row.id)
            .await
            .map_err(docs_error)?;
        let (counts, frames, loose) = read::outline(&snapshot.items);
        Ok(BoardOutline {
            board: to_board(&loaded.row, Some(loaded.role), me(cx)),
            doc_seq: snapshot.seq.unwrap_or(loaded.row.doc_seq),
            counts,
            frames,
            loose,
        })
    }

    async fn read_items(
        &self,
        cx: &Ctx,
        key: &str,
        query: ReadItems,
    ) -> Result<ItemsPage, BoardsError> {
        self.enabled(cx)?;
        let loaded = self.agent_board(cx, key, false).await?;
        let snapshot = self
            .deps
            .docs
            .load_snapshot(loaded.row.id)
            .await
            .map_err(docs_error)?;
        let mut page = read::read_page(
            &snapshot.items,
            &query,
            snapshot.seq.unwrap_or(loaded.row.doc_seq),
        )?;
        if query.include_comments {
            let ids: Vec<String> = page.items.iter().map(|v| v.item.id.clone()).collect();
            page.comments = self.comment_counts(cx, &loaded.row.key(), &ids).await;
        }
        Ok(page)
    }

    async fn create_board(
        &self,
        cx: &Ctx,
        input: CreateAgentBoard,
        options: AgentWriteOptions,
    ) -> Result<CreateBoardOutcome, BoardsError> {
        self.agent_create(cx, input, options).await
    }

    async fn add_items(
        &self,
        cx: &Ctx,
        key: &str,
        batch: AgentBatch,
        options: AgentWriteOptions,
    ) -> Result<AgentEditOutcome, BoardsError> {
        self.agent_edit_call(cx, key, ADD_ITEMS, AgentWrite::Add(batch), options)
            .await
    }

    async fn update_items(
        &self,
        cx: &Ctx,
        key: &str,
        update: AgentUpdate,
        options: AgentWriteOptions,
    ) -> Result<AgentEditOutcome, BoardsError> {
        self.agent_edit_call(cx, key, UPDATE_ITEMS, AgentWrite::Update(update), options)
            .await
    }

    async fn arrange_items(
        &self,
        cx: &Ctx,
        key: &str,
        call: ArrangeItems,
        options: AgentWriteOptions,
    ) -> Result<AgentEditOutcome, BoardsError> {
        let write = AgentWrite::Layout(LayoutWrite::Arrange(call));
        self.agent_edit_call(cx, key, ARRANGE_ITEMS, write, options)
            .await
    }

    async fn place_item(
        &self,
        cx: &Ctx,
        key: &str,
        call: PlaceItem,
        options: AgentWriteOptions,
    ) -> Result<AgentEditOutcome, BoardsError> {
        let write = AgentWrite::Layout(LayoutWrite::Place(call));
        self.agent_edit_call(cx, key, PLACE_ITEM, write, options)
            .await
    }

    async fn fit_frame(
        &self,
        cx: &Ctx,
        key: &str,
        call: FitFrame,
        options: AgentWriteOptions,
    ) -> Result<AgentEditOutcome, BoardsError> {
        let write = AgentWrite::Layout(LayoutWrite::FitFrame(call));
        self.agent_edit_call(cx, key, FIT_FRAME, write, options)
            .await
    }

    async fn revert_edit(
        &self,
        cx: &Ctx,
        key: &str,
        token: &str,
        options: AgentWriteOptions,
    ) -> Result<AgentRevertOutcome, BoardsError> {
        self.agent_revert(cx, key, token, options).await
    }
}
