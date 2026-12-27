//! The actor side of the `notes.edit` ApplyHandler (plan D14, WK2a H3): `validate_ops`,
//! `handler_apply` and `handler_revert`, and [`revert_edit`], the revert of a recorded agent
//! edit that the REST revert (H4, `RevertMode::Partial`) reuses.
//!
//! `handler_apply` and `handler_revert` follow the guide's section 5 in this order, all in one
//! fenced write transaction whose actor is the caller (the approver or reverter):
//!
//! 1. the ledger row `(proposal, operation)` is inserted if absent and locked; a recorded result
//!    is returned unchanged, before any authorization or fence check;
//! 2. an attempt at or below the row's `fenced_through` is [`OpError::Fenced`];
//! 3. the caller's access is checked with the note locked;
//! 4. the change is made (the operations re-run against the document as it is now: when they no
//!    longer resolve it is [`OpError::Stale`]; the revert conflicts with later changes:
//!    [`OpError::Conflict`]), the result is recorded on the ledger row, and the transaction
//!    commits. Every error before that rolled back, so it promises that nothing was applied.
//!
//! An uncertain commit retires the actor (`OpCx::commit`) and the caller sees it as unavailable,
//! which the handler turns into `Unknown`; `settle` reads the ledger for the truth.
//!
//! Document contents are never logged.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::principal::PrincipalKind;
use wrapt_doc_format::ops::{BlockRecord, RecordKind};
use wrapt_doc_format::{
    Node, Op, RevertMode, SerializeOptions, project, revert as revert_blocks, serialize, yjs,
};
use wrapt_notes_api::{EditAuthor, EditRevertedV1};
use wrapt_shell_api::{Applied, Reverted};
use yrs::Doc;

use super::{ApplyArgs, Done, Persist, fresh_client_id, persist, proposer_who, unavailable};
use super::{compute_outcome, finish, projected_after, write_ops};
use crate::collab::leader::FencedTx;
use crate::collab::ops::{LiveEffect, OpCx, OpError};
use crate::ledger;
use crate::roles::Need;
use crate::service::Service;

/// The arguments of `handler_apply`.
pub(in crate::collab) struct HandlerApply {
    pub(in crate::collab) proposal: Uuid,
    pub(in crate::collab) attempt: i64,
    pub(in crate::collab) proposer: wrapt_core::actor::Actor,
    pub(in crate::collab) accountable: Uuid,
    pub(in crate::collab) ops: Vec<Op>,
    pub(in crate::collab) base_version: Option<i64>,
    pub(in crate::collab) reason: Option<String>,
    pub(in crate::collab) proposal_key: Option<String>,
}

/// The Markdown of the blocks an edit changed or deleted, as they were before it: what a
/// reviewer sees as the "before" of the diff.
pub(crate) fn before_markdown(records: &[BlockRecord]) -> String {
    let blocks: Vec<Node> = records
        .iter()
        .filter(|r| r.kind != RecordKind::Inserted)
        .filter_map(|r| r.before.clone())
        .collect();
    if blocks.is_empty() {
        return String::new();
    }
    serialize(
        &Node::with_content("doc", blocks),
        &SerializeOptions { block_ids: false },
    )
    .markdown
}

/// The page's headings, for a `Stale` answer.
fn outline(doc: &Doc) -> Value {
    let projection = project(&yjs::read_doc(doc));
    Value::Array(
        projection
            .outline
            .iter()
            .map(|h| json!({"id": h.id, "level": h.level, "text": h.text}))
            .collect(),
    )
}

fn stale(cx: &OpCx) -> OpError {
    OpError::Stale {
        current: json!({"doc_version": cx.doc_seq, "outline": outline(&cx.doc)}),
    }
}

