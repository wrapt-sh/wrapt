//! `tools/list` (plan D13): the tools a caller sees, with schemas and metadata.

use std::sync::Arc;

use rmcp::model::{CacheScope, ListToolsResult, MetaObject, Tool, ToolAnnotations};
use serde_json::{Value, json};
use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_core::{Ctx, Principal};
use wrapt_mcp_api::Access;

use crate::budget::MAX_RESULT_CHARS;
use crate::profile::visible;
use crate::registry::{RegisteredTool, ToolRegistry};

/// How long a client may reuse a listing (ADR-0012 item 1): a re-granted source appears within
/// 30 seconds.
pub const LIST_TTL_MS: u64 = 30_000;

/// The tool as rmcp lists it, for a caller whose write policies are `principal`'s.
pub(crate) fn definition(tool: &RegisteredTool, principal: Option<&Principal>) -> Tool {
    let spec = tool.spec();
    let mut out = Tool::new(
        tool.wire_name().to_owned(),
        spec.description,
        Arc::new(tool.input_schema().clone()),
    );
    out.title = Some(spec.title.to_owned());
    out.output_schema = Some(Arc::new(tool.output_schema().clone()));
    out.annotations = Some(
        ToolAnnotations::new()
            .read_only(spec.access == Access::Read)
            .destructive(false)
            .open_world(spec.external_channel),
    );

    let review_gated = spec.access == Access::Outbound
        || principal.is_some_and(|p| {
            tool.write_scope()
                .is_some_and(|scope| matches!(agent_write_policy(p, scope), WriteDecision::Gate(_)))
        });
    let classes: Vec<&str> = tool.required_classes().iter().map(|c| c.as_str()).collect();
    let mut meta = serde_json::Map::new();
    meta.insert(
        "harness/write".to_owned(),
        json!(spec.access != Access::Read),
    );
    meta.insert("harness/review_gated".to_owned(), json!(review_gated));
    meta.insert("harness/data_class".to_owned(), json!(classes));
    meta.insert(
        "harness/returns_untrusted_text".to_owned(),
        json!(spec.untrusted_output),
    );
    meta.insert(
        "harness/external_channel".to_owned(),
        json!(spec.external_channel),
    );
    if spec.always_load {
        meta.insert("anthropic/alwaysLoad".to_owned(), Value::Bool(true));
    }
    meta.insert(
        "anthropic/maxResultSizeChars".to_owned(),
        json!(MAX_RESULT_CHARS),
    );
    out.meta = Some(MetaObject(meta));
    out
}

/// The listing for `principal`: every visible tool, in registry order.
pub(crate) async fn list(registry: &ToolRegistry, cx: &Ctx) -> ListToolsResult {
    let principal = cx.principal();
    let mut tools: Vec<Tool> = registry
        .tools()
        .iter()
        .filter(|t| registry.is_enabled(t) && visible(t, principal))
        .map(|t| definition(t, Some(principal)))
        .collect();
    // The tools of service plugins (PL8 D6) follow the static ones.
    tools.extend(
        crate::proxy::offered(registry, cx)
            .await
            .iter()
            .filter(|p| crate::proxy::visible_proxy(p, principal))
            .map(|p| crate::proxy::definition(p, principal)),
    );
    ListToolsResult::with_all_items(tools)
        .with_ttl_ms(LIST_TTL_MS)
        .with_cache_scope(CacheScope::Private)
}
