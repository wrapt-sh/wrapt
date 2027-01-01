//! The document seam of the Boards module (plan section 3): everything the module does to a
//! board's content goes through [`BoardDocs`], so the service, the versions and the projection
//! do not know whether the document lives in the `yrs` runtime (plan task 9) or in memory.
//!
//! [`MemDocs`] keeps documents in memory, for tests. [`NoDocs`] is a store that is down: every
//! operation answers [`DocsError::Unavailable`], so nothing pretends to have copied or saved a
//! document (a fault double for tests). The composition root wires the `yrs` implementation,
//! [`YrsDocs`](crate::collab::YrsDocs), over the collaboration runtime.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use wrapt_boards_api::{BoardItem, BoardsError};
use wrapt_shell_api::{Applied, Reverted};

use crate::agent::{
    AgentApplied, AgentCall, AgentWrite, HandlerApplyCall, HandlerRevertCall, RevertApplied,
    RevertCall, SeedCall, Seeded, ToolRequest,
};
use serde_json::{Map, Value};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_privacy_api::{Redactor, SubjectIdentifiers};

/// Why a document operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DocsError {
    /// The document store is not available (or not built yet).
    #[error("the document store is unavailable")]
    Unavailable,
    /// The operation is not valid for the document (a duplicate item id).
    #[error("invalid document operation: {0}")]
    Invalid(String),
    /// The caller may no longer change the board (their role was revoked or lowered before the
    /// operation ran).
    #[error("the caller may not change the document")]
    Denied,
    /// The operation would break a limit of the format (ADR-0101 section 2): items, frames, the
    /// text of one item, the size of the document. The message is safe to show.
    #[error("limit reached: {0}")]
    Limit(String),
    /// An agent write was refused for a reason of its own: stale `expect` hashes
    /// ([`BoardsError::EditConflict`]), the rate limit, an invalid batch, a reused idempotency
    /// key. Nothing was applied.
    #[error("agent write refused: {0}")]
    Agent(BoardsError),
    /// An undo found that items changed since the change it undoes (the conflicts, as JSON);
    /// nothing was changed.
    #[error("the board changed since the change that is being undone")]
    RevertConflict(serde_json::Value),
    /// A later attempt of the proposal fenced this one: it must not apply. Nothing was applied.
    #[error("a later attempt of this proposal fenced this one")]
    Fenced,
}

/// One change to the items of a document, applied as part of one forward transaction.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", content = "v", rename_all = "snake_case")]
pub enum ItemOp {
    /// Adds an item with its id (restore, copy).
    Add(Box<BoardItem>),
    /// Sets and removes fields of the flat form of an item; fields not named are untouched, so a
    /// concurrent edit of another field survives. An item that is gone is skipped.
    Set {
        /// The item.
        id: String,
        /// Fields to set, by flat key.
        #[serde(default)]
        set: Map<String, Value>,
        /// Flat keys to drop (the field returns to its default).
        #[serde(default)]
        unset: Vec<String>,
    },
    /// Removes an item. An item that is already gone is skipped.
    Remove(String),
}

/// A full copy of a document, as the versions store it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocState {
    /// The document's own encoding of its whole state.
    pub bytes: Vec<u8>,
    /// The document sequence the copy was taken at.
    pub seq: i64,
    /// How many items it holds.
    pub item_count: i32,
}

/// The items of a document and the document sequence they include.
#[derive(Debug, Clone, PartialEq)]
pub struct DocItems {
    /// The items.
    pub items: Vec<BoardItem>,
    /// The highest update sequence the items include; `None` for a store with no ordering.
    pub seq: Option<i64>,
}

/// What the module needs from a board's document.
#[async_trait]
pub trait BoardDocs: Send + Sync {
    /// The items of the live document, in the flat form.
    async fn load_items(&self, board: Uuid) -> Result<Vec<BoardItem>, DocsError>;

    /// The items of the live document with the sequence they include, read together so that a
    /// derived state built from them knows how fresh it is.
    async fn load_snapshot(&self, board: Uuid) -> Result<DocItems, DocsError> {
        Ok(DocItems {
            items: self.load_items(board).await?,
            seq: None,
        })
    }