/// `validate_ops`: runs the operations on a fork and writes nothing.
pub(in crate::collab) async fn validate_ops(
    cx: &mut OpCx,
    ops: Vec<Op>,
    base_version: Option<i64>,
    write: bool,
) -> Result<Value, OpError> {
    let mut tx = cx
        .begin(if write { Need::Write } else { Need::Read })
        .await?;
    let value = match compute_outcome(cx, &mut tx, &ops, base_version, fresh_client_id()).await {
        Ok(outcome) => json!({
            "resolved": true,
            "doc_version": cx.doc_seq,
            "before_md": before_markdown(&outcome.records),
            "after_md": outcome.changed_markdown,
        }),
        Err(OpError::Ops { .. }) => json!({
            "resolved": false,
            "doc_version": cx.doc_seq,
            "outline": outline(&cx.doc),
        }),
        Err(error) => {
            let _ = tx.rollback().await;
            return Err(error);
        }
    };
    // Through the mailbox there is no request row to answer: nothing to commit.
    if cx.row.is_none() {
        let _ = tx.rollback().await;
        return Ok(value);
    }
    if let Err(error) = cx.record_result(&mut tx, &value).await {
        let _ = tx.rollback().await;
        return Err(error);
    }
    cx.commit(tx).await?;
    Ok(value)
}

