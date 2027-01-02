//! Server-side operations on a board's document (ADR-0101 section 3): read the items, read the
//! full state, apply item operations. They run in the document actor on the leader, so they are
//! exactly-once and ordered against live edits; [`YrsDocs`] is the `BoardDocs` the module uses.

use std::sync::{Arc, Mutex, PoisonError};

use crate::agent::{
    AgentApplied, AgentCall, HandlerApplyCall, HandlerRevertCall, RevertApplied, RevertCall,
    SeedCall, Seeded,
};
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_boards_api::{BoardItem, BoardsError};
use wrapt_collab::{
    AppendRow, Caller, DocOps, DocRequest, HandledRequest, Need, OpError, RequestCx, RequestHandler,
};
use wrapt_core::actor::Actor;
use wrapt_core::principal::Principal;
use wrapt_db::Tx;
use wrapt_doc_format::yjs;
use wrapt_privacy_api::{Redactor, SubjectIdentifiers};
use wrapt_shell_api::{Applied, Reverted};
use yrs::{ReadTxn, Transact};

use super::agent_ops::{
    self, AGENT_APPLY, AGENT_REVERT, AGENT_SEED, HANDLER_APPLY, HANDLER_REVERT, boards_error,
};
use super::model;
use crate::docs::{BoardDocs, DocItems, DocState, DocsError, ItemOp};

const ITEMS: &str = "items";
const STATE: &str = "state";
const APPLY: &str = "apply";
/// The privileged maintenance write of the privacy path: it rewrites every item that names a
/// person, also on a board that ordinary writes refuse (an archived one, or one above the size
/// limits). Only the platform principal may send it.
const REDACT: &str = "redact";

#[derive(Serialize, Deserialize)]
struct ItemsResult {
    doc_seq: i64,
    items: Vec<BoardItem>,
}

#[derive(Serialize, Deserialize)]
struct StateResult {
    doc_seq: i64,
    item_count: i32,
    state: String,
}

#[derive(Serialize, Deserialize)]
struct ApplyBody {
    ops: Vec<ItemOp>,
    /// Who the change is attributed to (the rows' `actor_ids`). The request itself runs as the
    /// platform for maintenance, or as this person when the call carries their principal.
    by: Actor,
}

/// The operations are worked out by the actor, from the document it writes to: an edit that was
/// saved while the erasure was on its way is read like every other.
#[derive(Serialize, Deserialize)]
struct RedactBody {
    /// Whom the items must not name any more. The erasure deletes the finished request.
    subject: SubjectIdentifiers,
    by: Actor,
}

/// The request handler of Boards.
#[derive(Debug, Clone)]
pub struct BoardRequests {
    /// The events handle: an agent write emits its audit event in the actor's transaction.
    events: wrapt_events::Events,
}

impl BoardRequests {
    /// The handler that emits through `events`.
    #[must_use]
    pub fn new(events: wrapt_events::Events) -> Self {
        Self { events }
    }
}

fn client_id() -> u64 {
    // 32 bits (the document uses small client ids); random per request so that two forks of one
    // state never share an id.
    (Uuid::new_v4().as_u64_pair().0 & 0xFFFF_FFFF).max(1)
}

#[async_trait]
impl RequestHandler for BoardRequests {
    fn need(&self, kind: &str) -> Option<Need> {
        // A redaction is checked as a read (an archived board stays readable); the handler
        // itself admits nobody but the platform. The apply handlers of C8 look at their ledger
        // before they authorize, so the runtime does not check for them.
        match kind {
            APPLY | AGENT_APPLY | AGENT_SEED => Some(Need::Write),
            // An agent's undo is checked by the handler itself: it is allowed on a board that holds
            // agents' changes for review.
            AGENT_REVERT | HANDLER_APPLY | HANDLER_REVERT => None,
            _ => Some(Need::Read),
        }
    }