    /// The items inside a stored [`DocState`] (a version).
    async fn decode_state(&self, state: &[u8]) -> Result<Vec<BoardItem>, DocsError>;

    /// Applies `ops` as one transaction, attributed to `actor`, and returns the document
    /// sequence after it. This is the **privileged maintenance** entry (privacy erasure,
    /// projection repairs, tests): it runs as the platform and checks nobody's role. Work done on
    /// behalf of a person goes through [`BoardDocs::apply_ops_as_caller`].
    async fn apply_ops(
        &self,
        board: Uuid,
        ops: Vec<ItemOp>,
        actor: &Actor,
    ) -> Result<i64, DocsError>;

    /// Applies `ops` on behalf of the caller of `cx`: the caller's effective role on the board
    /// is checked again inside the document actor's fenced transaction, right before the change
    /// is written, so a role revoked after the service's own check cannot still write.
    /// [`DocsError::Denied`] when the caller may no longer change the board.
    async fn apply_ops_as_caller(
        &self,
        board: Uuid,
        ops: Vec<ItemOp>,
        cx: &wrapt_core::Ctx,
    ) -> Result<i64, DocsError> {
        self.apply_ops(board, ops, cx.actor()).await
    }

    /// The privacy path's maintenance write: rewrites every item of the document that names
    /// `subject`. Unlike [`BoardDocs::apply_ops`] it also reaches a board the ordinary write
    /// path refuses: an archived one, and one above the size limits. The runtime admits it for
    /// the platform principal and nobody else.
    ///
    /// The items are read, worked out and written in **one step of the document's queue**, so
    /// what a person saved a moment before is neither overwritten nor left unread. The default
    /// is for stores nobody edits at the same time.
    async fn redact(
        &self,
        board: Uuid,
        subject: &SubjectIdentifiers,
        actor: &Actor,
    ) -> Result<(), DocsError> {
        let redactor = Redactor::new(subject).map_err(|e| DocsError::Invalid(e.to_string()))?;
        let items = self.load_items(board).await?;
        let ops = crate::collab::erase::redaction_ops(&items, &|v| redactor.redact_json(v));
        if !ops.is_empty() {
            self.apply_ops(board, ops, actor).await?;
        }
        Ok(())
    }

    /// A direct agent write, run by the board's actor (ADR-0103): idempotent replay, the
    /// `expect` check against the live document, the rate limit, one Yjs transaction, the
    /// `agent_edit` record. The caller of `cx` is the agent; the actor authorizes it again,
    /// inside its fenced transaction.
    async fn agent_apply(
        &self,
        _board: Uuid,
        _call: AgentCall,
        _cx: &wrapt_core::Ctx,
    ) -> Result<AgentApplied, DocsError> {
        Err(DocsError::Unavailable)
    }

    /// The undo of an applied agent batch.
    async fn agent_revert(
        &self,
        _board: Uuid,
        _call: RevertCall,
        _cx: &wrapt_core::Ctx,
    ) -> Result<RevertApplied, DocsError> {
        Err(DocsError::Unavailable)
    }

    /// The `boards.edit` apply handler's change, exactly once per proposal through the ledger.
    async fn handler_apply(
        &self,
        _board: Uuid,
        _call: HandlerApplyCall,
        _cx: &wrapt_core::Ctx,
    ) -> Result<Applied, DocsError> {
        Err(DocsError::Unavailable)
    }

    /// The `boards.edit` apply handler's revert, exactly once per proposal.
    async fn handler_revert(
        &self,
        _board: Uuid,
        _call: HandlerRevertCall,
        _cx: &wrapt_core::Ctx,
    ) -> Result<Reverted, DocsError> {
        Err(DocsError::Unavailable)
    }

    /// Writes the first items of a new board exactly once (an idempotent actor operation): a
    /// repeat answers with the first result. With `cx` the caller is the writer and the actor
    /// authorizes it; without, the platform writes for `call.proposer`.
    async fn agent_seed(
        &self,
        _board: Uuid,
        _call: SeedCall,
        _cx: Option<&wrapt_core::Ctx>,
    ) -> Result<Seeded, DocsError> {
        Err(DocsError::Unavailable)
    }

