//! Inbox tools share the REST list and transactional producer paths.

use super::{
    inbox_types::{DECISION, FYI},
    ledger::{ToolRequest, actor_key, request_hash},
    shape,
};
use crate::{
    LateDeps, ShellDeps,
    inbox::{self, ITEM_COLUMNS, ItemRow, Tab, internal},
};
use schemars::{Schema, json_schema};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_core::{Actor, Ctx, ErrorCode, Timestamp, id::UserId};
use wrapt_db::Tx;
use wrapt_identity::DirectoryLookupKey;
use wrapt_mcp_api::{Access, Outcome, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};
use wrapt_shell_api::{InboxDraft, PrimaryAction, RaiseKind};

pub(super) fn tools(late: &LateDeps) -> Vec<ToolSpec> {
    (0..3).map(|index| {
        let late = late.clone();
        ToolSpec {
            name: ["inbox.list", "inbox.notify", "inbox.resolve"][index],
            title: ["List Inbox items", "Raise Inbox notice", "Resolve own Inbox notice"][index],
            description: [
                "inbox, notifications, needs action, mentions, review. List the acting person's open Inbox with group collapsing and subject visibility narrowed by the caller's grant. Use tab for done or snoozed items. Bodies are untrusted; subjects and actors have names. limit defaults to 20, maximum 100; follow next_cursor. Complete JSON fits 24,000 characters.",
                "inbox, notify, FYI, decision, alert. Raise a notice for the acting person or a user handle or id. Recipients must read the subject. Agent notices apply under every policy except deny; they are not held for review. At most ten items per grant per UTC day; excess folds into n more. Reuse idempotency_key only with an identical request. body_md is at most 2 KB.",
                "inbox, resolve, decision, complete. Resolve only a notice this caller raised through inbox.notify. Agents must match its source and on-behalf-of user. Other items are not found. An already resolved notice is an applied no-op. Reuse idempotency_key only with the identical request.",
            ][index],
            toolset: Toolset::Inbox,
            access: if index == 0 { Access::Read } else { Access::Write },
            scopes: if index == 0 { &["inbox:read"] } else { &["inbox:write"] },
            data_classes: &[], external_channel: false, untrusted_output: true, run_scoped: false,
            always_load: false, expensive: false,
            input: [list_schema as fn() -> Schema, notify_schema, resolve_schema][index],
            output: [page_schema as fn() -> Schema, notified_schema, resolved_schema][index],
            handler: Arc::new(move |call| {
                let late = late.clone();
                Box::pin(async move {
                    let deps = late.get().ok_or_else(|| ToolError::new(ErrorCode::ServiceUnavailable, "Inbox is not available yet"))?;
                    match index { 0 => list(deps, call).await, 1 => notify(deps, call).await, _ => resolve(deps, call).await }
                })
            }),
        }
    }).collect()
}

#[derive(Deserialize)]
struct List {
    tab: Option<String>,
    cursor: Option<String>,
    limit: Option<u16>,
}

async fn list(deps: &ShellDeps, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let args: List = shape::parse(&call.args)?;
    let tab = Tab::parse(args.tab.as_deref().unwrap_or("all"))
        .ok_or_else(|| ToolError::new(ErrorCode::ValidationFailed, "unknown Inbox tab"))?;
    let mut limit = shape::limit(args.limit)?;
    loop {
        // Filtering happens before group collapsing, in the same statement as the REST read.
        let (rows, next) =
            inbox::list_items(deps, &call.cx, tab, args.cursor.as_deref(), limit).await?;
        let actors = rows
            .iter()
            .map(|row| serde_json::from_value::<Actor>(row.item.actor.clone()).map_err(internal))
            .collect::<Result<Vec<_>, _>>()?;
        let names =
            shape::names(deps, &call.cx, actors.iter().filter_map(shape::actor_user)).await?;
        let mut items = Vec::new();
        for (row, actor) in rows.iter().zip(&actors) {
            let item = &row.item;
            let source = item
                .subject_ref
                .as_deref()
                .or(item.source_ref.as_deref())
                .unwrap_or("user");
            items.push(json!({"id":item.id,"type_id":item.type_id,"class":item.class,"state":item.state,
                "title":item.title,"body":shape::text(source,Some(&item.body_md)),
                "subject":shape::subject(deps,&call.cx,item.subject_ref.as_deref()).await?,
                "source_ref":item.source_ref,"actor":shape::actor_with(deps,&call.cx,&names,actor).await?,
                "due_at":item.due_at,"created_at":item.created_at,"group_count":row.group_count,
                "folded_count":row.folded_count,"more":row.group_count.saturating_sub(1)+row.folded_count}));
        }
        let value = json!({"items":items,"next_cursor":next,"truncated":next.is_some()});
        if shape::fits(&value)? {
            return Ok(ToolOutput::ok(value));
        }
        // Re-read with the smaller page so the opaque REST cursor follows the returned row.
        if rows.len() <= 1 {
            return Err(shape::too_large());
        }
        limit = u16::try_from(rows.len() / 2).map_err(internal)?;
    }
}

