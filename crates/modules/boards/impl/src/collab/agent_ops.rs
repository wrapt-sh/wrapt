//! Agent access inside the document actor (ADR-0103, plan BD6 task 3): the request kinds
//! `agent_apply`, `agent_revert`, `handler_apply` and `handler_revert`.
//!
//! Each runs in the actor's **fenced transaction**, after everything clients wrote is saved,
//! and follows one order:
//!
//! 1. replay: the MCP call's `tool_request` (or, for the handlers, the `apply_ledger` row) is
//!    looked at first, so a repeat returns the first result and changes nothing;
//! 2. plan, against the **live** document: the `expect` hashes of every patch are checked before
//!    anything changes (all or nothing; the conflicts come back with the items' current state);
//! 3. admission: the per-source rate limit takes its advisory lock and counts;
//! 4. write: the first agent write to a board in 24 hours saves an automatic version of the
//!    board as it was; the change is **one Yjs transaction** with the origin `agent`
//!    (text is edited with an identity-preserving splice, so a person's concurrent typing in
//!    the same text survives); the update row carries `agent_edit_id`; the `boards.agent_edit`
//!    record keeps the batch, the before-images and the after-hashes the revert needs.
//!
//! The live document changes only after `COMMIT` (the runtime applies the returned update). An
//! error rolls the whole transaction back: no ledger row, no record, no change.
//!
//! Document text is never logged.

use std::collections::HashMap;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_boards_api::{
    AddedItem, AgentBatch, AgentEditOutcome, AgentEditStatus, AgentUpdate, BoardAgentEditedV1,
    BoardItem, BoardsError, ChangedItem, ExpectConflict, ItemEdit, LayoutWrite, MAX_VERSIONS,
    RevertOutcome, VersionKind, item_hash, item_id_from_bytes,
};
use wrapt_collab::{AppendRow, HandledRequest, Need, OpError, RequestCx};
use wrapt_core::actor::Actor;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_doc_format::yjs;
use wrapt_events::Events;
use wrapt_shell_api::{Applied, Reverted};
use yrs::{ReadTxn, Transact};

use super::authority::{authorize_tx, authorize_undo_tx};
use super::model;
use crate::acl::emit_in;
use crate::agent::arrange;
use crate::agent::batch::{Resolved, plan_update, resolve_batch};
use crate::agent::ops::item_set_op;
use crate::agent::revert::{added_edit, changed_edit, plan_revert};
use crate::agent::{
    AgentApplied, AgentCall, AgentWrite, HandlerApplyCall, HandlerRevertCall, RevertApplied,
    RevertCall, SeedCall, Seeded, agent_source, ledger, rate, tool_request::ToolRequest,
};
use crate::docs::ItemOp;
use crate::events::BOARD_AGENT_EDITED;
use crate::repo::{self, Stamp, Which};
use crate::versions::insert_version;

pub(super) const AGENT_APPLY: &str = "agent_apply";
pub(super) const AGENT_REVERT: &str = "agent_revert";
pub(super) const AGENT_SEED: &str = "agent_seed";
pub(super) const HANDLER_APPLY: &str = "handler_apply";
pub(super) const HANDLER_REVERT: &str = "handler_revert";

/// The origin of an agent write's Yjs transaction.
const ORIGIN: &str = "agent";

// ---------------------------------------------------------------- errors

fn unavailable(error: impl std::fmt::Display) -> OpError {
    tracing::warn!(%error, "an agent write statement failed");
    OpError::Unavailable
}

fn refused(error: impl std::fmt::Display) -> OpError {
    OpError::Refused {
        message: error.to_string(),
    }
}

fn rejected(reason: &str, message: &str, current: Value) -> OpError {
    OpError::Rejected {
        reason: reason.to_owned(),
        message: message.to_owned(),
        current,
    }
}

/// A module error as the actor's answer (structured, so it crosses the request queue).
pub(crate) fn op_error(error: BoardsError) -> OpError {
    match error {
        BoardsError::NotFound | BoardsError::ProjectModuleDisabled => OpError::NotFound,
        BoardsError::Forbidden => OpError::Forbidden,
        BoardsError::ProjectRequired => {
            rejected("project_required", "a project is required", Value::Null)
        }
        BoardsError::ProjectArchived => {
            rejected("project_archived", "the project was archived", Value::Null)
        }
        BoardsError::Disabled | BoardsError::Unavailable => OpError::Unavailable,
        BoardsError::Invalid(errors) => rejected(
            "invalid",
            "the batch is invalid",
            serde_json::to_value(&errors).unwrap_or(Value::Null),
        ),
        BoardsError::EditConflict(conflicts) => rejected(
            "edit_conflict",
            "items changed since they were read; nothing was applied",
            serde_json::to_value(&conflicts).unwrap_or(Value::Null),
        ),
        BoardsError::RateLimited { retry_after_secs } => rejected(
            "rate_limited",
            "too many write batches",
            json!({"retry_after_secs": retry_after_secs}),
        ),
        BoardsError::Conflict(message) => rejected("conflict", &message, Value::Null),
        BoardsError::Denied(message) => rejected("denied", &message, Value::Null),
        BoardsError::PreconditionRequired => rejected(
            "precondition_required",
            "an expect hash is required",
            Value::Null,
        ),
        BoardsError::IdempotencyKeyReused => rejected(
            "idempotency_key_reused",
            "the idempotency key was used for a different request",
            Value::Null,
        ),
        other @ (BoardsError::VersionConflict { .. } | BoardsError::CursorMismatch) => {
            refused(other)
        }
    }
}

