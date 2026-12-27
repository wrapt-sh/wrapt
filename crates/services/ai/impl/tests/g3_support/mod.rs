#![allow(dead_code, clippy::unwrap_used)]

use std::time::Duration;

use wrapt_ai::{
    Capabilities,
    overrides::{EffectiveRoute, effective},
    registry::Registration,
};
use wrapt_ai_api::{
    CachePolicy, Effort, Fallback, Lane, Model, OnTruncated, Output, PromptRef, PromptSet,
    PromptSource, Residency, RouteSpec,
};

pub const SOURCE: PromptSource = PromptSource {
    path: "sample/v1.md.j2",
    source: include_str!("../fixtures/sample/v1.md.j2"),
};
pub const PROMPTS: PromptSet = PromptSet {
    lock: "sample/v1.md.j2 sha256=4579db4f2d8508c22bedd8084e53998d483a43a69eeb3792446cc4bd52e4e9e5\n",
    sources: &[SOURCE],
};
pub const FOLLOW_SOURCE: PromptSource = PromptSource {
    path: "followup/v1.md.j2",
    source: include_str!("../fixtures/followup/v1.md.j2"),
};
pub const FOLLOW_PROMPTS: PromptSet = PromptSet {
    lock: "followup/v1.md.j2 sha256=f81a8034aef4e84aaf64f02535fb37d585e4a84fb68f63c1a256a2c8aafc34ea\n",
    sources: &[FOLLOW_SOURCE],
};
/// A route whose prompt has a `follow_up` block.
pub const FOLLOW_ROUTE: RouteSpec = RouteSpec {
    id: "tasks.followup",
    prompt: PromptRef {
        id: "tasks.followup",
        version: 1,
    },
    ..ROUTE
};
pub const CAPS: Capabilities = Capabilities {
    server_fallback: true,
    batches: true,
    eu_residency: false,
    web_search: true,
};
pub const ROUTE: RouteSpec = RouteSpec {
    id: "tasks.answer",
    prompt: PromptRef {
        id: "tasks.answer",
        version: 1,
    },
    model: Model::Opus5_5,
    effort: Effort::Low,
    max_tokens: 4_000,
    output: Output::Text,
    cache: CachePolicy::None,
    fallback: Fallback::None,
    on_truncated: OnTruncated::Fail,
    residency: Residency::Default,
    allowed_classes: &[],
    lane: Lane::Interactive,
    batchable: false,
    timeout: Duration::from_secs(60),
};

pub fn registration(spec: RouteSpec) -> Registration {
    Registration {
        origin: "tasks".into(),
        spec: Box::leak(Box::new(spec)),
        prompts: PROMPTS,
    }
}

pub fn effective_route(spec: &RouteSpec) -> EffectiveRoute {
    effective(spec, None, &CAPS, "anthropic").unwrap()
}

pub fn source_with(source: String) -> PromptSource {
    PromptSource {
        source: Box::leak(source.into_boxed_str()),
        ..SOURCE
    }
}

pub fn schema() -> schemars::Schema {
    serde_json::from_value(serde_json::json!({
        "type": "object", "properties": {"answer": {"type":"string", "minLength":3}},
        "required": ["answer"]
    }))
    .unwrap()
}

pub fn recursive_schema() -> schemars::Schema {
    serde_json::from_value(serde_json::json!({"type":"object", "properties":{"next":{"$ref":"#"}}}))
        .unwrap()
}
