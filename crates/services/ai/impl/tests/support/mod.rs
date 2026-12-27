#![allow(dead_code, clippy::unwrap_used)]

use serde_json::{Value, json};
use wrapt_ai::config::AnthropicConfig;
use wrapt_ai::provider::anthropic::AnthropicProvider;
use wrapt_ai::provider::wire::MessagesRequest;

pub const KEY: &str = "sk-ant-test-fake-0000";

pub fn request() -> MessagesRequest {
    serde_json::from_value(json!({
        "model":"claude-opus-5-5", "max_tokens":4000,
        "system":[{"type":"text", "text":"Fictional sample instructions.",
            "cache_control":{"type":"ephemeral", "ttl":"1h"}}],
        "messages":[{"role":"user", "content":[{"type":"text", "text":"Sample question."}]}],
        "thinking":{"type":"adaptive", "display":"omitted"},
        "output_config":{"effort":"low", "format":{"type":"json_schema",
            "schema":{"type":"object", "properties":{"answer":{"type":"string"}},
                "required":["answer"], "additionalProperties":false}}},
        "tools":[{"name":"sample_lookup", "description":"Look up fictional facts.",
            "input_schema":{"type":"object", "properties":{}, "additionalProperties":false},
            "strict":true},
            {"type":"web_search_20250305", "name":"web_search", "max_uses":1}],
        "tool_choice":{"type":"auto"}, "fallbacks":"default", "inference_geo":"global"
    }))
    .unwrap()
}

pub fn provider(base_url: &str) -> AnthropicProvider {
    let config: AnthropicConfig = serde_json::from_value(json!({
        "api_key":KEY, "base_url":base_url
    }))
    .unwrap();
    AnthropicProvider::new(&config).unwrap()
}

pub fn message(stop: &str) -> Value {
    json!({"id":"msg_sample", "type":"message", "role":"assistant",
        "model":"claude-opus-5-5", "content":[{"type":"text", "text":"Hello, sample!"}],
        "stop_reason":stop, "stop_sequence":null,
        "usage":{"input_tokens":12, "output_tokens":4, "cache_read_input_tokens":6,
            "cache_creation_input_tokens":3, "server_tool_use":{"web_search_requests":1},
            "iterations":2, "inference_geo":"global"}})
}

pub fn event(name: &str, data: &Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

pub fn events_for(message: &Value) -> Vec<String> {
    let mut start = message.clone();
    start["content"] = json!([]);
    start["stop_reason"] = Value::Null;
    start["usage"]["output_tokens"] = json!(0);
    start.as_object_mut().unwrap().remove("stop_details");
    let mut events = vec![
        event(
            "message_start",
            &json!({"type":"message_start", "message":start}),
        ),
        event("ping", &json!({"type":"ping"})),
    ];
    for (index, block) in message["content"].as_array().unwrap().iter().enumerate() {
        events.push(event(
            "content_block_start",
            &json!({"type":"content_block_start",
            "index":index, "content_block":block}),
        ));
        events.push(event(
            "content_block_stop",
            &json!({"type":"content_block_stop", "index":index}),
        ));
    }
    events.push(event(
        "message_delta",
        &json!({"type":"message_delta",
        "delta":{"stop_reason":message["stop_reason"], "stop_sequence":null,
            "stop_details":message.get("stop_details")}, "usage":message["usage"]}),
    ));
    events.push(event("message_stop", &json!({"type":"message_stop"})));
    events
}
