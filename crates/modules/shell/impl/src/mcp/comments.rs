//! Comment tools call the REST service and measure the whole serialized result before paging.

use super::ledger::ToolRequest;
use crate::{
    ShellDeps,
    comments::{MAX_BODY_BYTES, Store, comment_cursor},
    inbox::internal,
};
use schemars::{Schema, json_schema};
use serde::Deserialize;
use serde_json::{Value, json};
use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_core::{
    Actor, ErrorCode,
    principal::{PolicyMode, PrincipalKind},
};
use wrapt_db::Tx;
use wrapt_mcp_api::{Outcome, ToolCall, ToolError, ToolOutput, untrusted};
use wrapt_shell_api::{Comment, NewComment};

const BUDGET: usize = 24_000;

#[derive(Deserialize)]
struct List {
    subject: String,
    cursor: Option<String>,
    limit: Option<u32>,
}

fn parse<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, ToolError> {
    serde_json::from_value(args)
        .map_err(|_| ToolError::new(ErrorCode::ValidationFailed, "invalid comment arguments"))
}

async fn shape(deps: &ShellDeps, call: &ToolCall, comment: &Comment) -> Result<Value, ToolError> {
    let user = deps.identity.user(comment.author_user_id).await?;
    let person = json!({"id":comment.author_user_id,"name":user.map(|u| u.display_name)});
    let author = match comment
        .author_via
        .as_ref()
        .and_then(|v| serde_json::from_value::<Actor>(v.clone()).ok())
    {
        Some(Actor::Agent { agent, .. }) => {
            let mut tx = Tx::begin(&deps.db, crate::SCHEMA, &call.cx).await?;
            let source = deps
                .graph
                .resolve_one(&mut tx, call.cx.principal(), &agent.reference)
                .await?;
            tx.rollback().await.map_err(internal)?;
            json!({"kind":"agent","id":agent.reference.to_string(),"ref":agent.reference.to_string(),"name":source.title,"on_behalf_of":person})
        }
        _ => json!({"kind":"user","id":person["id"],"name":person["name"]}),
    };
    Ok(
        json!({"id":comment.id,"author":author,"created_at":comment.created_at,"edited_at":comment.edited_at,
        "deleted_at":comment.deleted_at,"anchor":comment.anchor,"resolved":comment.resolved_at.is_some(),
        "resolved_at":comment.resolved_at,"parent_id":comment.parent_id,
        "thread_id":comment.parent_id.unwrap_or(comment.id),"body":untrusted::untrusted(&comment.subject_ref.to_string(),&comment.body_md)}),
    )
}

pub(super) async fn list(deps: &ShellDeps, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: List = parse(call.args.clone())?;
    let subject = input
        .subject
        .parse()
        .map_err(|_| ToolError::new(ErrorCode::NotFound, "not found"))?;
    let limit = input.limit.unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return Err(ToolError::new(
            ErrorCode::ValidationFailed,
            "limit must be 1 to 100",
        ));
    }
    let page = Store { deps: deps.clone() }
        .list_comments(&call.cx, &subject, input.cursor.as_deref(), limit)
        .await?;
    let mut items = Vec::new();
    for comment in &page.comments {
        items.push(shape(deps, &call, comment).await?);
    }
    let mut next = page.next;
    loop {
        let value = json!({"comments":items,"next_cursor":next,"truncated":next.is_some()});
        if serde_json::to_string(&value)
            .map_err(internal)?
            .chars()
            .count()
            <= BUDGET
        {
            return Ok(ToolOutput::ok(value));
        }
        items.pop();
        let Some(last) = items
            .len()
            .checked_sub(1)
            .and_then(|i| page.comments.get(i))
        else {
            return Err(ToolError::new(
                ErrorCode::PayloadTooLarge,
                "one comment exceeds the 24,000-character result budget",
            ));
        };
        next = Some(comment_cursor(last));
    }
}

