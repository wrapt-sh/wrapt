//! Service-backed Notes reads. Cursors always describe the rows or text actually returned.

use super::{LateNotesTools, args, shape};
use crate::{content::WINDOW_CHARS, service::Service};
use serde_json::{Value, json};
use wrapt_core::Actor;
use wrapt_db::Tx;
use wrapt_graph::{LinkDirection, LinksQuery};
use wrapt_mcp_api::{ToolCall, ToolError, ToolOutput, untrusted};
use wrapt_notes_api::{ContentRequest, NotesService};
use wrapt_search_api::{Group, Mode, SearchRequest};

fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ToolError> {
    serde_json::from_value(value).map_err(|_| shape::invalid("invalid Notes arguments"))
}

fn limit(raw: Option<u32>) -> Result<u32, ToolError> {
    let limit = raw.unwrap_or(20);
    if (1..=100).contains(&limit) {
        Ok(limit)
    } else {
        Err(shape::invalid("limit must be 1 to 100"))
    }
}

pub(super) async fn search(
    late: &LateNotesTools,
    s: &Service,
    call: ToolCall,
) -> Result<ToolOutput, ToolError> {
    let input: args::Search = parse(call.args)?;
    s.enabled(&call.cx)?;
    let search = late.0.search.get().ok_or_else(shape::unavailable)?;
    let mut request = SearchRequest {
        q: input.query,
        kinds: Some(vec!["note".into()]),
        facets: None,
        mode: Mode::Lexical,
        group: Group::None,
        limit: Some(limit(input.limit)?),
        cursor: input.cursor,
        project: input.project,
    };
    loop {
        let found = search.query(&call.cx, request.clone()).await?;
        let items:Vec<_>=found.groups.iter().flat_map(|g|&g.items).map(|hit|json!({
            "key":hit.reference,"title":hit.title,"kind":hit.kind,"anchor":hit.anchor,
            "snippet":hit.snippet.as_deref().map(|text|untrusted::untrusted(&hit.reference,text))
        })).collect();
        let count = items.len();
        let value = json!({"items":items,"next_cursor":found.next_cursor,"truncated":found.truncated||found.next_cursor.is_some()});
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(ToolOutput::ok(value));
        }
        if count <= 1 {
            return Err(shape::too_large());
        }
        // Repeat from the same position with a smaller limit: the backend emits a cursor
        // exactly after these hits, without an implementation-crate cursor dependency.
        request.limit = Some(u32::try_from(count / 2).map_err(|_| shape::internal())?);
    }
}

async fn comments(
    late: &LateNotesTools,
    s: &Service,
    call: &ToolCall,
    key: &str,
) -> Result<Value, ToolError> {
    let reader = late.0.comments.get().ok_or_else(shape::unavailable)?;
    let reference = key.parse().map_err(|_| shape::internal())?;
    let page = reader.list(&call.cx, &reference, None, 20).await?;
    let names = shape::names(
        s.deps.people.as_ref(),
        s.deps.clock.clone(),
        page.comments.iter().map(|c| c.author_user_id),
    )
    .await?;
    let mut comments = Vec::new();
    for comment in page.comments {
        let person = shape::person(&names, comment.author_user_id);
        let author = match comment
            .author_via
            .as_ref()
            .and_then(|v| serde_json::from_value::<Actor>(v.clone()).ok())
        {
            Some(Actor::Agent { agent, .. }) => {
                let mut tx = Tx::begin(&s.deps.db, crate::SCHEMA, &call.cx).await?;
                let source = s
                    .deps
                    .graph
                    .resolve_one(&mut tx, call.cx.principal(), &agent.reference)
                    .await?;
                tx.rollback().await.map_err(|_| shape::internal())?;
                json!({"kind":"agent","id":agent.reference.to_string(),"ref":agent.reference.to_string(),"name":source.title,"on_behalf_of":person})
            }
            _ => json!({"kind":"user","id":person["id"],"name":person["name"]}),
        };
        comments.push(json!({"id":comment.id,"author":author,"created_at":comment.created_at,"edited_at":comment.edited_at,
            "deleted_at":comment.deleted_at,"resolved":false,"thread_id":comment.parent_id.unwrap_or(comment.id),"parent_id":comment.parent_id,
            "body":untrusted::untrusted(key,&comment.body_md)}));
    }
    Ok(json!({"comments":comments,"next_cursor":page.next,"truncated":page.next.is_some()}))
}

async fn backlinks(
    s: &Service,
    call: &ToolCall,
    tx: &mut Tx,
    note: uuid::Uuid,
) -> Result<Value, ToolError> {
    let mut query = LinksQuery {
        direction: LinkDirection::In,
        limit: 50,
        ..LinksQuery::default()
    };
    let mut items = Vec::new();
    loop {
        let page = s
            .deps
            .graph
            .links(tx, call.cx.principal(), note, &query)
            .await?;
        items.extend(page.items.iter().map(shape::link));
        // These fields cannot be reduced by shrinking the content window. Refuse an
        // irreducible envelope rather than silently omitting readable incoming links.
        if shape::chars(&json!(items))? > shape::BUDGET {
            return Err(shape::too_large());
        }
        query.after = page.next;
        if query.after.is_none() {
            return Ok(json!(items));
        }
    }
}

