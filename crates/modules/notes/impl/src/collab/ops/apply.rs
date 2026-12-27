//! The write operations of the request framework (plan D13, H5): `apply_ops` (`:edit`) and
//! `append_child_page`.
//!
//! Both run in the document's actor on the leader, after everything clients wrote is saved. One
//! fenced transaction (document write barrier, request claim, re-authorization of the caller with
//! the note locked) holds the `doc_update` row, the agent's record, the "before" version, the
//! synchronous projection (`notes.projection`, the note's version, graph links) and the
//! `notes.note.edited` event. The live document changes only after `COMMIT` succeeded
//! ([`LiveEffect`]); an uncertain commit retires the actor (`OpCx::commit`).
//!
//! # For plan H3 (the `notes.edit` handler)
//!
//! `run_apply` is the part to reuse: it takes the operations, the attribution and returns the
//! response; the handler adds the ledger row before it, the proposal id to the record and the
//! approver as the transaction's actor. Document contents are never logged.

use std::fmt::Display;
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_core::actor::Actor;
use wrapt_core::principal::{PrincipalKind, Scope, ScopeLevel};
use wrapt_doc_format::ops::{Base, OpsContext, OpsOutcome};
use wrapt_doc_format::{Node, Projection, project, yjs};
use wrapt_notes_api::{AgentPolicy, EditAuthor, NoteEditedV1, VersionCreatedV1};
use yrs::updates::decoder::Decode;
use yrs::{Transact, Update};

pub(in crate::collab) mod handler;

use super::{LiveEffect, OpCx, OpError};
use crate::collab::leader::FencedTx;
use crate::edit::{RATE_LIMIT_PER_MINUTE, recent_operations};
use crate::page_sql::{self, Life, Which};
use crate::pages::effective_policy;
use crate::projection::{self, block_index_json, parse_block_index};
use crate::service::{Failure, Service};

/// How long a connected client sees the agent's synthetic awareness entry.
const AWARENESS_LIFETIME: Duration = Duration::from_secs(3);

/// The arguments of `apply_ops`.
pub(in crate::collab) struct ApplyArgs {
    pub(in crate::collab) ops: Vec<wrapt_doc_format::Op>,
    pub(in crate::collab) base_version: Option<i64>,
    pub(in crate::collab) idempotency_key: Option<String>,
    pub(in crate::collab) reason: Option<String>,
    /// The proposal this edit applies (the `notes.edit` handler), kept on the record.
    pub(in crate::collab) proposal: Option<Uuid>,
    /// The proposal's key (`PC-n`), kept in the record's summary.
    pub(in crate::collab) proposal_key: Option<String>,
}

fn unavailable(error: impl Display) -> OpError {
    tracing::warn!(%error, "an edit operation failed");
    OpError::Unavailable
}

fn failed(failure: Failure) -> OpError {
    match failure {
        Failure::Error(wrapt_notes_api::NotesError::NotFound) => OpError::NotFound,
        Failure::Error(wrapt_notes_api::NotesError::Forbidden) => OpError::Forbidden,
        Failure::Error(wrapt_notes_api::NotesError::IdempotencyKeyReused) => {
            OpError::IdempotencyKeyReused
        }
        other => unavailable(format!("{other:?}")),
    }
}

/// The caller context used for the MCP request ledger inside the leader transaction.
fn tool_context(cx: &OpCx) -> Result<wrapt_core::Ctx, OpError> {
    wrapt_core::Ctx::builder(
        cx.caller.actor().clone(),
        cx.caller.principal().clone(),
        cx.shared.deps.clock.clone(),
    )
    .build()
    .map_err(unavailable)
}