pub(super) async fn create(deps: &ShellDeps, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let request = ToolRequest::new(&call.cx, "comments.create", &call.args)?;
    let is_agent = call.cx.principal().kind == PrincipalKind::Agent
        || matches!(call.cx.actor(), Actor::Agent { .. });
    let policy = if is_agent {
        agent_write_policy(
            call.cx.principal(),
            "comments:write".parse().map_err(internal)?,
        )
    } else {
        WriteDecision::Apply
    };
    match policy {
        WriteDecision::Deny => {
            return Err(ToolError::new(
                ErrorCode::Forbidden,
                "comment writes are denied",
            ));
        }
        WriteDecision::Gate(PolicyMode::RecordOnly) => {
            return Ok(ToolOutput::with_outcome(
                json!({"status":"recorded"}),
                Outcome::Recorded,
            ));
        }
        WriteDecision::Gate(_) => return Err(ToolError::new(
            ErrorCode::Forbidden,
            "comment writes require a direct policy",
        )
        .with_hint(
            "comments by agents under a review policy are not supported; ask a person to post it",
        )),
        WriteDecision::Apply => {}
    }
    let mut body = call.args.clone();
    if let Some(object) = body.as_object_mut() {
        for field in ["idempotency_key", "reason", "confidence"] {
            object.remove(field);
        }
    }
    let new: NewComment = parse(body)?;
    let store = Store { deps: deps.clone() };
    // Before the transaction: the lookups take connections of their own.
    let prepared = store.prepare_create(&call.cx, &new).await?;
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, &call.cx).await?;
    if let Some(value) = request.replay(&mut tx).await? {
        // Like a REST replay, a stored result still requires a readable subject today.
        store
            .resolve(&mut tx, call.cx.principal(), &new.subject)
            .await?;
        tx.rollback().await.map_err(internal)?;
        return Ok(ToolOutput::with_outcome(value, Outcome::Applied));
    }
    let comment = store
        .create_comment_in(
            &mut tx,
            &call.cx,
            new,
            prepared,
            call.args["idempotency_key"].as_str(),
        )
        .await?;
    let value = json!({"status":"applied","comment_id":comment.id,"subject":comment.subject_ref,"created_at":comment.created_at});
    request.record(&mut tx, &call.cx, &value).await?;
    tx.commit().await.map_err(internal)?;
    Ok(ToolOutput::with_outcome(value, Outcome::Applied))
}

pub(super) fn list_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "subject":{"type":"string","minLength":1},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20}
    },"required":["subject"],"additionalProperties":false})
}

pub(super) fn create_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "subject":{"type":"string","minLength":1},"body_md":{"type":"string","minLength":1,"maxLength":MAX_BODY_BYTES},
        "parent_id":{"type":["string","null"],"format":"uuid"},
        "anchor":{"description":"Where in the subject a new thread attaches: {item: \"<item id>\"} (1 to 32 letters, digits, _ or -) or a point {x, y}. Not for replies.",
            "oneOf":[{"type":"object","properties":{"item":{"type":"string","pattern":"^[A-Za-z0-9_-]{1,32}$"}},"required":["item"],"additionalProperties":false},
            {"type":"object","properties":{"x":{"type":"number"},"y":{"type":"number"}},"required":["x","y"],"additionalProperties":false},
            {"type":"null"}]},
        "idempotency_key":{"type":"string","minLength":1,"maxLength":200},
        "reason":{"type":["string","null"],"maxLength":2000},"confidence":{"type":["number","null"],"minimum":0,"maximum":1}
    },"required":["subject","body_md","idempotency_key"],"additionalProperties":false})
}

pub(super) fn page_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "comments":{"type":"array","items":{"type":"object","properties":{"body":untrusted::schema(),
            "anchor":{"description":"{item}, a point {x, y}, or null","type":["object","null"]},"resolved":{"type":"boolean"},"resolved_at":{"type":["string","null"]}},"required":["id","author","created_at","edited_at","resolved","thread_id","parent_id","body"]}},
        "next_cursor":{"type":["string","null"]},"truncated":{"type":"boolean"}
    },"required":["comments","next_cursor","truncated"],"additionalProperties":false})
}

pub(super) fn created_schema() -> Schema {
    json_schema!({"type":"object","properties":{
        "status":{"enum":["applied","recorded"]},"comment_id":{"type":"string"},"subject":{"type":"string"},"created_at":{"type":"string"}
    },"required":["status"],"additionalProperties":false})
}