pub(super) async fn get(
    late: &LateNotesTools,
    s: &Service,
    call: ToolCall,
) -> Result<ToolOutput, ToolError> {
    let input: args::Get = parse(call.args.clone())?;
    let request = ContentRequest {
        section: input.section,
        block_ids: input.include_block_ids,
        min_version: input.min_version,
        cursor: input.cursor,
        ..ContentRequest::default()
    };
    // Reading content first preserves REST's min_version/live-render semantics before shaping
    // metadata; each retry uses exactly the same cursor and the content reader's version.
    let mut content = s
        .note_content_window(&call.cx, &input.key, request.clone(), WINDOW_CHARS)
        .await
        .map_err(shape::error)?
        .content;
    let note = s.get(&call.cx, &input.key).await?;
    let owner = s.deps.people.person(note.owner_id).await?;
    let mut tx = Tx::begin(&s.deps.db, crate::SCHEMA, &call.cx).await?;
    let mut acls = s
        .deps
        .graph
        .entity_acl(&mut tx, call.cx.principal(), &[note.id.as_uuid()])
        .await?;
    let data_class = acls
        .remove(&note.id.as_uuid())
        .and_then(|acl| acl.acl.data_class);
    let mut value = json!({
        "key":note.key,"title":note.title,"icon":note.icon,"space":{"id":note.space.id,"name":note.space.name},
        "parent":note.parent,"owner":{"id":note.owner_id,"name":owner.map(|u|u.display_name)},
        "policy":note.effective_agent_policy,"data_class":data_class.map(wrapt_authz::DataClass::as_str),"updated_at":note.updated_at,
        "version":note.version,"attached_refs":note.attached
    });
    if input.include.iter().any(|i| i == "backlinks") {
        value["backlinks"] = backlinks(s, &call, &mut tx, note.id.as_uuid()).await?;
    }
    tx.rollback().await.map_err(|_| shape::internal())?;
    if input.include.iter().any(|i| i == "comments") {
        value["comments"] = comments(late, s, &call, &note.key).await?;
    }
    loop {
        value["doc_version"] = json!(content.doc_version);
        value["body"] = untrusted::untrusted(
            &note.key,
            content.body.as_str().ok_or_else(shape::internal)?,
        );
        value["outline"] = serde_json::to_value(&content.outline).map_err(|_| shape::internal())?;
        value["next_cursor"] = json!(content.next_cursor);
        value["truncated"] = json!(content.truncated);
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(ToolOutput::ok(value));
        }
        let chars = content
            .body
            .as_str()
            .ok_or_else(shape::internal)?
            .chars()
            .count();
        if chars <= 1 {
            return Err(shape::too_large());
        }
        content = s
            .note_content_window(&call.cx, &input.key, request.clone(), chars / 2)
            .await
            .map_err(shape::error)?
            .content;
    }
}

pub(super) async fn list(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: args::List = parse(call.args)?;
    if input.space_id.is_some() && input.parent.is_some() {
        return Err(shape::invalid("choose space_id or parent"));
    }
    let limit = usize::try_from(limit(input.limit)?).map_err(|_| shape::internal())?;
    let (mode, rows): (String, Vec<(String, Value)>) = if input.space_id.is_none()
        && input.parent.is_none()
    {
        ("spaces".into(),s.spaces_list_in(&call.cx, input.project.as_deref()).await?.into_iter().map(|space| {
            (space.id.to_string(),json!({"id":space.id,"ref":space.reference,"name":space.name,"policy":space.default_agent_policy}))
        }).collect())
    } else {
        // Under a page the page is asked, not its space: the caller may have it through a share.
        let (mode, nodes) = if let Some(key) = &input.parent {
            let (parent, nodes) = s.page_children(&call.cx, key).await.map_err(shape::error)?;
            (format!("parent-{parent}"), nodes)
        } else {
            let space = input.space_id.ok_or_else(shape::internal)?;
            let nodes = s.page_tree(&call.cx, space).await.map_err(shape::error)?;
            (format!("space-{space}"), nodes)
        };
        let rows = nodes.into_iter().map(|n| {
            (n.id.to_string(),json!({"key":n.key,"title":n.title,"icon":n.icon,"parent":n.parent,"has_children":n.child_count>0}))
        }).collect();
        (mode, rows)
    };
    let prefix = format!("nl1.{mode}.");
    let start = if let Some(cursor) = input.cursor {
        let id = cursor
            .strip_prefix(&prefix)
            .ok_or_else(|| shape::invalid("cursor does not match the listing"))?;
        rows.iter()
            .position(|(key, _)| key == id)
            .map(|i| i + 1)
            .ok_or_else(|| shape::invalid("listing changed; restart the read"))?
    } else {
        0
    };
    let mut end = (start + limit).min(rows.len());
    loop {
        let more = end < rows.len();
        let next = if more && end > start {
            Some(format!("{prefix}{}", rows[end - 1].0))
        } else {
            None
        };
        let items: Vec<_> = rows[start..end].iter().map(|(_, row)| row).collect();
        let value = json!({"items":items,"next_cursor":next,"truncated":more});
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(ToolOutput::ok(value));
        }
        if end <= start + 1 {
            return Err(shape::too_large());
        }
        end -= 1;
    }
}