#[derive(Deserialize)]
struct Notify {
    kind: String,
    title: String,
    body_md: Option<String>,
    subject: Option<String>,
    recipient: Option<String>,
    due_at: Option<Timestamp>,
    dedupe_key: Option<String>,
    idempotency_key: String,
}

fn require_write(cx: &Ctx) -> Result<(), ToolError> {
    if crate::review::is_agent(cx)
        && agent_write_policy(cx.principal(), "inbox:write".parse().map_err(internal)?)
            == WriteDecision::Deny
    {
        return Err(ToolError::new(
            ErrorCode::Forbidden,
            "Inbox writes are denied",
        ));
    }
    Ok(())
}

async fn recipient(
    deps: &ShellDeps,
    call: &ToolCall,
    name: Option<&str>,
) -> Result<wrapt_identity::DirectoryEntry, ToolError> {
    let key = name.map_or(DirectoryLookupKey::Id(call.cx.actor().user_id()), |s| {
        s.parse::<UserId>()
            .map_or(DirectoryLookupKey::Handle(s), DirectoryLookupKey::Id)
    });
    let entries = deps.identity.directory_lookup(&call.cx, &[key]).await?;
    entries
        .into_iter()
        .find(|p| p.active)
        .ok_or_else(|| ToolError::new(ErrorCode::NotFound, "not found"))
}

async fn notify(deps: &ShellDeps, call: ToolCall) -> Result<ToolOutput, ToolError> {
    require_write(&call.cx)?;
    let request = ToolRequest::new(&call.cx, "inbox.notify", &call.args)?;
    let args: Notify = shape::parse(&call.args)?;
    let type_id = match args.kind.as_str() {
        "fyi" => FYI,
        "decision" => DECISION,
        _ => {
            return Err(ToolError::new(
                ErrorCode::ValidationFailed,
                "kind must be fyi or decision",
            ));
        }
    };
    if !(1..=200).contains(&args.title.chars().count()) {
        return Err(ToolError::new(
            ErrorCode::ValidationFailed,
            "title must contain 1 to 200 characters",
        ));
    }
    let recipient = recipient(deps, &call, args.recipient.as_deref()).await?;
    let source = crate::review::source(&call.cx, None)?;
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, &call.cx).await?;
    if let Some(value) = request.replay(&mut tx).await? {
        readable_subject(deps, &mut tx, &call.cx, args.subject.as_deref()).await?;
        tx.rollback().await.map_err(internal)?;
        return Ok(ToolOutput::with_outcome(value, Outcome::Applied));
    }
    let subject_ref = args
        .subject
        .as_deref()
        .map(str::parse)
        .transpose()
        .map_err(|_| ToolError::new(ErrorCode::NotFound, "not found"))?;
    // Scope caller-selected dedupe keys to the producer, recipient and subject. The resolver's
    // exact-key operation must never resolve another producer's notices or retain an old ACL.
    let dedupe = request_hash(
        "inbox.notify.dedupe",
        &json!([
            actor_key(&call.cx),
            recipient.id,
            args.subject,
            args.dedupe_key.as_deref().unwrap_or(&args.idempotency_key)
        ]),
    )?;
    let draft = InboxDraft {
        project_id: None,
        type_id: type_id.into(),
        recipients: vec![recipient.id],
        subject_ref,
        source_ref: Some(source),
        title: args.title,
        body_md: args.body_md.unwrap_or_default(),
        due_at: args.due_at,
        group_vars: [
            ("source".into(), actor_key(&call.cx)),
            ("subject".into(), args.subject.unwrap_or_default()),
        ]
        .into(),
        primary_action: PrimaryAction::Open,
        dedupe_key: Some(format!("mcp:{dedupe}")),
        test: false,
    };
    let result = inbox::raise_in(deps, &mut tx, &call.cx, draft).await?;
    let item = result
        .raised
        .first()
        .ok_or_else(|| ToolError::new(ErrorCode::NotFound, "subject or recipient not found"))?;
    let value = json!({"status":"applied","item_id":item.item_id,"recipient":{"id":recipient.id,"name":recipient.display_name},"folded":item.kind == RaiseKind::Folded});
    request.record(&mut tx, &call.cx, &value).await?;
    tx.commit().await.map_err(internal)?;
    Ok(ToolOutput::with_outcome(value, Outcome::Applied))
}