/// MCP edits deduplicate people and agents, including no-ops, before applying any operation.
pub(in crate::collab) async fn tool_edit(cx: &mut OpCx, args: Value) -> Result<Value, OpError> {
    let caller = tool_context(cx)?;
    let request = crate::tool_request::ToolRequest::new(&caller, "notes.edit", &args)
        .map_err(|e| failed(e.into()))?;
    let mut tx = cx.begin_as_caller(crate::roles::Need::Write).await?;
    let run = async {
        if let Some(value) = request.replay(&mut tx).await.map_err(failed)? {
            return Ok(Done {
                value,
                effects: Vec::new(),
                seq: None,
            });
        }
        let mut body = args.clone();
        if let Some(body) = body.as_object_mut() {
            body.remove("key");
        }
        let input: wrapt_notes_api::EditRequest =
            serde_json::from_value(body).map_err(|_| OpError::Refused {
                message: "invalid edit arguments".into(),
            })?;
        let ops = crate::edit::engine_ops(&input).map_err(|e| failed(e.into()))?;
        let who = who(cx)?;
        let done = run_apply(
            cx,
            &mut tx,
            &who,
            &ApplyArgs {
                ops,
                base_version: input.base_version,
                idempotency_key: None,
                reason: input.reason,
                proposal: None,
                proposal_key: None,
            },
        )
        .await?;
        request
            .record(&mut tx, &caller, &done.value)
            .await
            .map_err(failed)?;
        Ok::<_, OpError>(done)
    }
    .await;
    match run {
        Ok(done) => finish(cx, tx, done).await,
        Err(error) => {
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

/// The agent behind an operation.
struct AgentWho {
    /// `TH-1`.
    reference: String,
    /// What a connected editor sees next to the cursor.
    label: String,
}

/// Who writes: the accountable user and, for an agent, which one.
struct Who {
    user: Uuid,
    agent: Option<AgentWho>,
    /// The actor the record is attributed to (the caller's, or a proposal's proposer).
    actor: Actor,
}

/// The author of a proposal's edit: its proposer, whose accountable user is `accountable`.
fn proposer_who(proposer: &Actor, accountable: Uuid) -> Who {
    let agent = match proposer {
        Actor::Agent { agent, .. } => Some(AgentWho {
            reference: agent.reference.to_string(),
            label: format!("{} {}", agent.provider, agent.reference),
        }),
        _ => None,
    };
    Who {
        user: accountable,
        agent,
        actor: proposer.clone(),
    }
}

fn who(cx: &OpCx) -> Result<Who, OpError> {
    let principal = cx.caller.principal();
    let actor = cx.caller.actor();
    let user = principal.user_id.as_uuid();
    let from_actor = match actor {
        Actor::Agent { agent, .. } => Some((agent.reference.to_string(), agent.provider.clone())),
        _ => None,
    };
    if principal.kind != PrincipalKind::Agent
        && principal.agent.is_none()
        && principal.plugin_id.is_none()
        && from_actor.is_none()
    {
        return Ok(Who {
            user,
            agent: None,
            actor: actor.clone(),
        });
    }
    let reference = match (&principal.agent, &from_actor) {
        (Some(scope), _) => scope.subject.to_string(),
        (None, Some((reference, _))) => reference.clone(),
        (None, None) => {
            return Err(OpError::Refused {
                message: "an agent caller names no source".to_owned(),
            });
        }
    };
    let label = match &from_actor {
        Some((_, provider)) => format!("{provider} {reference}"),
        None => reference.clone(),
    };
    Ok(Who {
        user,
        agent: Some(AgentWho { reference, label }),
        actor: actor.clone(),
    })
}

/// What a finished operation hands back.
pub(super) struct Done {
    value: Value,
    effects: Vec<LiveEffect>,
    /// The document sequence after the operation, when it wrote one.
    seq: Option<i64>,
}

/// `apply_ops`: see the module documentation.
pub(in crate::collab) async fn apply_ops(cx: &mut OpCx, args: ApplyArgs) -> Result<Value, OpError> {
    let who = who(cx)?;
    let mut tx = cx.begin_as_caller(crate::roles::Need::Write).await?;
    match run_apply(cx, &mut tx, &who, &args).await {
        Ok(done) => finish(cx, tx, done).await,
        Err(error) => {
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

/// The page's effective agent policy at the moment of writing (note, nearest ancestor, space
/// default): `read_only` is forbidden and `review` is refused, so the shell falls back to a
/// person's review. Nothing has been written when this answers.
pub(super) async fn check_page_policy(
    tx: &mut FencedTx,
    principal: &wrapt_core::principal::Principal,
    note: Uuid,
) -> Result<(), OpError> {
    let loaded = page_sql::load(tx, principal, Which::Id(note), Life::Live, false)
        .await
        .map_err(failed)?
        .ok_or(OpError::NotFound)?;
    match effective_policy(&loaded).map_err(unavailable)? {
        AgentPolicy::Direct => Ok(()),
        AgentPolicy::ReadOnly => Err(OpError::Forbidden),
        AgentPolicy::Review => Err(OpError::Refused {
            message: "the page's agent policy holds this edit back for review".to_owned(),
        }),
    }
}

async fn finish(cx: &mut OpCx, mut tx: FencedTx, done: Done) -> Result<Value, OpError> {
    if let Err(error) = cx.record_result(&mut tx, &done.value).await {
        let _ = tx.rollback().await;
        return Err(error);
    }
    cx.commit(tx).await?;
    if let Some(seq) = done.seq {
        cx.doc_seq = cx.doc_seq.max(seq);
    }
    cx.effects.extend(done.effects);
    Ok(done.value)
}

async fn run_apply(
    cx: &OpCx,
    tx: &mut FencedTx,
    who: &Who,
    args: &ApplyArgs,
) -> Result<Done, OpError> {
    let note = cx.note;
    let principal = cx.caller.principal();
    let now = cx.shared.fence.clock().now();
    if let (Some(agent), Some(key)) = (&who.agent, &args.idempotency_key) {
        let recorded: Option<(Uuid, Value)> = sqlx::query_as(
            "SELECT id, summary FROM notes.agent_edit
             WHERE note_id = $1 AND source_ref = $2 AND idempotency_key = $3",
        )
        .bind(note)
        .bind(&agent.reference)
        .bind(key)
        .fetch_optional(&mut ***tx)
        .await
        .map_err(unavailable)?;
        if let Some((_, summary)) = recorded {
            return Ok(Done {
                value: summary["result"].clone(),
                effects: Vec::new(),
                seq: None,
            });
        }
    }
    if let Some(agent) = &who.agent {
        // The policies hold at the moment of writing, not only when the call was made.
        let scope = Scope::Module {
            module: wrapt_notes_api::MODULE
                .parse()
                .map_err(|_| OpError::Unavailable)?,
            level: ScopeLevel::Write,
        };
        match agent_write_policy(principal, scope) {
            WriteDecision::Apply => {}
            WriteDecision::Deny => return Err(OpError::Forbidden),
            WriteDecision::Gate(_) => {
                return Err(OpError::Refused {
                    message: "the agent's write policy holds this edit back for review".to_owned(),
                });
            }
        }
        check_page_policy(tx, principal, note).await?;
        check_source_budget(tx, &agent.reference, args.ops.len(), now).await?;
    }
    write_ops(cx, tx, who, args).await
}

/// Direct edits and automatic proposals share the lock, count and writing transaction.
async fn check_source_budget(
    tx: &mut FencedTx,
    source: &str,
    operations: usize,
    now: wrapt_core::time::Timestamp,
) -> Result<(), OpError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("notes.agent_rate:{source}"))
        .execute(&mut ***tx)
        .await
        .map_err(unavailable)?;
    let recent = recent_operations(tx, source, now)
        .await
        .map_err(unavailable)?;
    if recent + i64::try_from(operations).unwrap_or(i64::MAX) > RATE_LIMIT_PER_MINUTE {
        return Err(OpError::RateLimited);
    }
    Ok(())
}

/// Runs `ops` on a fork of the live document with the Yjs client id `client_id`: the engine's
/// outcome, or [`OpError::Ops`] when an operation does not resolve. Nothing is written.
pub(super) async fn compute_outcome(
    cx: &OpCx,
    tx: &mut FencedTx,
    ops: &[wrapt_doc_format::Op],
    base_version: Option<i64>,
    client_id: u64,
) -> Result<OpsOutcome, OpError> {
    let note = cx.note;
    let people_active = match cx.people_active {
        Some(active) => active,
        None => sqlx::query_scalar(
            "SELECT COALESCE(max(created_at) > now() - interval '60 seconds', false)
             FROM notes.doc_update WHERE note_id = $1 AND agent_edit_id IS NULL",
        )
        .bind(note)
        .fetch_one(&mut ***tx)
        .await
        .map_err(unavailable)?,
    };
    let base = match base_version {
        Some(version) => load_base(tx, note, version).await?,
        None => None,
    };
    let outcome = {
        let doc = cx.doc.clone();
        let ops = ops.to_vec();
        let ctx = OpsContext {
            client_id,
            base,
            people_active,
        };
        tokio::task::spawn_blocking(move || wrapt_doc_format::apply_ops(&doc, &ops, &ctx))
            .await
            .map_err(unavailable)?
            .map_err(|problems| OpError::Ops { problems })?
    };
    Ok(outcome)
}

/// The ops' computation and write, after the callers' own checks: the "before" version, the
/// update row, the record of an agent's edit, the projection and `notes.note.edited`.
async fn write_ops(
    cx: &OpCx,
    tx: &mut FencedTx,
    who: &Who,
    args: &ApplyArgs,
) -> Result<Done, OpError> {
    let now = cx.shared.fence.clock().now();
    let client_id = fresh_client_id();
    let outcome = compute_outcome(cx, tx, &args.ops, args.base_version, client_id).await?;
    let summary = json!({
        "changed": outcome.summary.changed,
        "inserted": outcome.summary.inserted,
        "deleted": outcome.summary.deleted,
    });
    if outcome.update.is_empty() {
        let value = json!({
            "doc_version": cx.doc_seq,
            "summary": summary,
            "changed_markdown": "",
            "agent_edit_id": null,
        });
        return Ok(Done {
            value,
            effects: Vec::new(),
            seq: None,
        });
    }

    let svc = Service::new(cx.shared.deps.clone());
    let projection = projected_after(cx, &outcome.update).await?;
    let edit_id = who.agent.as_ref().map(|_| Uuid::now_v7());
    if let Some(agent) = &who.agent {
        write_before_version(cx, tx, &svc, who, agent, now).await?;
    }
    let editor = EditAuthor {
        user_id: who.user,
        agent: who.agent.as_ref().map(|a| a.reference.clone()),
    };
    let written = persist(
        cx,
        tx,
        &svc,
        Persist {
            update: &outcome.update,
            projection: &projection,
            actors: vec![who.user],
            agent_edit: edit_id,
            client: client_id,
            editor,
            client_key: args
                .idempotency_key
                .as_deref()
                .filter(|_| who.agent.is_some()),
        },
    )
    .await?;
    let value = json!({
        "doc_version": written.seq,
        "summary": summary,
        "changed_markdown": outcome.changed_markdown,
        "agent_edit_id": edit_id,
    });
    if let (Some(agent), Some(id)) = (&who.agent, edit_id) {
        record_edit(
            cx,
            tx,
            who,
            agent,
            id,
            args,
            &outcome,
            &summary,
            &value,
            written.seq,
            now,
        )
        .await?;
    }
    let mut effects = vec![LiveEffect::Update(outcome.update)];
    if let Some(agent) = &who.agent {
        effects.push(LiveEffect::Awareness {
            client: client_id,
            json: json!({"user": {
                "id": who.user,
                "name": agent.label,
                "agent": {"ref": agent.reference},
            }})
            .to_string(),
            lifetime: AWARENESS_LIFETIME,
        });
    }
    Ok(Done {
        value,
        effects,
        seq: Some(written.seq),
    })
}

/// A fresh 32-bit Yjs client id (documents use 32-bit ids).
fn fresh_client_id() -> u64 {
    let random = Uuid::now_v7().as_u128() & 0xFFFF_FFFF;
    u64::try_from(random).unwrap_or(1).max(1)
}

/// The base of `replace_all` and of block id hints: the stored Markdown and block index of the
/// projection `version`, when history still has it.
async fn load_base(tx: &mut FencedTx, note: Uuid, version: i64) -> Result<Option<Base>, OpError> {
    let row = sqlx::query(
        "SELECT markdown, block_index FROM notes.projection_history
         WHERE note_id = $1 AND doc_seq = $2",
    )
    .bind(note)
    .bind(version)
    .fetch_optional(&mut ***tx)
    .await
    .map_err(unavailable)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let packed: Vec<u8> = row.try_get("markdown").map_err(unavailable)?;
    let index: Value = row.try_get("block_index").map_err(unavailable)?;
    let markdown = zstd::decode_all(packed.as_slice())
        .map_err(unavailable)
        .and_then(|bytes| String::from_utf8(bytes).map_err(unavailable))?;
    Ok(Some(Base {
        markdown,
        block_index: parse_block_index(&index),
    }))
}

/// The projection of the document after `update`, computed on a fork (the live document changes
/// only after the commit).
async fn projected_after(cx: &OpCx, update: &[u8]) -> Result<Projection, OpError> {
    let doc = cx.doc.clone();
    let update = update.to_vec();
    tokio::task::spawn_blocking(move || {
        let fork = yjs::fork(&doc, None).map_err(|e| e.to_string())?;
        let decoded = Update::decode_v1(&update).map_err(|e| e.to_string())?;
        fork.transact_mut()
            .apply_update(decoded)
            .map_err(|e| e.to_string())?;
        Ok::<Projection, String>(project(&yjs::read_doc(&fork)))
    })
    .await
    .map_err(unavailable)?
    .map_err(unavailable)
}

/// The state before an agent's edit, once per agent source and page in 10 minutes (NTS-FR-50).
async fn write_before_version(
    cx: &OpCx,
    tx: &mut FencedTx,
    svc: &Service,
    who: &Who,
    agent: &AgentWho,
    now: wrapt_core::time::Timestamp,
) -> Result<(), OpError> {
    let authors = json!([{"user_id": who.user, "agent": agent.reference}]);
    let due: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM notes.version
         WHERE note_id = $1 AND kind = 'agent_before' AND authors @> $2
           AND created_at > $3 - interval '10 minutes')",
    )
    .bind(cx.note)
    .bind(&authors)
    .bind(now)
    .fetch_one(&mut ***tx)
    .await
    .map_err(unavailable)?;
    if !due {
        return Ok(());
    }
    let state = zstd::encode_all(yjs::encode_state(&cx.doc).as_slice(), 3).map_err(unavailable)?;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO notes.version (id, note_id, kind, doc_seq, state, authors, created_at, created_by)
         VALUES ($1, $2, 'agent_before', $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(cx.note)
    .bind(cx.doc_seq)
    .bind(state)
    .bind(&authors)
    .bind(now)
    .bind(who.user)
    .execute(&mut ***tx)
    .await
    .map_err(unavailable)?;
    let payload = VersionCreatedV1 {
        version_id: id,
        kind: "agent_before".to_owned(),
        doc_seq: cx.doc_seq,
    };
    svc.emit_for_note(tx, cx.note, "notes.version.created", &payload, None)
        .await
        .map_err(failed)
}

/// The record of an agent edit, for idempotent replay and revert (plan D13, D15). `before`
/// holds the `Vec<BlockRecord>` of the engine (kind, Yjs identity, the block before, the hash
/// after), which `wrapt_doc_format::revert` reads.
#[allow(clippy::too_many_arguments)]
async fn record_edit(
    cx: &OpCx,
    tx: &mut FencedTx,
    who: &Who,
    agent: &AgentWho,
    id: Uuid,
    args: &ApplyArgs,
    outcome: &OpsOutcome,
    summary: &Value,
    result: &Value,
    seq_after: i64,
    now: wrapt_core::time::Timestamp,
) -> Result<(), OpError> {
    let ops = serde_json::to_value(&args.ops).map_err(unavailable)?;
    let before = serde_json::to_value(&outcome.records).map_err(unavailable)?;
    let mut after_hashes = serde_json::Map::new();
    let mut inserted = Vec::new();
    for record in &outcome.records {
        let yid = format!("{}:{}", record.yid.client, record.yid.clock);
        if let Some(hash) = &record.after_hash {
            after_hashes.insert(yid.clone(), Value::String(hash.clone()));
        }
        if record.kind == wrapt_doc_format::ops::RecordKind::Inserted {
            inserted.push(yid);
        }
    }
    let mut stored = summary.clone();
    stored["result"] = result.clone();
    if let Some(reason) = &args.reason {
        stored["reason"] = Value::String(reason.clone());
    }
    if let Some(key) = &args.proposal_key {
        stored["proposal_key"] = Value::String(key.clone());
    }
    if args.proposal.is_some()
        && crate::edit::agent_source(cx.caller.principal(), cx.caller.actor()).is_none()
    {
        stored["human_approved"] = Value::Bool(true);
    }
    let actor = serde_json::to_value(&who.actor).map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO notes.agent_edit
            (id, note_id, actor, source_ref, proposal_id, idempotency_key, ops, before,
             after_hashes, inserted, doc_seq_before, doc_seq_after, summary, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(id)
    .bind(cx.note)
    .bind(actor)
    .bind(&agent.reference)
    .bind(args.proposal)
    .bind(args.idempotency_key.as_deref())
    .bind(ops)
    .bind(before)
    .bind(Value::Object(after_hashes))
    .bind(&inserted)
    .bind(cx.doc_seq)
    .bind(seq_after)
    .bind(stored)
    .bind(now)
    .execute(&mut ***tx)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// What a change writes besides its domain records.
struct Persist<'a> {
    update: &'a [u8],
    projection: &'a Projection,
    /// The users the update's row names.
    actors: Vec<Uuid>,
    agent_edit: Option<Uuid>,
    /// The Yjs client id the update was made with.
    client: u64,
    /// The one who wrote, for the event's `authors`.
    editor: EditAuthor,
    client_key: Option<&'a str>,
}

struct Written {
    seq: i64,
}

/// The shared tail of a document change: the update row, the projection, the links, the page's
/// editor stamp and `notes.note.edited` (authors: the editor plus the people whose flushed rows
/// the projection had not covered yet).
async fn persist(
    cx: &OpCx,
    tx: &mut FencedTx,
    svc: &Service,
    p: Persist<'_>,
) -> Result<Written, OpError> {
    let note = cx.note;
    let now = cx.shared.fence.clock().now();
    let stored: Option<(i64, Value)> = sqlx::query_as(
        "SELECT doc_seq, block_index FROM notes.projection WHERE note_id = $1 FOR UPDATE",
    )
    .bind(note)
    .fetch_optional(&mut ***tx)
    .await
    .map_err(unavailable)?;
    let (previous, old_index) = stored.unwrap_or((0, Value::Array(Vec::new())));
    let seq: i64 = sqlx::query_scalar(
        "INSERT INTO notes.doc_update (note_id, update, actor_ids, agent_edit_id, created_at)
         VALUES ($1, $2, $3, $4, $5) RETURNING seq",
    )
    .bind(note)
    .bind(p.update)
    .bind(&p.actors)
    .bind(p.agent_edit)
    .bind(now)
    .fetch_one(&mut ***tx)
    .await
    .map_err(unavailable)?;
    if let (Ok(client), Some(actor)) = (i64::try_from(p.client), p.actors.first()) {
        sqlx::query(
            "INSERT INTO notes.doc_client (note_id, client_id, actor_id, seen_at)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (note_id, client_id)
             DO UPDATE SET actor_id = EXCLUDED.actor_id, seen_at = EXCLUDED.seen_at",
        )
        .bind(note)
        .bind(client)
        .bind(actor)
        .bind(now)
        .execute(&mut ***tx)
        .await
        .map_err(unavailable)?;
    }
    projection::publish_projected(tx, note, seq, p.projection, now)
        .await
        .map_err(unavailable)?;
    svc.sync_refs(tx, note, p.projection)
        .await
        .map_err(failed)?;
    let via = serde_json::to_value(cx.caller.actor()).map_err(unavailable)?;
    sqlx::query("UPDATE notes.note SET updated_by = $2, updated_via = $3 WHERE id = $1")
        .bind(note)
        .bind(cx.caller.principal().user_id.as_uuid())
        .bind(via)
        .execute(&mut ***tx)
        .await
        .map_err(unavailable)?;
    let people: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT a FROM notes.doc_update u, unnest(u.actor_ids) AS a
         WHERE u.note_id = $1 AND u.seq > $2 AND u.seq < $3 AND u.agent_edit_id IS NULL
         ORDER BY a",
    )
    .bind(note)
    .bind(previous)
    .bind(seq)
    .fetch_all(&mut ***tx)
    .await
    .map_err(unavailable)?;
    let mut authors = vec![p.editor.clone()];
    for user_id in people {
        let author = EditAuthor {
            user_id,
            agent: None,
        };
        if !authors.contains(&author) {
            authors.push(author);
        }
    }
    let payload = NoteEditedV1 {
        authors,
        blocks_changed: crate::project::blocks_changed(
            &old_index,
            &Value::Array(block_index_json(p.projection)),
        ),
        doc_version: seq,
        agent_edit_id: p.agent_edit,
    };
    svc.emit_edited(tx, note, &payload, p.client_key)
        .await
        .map_err(failed)?;
    Ok(Written { seq })
}

/// `append_child_page`: adds the `childPage` block of `child` (`N-n`) at the end of the document
/// as the caller (the system), unless one for it exists (plan H5; ADR-0033 "Child page link").
pub(in crate::collab) async fn append_child_page(
    cx: &mut OpCx,
    child: &str,
) -> Result<Value, OpError> {
    let who = who(cx)?;
    let mut tx = cx.begin_as_caller(crate::roles::Need::Write).await?;
    match run_append_child(cx, &mut tx, &who, child).await {
        Ok(done) => finish(cx, tx, done).await,
        Err(error) => {
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

fn has_child_block(node: &Node, child: &str) -> bool {
    (node.r#type == "childPage" && node.attrs.get("note_id").and_then(Value::as_str) == Some(child))
        || node.content.iter().any(|n| has_child_block(n, child))
}

async fn run_append_child(
    cx: &OpCx,
    tx: &mut FencedTx,
    who: &Who,
    child: &str,
) -> Result<Done, OpError> {
    let number = child
        .strip_prefix("N-")
        .and_then(|n| n.parse::<i64>().ok())
        .ok_or_else(|| OpError::Refused {
            message: "not the key of a page".to_owned(),
        })?;
    let live: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM notes.note WHERE number = $1 AND deleted_at IS NULL")
            .bind(number)
            .fetch_optional(&mut ***tx)
            .await
            .map_err(unavailable)?;
    let tail = |appended: bool| Done {
        value: json!({ "appended": appended }),
        effects: Vec::new(),
        seq: None,
    };
    if live.is_none() || has_child_block(&yjs::read_doc(&cx.doc), child) {
        return Ok(tail(false));
    }
    let mut block = Node::new("childPage");
    block
        .attrs
        .insert("note_id".to_owned(), Value::String(child.to_owned()));
    let mut doc = Node::with_content("doc", vec![block]);
    wrapt_doc_format::ensure_ids(&mut doc);
    let client_id = fresh_client_id();
    let update = yjs::diff_update(&cx.doc, Some(client_id), |txn, fragment| {
        yjs::write(txn, fragment, &doc);
    })
    .map_err(unavailable)?;
    let svc = Service::new(cx.shared.deps.clone());
    let projection = projected_after(cx, &update).await?;
    let written = persist(
        cx,
        tx,
        &svc,
        Persist {
            update: &update,
            projection: &projection,
            actors: vec![who.user],
            agent_edit: None,
            client: client_id,
            editor: EditAuthor {
                user_id: who.user,
                agent: None,
            },
            client_key: None,
        },
    )
    .await?;
    Ok(Done {
        value: json!({ "appended": true }),
        effects: vec![LiveEffect::Update(update)],
        seq: Some(written.seq),
    })
}