/// `handler_apply`: see the module documentation. Returns the recorded `Applied` as JSON.
pub(in crate::collab) async fn handler_apply(
    cx: &mut OpCx,
    args: HandlerApply,
) -> Result<Value, OpError> {
    let mut tx = cx.begin_unauthorized().await?;
    match run_apply(cx, &mut tx, &args).await {
        Ok(done) => finish(cx, tx, done).await,
        Err(error) => {
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

async fn run_apply(cx: &OpCx, tx: &mut FencedTx, a: &HandlerApply) -> Result<Done, OpError> {
    let row = ledger::lock(tx, a.proposal, ledger::APPLY)
        .await
        .map_err(unavailable)?;
    if let Some(recorded) = row.result {
        return Ok(Done {
            value: recorded,
            effects: Vec::new(),
            seq: None,
        });
    }
    if a.attempt <= row.fenced_through {
        return Err(OpError::Fenced);
    }
    cx.authorize(tx, Need::Write).await?;
    let who = proposer_who(&a.proposer, a.accountable);
    let caller = cx.caller.principal();
    if caller.kind == PrincipalKind::Agent
        || caller.agent.is_some()
        || caller.plugin_id.is_some()
        || matches!(cx.caller.actor(), Actor::Agent { .. })
    {
        // An automatic application by the proposing agent: the page's policy may have changed
        // since the proposal was validated. A person approving is not held to it (ADR-0034).
        super::check_page_policy(tx, caller, cx.note).await?;
        if let Some(agent) = &who.agent {
            super::check_source_budget(
                tx,
                &agent.reference,
                a.ops.len(),
                cx.shared.fence.clock().now(),
            )
            .await?;
        }
    }
    let args = ApplyArgs {
        ops: a.ops.clone(),
        base_version: a.base_version,
        idempotency_key: None,
        reason: a.reason.clone(),
        proposal: Some(a.proposal),
        proposal_key: a.proposal_key.clone(),
    };
    let done = match write_ops(cx, tx, &who, &args).await {
        Ok(done) => done,
        Err(OpError::Ops { .. }) => return Err(stale(cx)),
        Err(error) => return Err(error),
    };
    let at = cx.shared.fence.clock().now();
    let mut inverse = json!({"agent_edit_id": done.value["agent_edit_id"], "result":done.value});
    if done.seq.is_none() {
        // The operations changed nothing: there is nothing to revert.
        inverse["noop"] = Value::Bool(true);
    }
    let applied = Applied {
        version: wrapt_core::Version::try_from(done.seq.unwrap_or(cx.doc_seq)).ok(),
        created_ref: None,
        created_id: None,
        at,
        inverse,
    };
    let value = serde_json::to_value(&applied).map_err(unavailable)?;
    ledger::record(tx, a.proposal, ledger::APPLY, &value)
        .await
        .map_err(unavailable)?;
    Ok(Done {
        value,
        effects: done.effects,
        seq: done.seq,
    })
}

/// `handler_revert`: see the module documentation. Returns the recorded `Reverted` as JSON.
pub(in crate::collab) async fn handler_revert(
    cx: &mut OpCx,
    proposal: Uuid,
    attempt: i64,
    edit: Option<Uuid>,
) -> Result<Value, OpError> {
    let mut tx = cx.begin_unauthorized().await?;
    match run_revert(cx, &mut tx, proposal, attempt, edit).await {
        Ok(done) => finish(cx, tx, done).await,
        Err(error) => {
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

async fn run_revert(
    cx: &OpCx,
    tx: &mut FencedTx,
    proposal: Uuid,
    attempt: i64,
    edit: Option<Uuid>,
) -> Result<Done, OpError> {
    let row = ledger::lock(tx, proposal, ledger::REVERT)
        .await
        .map_err(unavailable)?;
    if let Some(recorded) = row.result {
        return Ok(Done {
            value: recorded,
            effects: Vec::new(),
            seq: None,
        });
    }
    if attempt <= row.fenced_through {
        return Err(OpError::Fenced);
    }
    cx.authorize(tx, Need::Write).await?;
    let done = match edit {
        Some(edit) => revert_edit(cx, tx, edit, Some(proposal), RevertMode::AllOrNothing).await?,
        None => Done {
            value: Value::Null,
            effects: Vec::new(),
            seq: None,
        },
    };
    let reverted = Reverted {
        version: wrapt_core::Version::try_from(done.seq.unwrap_or(cx.doc_seq)).ok(),
        at: cx.shared.fence.clock().now(),
    };
    let value = serde_json::to_value(&reverted).map_err(unavailable)?;
    ledger::record(tx, proposal, ledger::REVERT, &value)
        .await
        .map_err(unavailable)?;
    Ok(Done {
        value,
        effects: done.effects,
        seq: done.seq,
    })
}

/// `revert_edit` (plan D15, H4): the REST revert of a direct agent edit, by a person who can
/// write the note. Partial: blocks people changed since are listed and kept. An edit that came
/// through a proposal is refused, naming it (it reverts through the review API).
pub(in crate::collab) async fn rest_revert(cx: &mut OpCx, edit: Uuid) -> Result<Value, OpError> {
    let mut tx = cx.begin_as_caller(Need::Write).await?;
    match run_rest_revert(cx, &mut tx, edit).await {
        Ok(done) => finish(cx, tx, done).await,
        Err(error) => {
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

async fn run_rest_revert(cx: &OpCx, tx: &mut FencedTx, edit: Uuid) -> Result<Done, OpError> {
    if crate::edit::agent_source(cx.caller.principal(), cx.caller.actor()).is_some() {
        return agent_revert(cx, tx, edit).await;
    }
    let found: Option<(Option<Uuid>, Option<String>)> = sqlx::query_as(
        "SELECT proposal_id, summary->>'proposal_key' FROM notes.agent_edit
         WHERE id = $1 AND note_id = $2",
    )
    .bind(edit)
    .bind(cx.note)
    .fetch_optional(&mut ***tx)
    .await
    .map_err(unavailable)?;
    let Some((proposal, key)) = found else {
        return Err(OpError::NotFound);
    };
    if proposal.is_some() {
        let name = key.unwrap_or_else(|| "its proposal".to_owned());
        return Err(OpError::Refused {
            message: format!("The edit came through {name}; revert it from the review."),
        });
    }
    revert_edit(cx, tx, edit, None, RevertMode::Partial).await
}

/// An agent's direct undo is bound to its source, with R2's record-only exception.
async fn agent_revert(cx: &OpCx, tx: &mut FencedTx, edit: Uuid) -> Result<Done, OpError> {
    let source = crate::edit::agent_source(cx.caller.principal(), cx.caller.actor())
        .ok_or(OpError::Forbidden)?;
    let found:Option<(String,bool)>=sqlx::query_as("SELECT source_ref,reverted_at IS NOT NULL FROM notes.agent_edit WHERE id=$1 AND note_id=$2 FOR UPDATE")
        .bind(edit).bind(cx.note).fetch_optional(&mut ***tx).await.map_err(unavailable)?;
    let Some((owner, reverted)) = found else {
        return Err(OpError::NotFound);
    };
    if owner != source {
        return Err(OpError::Forbidden);
    }
    let loaded = crate::page_sql::load(
        tx,
        cx.caller.principal(),
        crate::page_sql::Which::Id(cx.note),
        crate::page_sql::Life::Live,
        false,
    )
    .await
    .map_err(super::failed)?
    .ok_or(OpError::NotFound)?;
    if crate::pages::effective_policy(&loaded).map_err(unavailable)?
        == wrapt_notes_api::AgentPolicy::ReadOnly
    {
        return Err(OpError::Forbidden);
    }
    let policy = wrapt_authz::agent_write_policy(
        cx.caller.principal(),
        "notes:write".parse().map_err(unavailable)?,
    );
    if policy == wrapt_authz::WriteDecision::Deny {
        return Err(OpError::Forbidden);
    }
    if policy == wrapt_authz::WriteDecision::Gate(wrapt_core::principal::PolicyMode::RecordOnly) {
        return Ok(Done {
            value: json!({"status":"recorded","reverted":0,"conflicts":[]}),
            effects: Vec::new(),
            seq: None,
        });
    }
    if reverted {
        return Ok(Done {
            value: json!({"status":"applied","already_reverted":true,"doc_version":cx.doc_seq,"reverted":0,"conflicts":[]}),
            effects: Vec::new(),
            seq: None,
        });
    }
    let mut done = revert_edit(cx, tx, edit, None, RevertMode::Partial).await?;
    done.value["status"] = json!("applied");
    Ok(done)
}

/// MCP undo records its result with the document and the reverted-at marker.
pub(in crate::collab) async fn tool_revert(cx: &mut OpCx, args: Value) -> Result<Value, OpError> {
    let caller = super::tool_context(cx)?;
    let request = crate::tool_request::ToolRequest::new(&caller, "notes.revert_edit", &args)
        .map_err(|e| super::failed(e.into()))?;
    let edit = args["agent_edit_id"]
        .as_str()
        .and_then(|s| s.parse::<Uuid>().ok())
        .ok_or_else(|| OpError::Refused {
            message: "agent_edit_id must be a UUID".into(),
        })?;
    let mut tx = cx.begin_as_caller(Need::Write).await?;
    let run=async {
        if let Some(value)=request.replay(&mut tx).await.map_err(super::failed)?{return Ok(Done{value,effects:Vec::new(),seq:None});}
        let mut done=if crate::edit::agent_source(cx.caller.principal(),cx.caller.actor()).is_some(){
            agent_revert(cx,&mut tx,edit).await?
        }else{
            let reverted:Option<bool>=sqlx::query_scalar("SELECT reverted_at IS NOT NULL FROM notes.agent_edit WHERE id=$1 AND note_id=$2 FOR UPDATE").bind(edit).bind(cx.note).fetch_optional(&mut **tx).await.map_err(unavailable)?;
            match reverted {
                None=>return Err(OpError::NotFound),
                Some(true)=>Done{value:json!({"status":"applied","already_reverted":true,"reverted":0,"conflicts":[],"doc_version":cx.doc_seq}),effects:Vec::new(),seq:None},
                Some(false)=>run_rest_revert(cx,&mut tx,edit).await?,
            }
        };
        if done.value.get("status").is_none(){done.value["status"]=json!("applied");}
        request.record(&mut tx,&caller,&done.value).await.map_err(super::failed)?;
        Ok::<_,OpError>(done)
    }.await;
    match run {
        Ok(done) => finish(cx, tx, done).await,
        Err(error) => {
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

/// Reverts the recorded agent edit `edit` of this note in `tx` (D15): one Yjs update attributed
/// to the caller, `agent_edit.reverted_at/by`, the projection, `notes.note.edited` and
/// `notes.edit.reverted`. The caller has been authorized to write the note already.
///
/// With [`RevertMode::AllOrNothing`] a block people changed since is [`OpError::Conflict`] and
/// nothing is written; with [`RevertMode::Partial`] such blocks are listed in the answer and the
/// rest is reverted. `proposal` names the proposal the edit must belong to (the handler's revert);
/// the REST revert passes `None`. The answer is `{doc_version, reverted, conflicts: [{block_id,
/// markdown}]}`; `Done::seq` is the new document sequence when a change was written.
///
/// # Errors
/// [`OpError::NotFound`] when the record does not exist on this note, [`OpError::Refused`] when it
/// was reverted already or belongs to another proposal, [`OpError::Conflict`] as above.
pub(in crate::collab) async fn revert_edit(
    cx: &OpCx,
    tx: &mut FencedTx,
    edit: Uuid,
    proposal: Option<Uuid>,
    mode: RevertMode,
) -> Result<Done, OpError> {
    let found: Option<(Value, bool, Option<Uuid>)> = sqlx::query_as(
        "SELECT before, reverted_at IS NOT NULL, proposal_id FROM notes.agent_edit
         WHERE id = $1 AND note_id = $2 FOR UPDATE",
    )
    .bind(edit)
    .bind(cx.note)
    .fetch_optional(&mut ***tx)
    .await
    .map_err(unavailable)?;
    let Some((before, reverted, recorded_proposal)) = found else {
        return Err(OpError::NotFound);
    };
    if reverted {
        return Err(OpError::Refused {
            message: "the edit was reverted already".to_owned(),
        });
    }
    if proposal.is_some() && recorded_proposal != proposal {
        return Err(OpError::Refused {
            message: "the edit belongs to another proposal".to_owned(),
        });
    }
    let records: Vec<BlockRecord> = serde_json::from_value(before).map_err(unavailable)?;
    let client_id = fresh_client_id();
    let outcome = {
        let doc = cx.doc.clone();
        tokio::task::spawn_blocking(move || revert_blocks(&doc, &records, client_id, mode))
            .await
            .map_err(unavailable)?
            .map_err(unavailable)?
    };
    let conflicts: Vec<Value> = outcome
        .conflicts
        .iter()
        .map(|c| {
            json!({
                "block_id": c.id.clone()
                    .unwrap_or_else(|| format!("{}:{}", c.yid.client, c.yid.clock)),
                "markdown": c.current_markdown,
            })
        })
        .collect();
    if mode == RevertMode::AllOrNothing && !conflicts.is_empty() {
        return Err(OpError::Conflict {
            current: json!({"conflicts": conflicts}),
        });
    }

    let user = cx.caller.principal().user_id.as_uuid();
    let now = cx.shared.fence.clock().now();
    let svc = Service::new(cx.shared.deps.clone());
    let mut seq = None;
    let mut effects = Vec::new();
    if !outcome.update.is_empty() {
        let projection = projected_after(cx, &outcome.update).await?;
        let written = persist(
            cx,
            tx,
            &svc,
            Persist {
                update: &outcome.update,
                projection: &projection,
                actors: vec![user],
                agent_edit: None,
                client: client_id,
                editor: EditAuthor {
                    user_id: user,
                    agent: None,
                },
                client_key: None,
            },
        )
        .await?;
        seq = Some(written.seq);
        effects.push(LiveEffect::Update(outcome.update.clone()));
    }
    sqlx::query("UPDATE notes.agent_edit SET reverted_at = $2, reverted_by = $3 WHERE id = $1")
        .bind(edit)
        .bind(now)
        .bind(user)
        .execute(&mut ***tx)
        .await
        .map_err(unavailable)?;
    let payload = EditRevertedV1 {
        agent_edit_id: edit,
        reverted: i64::try_from(outcome.reverted.len()).unwrap_or(i64::MAX),
        conflicts: i64::try_from(conflicts.len()).unwrap_or(i64::MAX),
    };
    svc.emit_for_note(tx, cx.note, crate::events::EDIT_REVERTED, &payload, None)
        .await
        .map_err(|failure| unavailable(format!("{failure:?}")))?;
    Ok(Done {
        value: json!({
            "doc_version": seq.unwrap_or(cx.doc_seq),
            "reverted": payload.reverted,
            "conflicts": conflicts,
        }),
        effects,
        seq,
    })
}
