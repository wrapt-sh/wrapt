//! `boards.create_board` (ADR-0103): a new board under the caller's write policy, restricted to
//! the person the agent acts for, optionally with its first items.
//!
//! The board row (and the idempotency record) commit first; the first items are one Yjs
//! transaction through the document actor afterwards: the template's items and the batch,
//! resolved together, so a board has all of its first items or none. A repeated call with the
//! same key finds the record: while `pending` it finishes the items (a board that already
//! holds items is left alone), then the record becomes the final result.
//!
//! The same fill serves the `boards.create` apply handler ([`crate::apply`]), which writes as
//! the platform on behalf of the proposing agent, because the reviewer need not see the new
//! restricted board.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_boards_api::{
    AddedItem, AgentBatch, AgentEditStatus, AgentPolicy, AgentWriteOptions, BoardItem, BoardRole,
    BoardVisibility, BoardsError, CreateAgentBoard, CreateBoardOutcome, item_id_from_bytes,
};
use wrapt_core::actor::Actor;
use wrapt_core::{Ctx, FieldError};
use wrapt_shell_api::{ProposalAcl, ProposalDraft};

use super::api::{CREATE_BOARD, docs_error};
use super::gate::{CREATE_KIND, check_size, create_outcome, gate_failure};
use super::policy::{self, Route};
use super::tool_request::ToolRequest;
use super::{SeedCall, agent_source};
use crate::boards::{Spec, check_description, check_title};
use crate::service::{Service, is_agent, me, require_module};

/// Most characters of a reason.
const MAX_REASON: usize = 2000;

fn new_item_id() -> String {
    let uuid = Uuid::new_v4();
    let mut bytes = [0_u8; 9];
    bytes.copy_from_slice(&uuid.as_bytes()[..9]);
    item_id_from_bytes(bytes)
}

/// Who writes the first items.
pub(crate) enum Writer<'a> {
    /// The caller, whose role the actor checks again.
    Caller(&'a Ctx),
    /// The platform on behalf of `actor` (an approved proposal with the key `PC-n`).
    Platform(&'a Actor, Option<String>),
}

/// What a creation holds besides the title: the template and the first batch.
pub(crate) struct Content<'a> {
    pub(crate) template: Option<&'a str>,
    pub(crate) batch: Option<&'a AgentBatch>,
}

/// The `by` stamp of items written for `actor`.
pub(crate) fn by_of(source: Option<String>, actor: &Actor) -> String {
    match source {
        Some(source) => format!("agent:{source}"),
        None => format!("user:{}", actor.user_id().as_uuid()),
    }
}

impl Service {
    /// Writes the first items of a new board: the template's items and the batch, one
    /// transaction, exactly once (the document actor keeps the record of the seeding, so a
    /// repeated or concurrent call answers with the first call's result). Returns the batch's
    /// items with their real ids and hashes as written.
    pub(crate) async fn seed_board(
        &self,
        board: Uuid,
        template_items: Vec<BoardItem>,
        batch: Option<&AgentBatch>,
        writer: Writer<'_>,
    ) -> Result<Vec<AddedItem>, BoardsError> {
        // An agent's creation is a counted write even without items; nothing else is without
        // items.
        let counted = matches!(&writer, Writer::Caller(cx) if is_agent(cx));
        if template_items.is_empty() && batch.is_none() && !counted {
            return Ok(Vec::new());
        }
        let (proposer, proposal_key, cx) = match writer {
            Writer::Caller(cx) => (None, None, Some(cx)),
            Writer::Platform(actor, key) => (Some(actor.clone()), key, None),
        };
        let seeded = self
            .deps
            .docs
            .agent_seed(
                board,
                SeedCall {
                    template_items,
                    batch: batch.cloned(),
                    proposer,
                    proposal_key,
                },
                cx,
            )
            .await
            .map_err(docs_error)?;
        Ok(seeded.added)
    }

