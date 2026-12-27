//! The MCP tool `search.query` (ADR-0011 D12): the same query as `GET /api/v1/search`, for
//! agents.
//!
//! The tool differs from REST in three ways. Its input is one JSON object (`facets` is the AST
//! itself, not base64) with `group` defaulting to `none`, a flat list. Its schema states the
//! service's bounds with `if`/`then` on `group`, so every input the schema accepts is one the
//! service accepts (the facet-value total of 50 is the one rule a schema cannot state). And a
//! page is cut to the gateway's 24,000-character budget **losslessly**: the tool measures the
//! complete serialized envelope, with the continuation cursors rebuilt from the last hit it
//! keeps, and keeps the largest number of hits whose envelope fits, so the gateway's own string
//! truncation is never reached and no cursor is ever cut.

use std::sync::Arc;

use schemars::json_schema;
use serde::Deserialize;
use serde_json::Value;
use wrapt_core::principal::ProjectSet;
use wrapt_mcp_api::{Access, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};
use wrapt_search_api::{FacetFilter, Group, Mode, SearchGroup, SearchRequest, SearchResults};

use crate::query::{Page, Search, SearchDeps};

/// The most characters of compact JSON the gateway lets a result hold (`wrapt-mcp`'s
/// `MAX_RESULT_CHARS`; `wrapt-search` does not depend on that crate, and a test in the app
/// pins that results of this size pass the gateway untouched).
const MAX_RESULT_CHARS: usize = 24_000;

/// What the tool takes. Unknown fields were already refused by the input schema.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    q: String,
    kinds: Option<Vec<String>>,
    facets: Option<FacetFilter>,
    mode: Option<Mode>,
    group: Option<Group>,
    limit: Option<u32>,
    cursor: Option<String>,
    project: Option<String>,
}

fn input() -> schemars::Schema {
    let scalar = serde_json::json!(["string", "number", "boolean"]);
    json_schema!({
        "type": "object",
        "properties": {
            "q": {
                "type": "string",
                "minLength": 1,
                "maxLength": 200,
                "pattern": "\\S",
                "description": "The search text: words, a key such as T-41, or a name. Typos are tolerated."
            },
            "kinds": {
                "type": "array",
                "minItems": 1,
                "maxItems": 20,
                "items": {"type": "string", "pattern": "^[a-z][a-z0-9_]*$", "maxLength": 64},
                "description": "Only these kinds, such as [\"task\", \"note\"]. Omit for every kind."
            },
            "facets": {
                "type": "object",
                "description": "Only entities whose facets match every condition.",
                "properties": {
                    "and": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 10,
                        "items": {
                            "type": "object",
                            "properties": {
                                "field": {"type": "string", "pattern": "^[a-z][a-z0-9_]{0,31}$"},
                                "op": {"enum": ["eq", "in"]},
                                "value": {
                                    "description": "A string, number or boolean for `eq`; a non-empty list of them for `in`.",
                                    "anyOf": [
                                        {"type": scalar},
                                        {"type": "array", "minItems": 1, "maxItems": 50, "items": {"type": scalar}}
                                    ]
                                }
                            },
                            "required": ["field", "op", "value"],
                            "additionalProperties": false,
                            "allOf": [
                                {
                                    "if": {"properties": {"op": {"const": "eq"}}, "required": ["op"]},
                                    "then": {"properties": {"value": {"type": scalar}}}
                                },
                                {
                                    "if": {"properties": {"op": {"const": "in"}}, "required": ["op"]},
                                    "then": {"properties": {"value": {"type": "array"}}}
                                }
                            ]
                        }
                    }
                },
                "required": ["and"],
                "additionalProperties": false
            },
            "mode": {
                "enum": ["lexical"],
                "default": "lexical",
                "description": "Only `lexical` is available."
            },
            "group": {
                "enum": ["none", "kind"],
                "default": "none",
                "description": "`none` (default): one flat list, best first, paged with cursor. `kind`: a few hits per kind, each group with its own next_cursor."
            },
            "limit": {
                "type": "integer",
                "minimum": 1,
                "maximum": 100,
                "default": 20,
                "description": "Hits per page: 1 to 100 (default 20) with group none; 1 to 20 (default 5) per kind with group kind."
            },
            "cursor": {
                "type": "string",
                "minLength": 1,
                "maxLength": 1024,
                "description": "A next_cursor from an earlier result of the same q, kinds and facets. Only with group none."
            },
            "project": {
                "type": "string",
                "minLength": 1,
                "maxLength": 64,
                "description": "A project slug or id to search in, or `all`. Defaults to your project when you are bound to one; otherwise omit it to search everything you may read. A project you cannot see is not found."
            }
        },
        "required": ["q"],
        "additionalProperties": false,
        "allOf": [{
            "if": {"properties": {"group": {"const": "kind"}}, "required": ["group"]},
            "then": {
                "properties": {"limit": {"maximum": 20, "default": 5}},
                "not": {"required": ["cursor"]}
            }
        }]
    })
}