/// The module error behind an [`OpError::Rejected`] of this file, if it is one.
pub(crate) fn boards_error(reason: &str, message: &str, current: &Value) -> Option<BoardsError> {
    Some(match reason {
        "invalid" => BoardsError::Invalid(serde_json::from_value(current.clone()).ok()?),
        "edit_conflict" => BoardsError::EditConflict(
            serde_json::from_value::<Vec<ExpectConflict>>(current.clone()).ok()?,
        ),
        "rate_limited" => BoardsError::RateLimited {
            retry_after_secs: current["retry_after_secs"].as_u64().unwrap_or(60),
        },
        "conflict" => BoardsError::Conflict(message.to_owned()),
        "denied" => BoardsError::Denied(message.to_owned()),
        "precondition_required" => BoardsError::PreconditionRequired,
        "idempotency_key_reused" => BoardsError::IdempotencyKeyReused,
        _ => return None,
    })
}

fn fenced() -> OpError {
    rejected(
        "fenced",
        "a later attempt of this proposal fenced this one",
        Value::Null,
    )
}

// ---------------------------------------------------------------- who

struct Who {
    /// The agent source (`TH-7`), or `user:<id>` for a person writing through a token.
    source: String,
    /// The creator stamp of new items.
    by: String,
    /// The actor as the record keeps it.
    actor: Value,
    /// The people the update row is attributed to.
    users: Vec<Uuid>,
    /// Whether a person approved the change (it then does not count against the rate limit).
    approved: bool,
    /// Whether the caller of the request is an agent (it is admitted by the rate limit).
    agent_caller: bool,
    /// The proposal's key (`PC-n`), kept in the record's summary.
    proposal_key: Option<String>,
}

fn is_agent(cx: &RequestCx<'_>) -> bool {
    let principal = cx.caller.principal();
    principal.kind == PrincipalKind::Agent
        || principal.agent.is_some()
        || principal.plugin_id.is_some()
        || matches!(cx.caller.actor(), Actor::Agent { .. })
}