    pub(crate) async fn agent_create(
        &self,
        cx: &Ctx,
        input: CreateAgentBoard,
        options: AgentWriteOptions,
    ) -> Result<CreateBoardOutcome, BoardsError> {
        self.enabled(cx)?;
        let token = policy::check_token(cx)?;
        super::api::check_options(&options)?;
        require_module(cx.principal(), Action::Write).map_err(|e| match e {
            BoardsError::NotFound => BoardsError::Forbidden,
            other => other,
        })?;
        if let Some(title) = &input.title {
            check_title(title)?;
        }
        if let Some(description) = &input.description {
            check_description(description)?;
        }
        if input
            .reason
            .as_deref()
            .is_some_and(|r| r.chars().count() > MAX_REASON)
        {
            return Err(BoardsError::Invalid(vec![FieldError::new(
                "/reason",
                "too_long",
                "The reason must be at most 2000 characters.",
            )]));
        }
        let batch = input.items.as_ref().filter(|b| !b.items.is_empty());
        if let Some(batch) = batch {
            batch.validate()?;
        }
        let request = match &options.idempotency_key {
            Some(_) => Some(ToolRequest::new(
                cx.actor(),
                CREATE_BOARD,
                &json!({"input": input, "idempotency_key": options.idempotency_key}),
            )?),
            None => None,
        };
        if let Some(request) = &request
            && let Some(recorded) = self.recorded(cx, request).await?
        {
            return self
                .create_replay(cx, &input, batch, request, recorded)
                .await;
        }
        match policy::create_route(token) {
            Route::Direct => self.create_direct(cx, &input, batch, request).await,
            Route::Gate { .. } => self.create_gate(cx, &input, batch, &options, request).await,
        }
    }

    async fn create_replay(
        &self,
        cx: &Ctx,
        input: &CreateAgentBoard,
        batch: Option<&AgentBatch>,
        request: &ToolRequest,
        recorded: Value,
    ) -> Result<CreateBoardOutcome, BoardsError> {
        if recorded["pending"] != Value::Bool(true) {
            return serde_json::from_value(recorded).map_err(|e| {
                tracing::warn!(error = %e, "a recorded board creation cannot be read");
                BoardsError::Unavailable
            });
        }
        // The board exists; its first items may not have been written: finish them.
        let board: Uuid = recorded["board"]
            .as_str()
            .and_then(|b| b.parse().ok())
            .ok_or(BoardsError::Unavailable)?;
        let template_items = match &input.template {
            Some(id) => self.instantiate(cx, id).await?.items,
            None => Vec::new(),
        };
        let added = self
            .seed_board(board, template_items, batch, Writer::Caller(cx))
            .await?;
        let done = CreateBoardOutcome {
            status: AgentEditStatus::Applied,
            reference: recorded["ref"].as_str().map(str::to_owned),
            title: recorded["title"].as_str().map(str::to_owned),
            added,
            proposal: None,
        };
        let mut tx = self.begin_write(cx).await?;
        request
            .finish(&mut tx, &serde_json::to_value(&done).unwrap_or(Value::Null))
            .await?;
        tx.commit().await.map_err(|_| BoardsError::Unavailable)?;
        self.project_after(board).await;
        Ok(done)
    }

