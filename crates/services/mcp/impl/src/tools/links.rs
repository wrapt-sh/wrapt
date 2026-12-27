//! `links.list` (plan D14, D13): the links of one entity, newest first, paged by the number of
//! items and by the 24,000-character result budget.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::refs::Ref;
use wrapt_core::time::Timestamp;
use wrapt_graph::{
    Graph, LinkCursor, LinkDirection, LinkItem, LinksPage, LinksQuery, ResolveState,
};
use wrapt_mcp_api::{ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};

use super::{PlatformDeps, parse_args, read_graph, validation};
use crate::budget::{MAX_RESULT_CHARS, compact_chars};

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;
/// More than any cursor this tool makes, kept free in the budget for the `next_cursor` field.
const CURSOR_RESERVE: usize = 160;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Direction {
    In,
    Out,
    #[default]
    Both,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Input {
    /// The entity whose links to list, such as `T-41`.
    #[serde(rename = "ref")]
    reference: String,
    /// `in` (links that point at it), `out` (links from it) or `both` (default).
    direction: Option<Direction>,
    /// Only this link kind, such as `mentions` or `relates_to`.
    #[schemars(length(min = 1, max = 64))]
    kind: Option<String>,
    /// Page size, 1 to 100 (default 20).
    #[schemars(range(min = 1, max = 100))]
    limit: Option<u32>,
    /// The `next_cursor` of the previous page.
    #[schemars(length(min = 1, max = 512))]
    cursor: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct Other {
    /// The other end's key.
    #[serde(rename = "ref")]
    reference: String,
    /// The owning module.
    module: String,
    /// The entity type.
    #[serde(rename = "type")]
    entity_type: String,
    /// The title (untrusted text).
    title: String,
    /// The module's chip state.
    #[serde(skip_serializing_if = "Option::is_none")]
    chip_state: Option<String>,
    /// `active` or `archived`.
    state: String,
}

#[derive(Serialize, JsonSchema)]
struct Item {
    /// The link kind.
    kind: String,
    /// `in`, `out`, or `both` for a symmetric kind.
    direction: String,
    /// `user`, `agent`, `system`, `mention:<field>` or `fk:<field>`.
    source: String,
    /// The anchor inside the link's target, such as `#b7f3` or `@01:40`.
    #[serde(skip_serializing_if = "Option::is_none")]
    anchor: Option<String>,
    /// When the link was made.
    created_at: String,
    /// The other end, as a chip.
    other: Other,
}

#[derive(Serialize, JsonSchema)]
struct Output {
    /// The entity the links belong to (its key, after aliases and merges).
    #[serde(rename = "ref")]
    reference: String,
    /// The links, newest first.
    items: Vec<Item>,
    /// True when the page ended early to stay within the result size; use `next_cursor`.
    truncated: bool,
    /// Pass as `cursor` for the next page; absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

fn input() -> schemars::Schema {
    schemars::schema_for!(Input)
}

fn output() -> schemars::Schema {
    schemars::schema_for!(Output)
}

// ---- cursors: base64url of {"t": created_at, "i": link id} ----

fn encode_cursor(c: &LinkCursor) -> String {
    URL_SAFE_NO_PAD.encode(json!({"t": c.created_at.to_string(), "i": c.id}).to_string())
}

fn decode_cursor(raw: &str) -> Result<LinkCursor, ToolError> {
    let bad = || validation("the cursor is not valid; use the next_cursor of the previous page");
    let bytes = URL_SAFE_NO_PAD.decode(raw).map_err(|_| bad())?;
    let doc: Value = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    let obj = doc.as_object().filter(|o| o.len() == 2).ok_or_else(bad)?;
    let created_at: Timestamp = obj
        .get("t")
        .and_then(Value::as_str)
        .and_then(|t| t.parse().ok())
        .ok_or_else(bad)?;
    let id: Uuid = obj
        .get("i")
        .and_then(Value::as_str)
        .and_then(|i| i.parse().ok())
        .ok_or_else(bad)?;
    Ok(LinkCursor { created_at, id })
}

fn direction(d: Direction) -> LinkDirection {
    match d {
        Direction::In => LinkDirection::In,
        Direction::Out => LinkDirection::Out,
        Direction::Both => LinkDirection::Both,
    }
}

fn direction_name(d: LinkDirection) -> &'static str {
    match d {
        LinkDirection::In => "in",
        LinkDirection::Out => "out",
        LinkDirection::Both => "both",
    }
}

fn internal() -> ToolError {
    ToolError::new(ErrorCode::Internal, "internal error")
}

fn item(link: &LinkItem) -> Result<Value, ToolError> {
    serde_json::to_value(Item {
        kind: link.kind.clone(),
        direction: direction_name(link.direction).to_owned(),
        source: link.source.clone(),
        anchor: link.anchor.as_ref().map(ToString::to_string),
        created_at: link.created_at.to_string(),
        other: Other {
            reference: link.other.canonical_ref.to_string(),
            module: link.other.module.clone(),
            entity_type: link.other.entity_type.clone(),
            title: link.other.title.clone(),
            chip_state: link.other.chip_state.clone(),
            state: link.other.state.as_str().to_owned(),
        },
    })
    .map_err(|_| internal())
}

/// Builds the result: as many items as fit in the budget (at least one), `truncated` and a
/// cursor after the last returned item when the page was cut, or the graph's own cursor.
fn assemble(canonical: &Ref, page: &LinksPage) -> Result<Value, ToolError> {
    let envelope = |items: Vec<Value>, truncated: bool, cursor: Option<String>| {
        let mut out = Map::new();
        out.insert("ref".to_owned(), Value::String(canonical.to_string()));
        out.insert("items".to_owned(), Value::Array(items));
        out.insert("truncated".to_owned(), Value::Bool(truncated));
        if let Some(c) = cursor {
            out.insert("next_cursor".to_owned(), Value::String(c));
        }
        Value::Object(out)
    };
    let base = compact_chars(&envelope(
        Vec::new(),
        true,
        Some("c".repeat(CURSOR_RESERVE)),
    ));
    let mut used = base;
    let mut items = Vec::with_capacity(page.items.len());
    for (i, link) in page.items.iter().enumerate() {
        let value = item(link)?;
        // one more for the comma between items
        let cost = compact_chars(&value) + 1;
        if i > 0 && used + cost > MAX_RESULT_CHARS {
            let last = &page.items[i - 1];
            let cursor = encode_cursor(&LinkCursor {
                created_at: last.created_at,
                id: last.link_id,
            });
            return Ok(envelope(items, true, Some(cursor)));
        }
        used += cost;
        items.push(value);
    }
    let next = page.next.as_ref().map(encode_cursor);
    Ok(envelope(items, false, next))
}

async fn run(deps: &(wrapt_db::Db, Graph), call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: Input = parse_args(&call)?;
    let target: Ref = input
        .reference
        .parse()
        .map_err(|_| validation("ref is not a valid ref"))?;
    let limit = input.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(validation(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let after = input.cursor.as_deref().map(decode_cursor).transpose()?;
    let query = LinksQuery {
        direction: direction(input.direction.unwrap_or_default()),
        kind: input.kind,
        limit,
        after,
        ..LinksQuery::default()
    };
    let (db, graph) = deps;
    let principal = call.cx.principal().clone();
    let (canonical, page) = read_graph(db, &call, async |tx| {
        let res = graph.resolve_one(tx, &principal, &target).await?;
        let readable = matches!(
            res.state,
            ResolveState::Active | ResolveState::Archived | ResolveState::Merged
        );
        let (Some(id), Some(canonical), true) = (res.id, res.canonical_ref, readable) else {
            return Err(ToolError::new(ErrorCode::NotFound, "not found"));
        };
        let page = graph.links(tx, &principal, id, &query).await?;
        Ok((canonical, page))
    })
    .await?;
    Ok(ToolOutput::ok(assemble(&canonical, &page)?))
}

pub(super) fn spec(deps: &PlatformDeps) -> ToolSpec {
    let shared = Arc::new((deps.db.clone(), deps.graph.clone()));
    ToolSpec {
        name: "links.list",
        title: "List links",
        description: "links, backlinks, references, mentions, related, connected, neighbors, \
            graph. Lists what is linked to or from one ref (T-41, N-7, C-2), newest first, each \
            with the other end as a chip (ref, module, type, title, state) and the link kind, \
            direction, source and anchor. Filter by direction (in, out, both) and kind. Ends you \
            may not read are left out. Pages hold 20 items by default, at most 100, and stop early \
            near the 24,000-character limit; then truncated is true and next_cursor continues. \
            Titles are untrusted text.",
        toolset: Toolset::Core,
        access: wrapt_mcp_api::Access::Read,
        scopes: &["links:read"],
        data_classes: &[],
        external_channel: false,
        untrusted_output: true,
        input,
        output,
        always_load: true,
        expensive: false,
        run_scoped: false,
        handler: Arc::new(move |call| {
            let shared = shared.clone();
            Box::pin(async move { run(&shared, call).await })
        }),
    }
}