    async fn handle(&self, tx: &mut Tx, cx: &RequestCx<'_>) -> Result<HandledRequest, OpError> {
        // The plugin purge's fence (PL7): every write refuses while it is set. Reads and the
        // privacy redaction are not fenced.
        if !matches!(cx.kind, ITEMS | STATE | REDACT)
            && crate::fence::is_set(tx)
                .await
                .map_err(|_| OpError::Unavailable)?
        {
            return Err(OpError::Unavailable);
        }
        match cx.kind {
            ITEMS => {
                let items = model::read_items(cx.live);
                let result = serde_json::to_value(ItemsResult {
                    doc_seq: cx.doc_seq,
                    items,
                })
                .map_err(|e| refused(&e))?;
                Ok(HandledRequest::result(result))
            }
            STATE => {
                let (items, _) = model::counts(cx.live);
                let result = serde_json::to_value(StateResult {
                    doc_seq: cx.doc_seq,
                    item_count: i32::try_from(items).unwrap_or(i32::MAX),
                    state: STANDARD.encode(yjs::encode_state(cx.live)),
                })
                .map_err(|e| refused(&e))?;
                Ok(HandledRequest::result(result))
            }
            REDACT => {
                if !cx.caller.principal().is_system() {
                    return Err(OpError::Forbidden);
                }
                let body: RedactBody =
                    serde_json::from_value(cx.body.clone()).map_err(|e| refused(&e))?;
                let redactor = Redactor::new(&body.subject).map_err(|e| refused(&e))?;
                let ops = super::erase::redaction_ops(&model::read_items(cx.live), &|v| {
                    redactor.redact_json(v)
                });
                // No limit applies: a name is erased from a board of any size, and the
                // replacement may be longer than the name.
                write(tx, cx, &ops, &body.by).await
            }
            APPLY => {
                let body: ApplyBody =
                    serde_json::from_value(cx.body.clone()).map_err(|e| refused(&e))?;
                if body.ops.is_empty() {
                    return Ok(HandledRequest::result(json!({"doc_seq": cx.doc_seq})));
                }
                if model::too_large(cx.live) {
                    return Err(rejected_limit(
                        "The board is over its size limit and is read-only.",
                    ));
                }
                model::check_limits(cx.live, &body.ops).map_err(|e| match e {
                    DocsError::Limit(m) => rejected_limit(&m),
                    other => refused(&other),
                })?;
                write(tx, cx, &body.ops, &body.by).await
            }
            AGENT_APPLY => agent_ops::agent_apply(tx, cx, &self.events).await,
            AGENT_REVERT => agent_ops::agent_revert(tx, cx, &self.events).await,
            AGENT_SEED => agent_ops::agent_seed(tx, cx).await,
            HANDLER_APPLY => agent_ops::handler_apply(tx, cx, &self.events).await,
            HANDLER_REVERT => agent_ops::handler_revert(tx, cx).await,
            other => Err(OpError::Refused {
                message: format!("unknown request {other}"),
            }),
        }
    }
}

/// How large a row of changes becomes before the next one begins. The database takes ten times as
/// much, and one operation never changes that much.
const ROW_BYTES: usize = 2 * 1024 * 1024;

/// Puts the changes `updates` together to rows of about [`ROW_BYTES`] at most.
fn rows_of(updates: &[Vec<u8>]) -> Result<Vec<Vec<u8>>, yrs::error::Error> {
    let mut rows = Vec::new();
    let (mut from, mut size) = (0, 0);
    for (at, update) in updates.iter().enumerate() {
        if at > from && size + update.len() > ROW_BYTES {
            rows.push(yrs::merge_updates_v1(&updates[from..at])?);
            (from, size) = (at, 0);
        }
        size += update.len();
    }
    if from < updates.len() {
        rows.push(yrs::merge_updates_v1(&updates[from..])?);
    }
    Ok(rows)
}

/// Applies `ops` to the live document as one change attributed to `by`. An erasure can write more
/// than one row takes, so the change is stored in as many rows as it needs, all in `tx`.
async fn write(
    tx: &mut Tx,
    cx: &RequestCx<'_>,
    ops: &[ItemOp],
    by: &Actor,
) -> Result<HandledRequest, OpError> {
    if ops.is_empty() {
        return Ok(HandledRequest::result(json!({"doc_seq": cx.doc_seq})));
    }
    let fork = yjs::fork(cx.live, Some(client_id())).map_err(|e| refused(&e))?;
    let before = fork.transact().state_vector();
    let written = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&written);
    fork.observe_update_v1("rows", move |_, event| {
        sink.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event.update.clone());
    })
    .map_err(|e| refused(&e))?;
    model::apply_ops_one_by_one(&fork, ops).map_err(|e| match e {
        DocsError::Limit(m) => rejected_limit(&m),
        other => refused(&other),
    })?;
    // The repairs the operation implies travel in the same change.
    model::normalize(&fork);
    let written = std::mem::take(&mut *written.lock().unwrap_or_else(PoisonError::into_inner));
    if written.is_empty() {
        return Ok(HandledRequest::result(json!({"doc_seq": cx.doc_seq})));
    }
    let rows: Vec<AppendRow> = rows_of(&written)
        .map_err(|e| refused(&e))?
        .into_iter()
        .map(|bytes| AppendRow {
            bytes,
            actor_ids: vec![by.user_id().as_uuid()],
            agent_edit_id: None,
        })
        .collect();
    let seq = cx
        .store
        .append_updates(tx, cx.doc, &rows, cx.now)
        .await
        .map_err(OpError::from)?;
    // Open pages get the change in one piece, and never see half of it.
    let update = fork.transact().encode_diff_v1(&before);
    Ok(HandledRequest {
        result: json!({"doc_seq": seq}),
        update: Some(update),
        doc_seq: Some(seq),
        awareness: Vec::new(),
    })
}

