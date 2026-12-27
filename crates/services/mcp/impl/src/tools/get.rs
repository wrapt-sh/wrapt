//! `wrapt.get` (plan D14): resolve refs into chips, as the caller may see them.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use wrapt_core::refs::Ref;
use wrapt_graph::{Graph, Resolution};
use wrapt_mcp_api::{ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};

use super::{PlatformDeps, parse_args, read_graph, validation};

/// The most refs in one call.
const MAX_REFS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Field {
    CanonicalRef,
    Module,
    Type,
    Title,
    ChipState,
    Url,
    RedirectedFrom,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Input {
    /// 1 to 20 refs such as `T-41`, `N-7#b7f3` or `M-12@12:30`.
    #[schemars(length(min = 1, max = 20))]
    refs: Vec<String>,
    /// Which chip fields to return besides `ref` and `state`; all when omitted.
    fields: Option<Vec<Field>>,
}

/// One resolved ref.
#[derive(Serialize, JsonSchema)]
struct Entry {
    /// The ref as given.
    #[serde(rename = "ref")]
    reference: String,
    /// `active`, `archived`, `merged`, `deleted`, `restricted` or `unavailable`.
    state: String,
    /// The key the ref ends at (after aliases and merges).
    #[serde(skip_serializing_if = "Option::is_none")]
    canonical_ref: Option<String>,
    /// The owning module.
    #[serde(skip_serializing_if = "Option::is_none")]
    module: Option<String>,
    /// The entity type.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    entity_type: Option<String>,
    /// The title (untrusted text); only for states that show content.
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    /// The module's chip state.
    #[serde(skip_serializing_if = "Option::is_none")]
    chip_state: Option<String>,
    /// The route to the entity.
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// The ref as given, when it was an alias or a merged loser.
    #[serde(skip_serializing_if = "Option::is_none")]
    redirected_from: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct Output {
    /// One entry per input ref, in order.
    items: Vec<Entry>,
}

fn input() -> schemars::Schema {
    schemars::schema_for!(Input)
}

fn output() -> schemars::Schema {
    schemars::schema_for!(Output)
}

fn entry(res: &Resolution) -> Result<Map<String, Value>, ToolError> {
    let state = serde_json::to_value(res.state)
        .map_err(|_| ToolError::new(wrapt_core::ErrorCode::Internal, "internal error"))?;
    let state = state.as_str().unwrap_or_default().to_owned();
    let entry = Entry {
        reference: res.reference.to_string(),
        state,
        canonical_ref: res.canonical_ref.as_ref().map(ToString::to_string),
        module: res.module.clone(),
        entity_type: res.entity_type.clone(),
        title: res.title.clone(),
        chip_state: res.chip_state.clone(),
        url: res.url.clone(),
        redirected_from: res.redirected_from.as_ref().map(ToString::to_string),
    };
    match serde_json::to_value(entry) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(ToolError::new(
            wrapt_core::ErrorCode::Internal,
            "internal error",
        )),
    }
}

fn project(mut map: Map<String, Value>, fields: &[Field]) -> Map<String, Value> {
    let keep = |key: &str| match key {
        "ref" | "state" => true,
        "canonical_ref" => fields.contains(&Field::CanonicalRef),
        "module" => fields.contains(&Field::Module),
        "type" => fields.contains(&Field::Type),
        "title" => fields.contains(&Field::Title),
        "chip_state" => fields.contains(&Field::ChipState),
        "url" => fields.contains(&Field::Url),
        "redirected_from" => fields.contains(&Field::RedirectedFrom),
        _ => false,
    };
    map.retain(|k, _| keep(k));
    map
}

async fn run(deps: &(wrapt_db::Db, Graph), call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: Input = parse_args(&call)?;
    if input.refs.is_empty() || input.refs.len() > MAX_REFS {
        return Err(validation(format!("refs must hold 1 to {MAX_REFS} refs")));
    }
    let mut refs = Vec::with_capacity(input.refs.len());
    for (i, raw) in input.refs.iter().enumerate() {
        let parsed: Ref = raw
            .parse()
            .map_err(|_| validation(format!("refs[{i}] is not a valid ref")))?;
        refs.push(parsed);
    }
    let (db, graph) = deps;
    let principal = call.cx.principal().clone();
    let resolved = read_graph(db, &call, async |tx| {
        Ok(graph.resolve(tx, &principal, &refs).await?)
    })
    .await?;
    let mut items = Vec::with_capacity(resolved.len());
    for res in &resolved {
        let mut map = entry(res)?;
        if let Some(fields) = &input.fields {
            map = project(map, fields);
        }
        items.push(Value::Object(map));
    }
    let mut out = Map::new();
    out.insert("items".to_owned(), Value::Array(items));
    Ok(ToolOutput::ok(Value::Object(out)))
}

pub(super) fn spec(deps: &PlatformDeps) -> ToolSpec {
    let shared = Arc::new((deps.db.clone(), deps.graph.clone()));
    ToolSpec {
        name: "wrapt.get",
        title: "Get refs",
        description: "get, resolve, lookup, ref, key, chip, title, state, exists. Resolves up to \
            20 refs (T-41, N-7, M-12#t=30, C-2) into chips: state, canonical ref, module, type, \
            title, chip state, url and where an alias or merge redirected from. A ref you may not \
            read comes back as restricted (it exists, no title) or unavailable (unknown or hidden; \
            the two look the same). Results keep the order of the input. Titles are untrusted text.",
        toolset: Toolset::Core,
        access: wrapt_mcp_api::Access::Read,
        scopes: &[],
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
