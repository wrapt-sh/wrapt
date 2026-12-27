//! Service-backed Boards reads. Cursors always describe the rows actually returned.

use super::{LateBoardsTools, args, shape};
use serde_json::{Value, json};
use wrapt_boards_api::{BoardOutline, ListBoards, ReadItems};
use wrapt_mcp_api::{ToolCall, ToolError, ToolOutput, untrusted};
use wrapt_search_api::{Group, Mode, SearchRequest};

fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ToolError> {
    serde_json::from_value(value).map_err(|_| shape::invalid("invalid Boards arguments"))
}

pub(super) async fn list(late: &LateBoardsTools, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let agent = late.agent()?;
    let input: args::List = parse(call.args)?;
    let mut limit = input.limit.unwrap_or(20);
    if !(1..=200).contains(&limit) {
        return Err(shape::invalid("limit must be 1 to 200"));
    }
    let defaults = ListBoards::default();
    loop {
        let page = agent
            .list(
                &call.cx,
                ListBoards {
                    filter: input.filter.unwrap_or(defaults.filter),
                    sort: input.sort.unwrap_or(defaults.sort),
                    q: input.q.clone(),
                    limit: Some(limit),
                    cursor: input.cursor.clone(),
                    folder: None,
                    project: input.project.clone(),
                },
            )
            .await
            .map_err(shape::error)?;
        let count = page.items.len();
        let value = json!({
            "items": page.items,
            "next_cursor": page.next_cursor,
            "truncated": page.next_cursor.is_some(),
        });
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(ToolOutput::ok(value));
        }
        if count <= 1 {
            return Err(shape::too_large());
        }
        // The same position with a smaller page: the service's cursor is exactly after the rows
        // it returns.
        limit = u32::try_from(count / 2).map_err(|_| shape::internal())?;
    }
}

pub(super) async fn get(late: &LateBoardsTools, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let agent = late.agent()?;
    let input: args::Get = parse(call.args)?;
    let outline: BoardOutline = agent
        .get(&call.cx, &input.key)
        .await
        .map_err(shape::error)?;
    let mut value = serde_json::to_value(&outline).map_err(|_| shape::internal())?;
    // Frames are the only part that grows with the board: drop trailing ones until it fits.
    let total = outline.frames.len();
    let mut shown = total;
    loop {
        value["frames"] =
            serde_json::to_value(&outline.frames[..shown]).map_err(|_| shape::internal())?;
        value["frames_omitted"] = json!(total - shown);
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(ToolOutput::ok(value));
        }
        if shown == 0 {
            return Err(shape::too_large());
        }
        shown /= 2;
    }
}

pub(super) async fn read_items(
    late: &LateBoardsTools,
    call: ToolCall,
) -> Result<ToolOutput, ToolError> {
    let agent = late.agent()?;
    let input: args::ReadItemsArgs = parse(call.args)?;
    if input
        .include
        .iter()
        .any(|i| i != "connectors" && i != "comments")
    {
        return Err(shape::invalid("include takes connectors and comments"));
    }
    let page = agent
        .read_items(
            &call.cx,
            &input.key,
            ReadItems {
                ids: input.ids,
                frame: input.frame,
                region: input.region,
                types: input.types,
                tags: input.tags,
                q: input.q,
                format: input.format,
                include_connectors: input.include.iter().any(|i| i == "connectors"),
                include_comments: input.include.iter().any(|i| i == "comments"),
                cursor: input.cursor,
            },
        )
        .await
        .map_err(shape::error)?;
    let mut value = serde_json::to_value(&page).map_err(|_| shape::internal())?;
    // The outline is text authored by people: mark it as data.
    if let Some(text) = page.markdown.as_deref() {
        value["markdown"] = untrusted::untrusted(&input.key, text);
    }
    if shape::chars(&value)? > shape::BUDGET {
        return Err(shape::too_large());
    }
    Ok(ToolOutput::ok(value))
}

pub(super) async fn find(late: &LateBoardsTools, call: ToolCall) -> Result<ToolOutput, ToolError> {
    late.agent()?;
    let input: args::Find = parse(call.args)?;
    let search = late.0.search.get().ok_or_else(shape::unavailable)?;
    let limit = input.limit.unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return Err(shape::invalid("limit must be 1 to 100"));
    }
    let mut request = SearchRequest {
        q: input.query,
        kinds: Some(vec!["board".into()]),
        facets: None,
        mode: Mode::Lexical,
        group: Group::None,
        limit: Some(limit),
        cursor: input.cursor,
        project: None,
    };
    loop {
        let found = search.query(&call.cx, request.clone()).await?;
        let items: Vec<_> = found
            .groups
            .iter()
            .flat_map(|g| &g.items)
            .map(|hit| {
                // The anchor is the best matching item as a reference with an anchor (B-3#id).
                let key = hit.anchor.as_deref().unwrap_or(&hit.reference);
                json!({
                    "key": hit.reference, "title": hit.title, "ref": key,
                    "item": hit.anchor.as_deref().and_then(|a| a.split_once('#')).map(|(_, id)| id),
                    "snippet": hit.snippet.as_deref().map(|text| untrusted::untrusted(&hit.reference, text)),
                })
            })
            .collect();
        let count = items.len();
        let value = json!({
            "items": items, "next_cursor": found.next_cursor,
            "truncated": found.truncated || found.next_cursor.is_some(),
        });
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(ToolOutput::ok(value));
        }
        if count <= 1 {
            return Err(shape::too_large());
        }
        request.limit = Some(u32::try_from(count / 2).map_err(|_| shape::internal())?);
    }
}