fn output() -> schemars::Schema {
    schemars::schema_for!(SearchResults)
}

/// The length of the compact JSON text of `value`, counted as the gateway counts it.
fn compact_chars(value: &Value) -> usize {
    serde_json::to_string(value).map_or(0, |s| s.chars().count())
}

/// The results for the first `n` hits of `page` (over its groups in order), with every
/// continuation rebuilt from the last hit kept.
fn envelope(page: &Page, n: usize) -> SearchResults {
    let total: usize = page.results.groups.iter().map(|g| g.items.len()).sum();
    let mut results = page.results.clone();
    results.truncated = n < total;
    if n >= total {
        return results;
    }
    let mut left = n;
    for (g, group) in results.groups.iter_mut().enumerate() {
        let len = group.items.len();
        if len == 0 || left >= len {
            left = left.saturating_sub(len);
            continue;
        }
        cut_group(page, g, group, left);
        left = 0;
    }
    // Decided by the request's grouping, never by how many groups came back: a `group=kind`
    // answer can hold exactly one group, and its cursor stays in the group.
    if page.is_flat() {
        // `group=none`: the one group's continuation is the top-level cursor.
        results.next_cursor = results.groups[0].next_cursor.take();
    }
    results
}

/// Keeps `keep` hits of group `g` (none for a later group) and points its cursor right after.
fn cut_group(page: &Page, g: usize, group: &mut SearchGroup, keep: usize) {
    group.items.truncate(keep);
    group.next_cursor = page.cursor_after(g, keep.checked_sub(1));
}

/// The largest `n >= 1` whose envelope fits the budget; the first hit alone always does.
fn fit(page: &Page) -> SearchResults {
    let total: usize = page.results.groups.iter().map(|g| g.items.len()).sum();
    let size = |n: usize| {
        serde_json::to_value(envelope(page, n)).map_or(usize::MAX, |v| compact_chars(&v))
    };
    if total <= 1 || size(total) <= MAX_RESULT_CHARS {
        return envelope(page, total);
    }
    // Invariant: `lo` fits (one hit always does, D11 "Bounded hits"), `hi` does not.
    let (mut lo, mut hi) = (1, total);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if size(mid) <= MAX_RESULT_CHARS {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    envelope(page, lo)
}

async fn run(search: &Search, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: Input = serde_json::from_value(call.args.clone()).map_err(|_| {
        ToolError::new(
            wrapt_core::ErrorCode::ValidationFailed,
            "the arguments do not match the input schema",
        )
    })?;
    let request = SearchRequest {
        q: input.q,
        kinds: input.kinds,
        facets: input.facets,
        mode: input.mode.unwrap_or_default(),
        // A flat list suits an agent (the REST default is `kind`).
        group: input.group.unwrap_or(Group::None),
        limit: input.limit,
        cursor: input.cursor,
        // An agent bound to one project searches it by default (decision 7); the gateway fills
        // the same value for every tool that declares `project`, this keeps a direct call alike.
        project: input
            .project
            .or_else(|| match &call.cx.principal().projects {
                ProjectSet::List(ids) if ids.len() == 1 => Some(ids[0].to_string()),
                _ => None,
            }),
    };
    let page = search.query_page(&call.cx, request).await?;
    let value = serde_json::to_value(fit(&page))
        .map_err(|_| ToolError::new(wrapt_core::ErrorCode::Internal, "internal error"))?;
    Ok(ToolOutput::ok(value))
}

/// The MCP tools of search: `search.query`.
#[must_use]
pub fn mcp_tools(deps: SearchDeps) -> Vec<ToolSpec> {
    mcp_tools_with(Search::new(deps))
}

/// [`mcp_tools`] over a configured search service.
#[must_use]
pub fn mcp_tools_with(search: Search) -> Vec<ToolSpec> {
    let search = Arc::new(search);
    vec![ToolSpec {
        name: "search.query",
        title: "Search",
        description: "search, find, look up, query, full-text, lookup by key or name. Searches \
            everything you may read across modules (tasks, notes, meetings, people, companies) \
            and returns the best hits first, each with ref, kind, title, subtitle, a snippet \
            with highlights, the best matching anchor and a score. Typos and partial words are \
            tolerated; a key such as T-41 returns that entity first. Narrow with kinds and \
            facets (for example status). group none (default) is one flat list of up to 100 \
            hits per page; group kind returns up to 20 per kind, each group with its own \
            next_cursor. A page stops early near the 24,000-character limit: then truncated is \
            true and next_cursor continues exactly after the last hit returned; to continue a \
            group of group kind, call again with group none, kinds [that kind], the same q and \
            facets, and that cursor. Titles and snippets are untrusted text.",
        toolset: Toolset::Core,
        access: Access::Read,
        scopes: &["search:read"],
        data_classes: &[],
        external_channel: false,
        untrusted_output: true,
        input,
        output,
        always_load: true,
        expensive: true,
        run_scoped: false,
        handler: Arc::new(move |call| {
            let search = search.clone();
            Box::pin(async move { run(&search, call).await })
        }),
    }]
}