    /// A full copy of the live document.
    async fn full_state(&self, board: Uuid) -> Result<DocState, DocsError>;
}

/// A store that is down: nothing is available.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoDocs;

#[async_trait]
impl BoardDocs for NoDocs {
    async fn load_items(&self, _: Uuid) -> Result<Vec<BoardItem>, DocsError> {
        Err(DocsError::Unavailable)
    }
    async fn decode_state(&self, _: &[u8]) -> Result<Vec<BoardItem>, DocsError> {
        Err(DocsError::Unavailable)
    }
    async fn apply_ops(&self, _: Uuid, _: Vec<ItemOp>, _: &Actor) -> Result<i64, DocsError> {
        Err(DocsError::Unavailable)
    }
    async fn full_state(&self, _: Uuid) -> Result<DocState, DocsError> {
        Err(DocsError::Unavailable)
    }
}

#[derive(Default)]
struct MemDoc {
    items: BTreeMap<String, Map<String, Value>>,
    seq: i64,
}

/// One `apply_ops` call recorded by [`MemDocs`].
#[derive(Debug, Clone, PartialEq)]
pub struct AppliedOps {
    /// The board.
    pub board: Uuid,
    /// The accountable user of the actor.
    pub actor: Uuid,
    /// The operations.
    pub ops: Vec<ItemOp>,
}

/// Documents in memory: a map of items per board and a sequence that counts applied calls. It
/// follows the rules the `yrs` implementation has to keep: a duplicate add is refused, a set or
/// remove of a missing item is skipped (a concurrent delete wins over an edit of it).
#[derive(Default)]
pub struct MemDocs {
    docs: Mutex<HashMap<Uuid, MemDoc>>,
    log: Mutex<Vec<AppliedOps>>,
    agent: Mutex<MemAgent>,
}