fn identity(actor: &Actor) -> (String, String) {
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

fn who_direct(cx: &RequestCx<'_>) -> Result<Who, OpError> {
    let actor = cx.caller.actor();
    let (source, by) = match agent_source(cx.caller.principal(), actor) {
        Some(source) => {
            let by = format!("agent:{source}");
            (source, by)
        }
        None => identity(actor),
    };
    Ok(Who {
        source,
        by,
        actor: serde_json::to_value(actor).map_err(refused)?,
        users: vec![actor.user_id().as_uuid()],
        approved: false,
        agent_caller: is_agent(cx),
        proposal_key: None,
    })
}

fn who_handler(
    cx: &RequestCx<'_>,
    proposer: &Actor,
    proposal_key: Option<String>,
) -> Result<Who, OpError> {
    let (source, by) = identity(proposer);
    let mut users = vec![cx.caller.actor().user_id().as_uuid()];
    let proposer_user = proposer.user_id().as_uuid();
    if !users.contains(&proposer_user) {
        users.push(proposer_user);
    }
    let agent_caller = is_agent(cx);
    Ok(Who {
        source,
        by,
        actor: serde_json::to_value(proposer).map_err(refused)?,
        users,
        approved: !agent_caller,
        agent_caller,
        proposal_key,
    })
}

fn parse<T: serde::de::DeserializeOwned>(body: &Value) -> Result<T, OpError> {
    serde_json::from_value(body.clone()).map_err(|e| refused(format!("bad request body: {e}")))
}

fn now_ms(cx: &RequestCx<'_>) -> i64 {
    cx.now.as_jiff().as_millisecond()
}

fn new_item_id() -> String {
    let uuid = Uuid::new_v4();
    let mut bytes = [0_u8; 9];
    bytes.copy_from_slice(&uuid.as_bytes()[..9]);
    item_id_from_bytes(bytes)
}

// ---------------------------------------------------------------- planning

/// A planned change to the board.
struct Change {
    /// The operations to apply, in one Yjs transaction.
    ops: Vec<ItemOp>,
    /// The batch as the record keeps it.
    ops_json: Value,
    /// Per changed or added item, what it was and its field groups; refreshed from the written
    /// document before it is stored.
    edits: Vec<ItemEdit>,
    /// Ids the change adds.
    inserted: Vec<String>,
    /// Counts and the reason, for the record.
    summary: Value,
}

/// What a planned write answers when it is applied (before the hashes are read back).
enum Shape {
    Add(Vec<(Option<String>, String)>),
    Update(Vec<String>),
    Layout {
        ids: Vec<String>,
        skipped: Vec<String>,
    },
}

fn plan_write(
    write: &AgentWrite,
    items: &[BoardItem],
    who: &Who,
    at: i64,
) -> Result<(Change, Shape), BoardsError> {
    match write {
        AgentWrite::Add(batch) => plan_add(batch, items, who, at),
        AgentWrite::Update(update) => plan_patch(update, items, at),
        AgentWrite::Layout(layout) => plan_layout(layout, items, at),
    }
}

fn plan_add(
    batch: &AgentBatch,
    items: &[BoardItem],
    who: &Who,
    at: i64,
) -> Result<(Change, Shape), BoardsError> {
    let resolved = resolve_batch(batch, items, &who.by, at, new_item_id)?;
    let ops = resolved
        .items
        .iter()
        .map(|i| ItemOp::Add(Box::new(i.clone())))
        .collect();
    let inserted = resolved.items.iter().map(|i| i.id.clone()).collect();
    let change = Change {
        ops,
        ops_json: serde_json::to_value(batch).unwrap_or(Value::Null),
        edits: resolved.edits(),
        inserted,
        summary: json!({"kind": "add", "items": resolved.items.len(), "reason": batch.reason}),
    };
    Ok((change, Shape::Add(resolved.ids)))
}

/// A layout helper: the patches are computed from the arguments and the live items, then
/// planned like any update; the record keeps the caller's arguments.
fn plan_layout(
    layout: &LayoutWrite,
    items: &[BoardItem],
    at: i64,
) -> Result<(Change, Shape), BoardsError> {
    let planned = arrange::plan(layout, items)?;
    let ops_json = serde_json::to_value(layout).unwrap_or(Value::Null);
    let skipped = planned.skipped;
    if planned.update.patches.is_empty() {
        let change = Change {
            ops: Vec::new(),
            ops_json,
            edits: Vec::new(),
            inserted: Vec::new(),
            summary: json!({"kind": "update", "items": 0, "reason": layout.reason()}),
        };
        return Ok((
            change,
            Shape::Layout {
                ids: Vec::new(),
                skipped,
            },
        ));
    }
    let (mut change, shape) = plan_patch(&planned.update, items, at)?;
    change.ops_json = ops_json;
    change.summary =
        json!({"kind": "update", "items": change.edits.len(), "reason": layout.reason()});
    let Shape::Update(ids) = shape else {
        return Err(BoardsError::Unavailable);
    };
    Ok((change, Shape::Layout { ids, skipped }))
}

fn plan_patch(
    update: &AgentUpdate,
    items: &[BoardItem],
    at: i64,
) -> Result<(Change, Shape), BoardsError> {
    let plan = plan_update(update, items, at)?;
    let mut ops = Vec::new();
    let mut edits = Vec::new();
    for (edit, after) in plan.edits.iter().zip(&plan.after) {
        if let Some(before) = &edit.before
            && let Some(op) = item_set_op(before, after)
        {
            ops.push(op);
            edits.push(edit.clone());
        }
    }
    let ids = plan.after.iter().map(|i| i.id.clone()).collect();
    let change = Change {
        ops,
        ops_json: serde_json::to_value(update).unwrap_or(Value::Null),
        summary: json!({"kind": "update", "items": edits.len(), "reason": update.reason}),
        edits,
        inserted: Vec::new(),
    };
    Ok((change, Shape::Update(ids)))
}

// ---------------------------------------------------------------- writing

struct Written {
    edit: Uuid,
    seq: i64,
    update: Vec<u8>,
    /// The board's items as the written document reads them.
    after: HashMap<String, BoardItem>,
}

/// The first agent write to a board in 24 hours saves an automatic version of the board as it
/// is now (before the change). At the version cap the oldest automatic version makes room; a
/// board whose versions are all named takes none.
async fn first_write_version(
    tx: &mut Tx,
    cx: &RequestCx<'_>,
    who: &Who,
    items: usize,
) -> Result<(), OpError> {
    let since = Timestamp::from_jiff(
        cx.now
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(24))
            .unwrap_or_else(|_| cx.now.as_jiff()),
    );
    let seen: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM boards.agent_edit WHERE board_id = $1 AND created_at > $2)",
    )
    .bind(cx.doc)
    .bind(since)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    if seen {
        return Ok(());
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.version WHERE board_id = $1")
        .bind(cx.doc)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
    if usize::try_from(count).unwrap_or(usize::MAX) >= MAX_VERSIONS {
        let made_room = sqlx::query(
            "DELETE FROM boards.version WHERE id = (
                 SELECT id FROM boards.version WHERE board_id = $1 AND kind = 'auto'
                 ORDER BY created_at, id LIMIT 1)",
        )
        .bind(cx.doc)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        if made_room == 0 {
            return Ok(());
        }
    }
    let state = yjs::encode_state(cx.live);
    insert_version(
        tx,
        cx.doc,
        VersionKind::Auto,
        None,
        cx.doc_seq,
        &state,
        i32::try_from(items).unwrap_or(i32::MAX),
        cx.now,
        who.users[0],
    )
    .await
    .map_err(|e| unavailable(format!("{e:?}")))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn write_change(
    tx: &mut Tx,
    cx: &RequestCx<'_>,
    who: &Who,
    mut change: Change,
    items: &[BoardItem],
    proposal: Option<Uuid>,
    key: Option<&str>,
    versioned: bool,
) -> Result<Written, OpError> {
    if model::too_large(cx.live) {
        return Err(rejected(
            "limit",
            "The board is over its size limit and is read-only.",
            Value::Null,
        ));
    }
    model::check_limits(cx.live, &change.ops).map_err(|e| match e {
        crate::docs::DocsError::Limit(m) => rejected("limit", &m, Value::Null),
        other => refused(other),
    })?;
    if versioned {
        first_write_version(tx, cx, who, items.len()).await?;
    }

    let client = (Uuid::new_v4().as_u64_pair().0 & 0xFFFF_FFFF).max(1);
    let fork = yjs::fork(cx.live, Some(client)).map_err(refused)?;
    let before = fork.transact().state_vector();
    model::apply_ops_with(
        &fork,
        &change.ops,
        &model::Mode {
            splice_text: true,
            origin: Some(ORIGIN),
        },
    )
    .map_err(|e| match e {
        crate::docs::DocsError::Limit(m) => rejected("limit", &m, Value::Null),
        other => refused(other),
    })?;
    model::normalize(&fork);
    let update = fork.transact().encode_diff_v1(&before);
    let after: HashMap<String, BoardItem> = model::read_items(&fork)
        .into_iter()
        .map(|i| (i.id.clone(), i))
        .collect();

    // The after-hashes are those of the document as written, which is what a later `expect`
    // and the revert compare with.
    for edit in &mut change.edits {
        if let Some(item) = after.get(&edit.id) {
            *edit = match &edit.before {
                Some(before) => changed_edit(before, item),
                None => added_edit(item),
            };
        }
    }
    let edit_id = Uuid::now_v7();
    let seq = cx
        .store
        .append_updates(
            tx,
            cx.doc,
            &[AppendRow {
                bytes: update.clone(),
                actor_ids: who.users.clone(),
                agent_edit_id: Some(edit_id),
            }],
            cx.now,
        )
        .await
        .map_err(OpError::from)?;
    let hashes: serde_json::Map<String, Value> = change
        .edits
        .iter()
        .map(|e| (e.id.clone(), Value::String(e.after_hash.clone())))
        .collect();
    let mut summary = change.summary.clone();
    summary["human_approved"] = Value::Bool(who.approved);
    if let Some(key) = &who.proposal_key {
        summary["proposal_key"] = Value::String(key.clone());
    }
    sqlx::query(
        "INSERT INTO boards.agent_edit
             (id, board_id, actor, ops, before, created_at, source_ref, proposal_id,
              idempotency_key, after_hashes, inserted, doc_seq_before, doc_seq_after, summary)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(edit_id)
    .bind(cx.doc)
    .bind(&who.actor)
    .bind(&change.ops_json)
    .bind(serde_json::to_value(&change.edits).map_err(refused)?)
    .bind(cx.now)
    .bind(&who.source)
    .bind(proposal)
    .bind(key)
    .bind(Value::Object(hashes))
    .bind(&change.inserted)
    .bind(cx.doc_seq)
    .bind(seq)
    .bind(&summary)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    sqlx::query("UPDATE boards.board SET doc_seq = GREATEST(doc_seq, $2) WHERE id = $1")
        .bind(cx.doc)
        .bind(seq)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(Written {
        edit: edit_id,
        seq,
        update,
        after,
    })
}

/// What one applied batch produced, for the request's result.
struct Done {
    applied: AgentApplied,
    update: Option<Vec<u8>>,
    seq: Option<i64>,
}

fn hash_of(after: &HashMap<String, BoardItem>, items: &[BoardItem], id: &str) -> String {
    after
        .get(id)
        .or_else(|| items.iter().find(|i| i.id == id))
        .map_or_else(String::new, item_hash)
}

async fn apply_write(
    tx: &mut Tx,
    cx: &RequestCx<'_>,
    who: &Who,
    write: &AgentWrite,
    request: Option<&ToolRequest>,
    proposal: Option<Uuid>,
) -> Result<Done, OpError> {
    let items = model::read_items(cx.live);
    let (change, shape) = plan_write(write, &items, who, now_ms(cx)).map_err(op_error)?;
    let key = request.map(ToolRequest::key);
    let (outcome, edit_id, update, seq) = if change.ops.is_empty() {
        // Every patch left its item as it is: nothing to write, nothing to revert.
        let outcome = outcome_of(&shape, &HashMap::new(), &items, None, None);
        (outcome, None, None, None)
    } else {
        if who.agent_caller {
            rate::admit(tx, &who.source, cx.now)
                .await
                .map_err(op_error)?;
        }
        let written = write_change(tx, cx, who, change, &items, proposal, key, true).await?;
        let outcome = outcome_of(
            &shape,
            &written.after,
            &items,
            Some(written.edit.to_string()),
            Some(written.seq),
        );
        (
            outcome,
            Some(written.edit),
            Some(written.update),
            Some(written.seq),
        )
    };
    if let Some(request) = request {
        request
            .record(
                tx,
                cx.now,
                &serde_json::to_value(&outcome).map_err(refused)?,
            )
            .await
            .map_err(op_error)?;
    }
    Ok(Done {
        applied: AgentApplied {
            outcome,
            edit_id,
            replayed: false,
        },
        update,
        seq,
    })
}

fn outcome_of(
    shape: &Shape,
    after: &HashMap<String, BoardItem>,
    items: &[BoardItem],
    revert_token: Option<String>,
    doc_seq: Option<i64>,
) -> AgentEditOutcome {
    let skipped = match shape {
        Shape::Layout { skipped, .. } => skipped.clone(),
        _ => Vec::new(),
    };
    let (added, changed) = match shape {
        Shape::Add(ids) => (
            ids.iter()
                .map(|(tmp, id)| AddedItem {
                    tmp_id: tmp.clone(),
                    id: id.clone(),
                    hash: hash_of(after, items, id),
                })
                .collect(),
            Vec::new(),
        ),
        Shape::Update(ids) | Shape::Layout { ids, .. } => (
            Vec::new(),
            ids.iter()
                .map(|id| ChangedItem {
                    id: id.clone(),
                    hash: hash_of(after, items, id),
                })
                .collect(),
        ),
    };
    AgentEditOutcome {
        status: AgentEditStatus::Applied,
        added,
        changed,
        revert_token,
        proposal: None,
        doc_seq,
        skipped,
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn write_kind(write: &AgentWrite) -> &'static str {
    match write {
        AgentWrite::Add(_) => "add",
        AgentWrite::Update(_) | AgentWrite::Layout(_) => "update",
    }
}

/// The board's own record of an agent write, in the actor's transaction (ADR-0006): the edit
/// time and editor, and the `boards.board.agent_edited` event. Both commit with the document
/// rows, so neither a crash nor a replay can lose or double them.
async fn stamp_and_emit(
    tx: &mut Tx,
    cx: &RequestCx<'_>,
    events: &Events,
    who: &Who,
    by: Uuid,
    event: BoardAgentEditedV1,
) -> Result<(), OpError> {
    let Some(row) = repo::find(tx, Which::Id(cx.doc), true)
        .await
        .map_err(|e| unavailable(format!("{e:?}")))?
    else {
        return Ok(());
    };
    let saved = repo::save(
        tx,
        &row,
        &Stamp {
            at: cx.now,
            by,
            via: who.actor.clone(),
        },
    )
    .await
    .map_err(|e| unavailable(format!("{e:?}")))?;
    emit_in(events, tx, BOARD_AGENT_EDITED, &saved, &event, None)
        .await
        .map_err(|e| unavailable(format!("{e:?}")))
}

fn handled<T: serde::Serialize>(value: &T) -> Result<HandledRequest, OpError> {
    Ok(HandledRequest::result(
        serde_json::to_value(value).map_err(refused)?,
    ))
}

// ---------------------------------------------------------------- agent_apply

/// `agent_apply`: a direct agent write (the caller is the agent, already authorized by the
/// runtime for `Need::Write`).
pub(super) async fn agent_apply(
    tx: &mut Tx,
    cx: &RequestCx<'_>,
    events: &Events,
) -> Result<HandledRequest, OpError> {
    let call: AgentCall = parse(cx.body)?;
    let who = who_direct(cx)?;
    if let Some(request) = &call.tool_request
        && let Some(recorded) = request.replay(tx).await.map_err(op_error)?
    {
        let outcome = serde_json::from_value(recorded).map_err(refused)?;
        return handled(&AgentApplied {
            outcome,
            edit_id: None,
            replayed: true,
        });
    }
    let done = apply_write(tx, cx, &who, &call.write, call.tool_request.as_ref(), None).await?;
    if let Some(edit) = done.applied.edit_id {
        let outcome = &done.applied.outcome;
        stamp_and_emit(
            tx,
            cx,
            events,
            &who,
            who.users[0],
            BoardAgentEditedV1 {
                edit_id: edit,
                source_ref: who.source.clone(),
                kind: write_kind(&call.write).to_owned(),
                on_behalf_of: cx.caller.actor().user_id().as_uuid(),
                added: count(outcome.added.len()),
                changed: count(outcome.changed.len()),
                removed: 0,
                proposal: None,
                doc_seq: done.seq.unwrap_or(0),
            },
        )
        .await?;
    }
    Ok(HandledRequest {
        result: serde_json::to_value(&done.applied).map_err(refused)?,
        update: done.update,
        doc_seq: done.seq,
        awareness: Vec::new(),
    })
}

// ---------------------------------------------------------------- agent_seed

/// The idempotency key of a board's seeding: one per board.
const SEED_KEY: &str = "seed";

/// `agent_seed`: the first items of a new board, written once. The edit record keyed `seed` is
/// both the exactly-once marker and the rate-limit entry of the creation (an agent's creation
/// counts as one batch, with or without items); a repeat answers with the recorded `added`.
pub(super) async fn agent_seed(tx: &mut Tx, cx: &RequestCx<'_>) -> Result<HandledRequest, OpError> {
    let call: SeedCall = parse(cx.body)?;
    let who = match &call.proposer {
        Some(proposer) => {
            // Only the platform writes on behalf of someone else.
            if !cx.caller.principal().is_system() {
                return Err(OpError::Forbidden);
            }
            let (source, by) = identity(proposer);
            Who {
                source,
                by,
                actor: serde_json::to_value(proposer).map_err(refused)?,
                users: vec![proposer.user_id().as_uuid()],
                approved: true,
                agent_caller: false,
                proposal_key: call.proposal_key.clone(),
            }
        }
        None => who_direct(cx)?,
    };
    let recorded: Option<Value> = sqlx::query_scalar(
        "SELECT summary->'added' FROM boards.agent_edit
         WHERE board_id = $1 AND idempotency_key = $2 LIMIT 1",
    )
    .bind(cx.doc)
    .bind(SEED_KEY)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    if let Some(added) = recorded {
        return handled(&Seeded {
            added: serde_json::from_value(added).unwrap_or_default(),
            replayed: true,
        });
    }
    let items = model::read_items(cx.live);
    let current: Vec<BoardItem> = call
        .template_items
        .iter()
        .chain(items.iter())
        .cloned()
        .collect();
    let resolved = match &call.batch {
        Some(batch) => Some(
            resolve_batch(batch, &current, &who.by, now_ms(cx), new_item_id).map_err(op_error)?,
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
                .map(|i| ItemOp::Add(Box::new(i.clone()))),
        );
    }
    if who.agent_caller {
        rate::admit(tx, &who.source, cx.now)
            .await
            .map_err(op_error)?;
    }
    let reason = call.batch.as_ref().and_then(|b| b.reason.clone());
    let inserted: Vec<String> = ops
        .iter()
        .filter_map(|op| match op {
            ItemOp::Add(i) => Some(i.id.clone()),
            _ => None,
        })
        .collect();
    let summary = json!({"kind": "create", "items": ops.len(), "reason": reason});
    if ops.is_empty() {
        // Nothing to write; the record still marks the seeding and counts the creation.
        let edit_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO boards.agent_edit
                 (id, board_id, actor, ops, before, created_at, source_ref, idempotency_key,
                  doc_seq_before, doc_seq_after, summary)
             VALUES ($1, $2, $3, '{}'::jsonb, '[]'::jsonb, $4, $5, $6, $7, $7,
                     $8 || jsonb_build_object('human_approved', $9::boolean, 'added', '[]'::jsonb))",
        )
        .bind(edit_id)
        .bind(cx.doc)
        .bind(&who.actor)
        .bind(cx.now)
        .bind(&who.source)
        .bind(SEED_KEY)
        .bind(cx.doc_seq)
        .bind(&summary)
        .bind(who.approved)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        return handled(&Seeded {
            added: Vec::new(),
            replayed: false,
        });
    }
    let change = Change {
        ops,
        ops_json: json!({"seed": true, "reason": reason}),
        edits: resolved.as_ref().map(Resolved::edits).unwrap_or_default(),
        inserted,
        summary,
    };
    // A new board has no earlier state worth a version.
    let written = write_change(tx, cx, &who, change, &items, None, Some(SEED_KEY), false).await?;
    let added: Vec<AddedItem> = resolved
        .map(|r| {
            r.ids
                .iter()
                .map(|(tmp, id)| AddedItem {
                    tmp_id: tmp.clone(),
                    id: id.clone(),
                    hash: written.after.get(id).map_or_else(String::new, item_hash),
                })
                .collect()
        })
        .unwrap_or_default();
    sqlx::query(
        "UPDATE boards.agent_edit SET summary = summary || jsonb_build_object('added', $2::jsonb)
         WHERE id = $1",
    )
    .bind(written.edit)
    .bind(serde_json::to_value(&added).map_err(refused)?)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    let result = Seeded {
        added,
        replayed: false,
    };
    Ok(HandledRequest {
        result: serde_json::to_value(&result).map_err(refused)?,
        update: Some(written.update),
        doc_seq: Some(written.seq),
        awareness: Vec::new(),
    })
}

// ---------------------------------------------------------------- revert

struct RevertDone {
    applied: RevertApplied,
    update: Option<Vec<u8>>,
    seq: Option<i64>,
}

fn nothing(outcome: RevertOutcome, already_reverted: bool) -> RevertDone {
    RevertDone {
        applied: RevertApplied {
            outcome,
            edit_id: None,
            doc_seq: None,
            already_reverted,
            replayed: false,
        },
        update: None,
        seq: None,
    }
}

/// Undoes the batch recorded as `edit`. An agent may undo only its own batches (`own_only`).
async fn revert_edit(
    tx: &mut Tx,
    cx: &RequestCx<'_>,
    who: &Who,
    edit: Uuid,
    own_only: bool,
    strict: bool,
) -> Result<RevertDone, OpError> {
    let found: Option<(String, Value, bool)> = sqlx::query_as(
        "SELECT source_ref, before, reverted_at IS NOT NULL FROM boards.agent_edit
         WHERE id = $1 AND board_id = $2 FOR UPDATE",
    )
    .bind(edit)
    .bind(cx.doc)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some((owner, before, reverted)) = found else {
        return Err(OpError::NotFound);
    };
    if own_only && owner != who.source {
        return Err(OpError::Forbidden);
    }
    if reverted {
        return Ok(nothing(RevertOutcome::default(), true));
    }
    let edits: Vec<ItemEdit> = serde_json::from_value(before).map_err(refused)?;
    let items = model::read_items(cx.live);
    let plan = plan_revert(&edits, &items);
    if strict && !plan.conflicts.is_empty() {
        // An approver's undo is all or nothing (module author guide section 5): refused
        // before anything changes.
        return Err(rejected(
            "revert_conflict",
            "items changed since the proposal was applied; nothing was reverted",
            serde_json::to_value(&plan.conflicts).map_err(refused)?,
        ));
    }
    let by_id: HashMap<&str, &BoardItem> = items.iter().map(|i| (i.id.as_str(), i)).collect();
    let at = now_ms(cx);
    let mut ops = Vec::new();
    let mut restored = Vec::new();
    for restore in &plan.restore {
        let Some(current) = by_id.get(restore.id.as_str()) else {
            continue;
        };
        let mut after = restore.apply(current);
        after.up = Some(at);
        if let Some(op) = item_set_op(current, &after) {
            ops.push(op);
            restored.push(restore.id.clone());
        }
    }
    ops.extend(plan.remove.iter().cloned().map(ItemOp::Remove));
    let outcome = RevertOutcome {
        restored,
        removed: plan.remove.clone(),
        conflicts: plan.conflicts.clone(),
    };
    if ops.is_empty() {
        return Ok(nothing(outcome, false));
    }
    if who.agent_caller {
        rate::admit(tx, &who.source, cx.now)
            .await
            .map_err(op_error)?;
    }
    let change = Change {
        ops,
        ops_json: json!({"revert": edit}),
        edits: Vec::new(),
        inserted: Vec::new(),
        summary: json!({
            "kind": "revert",
            "reverts": edit,
            "restored": outcome.restored.len(),
            "removed": outcome.removed.len(),
            "conflicts": outcome.conflicts.len(),
        }),
    };
    let written = write_change(tx, cx, who, change, &items, None, None, true).await?;
    sqlx::query("UPDATE boards.agent_edit SET reverted_at = $2, reverted_by = $3 WHERE id = $1")
        .bind(edit)
        .bind(cx.now)
        .bind(cx.caller.actor().user_id().as_uuid())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(RevertDone {
        applied: RevertApplied {
            outcome,
            edit_id: Some(written.edit),
            doc_seq: Some(written.seq),
            already_reverted: false,
            replayed: false,
        },
        update: Some(written.update),
        seq: Some(written.seq),
    })
}

/// `agent_revert`: an agent undoes its own batch; a person (a token without an agent) may undo
/// any batch of the board.
pub(super) async fn agent_revert(
    tx: &mut Tx,
    cx: &RequestCx<'_>,
    events: &Events,
) -> Result<HandledRequest, OpError> {
    let call: RevertCall = parse(cx.body)?;
    authorize_undo_tx(tx, cx.caller.principal(), cx.doc)
        .await
        .map_err(authz)?;
    let who = who_direct(cx)?;
    if let Some(request) = &call.tool_request
        && let Some(recorded) = request.replay(tx).await.map_err(op_error)?
    {
        let mut applied: RevertApplied = serde_json::from_value(recorded).map_err(refused)?;
        applied.replayed = true;
        return handled(&applied);
    }
    let done = revert_edit(tx, cx, &who, call.edit, who.agent_caller, false).await?;
    if let Some(edit) = done.applied.edit_id {
        let outcome = &done.applied.outcome;
        stamp_and_emit(
            tx,
            cx,
            events,
            &who,
            who.users[0],
            BoardAgentEditedV1 {
                edit_id: edit,
                source_ref: who.source.clone(),
                kind: "revert".to_owned(),
                on_behalf_of: cx.caller.actor().user_id().as_uuid(),
                added: 0,
                changed: count(outcome.restored.len()),
                removed: count(outcome.removed.len()),
                proposal: None,
                doc_seq: done.seq.unwrap_or(0),
            },
        )
        .await?;
    }
    if let Some(request) = &call.tool_request {
        request
            .record(
                tx,
                cx.now,
                &serde_json::to_value(&done.applied).map_err(refused)?,
            )
            .await
            .map_err(op_error)?;
    }
    Ok(HandledRequest {
        result: serde_json::to_value(&done.applied).map_err(refused)?,
        update: done.update,
        doc_seq: done.seq,
        awareness: Vec::new(),
    })
}

// ---------------------------------------------------------------- handlers

fn authz(error: wrapt_collab::AuthzError) -> OpError {
    OpError::from(error)
}

/// `handler_apply`: the apply handler's call, in the order of the module author guide section 5:
/// the ledger row is locked first and a recorded result returned unchanged (before any access
/// or fence check); an attempt at or below the fence is refused; the caller's access is checked
/// with the board locked; the change is made and the result recorded in the same transaction.
pub(super) async fn handler_apply(
    tx: &mut Tx,
    cx: &RequestCx<'_>,
    events: &Events,
) -> Result<HandledRequest, OpError> {
    let call: HandlerApplyCall = parse(cx.body)?;
    let row = ledger::lock(tx, call.proposal, ledger::APPLY, Some(cx.doc))
        .await
        .map_err(unavailable)?;
    if let Some(recorded) = row.result {
        return Ok(HandledRequest::result(recorded));
    }
    if call.attempt <= row.fenced_through {
        return Err(fenced());
    }
    authorize_tx(tx, cx.caller.principal(), cx.doc, Need::Write)
        .await
        .map_err(authz)?;
    let who = who_handler(cx, &call.proposer, call.proposal_key.clone())?;
    let done = apply_write(tx, cx, &who, &call.write, None, Some(call.proposal)).await?;
    if let Some(edit) = done.applied.edit_id {
        let outcome = &done.applied.outcome;
        stamp_and_emit(
            tx,
            cx,
            events,
            &who,
            call.proposer.user_id().as_uuid(),
            BoardAgentEditedV1 {
                edit_id: edit,
                source_ref: who.source.clone(),
                kind: write_kind(&call.write).to_owned(),
                on_behalf_of: call.proposer.user_id().as_uuid(),
                added: count(outcome.added.len()),
                changed: count(outcome.changed.len()),
                removed: 0,
                proposal: call.proposal_key.clone(),
                doc_seq: done.seq.unwrap_or(0),
            },
        )
        .await?;
    }
    let applied = Applied {
        version: wrapt_core::Version::try_from(done.seq.unwrap_or(cx.doc_seq)).ok(),
        created_ref: None,
        created_id: None,
        at: cx.now,
        inverse: json!({
            "agent_edit_id": done.applied.edit_id,
            "noop": done.applied.edit_id.is_none(),
            "result": done.applied.outcome,
        }),
    };
    let value = serde_json::to_value(&applied).map_err(refused)?;
    ledger::record(tx, call.proposal, ledger::APPLY, &value)
        .await
        .map_err(unavailable)?;
    Ok(HandledRequest {
        result: value,
        update: done.update,
        doc_seq: done.seq,
        awareness: Vec::new(),
    })
}

/// `handler_revert`: like [`handler_apply`], for the undo of an applied proposal.
pub(super) async fn handler_revert(
    tx: &mut Tx,
    cx: &RequestCx<'_>,
) -> Result<HandledRequest, OpError> {
    let call: HandlerRevertCall = parse(cx.body)?;
    let row = ledger::lock(tx, call.proposal, ledger::REVERT, Some(cx.doc))
        .await
        .map_err(unavailable)?;
    if let Some(recorded) = row.result {
        return Ok(HandledRequest::result(recorded));
    }
    if call.attempt <= row.fenced_through {
        return Err(fenced());
    }
    authorize_tx(tx, cx.caller.principal(), cx.doc, Need::Write)
        .await
        .map_err(authz)?;
    let who = who_handler(cx, cx.caller.actor(), None)?;
    let done = match call.edit {
        Some(edit) => Some(revert_edit(tx, cx, &who, edit, false, true).await?),
        None => None,
    };
    let seq = done.as_ref().and_then(|d| d.seq);
    let reverted = Reverted {
        version: wrapt_core::Version::try_from(seq.unwrap_or(cx.doc_seq)).ok(),
        at: cx.now,
    };
    let value = serde_json::to_value(&reverted).map_err(refused)?;
    ledger::record(tx, call.proposal, ledger::REVERT, &value)
        .await
        .map_err(unavailable)?;
    Ok(HandledRequest {
        result: value,
        update: done.and_then(|d| d.update),
        doc_seq: seq,
        awareness: Vec::new(),
    })
}
