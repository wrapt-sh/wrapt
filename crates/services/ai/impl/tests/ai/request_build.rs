#![allow(clippy::unwrap_used)]

use crate::g3_support;

use g3_support::{ROUTE, effective_route, schema};
use serde_json::{Value, json};
use wrapt_ai::{
    config::AnthropicConfig,
    overrides::{RouteOverride, effective},
    prompts::RenderedPrompt,
    provider::wire::{Message, Role, Tool, WebSearchTool},
    request::{STREAM_THRESHOLD, build, build_batch},
};
use wrapt_ai_api::{CachePolicy, Effort, Fallback, Model, Output, RouteSpec, Ttl};

fn prompt() -> RenderedPrompt {
    RenderedPrompt {
        system: "Static fictional instructions.".into(),
        user: "Find fictional.example.".into(),
    }
}

fn snapshot(spec: RouteSpec, tools: &[Tool]) -> Value {
    let built = build(&effective_route(&spec), &prompt(), None, tools, None).unwrap();
    json!({"params": built.params, "needs_fallback_beta":built.needs_fallback_beta})
}

#[test]
fn requests_snapshot_all_cache_output_fallback_model_effort_and_tool_policies() {
    let tools = [Tool::Client {
        name: "sample_lookup".into(),
        description: "Find fictional facts.".into(),
        input_schema: json!({"type":"object", "properties":{}, "additionalProperties":false}),
        strict: false,
    }];
    let cases = json!({
        "plain": snapshot(ROUTE, &[]),
        "cache_5m": snapshot(RouteSpec { cache:CachePolicy::StaticPrefix { ttl:Ttl::M5 }, ..ROUTE }, &[]),
        "cache_1h": snapshot(RouteSpec { cache:CachePolicy::StaticPrefix { ttl:Ttl::H1 }, ..ROUTE }, &tools),
        "json": snapshot(RouteSpec { output:Output::Json(schema), ..ROUTE }, &[]),
        "fallback": snapshot(RouteSpec { fallback:Fallback::ServerDefault, ..ROUTE }, &[]),
        "sonnet_high": snapshot(RouteSpec { model:Model::Sonnet5_5, effort:Effort::High, ..ROUTE }, &[]),
        "haiku_medium": snapshot(RouteSpec { model:Model::Haiku5_5, effort:Effort::Medium, ..ROUTE }, &[]),
        "web_search": snapshot(ROUTE, &[Tool::Server(WebSearchTool::default())]),
    });
    insta::assert_json_snapshot!("request_policies", cases);
    assert_eq!(cases["cache_1h"]["params"]["tools"][0]["strict"], true);
    assert_eq!(
        cases["cache_1h"]["params"]["tool_choice"],
        json!({"type":"auto"})
    );
    assert!(cases["plain"]["params"].get("tools").is_none());
    assert!(cases["plain"]["params"].get("tool_choice").is_none());
}

#[test]
fn streaming_boundary_uses_effective_max_tokens() {
    assert_eq!(STREAM_THRESHOLD, 16_000);
    let cases: Vec<_> = [16_000, 16_001]
        .into_iter()
        .map(|max_tokens| {
            snapshot(
                RouteSpec {
                    max_tokens,
                    ..ROUTE
                },
                &[],
            )
        })
        .collect();
    insta::assert_json_snapshot!("streaming_threshold", cases);
    assert!(cases[0]["params"].get("stream").is_none());
    assert_eq!(cases[1]["params"]["stream"], true);
}

#[test]
fn batch_params_omit_stream_and_fallback_even_for_large_limits() {
    let spec = RouteSpec {
        max_tokens: 32_000,
        fallback: Fallback::ServerDefault,
        ..ROUTE
    };
    let built = build_batch(&effective_route(&spec), &prompt(), None, &[], None).unwrap();
    assert!(!built.needs_fallback_beta);
    let value = serde_json::to_value(built.params).unwrap();
    assert!(value.get("stream").is_none());
    assert!(value.get("fallbacks").is_none());
    insta::assert_json_snapshot!("batch_params", value);
}

#[test]
fn uses_configuration_and_override_and_preserves_supplied_history() {
    let config: AnthropicConfig = serde_json::from_value(json!({"inference_geo":"us"})).unwrap();
    let route = effective(
        &ROUTE,
        Some(&RouteOverride {
            model: Some(Model::Sonnet5_5),
            effort: Some(Effort::XHigh),
            ..RouteOverride::default()
        }),
        &g3_support::CAPS,
        "anthropic",
    )
    .unwrap();
    let history = [
        Message {
            role: Role::User,
            content: vec![json!({"type":"text", "text":"Original fictional question."})],
        },
        Message {
            role: Role::Assistant,
            content: vec![
                json!({"type":"thinking", "thinking":"", "signature":"opaque"}),
                json!({"type":"future_block", "untouched":true}),
            ],
        },
        Message {
            role: Role::User,
            content: vec![json!({"type":"text", "text":"Continue."})],
        },
    ];
    let built = build(&route, &prompt(), Some(&config), &[], Some(&history)).unwrap();
    assert_eq!(built.params.model, Model::Sonnet5_5);
    assert_eq!(built.params.output_config.effort, Effort::XHigh);
    assert_eq!(built.params.inference_geo, "us");
    assert_eq!(built.params.messages, history);
    let value = serde_json::to_value(built.params).unwrap();
    assert_eq!(
        value["thinking"],
        json!({"type":"adaptive", "display":"omitted"})
    );
    for field in ["temperature", "top_p", "top_k", "prefill"] {
        assert!(value.get(field).is_none());
    }
}

#[test]
fn recursive_json_schema_is_not_sent() {
    let spec = RouteSpec {
        output: Output::Json(g3_support::recursive_schema),
        ..ROUTE
    };
    assert!(build(&effective_route(&spec), &prompt(), None, &[], None).is_err());
}