    async fn create_direct(
        &self,
        cx: &Ctx,
        input: &CreateAgentBoard,
        batch: Option<&AgentBatch>,
        request: Option<ToolRequest>,
    ) -> Result<CreateBoardOutcome, BoardsError> {
        // The project (ADR-0112): reachable by the agent's grant, Boards on there, live.
        let project_id = self
            .project_for(cx.principal(), input.project.as_deref(), true)
            .await?
            .project
            .id
            .as_uuid();
        let instance = match &input.template {
            Some(id) => Some(self.instantiate(cx, id).await?),
            None => None,
        };
        let title = check_title(
            input
                .title
                .as_deref()
                .or_else(|| instance.as_ref().map(|i| i.title.as_str()))
                .unwrap_or("Untitled board"),
        )?;
        let description = input.description.as_deref().unwrap_or("");
        let agent = is_agent(cx);
        let actor = cx.actor();
        let source = agent_source(cx.principal(), actor);
        let template_items = instance.as_ref().map_or_else(Vec::new, |i| i.items.clone());
        let count = template_items.len() + batch.map_or(0, |b| b.items.len());
        // A creation takes a slot of the source's write limit like any batch: refused before
        // the board exists (the actor's atomic admission counts it with the seeding).
        self.admit_gated(cx).await?;
        let mut tx = self.begin_write(cx).await?;
        if let Some(request) = &request
            && let Some(recorded) = request.replay(&mut tx).await?
        {
            let _ = tx.rollback().await;
            return self
                .create_replay(cx, input, batch, request, recorded)
                .await;
        }
        let row = self
            .insert_new(
                &mut tx,
                cx,
                &Spec {
                    title,
                    description,
                    // A board an agent creates is its person's until they share it.
                    visibility: if agent {
                        BoardVisibility::Restricted
                    } else {
                        BoardVisibility::Org
                    },
                    org_role: BoardRole::Editor,
                    agent_policy: AgentPolicy::Direct,
                    data_class: instance.as_ref().and_then(|i| i.data_class.as_deref()),
                    source: match (&source, &instance) {
                        (Some(source), instance) => Some(
                            json!({"kind": "agent", "ref": source, "template": instance.as_ref().map(|i| &i.reference)}),
                        ),
                        (None, Some(i)) => Some(json!({"kind": "template", "ref": i.reference})),
                        (None, None) => None,
                    },
                    item_count: i32::try_from(count).unwrap_or(i32::MAX),
                    members: Vec::new(),
                    template: None,
                    project_id,
                },
                None,
            )
            .await?;
        let request = request.map(|r| r.for_board(row.id));
        if let Some(request) = &request {
            request
                .record(
                    &mut tx,
                    cx.now(),
                    &json!({
                        "status": "applied", "pending": true, "board": row.id,
                        "ref": row.key(), "title": row.title,
                    }),
                )
                .await?;
        }
        tx.commit().await.map_err(|_| BoardsError::Unavailable)?;
        let added = match self
            .seed_board(row.id, template_items, batch, Writer::Caller(cx))
            .await
        {
            Ok(added) => added,
            Err(error) => {
                if request.is_none() {
                    // Nothing can finish the board later: do not leave it half made.
                    tracing::error!(%error, "filling a new board failed; removing it");
                    if let Err(purge) = self.purge_ids(&[row.id], &[], true).await {
                        tracing::error!(error = ?purge, "removing the failed board failed");
                    }
                }
                return Err(error);
            }
        };
        let done = CreateBoardOutcome {
            status: AgentEditStatus::Applied,
            reference: Some(row.key()),
            title: Some(row.title.clone()),
            added,
            proposal: None,
        };
        if let Some(request) = &request {
            let mut tx = self.begin_write(cx).await?;
            request
                .finish(&mut tx, &serde_json::to_value(&done).unwrap_or(Value::Null))
                .await?;
            tx.commit().await.map_err(|_| BoardsError::Unavailable)?;
        }
        self.project_after(row.id).await;
        Ok(done)
    }

    async fn create_gate(
        &self,
        cx: &Ctx,
        input: &CreateAgentBoard,
        batch: Option<&AgentBatch>,
        options: &AgentWriteOptions,
        request: Option<ToolRequest>,
    ) -> Result<CreateBoardOutcome, BoardsError> {
        // The project is settled now, so that one the agent cannot reach proposes nothing.
        let project_id = self
            .project_for(cx.principal(), input.project.as_deref(), true)
            .await?
            .project
            .id
            .as_uuid();
        // The template is read now, so that an unknown one proposes nothing.
        if let Some(id) = &input.template {
            self.instantiate(cx, id).await?;
        }
        self.admit_gated(cx).await?;
        let payload = json!({
            "project": project_id,
            "title": input.title,
            "description": input.description,
            "template": input.template,
            "items": batch,
            "reason": input.reason,
        });
        check_size(&payload)?;
        let Some(gate) = self.deps.gate.get() else {
            tracing::error!("the proposal gate is not bound");
            return Err(BoardsError::Unavailable);
        };
        let draft = ProposalDraft {
            kind: CREATE_KIND.to_owned(),
            target_ref: None,
            payload,
            rationale_md: input.reason.clone(),
            sources: Vec::new(),
            confidence: options.confidence,
            source_ref: None,
            reviewers: Vec::new(),
            idempotency_key: options
                .idempotency_key
                .clone()
                .unwrap_or_else(|| Uuid::now_v7().to_string()),
            test: false,
            acl: Some(ProposalAcl {
                visibility: wrapt_authz::Visibility::Restricted,
                acl_principals: vec![me(cx)],
                data_class: None,
            }),
            review_required: false,
            project: None,
        };
        let gated = create_outcome(gate.gate(cx, draft).await.map_err(gate_failure)?)?;
        let outcome = CreateBoardOutcome {
            status: gated.status,
            reference: gated.created_ref,
            title: input.title.clone(),
            added: gated.added,
            proposal: Some(gated.proposal),
        };
        if let Some(request) = request {
            let value = serde_json::to_value(&outcome).unwrap_or(Value::Null);
            let kept = self.keep(cx, &request, value).await?;
            return serde_json::from_value(kept).map_err(|_| BoardsError::Unavailable);
        }
        Ok(outcome)
    }
}