fn refused(error: &dyn std::fmt::Display) -> OpError {
    OpError::Refused {
        message: error.to_string(),
    }
}

fn rejected_limit(message: &str) -> OpError {
    OpError::Rejected {
        reason: "limit".to_owned(),
        message: message.to_owned(),
        current: Value::Null,
    }
}

/// `BoardDocs` over the collaboration runtime: every call is a request to the leader's actor of
/// the board (in this process when it leads, through the queue otherwise). The service has
/// already authorized the person; for work on a person's behalf the runtime authorizes the call
/// again as that person (`apply_ops_as_caller`), inside its fenced transaction, and attributes
/// writes to their actor. Reads and `apply_ops` are the platform's own (maintenance).
#[derive(Clone)]
pub struct YrsDocs {
    ops: DocOps,
}

impl std::fmt::Debug for YrsDocs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YrsDocs").finish_non_exhaustive()
    }
}

impl YrsDocs {
    /// Documents reached through `ops`.
    #[must_use]
    pub fn new(ops: DocOps) -> Self {
        Self { ops }
    }

    /// A call as the platform: reads and privileged maintenance.
    async fn call(&self, board: Uuid, kind: &str, body: Value) -> Result<Value, DocsError> {
        // The runtime wants actor and principal to name the same user: the platform for both.
        let caller = Caller::new(Self::system_actor(), Principal::system());
        self.call_as(board, kind, body, &caller).await
    }

    /// A call whose caller the actor authorizes inside its fenced transaction.
    async fn call_as(
        &self,
        board: Uuid,
        kind: &str,
        body: Value,
        caller: &Caller,
    ) -> Result<Value, DocsError> {
        self.ops
            .call(board, DocRequest::new(kind, body), caller)
            .await
            .map_err(|error| match error {
                // Only a person's call can be refused here: the platform's never is.
                OpError::Forbidden | OpError::NotFound if !caller.principal().is_system() => {
                    DocsError::Denied
                }
                OpError::Rejected {
                    reason, message, ..
                } if reason == "limit" => DocsError::Limit(message),
                OpError::Rejected { reason, .. } if reason == "fenced" => DocsError::Fenced,
                OpError::Rejected {
                    reason, current, ..
                } if reason == "revert_conflict" => DocsError::RevertConflict(current),
                OpError::Rejected {
                    reason,
                    message,
                    current,
                } => match boards_error(&reason, &message, &current) {
                    Some(error) => DocsError::Agent(error),
                    None => DocsError::Agent(BoardsError::Conflict(message)),
                },
                OpError::Refused { message } => DocsError::Invalid(message),
                OpError::NotFound => DocsError::Invalid("the board has no document".to_owned()),
                other => {
                    tracing::warn!(error = %other, "a board document request failed");
                    DocsError::Unavailable
                }
            })
    }

    /// A typed request as the caller of `cx`, whose own principal the actor authorizes.
    async fn call_typed<B: Serialize, R: serde::de::DeserializeOwned>(
        &self,
        board: Uuid,
        kind: &str,
        body: &B,
        cx: &wrapt_core::Ctx,
    ) -> Result<R, DocsError> {
        let body = serde_json::to_value(body).map_err(|e| DocsError::Invalid(e.to_string()))?;
        let caller = Caller::new(cx.actor().clone(), cx.principal().clone());
        let value = self.call_as(board, kind, body, &caller).await?;
        serde_json::from_value(value).map_err(|e| DocsError::Invalid(e.to_string()))
    }

    fn system_actor() -> Actor {
        Actor::System {
            user_id: wrapt_core::principal::SYSTEM_USER_ID,
            component: "boards.docs".to_owned(),
        }
    }
}

#[async_trait]
impl BoardDocs for YrsDocs {
    async fn load_items(&self, board: Uuid) -> Result<Vec<BoardItem>, DocsError> {
        let value = self.call(board, ITEMS, Value::Null).await?;
        serde_json::from_value::<ItemsResult>(value)
            .map(|r| r.items)
            .map_err(|e| DocsError::Invalid(e.to_string()))
    }