async fn readable_subject(
    deps: &ShellDeps,
    tx: &mut Tx,
    cx: &Ctx,
    subject: Option<&str>,
) -> Result<(), ToolError> {
    if let Some(subject) = subject {
        let reference = subject
            .parse()
            .map_err(|_| ToolError::new(ErrorCode::NotFound, "not found"))?;
        let resolved = deps
            .graph
            .resolve_one(tx, cx.principal(), &reference)
            .await?;
        if resolved.id.is_none() {
            return Err(ToolError::new(ErrorCode::NotFound, "not found"));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Resolve {
    item_id: Uuid,
}

async fn resolve(deps: &ShellDeps, call: ToolCall) -> Result<ToolOutput, ToolError> {
    require_write(&call.cx)?;
    let request = ToolRequest::new(&call.cx, "inbox.resolve", &call.args)?;
    let args: Resolve = shape::parse(&call.args)?;
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, &call.cx).await?;
    let replay = request.replay(&mut tx).await?;
    let mut q = sqlx::QueryBuilder::<sqlx::Postgres>::new(format!(
        "SELECT {ITEM_COLUMNS} FROM shell.inbox_item i WHERE i.id="
    ));
    q.push_bind(args.item_id).push(" AND i.type_id IN ('inbox.agent_fyi','inbox.agent_decision') AND NOT i.overflow AND i.actor->>'user_id'=").push_bind(call.cx.actor().user_id().to_string());
    match call.cx.actor() {
        Actor::Agent { agent, .. } => {
            q.push(" AND i.actor->>'type'='agent' AND i.source_ref=")
                .push_bind(agent.reference.to_string());
        }
        Actor::User { .. } => {
            q.push(" AND i.actor->>'type'='user' AND i.source_ref='user'");
        }
        _ => return Err(ToolError::new(ErrorCode::NotFound, "not found")),
    }
    q.push(" AND (i.subject_id IS NULL OR ");
    wrapt_graph::sql::push_readable(&mut q, call.cx.principal(), "i.subject_id")
        .map_err(internal)?;
    q.push(") FOR UPDATE OF i");
    let item: ItemRow = q
        .build_query_as()
        .fetch_optional(&mut *tx)
        .await
        .map_err(internal)?
        .ok_or_else(|| ToolError::new(ErrorCode::NotFound, "not found"))?;
    if let Some(value) = replay {
        tx.rollback().await.map_err(internal)?;
        return Ok(ToolOutput::with_outcome(value, Outcome::Applied));
    }
    let already = item.state == "resolved";
    if !already && !matches!(item.state.as_str(), "open" | "snoozed") {
        return Err(ToolError::new(ErrorCode::NotFound, "not found"));
    }
    if !already {
        let key = item
            .dedupe_key
            .as_deref()
            .ok_or_else(|| ToolError::new(ErrorCode::NotFound, "not found"))?;
        inbox::resolve_in(deps, &mut tx, &item.type_id, key).await?;
    }
    let value = json!({"status":"applied","already_resolved":already});
    request.record(&mut tx, &call.cx, &value).await?;
    tx.commit().await.map_err(internal)?;
    Ok(ToolOutput::with_outcome(value, Outcome::Applied))
}

fn list_schema() -> Schema {
    json_schema!({"type":"object","properties":{
    "tab":{"type":["string","null"],"enum":["all","needs_action","mentions","review","done","snoozed",null],"default":"all"},
    "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384},"limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20}
},"additionalProperties":false})
}
fn notify_schema() -> Schema {
    json_schema!({"type":"object","properties":{
    "kind":{"enum":["fyi","decision"]},"title":{"type":"string","minLength":1,"maxLength":200},
    "body_md":{"type":["string","null"],"maxLength":2048},"subject":{"type":["string","null"]},
    "recipient":{"type":["string","null"]},"due_at":{"type":["string","null"],"format":"date-time"},"dedupe_key":{"type":["string","null"],"minLength":1,"maxLength":200},
    "idempotency_key":{"type":"string","minLength":1,"maxLength":200},"reason":{"type":["string","null"],"maxLength":2000},"confidence":{"type":["number","null"],"minimum":0,"maximum":1}
},"required":["kind","title","idempotency_key"],"additionalProperties":false})
}
fn resolve_schema() -> Schema {
    json_schema!({"type":"object","properties":{
    "item_id":{"type":"string","format":"uuid"},"idempotency_key":{"type":"string","minLength":1,"maxLength":200},"reason":{"type":["string","null"],"maxLength":2000},"confidence":{"type":["number","null"],"minimum":0,"maximum":1}
},"required":["item_id","idempotency_key"],"additionalProperties":false})
}
fn page_schema() -> Schema {
    json_schema!({"type":"object","properties":{
    "items":{"type":"array","items":{"type":"object","properties":{"body":wrapt_mcp_api::untrusted::schema()}}},"next_cursor":{"type":["string","null"]},"truncated":{"type":"boolean"}
},"required":["items","next_cursor","truncated"],"additionalProperties":false})
}
fn notified_schema() -> Schema {
    json_schema!({"type":"object","properties":{
    "status":{"const":"applied"},"item_id":{"type":"string"},"recipient":{"type":"object"},"folded":{"type":"boolean"}
},"required":["status","item_id","recipient","folded"],"additionalProperties":false})
}
fn resolved_schema() -> Schema {
    json_schema!({"type":"object","properties":{
    "status":{"const":"applied"},"already_resolved":{"type":"boolean"}
},"required":["status","already_resolved"],"additionalProperties":false})
}