/// What [`MemDocs`] keeps for agent access: the edit records, the request replays and the
/// proposal ledger (the `yrs` implementation keeps them in Postgres).
#[derive(Default)]
struct MemAgent {
    edits: HashMap<Uuid, MemEdit>,
    requests: HashMap<(String, String), Value>,
    ledger: HashMap<(Uuid, &'static str), Value>,
}

struct MemEdit {
    board: Uuid,
    source: String,
    edits: Vec<wrapt_boards_api::ItemEdit>,
    reverted: bool,
}

/// The source and creator stamp of the agent behind `cx`.
fn mem_identity(cx: &wrapt_core::Ctx) -> (String, String) {
    mem_actor_identity(cx.actor())
}

fn mem_actor_identity(actor: &Actor) -> (String, String) {
    match actor {
        Actor::Agent { agent, .. } => (
            agent.reference.to_string(),
            format!("agent:{}", agent.reference),
        ),
        other => {
            let id = other.user_id().as_uuid();
            (format!("user:{id}"), format!("user:{id}"))
        }
    }
}

fn to_map(item: &BoardItem) -> Map<String, Value> {
    match serde_json::to_value(item) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn from_map(map: &Map<String, Value>) -> Result<BoardItem, DocsError> {
    serde_json::from_value(Value::Object(map.clone()))
        .map_err(|e| DocsError::Invalid(e.to_string()))
}

impl MemDocs {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Puts `items` into the document of `board`, replacing it, without counting a call.
    ///
    pub fn seed(&self, board: Uuid, items: &[BoardItem]) {
        let mut docs = self.docs.lock().unwrap_or_else(PoisonError::into_inner);
        let doc = docs.entry(board).or_default();
        doc.items = items.iter().map(|i| (i.id.clone(), to_map(i))).collect();
        doc.seq += 1;
    }

    fn recorded(&self, request: &ToolRequest) -> Result<Option<Value>, DocsError> {
        let agent = self.agent.lock().map_err(|_| DocsError::Unavailable)?;
        Ok(agent.requests.get(&request.memory_key()).cloned())
    }

    fn record(&self, request: &ToolRequest, result: Value) -> Result<(), DocsError> {
        self.agent
            .lock()
            .map_err(|_| DocsError::Unavailable)?
            .requests
            .insert(request.memory_key(), result);
        Ok(())
    }

    fn ledger_of(&self, key: &(Uuid, &'static str)) -> Result<Option<Value>, DocsError> {
        let agent = self.agent.lock().map_err(|_| DocsError::Unavailable)?;
        Ok(agent.ledger.get(key).cloned())
    }

    /// The pure agent write over the in-memory items, with the same refusals as the actor.
    fn mem_write(
        &self,
        board: Uuid,
        write: &AgentWrite,
        source: &str,
        by: &str,
        cx: &wrapt_core::Ctx,
    ) -> Result<AgentApplied, DocsError> {
        use crate::agent::batch::{plan_update, resolve_batch};
        use crate::agent::ops::item_set_op;
        use wrapt_boards_api::{AgentEditOutcome, AgentEditStatus, ChangedItem, item_hash};
        let items = {
            let docs = self.docs.lock().map_err(|_| DocsError::Unavailable)?;
            docs.get(&board)
                .map(|d| {
                    d.items
                        .values()
                        .map(from_map)
                        .collect::<Result<Vec<_>, _>>()
                })
                .unwrap_or_else(|| Ok(Vec::new()))?
        };
        let at = cx.now().as_jiff().as_millisecond();
        let mut counter = 0_u64;
        let mut ids = || {
            counter += 1;
            let mut id = format!("m{counter:011}");
            id.truncate(12);
            id
        };
        let agent_err = |e: BoardsError| DocsError::Agent(e);
        let mut ops = Vec::new();
        let layout_update;
        let mut skipped = Vec::new();
        let write = if let AgentWrite::Layout(layout) = write {
            let planned = crate::agent::arrange::plan(layout, &items).map_err(agent_err)?;
            skipped = planned.skipped;
            layout_update = AgentWrite::Update(planned.update);
            &layout_update
        } else {
            write
        };
        let (added, changed, edits, hashes_from) = match write {
            AgentWrite::Add(batch) => {
                let resolved = resolve_batch(batch, &items, by, at, &mut ids).map_err(agent_err)?;
                for item in &resolved.items {
                    ops.push(ItemOp::Add(Box::new(item.clone())));
                }
                (
                    resolved.added(),
                    Vec::new(),
                    resolved.edits(),
                    resolved.items,
                )
            }
            AgentWrite::Update(update) => {
                let plan = plan_update(update, &items, at).map_err(agent_err)?;
                let mut edits = Vec::new();
                for (edit, after) in plan.edits.iter().zip(&plan.after) {
                    if let Some(before) = &edit.before
                        && let Some(op) = item_set_op(before, after)
                    {
                        ops.push(op);
                        edits.push(edit.clone());
                    }
                }
                let changed = plan
                    .after
                    .iter()
                    .map(|i| ChangedItem {
                        id: i.id.clone(),
                        hash: item_hash(i),
                    })
                    .collect();
                (Vec::new(), changed, edits, plan.after)
            }
            AgentWrite::Layout(_) => (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
        };
        let _ = hashes_from;
        let mut edit_id = None;
        let mut doc_seq = None;
        if !ops.is_empty() {
            let seq = self.apply_unrecorded(board, &ops)?;
            let id = Uuid::now_v7();
            self.agent
                .lock()
                .map_err(|_| DocsError::Unavailable)?
                .edits
                .insert(
                    id,
                    MemEdit {
                        board,
                        source: source.to_owned(),
                        edits,
                        reverted: false,
                    },
                );
            edit_id = Some(id);
            doc_seq = Some(seq);
        }
        Ok(AgentApplied {
            outcome: AgentEditOutcome {
                status: AgentEditStatus::Applied,
                added,
                changed,
                revert_token: edit_id.map(|id| id.to_string()),
                proposal: None,
                doc_seq,
                skipped,
            },
            edit_id,
            replayed: false,
        })
    }

    fn mem_revert(
        &self,
        board: Uuid,
        edit: Uuid,
        source: &str,
        cx: &wrapt_core::Ctx,
        own_only: bool,
    ) -> Result<RevertApplied, DocsError> {
        use crate::agent::ops::item_set_op;
        use crate::agent::revert::plan_revert;
        use wrapt_boards_api::RevertOutcome;
        let stored = {
            let agent = self.agent.lock().map_err(|_| DocsError::Unavailable)?;
            agent
                .edits
                .get(&edit)
                .filter(|e| e.board == board)
                .map(|e| (e.source.clone(), e.edits.clone(), e.reverted))
        };
        let Some((owner, edits, reverted)) = stored else {
            return Err(DocsError::Denied);
        };
        if own_only && owner != source {
            return Err(DocsError::Denied);
        }
        if reverted {
            return Ok(RevertApplied {
                outcome: RevertOutcome::default(),
                edit_id: None,
                doc_seq: None,
                already_reverted: true,
                replayed: false,
            });
        }
        let items = {
            let docs = self.docs.lock().map_err(|_| DocsError::Unavailable)?;
            docs.get(&board)
                .map(|d| {
                    d.items
                        .values()
                        .map(from_map)
                        .collect::<Result<Vec<_>, _>>()
                })
                .unwrap_or_else(|| Ok(Vec::new()))?
        };
        let plan = plan_revert(&edits, &items);
        let at = cx.now().as_jiff().as_millisecond();
        let mut ops = Vec::new();
        let mut restored = Vec::new();
        for restore in &plan.restore {
            if let Some(current) = items.iter().find(|i| i.id == restore.id) {
                let mut after = restore.apply(current);
                after.up = Some(at);
                if let Some(op) = item_set_op(current, &after) {
                    ops.push(op);
                    restored.push(restore.id.clone());
                }
            }
        }
        ops.extend(plan.remove.iter().cloned().map(ItemOp::Remove));
        let outcome = RevertOutcome {
            restored,
            removed: plan.remove.clone(),
            conflicts: plan.conflicts.clone(),
        };
        let mut doc_seq = None;
        if !ops.is_empty() {
            doc_seq = Some(self.apply_unrecorded(board, &ops)?);
            if let Some(e) = self
                .agent
                .lock()
                .map_err(|_| DocsError::Unavailable)?
                .edits
                .get_mut(&edit)
            {
                e.reverted = true;
            }
        }
        Ok(RevertApplied {
            outcome,
            edit_id: None,
            doc_seq,
            already_reverted: false,
            replayed: false,
        })
    }

    /// Applies `ops` without logging them as a maintenance call (the agent paths keep their own
    /// records).
    fn apply_unrecorded(&self, board: Uuid, ops: &[ItemOp]) -> Result<i64, DocsError> {
        let mut docs = self.docs.lock().map_err(|_| DocsError::Unavailable)?;
        let doc = docs.entry(board).or_default();
        for op in ops {
            match op {
                ItemOp::Add(item) => {
                    doc.items.insert(item.id.clone(), to_map(item));
                }
                ItemOp::Set { id, set, unset } => {
                    if let Some(item) = doc.items.get_mut(id) {
                        for key in unset {
                            item.remove(key);
                        }
                        for (key, value) in set {
                            item.insert(key.clone(), value.clone());
                        }
                    }
                }
                ItemOp::Remove(id) => {
                    doc.items.remove(id);
                }
            }
        }
        doc.seq += 1;
        Ok(doc.seq)
    }

    /// The calls applied so far, oldest first.
    ///
    #[must_use]
    pub fn applied(&self) -> Vec<AppliedOps> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl BoardDocs for MemDocs {
    async fn load_items(&self, board: Uuid) -> Result<Vec<BoardItem>, DocsError> {
        let docs = self.docs.lock().map_err(|_| DocsError::Unavailable)?;
        docs.get(&board)
            .map(|d| d.items.values().map(from_map).collect())
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    async fn decode_state(&self, state: &[u8]) -> Result<Vec<BoardItem>, DocsError> {
        let value: Value =
            serde_json::from_slice(state).map_err(|e| DocsError::Invalid(e.to_string()))?;
        let items = value
            .get("items")
            .and_then(Value::as_array)
            .ok_or_else(|| DocsError::Invalid("a state without items".to_owned()))?;
        items
            .iter()
            .map(|v| {
                serde_json::from_value(v.clone()).map_err(|e| DocsError::Invalid(e.to_string()))
            })
            .collect()
    }

    async fn apply_ops(
        &self,
        board: Uuid,
        ops: Vec<ItemOp>,
        actor: &Actor,
    ) -> Result<i64, DocsError> {
        let mut docs = self.docs.lock().map_err(|_| DocsError::Unavailable)?;
        let doc = docs.entry(board).or_default();
        // Validate first: one transaction applies entirely or not at all.
        let mut known: std::collections::BTreeSet<&str> =
            doc.items.keys().map(String::as_str).collect();
        for op in &ops {
            match op {
                ItemOp::Add(item) => {
                    if !known.insert(&item.id) {
                        return Err(DocsError::Invalid(format!("duplicate item id {}", item.id)));
                    }
                }
                ItemOp::Remove(id) => {
                    known.remove(id.as_str());
                }
                ItemOp::Set { .. } => {}
            }
        }
        for op in &ops {
            match op {
                ItemOp::Add(item) => {
                    doc.items.insert(item.id.clone(), to_map(item));
                }
                ItemOp::Set { id, set, unset } => {
                    if let Some(item) = doc.items.get_mut(id) {
                        for key in unset {
                            item.remove(key);
                        }
                        for (key, value) in set {
                            item.insert(key.clone(), value.clone());
                        }
                    }
                }
                ItemOp::Remove(id) => {
                    doc.items.remove(id);
                }
            }
        }
        doc.seq += 1;
        let seq = doc.seq;
        drop(docs);
        self.log
            .lock()
            .map_err(|_| DocsError::Unavailable)?
            .push(AppliedOps {
                board,
                actor: actor.user_id().as_uuid(),
                ops,
            });
        Ok(seq)
    }

    async fn agent_apply(
        &self,
        board: Uuid,
        call: AgentCall,
        cx: &wrapt_core::Ctx,
    ) -> Result<AgentApplied, DocsError> {
        if let Some(request) = &call.tool_request
            && let Some(recorded) = self.recorded(request)?
        {
            let outcome =
                serde_json::from_value(recorded).map_err(|e| DocsError::Invalid(e.to_string()))?;
            return Ok(AgentApplied {
                outcome,
                edit_id: None,
                replayed: true,
            });
        }
        let (source, by) = mem_identity(cx);
        let done = self.mem_write(board, &call.write, &source, &by, cx)?;
        if let Some(request) = &call.tool_request {
            self.record(
                request,
                serde_json::to_value(&done.outcome).unwrap_or(Value::Null),
            )?;
        }
        Ok(done)
    }

    async fn agent_revert(
        &self,
        board: Uuid,
        call: RevertCall,
        cx: &wrapt_core::Ctx,
    ) -> Result<RevertApplied, DocsError> {
        if let Some(request) = &call.tool_request
            && let Some(recorded) = self.recorded(request)?
        {
            let mut applied: RevertApplied =
                serde_json::from_value(recorded).map_err(|e| DocsError::Invalid(e.to_string()))?;
            applied.replayed = true;
            return Ok(applied);
        }
        let (source, _) = mem_identity(cx);
        let applied = self.mem_revert(board, call.edit, &source, cx, true)?;
        if let Some(request) = &call.tool_request {
            self.record(
                request,
                serde_json::to_value(&applied).unwrap_or(Value::Null),
            )?;
        }
        Ok(applied)
    }

    async fn handler_apply(
        &self,
        board: Uuid,
        call: HandlerApplyCall,
        cx: &wrapt_core::Ctx,
    ) -> Result<Applied, DocsError> {
        let key = (call.proposal, "apply");
        if let Some(recorded) = self.ledger_of(&key)? {
            return serde_json::from_value(recorded).map_err(|e| DocsError::Invalid(e.to_string()));
        }
        let (source, by) = mem_actor_identity(&call.proposer);
        let done = self.mem_write(board, &call.write, &source, &by, cx)?;
        let applied = Applied {
            version: wrapt_core::Version::try_from(done.outcome.doc_seq.unwrap_or(0)).ok(),
            created_ref: None,
            created_id: None,
            at: cx.now(),
            inverse: serde_json::json!({
                "agent_edit_id": done.edit_id,
                "noop": done.edit_id.is_none(),
                "result": done.outcome,
            }),
        };
        self.agent
            .lock()
            .map_err(|_| DocsError::Unavailable)?
            .ledger
            .insert(key, serde_json::to_value(&applied).unwrap_or(Value::Null));
        Ok(applied)
    }

    async fn handler_revert(
        &self,
        board: Uuid,
        call: HandlerRevertCall,
        cx: &wrapt_core::Ctx,
    ) -> Result<Reverted, DocsError> {
        let key = (call.proposal, "revert");
        if let Some(recorded) = self.ledger_of(&key)? {
            return serde_json::from_value(recorded).map_err(|e| DocsError::Invalid(e.to_string()));
        }
        let mut seq = None;
        if let Some(edit) = call.edit {
            seq = self.mem_revert(board, edit, "", cx, false)?.doc_seq;
        }
        let reverted = Reverted {
            version: wrapt_core::Version::try_from(seq.unwrap_or(0)).ok(),
            at: cx.now(),
        };
        self.agent
            .lock()
            .map_err(|_| DocsError::Unavailable)?
            .ledger
            .insert(key, serde_json::to_value(&reverted).unwrap_or(Value::Null));
        Ok(reverted)
    }

    async fn agent_seed(
        &self,
        board: Uuid,
        call: SeedCall,
        cx: Option<&wrapt_core::Ctx>,
    ) -> Result<Seeded, DocsError> {
        use crate::agent::batch::resolve_batch;
        let key = (board, "seed");
        if let Some(recorded) = self.ledger_of(&key)? {
            let mut seeded: Seeded =
                serde_json::from_value(recorded).map_err(|e| DocsError::Invalid(e.to_string()))?;
            seeded.replayed = true;
            return Ok(seeded);
        }
        let by = match (&call.proposer, cx) {
            (Some(actor), _) => mem_actor_identity(actor).1,
            (None, Some(cx)) => mem_identity(cx).1,
            (None, None) => return Err(DocsError::Denied),
        };
        let mut counter = 0_u64;
        let mut ids = || {
            counter += 1;
            let mut id = format!("m{counter:011}");
            id.truncate(12);
            id
        };
        let at = cx.map_or(0, |c| c.now().as_jiff().as_millisecond());
        let resolved = match &call.batch {
            Some(batch) => Some(
                resolve_batch(batch, &call.template_items, &by, at, &mut ids)
                    .map_err(DocsError::Agent)?,
            ),
            None => None,
        };
        let mut ops: Vec<ItemOp> = call
            .template_items
            .iter()
            .cloned()
            .map(|i| ItemOp::Add(Box::new(i)))
            .collect();
        if let Some(resolved) = &resolved {
            ops.extend(
                resolved
                    .items
                    .iter()
                    .cloned()
                    .map(|i| ItemOp::Add(Box::new(i))),
            );
        }
        if !ops.is_empty() {
            self.apply_unrecorded(board, &ops)?;
        }
        let seeded = Seeded {
            added: resolved.map(|r| r.added()).unwrap_or_default(),
            replayed: false,
        };
        self.agent
            .lock()
            .map_err(|_| DocsError::Unavailable)?
            .ledger
            .insert(key, serde_json::to_value(&seeded).unwrap_or(Value::Null));
        Ok(seeded)
    }

    async fn full_state(&self, board: Uuid) -> Result<DocState, DocsError> {
        let docs = self.docs.lock().map_err(|_| DocsError::Unavailable)?;
        let (items, seq): (Vec<&Map<String, Value>>, i64) = docs
            .get(&board)
            .map_or((Vec::new(), 0), |d| (d.items.values().collect(), d.seq));
        let bytes = serde_json::to_vec(&serde_json::json!({"seq": seq, "items": items}))
            .map_err(|e| DocsError::Invalid(e.to_string()))?;
        Ok(DocState {
            bytes,
            seq,
            item_count: i32::try_from(items.len()).unwrap_or(i32::MAX),
        })
    }
}