    async fn load_snapshot(&self, board: Uuid) -> Result<DocItems, DocsError> {
        let value = self.call(board, ITEMS, Value::Null).await?;
        let result = serde_json::from_value::<ItemsResult>(value)
            .map_err(|e| DocsError::Invalid(e.to_string()))?;
        Ok(DocItems {
            items: result.items,
            seq: Some(result.doc_seq),
        })
    }

    async fn decode_state(&self, state: &[u8]) -> Result<Vec<BoardItem>, DocsError> {
        let doc = yjs::doc_from_update(state).map_err(|e| DocsError::Invalid(e.to_string()))?;
        Ok(model::read_items(&doc))
    }

    async fn apply_ops(
        &self,
        board: Uuid,
        ops: Vec<ItemOp>,
        actor: &Actor,
    ) -> Result<i64, DocsError> {
        let body = serde_json::to_value(ApplyBody {
            ops,
            by: actor.clone(),
        })
        .map_err(|e| DocsError::Invalid(e.to_string()))?;
        let value = self.call(board, APPLY, body).await?;
        value
            .get("doc_seq")
            .and_then(Value::as_i64)
            .ok_or_else(|| DocsError::Invalid("the request returned no sequence".to_owned()))
    }

    async fn apply_ops_as_caller(
        &self,
        board: Uuid,
        ops: Vec<ItemOp>,
        cx: &wrapt_core::Ctx,
    ) -> Result<i64, DocsError> {
        let body = serde_json::to_value(ApplyBody {
            ops,
            by: cx.actor().clone(),
        })
        .map_err(|e| DocsError::Invalid(e.to_string()))?;
        // The caller's own principal travels with the request: the actor re-checks their role
        // under the board's row lock, in the transaction that writes the change.
        let caller = Caller::new(cx.actor().clone(), cx.principal().clone());
        let value = self.call_as(board, APPLY, body, &caller).await?;
        value
            .get("doc_seq")
            .and_then(Value::as_i64)
            .ok_or_else(|| DocsError::Invalid("the request returned no sequence".to_owned()))
    }

    async fn redact(
        &self,
        board: Uuid,
        subject: &SubjectIdentifiers,
        actor: &Actor,
    ) -> Result<(), DocsError> {
        let body = serde_json::to_value(RedactBody {
            subject: subject.clone(),
            by: actor.clone(),
        })
        .map_err(|e| DocsError::Invalid(e.to_string()))?;
        // A flush of the board's dirty document is exempt from the purge fence while this runs.
        let _privacy = crate::fence::PrivacyGuard::new(board);
        self.call(board, REDACT, body).await.map(drop)
    }

    async fn agent_apply(
        &self,
        board: Uuid,
        call: AgentCall,
        cx: &wrapt_core::Ctx,
    ) -> Result<AgentApplied, DocsError> {
        self.call_typed(board, AGENT_APPLY, &call, cx).await
    }

    async fn agent_revert(
        &self,
        board: Uuid,
        call: RevertCall,
        cx: &wrapt_core::Ctx,
    ) -> Result<RevertApplied, DocsError> {
        self.call_typed(board, AGENT_REVERT, &call, cx).await
    }

    async fn handler_apply(
        &self,
        board: Uuid,
        call: HandlerApplyCall,
        cx: &wrapt_core::Ctx,
    ) -> Result<Applied, DocsError> {
        self.call_typed(board, HANDLER_APPLY, &call, cx).await
    }

    async fn handler_revert(
        &self,
        board: Uuid,
        call: HandlerRevertCall,
        cx: &wrapt_core::Ctx,
    ) -> Result<Reverted, DocsError> {
        self.call_typed(board, HANDLER_REVERT, &call, cx).await
    }

    async fn agent_seed(
        &self,
        board: Uuid,
        call: SeedCall,
        cx: Option<&wrapt_core::Ctx>,
    ) -> Result<Seeded, DocsError> {
        match cx {
            Some(cx) => self.call_typed(board, AGENT_SEED, &call, cx).await,
            None => {
                let body =
                    serde_json::to_value(&call).map_err(|e| DocsError::Invalid(e.to_string()))?;
                let value = self.call(board, AGENT_SEED, body).await?;
                serde_json::from_value(value).map_err(|e| DocsError::Invalid(e.to_string()))
            }
        }
    }

    async fn full_state(&self, board: Uuid) -> Result<DocState, DocsError> {
        let value = self.call(board, STATE, Value::Null).await?;
        let result: StateResult =
            serde_json::from_value(value).map_err(|e| DocsError::Invalid(e.to_string()))?;
        let bytes = STANDARD
            .decode(result.state)
            .map_err(|e| DocsError::Invalid(e.to_string()))?;
        Ok(DocState {
            bytes,
            seq: result.doc_seq,
            item_count: result.item_count,
        })
    }
}
