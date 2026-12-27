#![allow(clippy::unwrap_used)]

use crate::support;

use futures_util::StreamExt;
use serde_json::{Value, json};
use support::{KEY, events_for, message, provider, request};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path},
};
use wrapt_ai::provider::wire::{ContentBlock, MessageResponse};
use wrapt_ai::provider::{Provider, ProviderStreamEvent};
use wrapt_ai_api::StopReason;

#[tokio::test]
async fn headers_and_body_snapshot_and_beta_is_conditional() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", KEY))
        .and(header("anthropic-version", "2026-10-21"))
        .and(header("content-type", "application/json"))
        .and(header("user-agent", "wrapt-ai"))
        .respond_with(ResponseTemplate::new(200).set_body_json(message("end_turn")))
        .expect(2)
        .mount(&server)
        .await;
    let provider = provider(&server.uri());
    assert_eq!(provider.id(), "anthropic");
    let mut req = request();
    provider.send(&req).await.unwrap();
    req.fallbacks = None;
    provider.send(&req).await.unwrap();
    let received = server.received_requests().await.unwrap();
    assert_eq!(
        received[0].headers["anthropic-beta"],
        "server-side-fallback-2026-07-01"
    );
    assert!(!received[1].headers.contains_key("anthropic-beta"));
    let body: Value = received[0].body_json().unwrap();
    insta::assert_json_snapshot!("messages_request", body);
    assert!(!body.to_string().contains(KEY));
}

#[tokio::test]
async fn every_stop_reason_in_json_and_sse_and_optional_refusal_details() {
    let stops = [
        "end_turn",
        "stop_sequence",
        "max_tokens",
        "model_context_window_exceeded",
        "refusal",
        "tool_use",
        "pause_turn",
        "future_reason",
    ];
    for reason in stops {
        for category in [None, Some("sample_category")] {
            let server = MockServer::start().await;
            let mut fixture = message(reason);
            if let Some(category) = category {
                fixture["stop_details"] = json!({"category":category});
            }
            Mock::given(method("POST"))
                .and(path("/v1/messages"))
                .respond_with(ResponseTemplate::new(200).set_body_json(&fixture))
                .mount(&server)
                .await;
            let provider = provider(&server.uri());
            let direct = provider.send(&request()).await.unwrap().body;
            assert_eq!(direct.stop_reason, Some(StopReason::from(reason)));
            assert_eq!(
                direct.stop_details.as_ref().map(|d| d.category.as_deref()),
                category.map(Some)
            );
            server.reset().await;
            Mock::given(method("POST"))
                .and(path("/v1/messages"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_raw(events_for(&fixture).concat(), "text/event-stream"),
                )
                .mount(&server)
                .await;
            let mut stream = provider.stream(&request()).await.unwrap();
            let mut done = None;
            while let Some(event) = stream.next().await {
                if let ProviderStreamEvent::Done(message) = event.unwrap() {
                    done = Some(*message);
                }
            }
            assert_eq!(done.unwrap(), direct);
        }
    }
}

#[tokio::test]
async fn raw_blocks_unknown_fields_fallback_and_web_search_views() {
    let server = MockServer::start().await;
    let mut fixture = message("pause_turn");
    fixture["future_top_level"] = json!({"sample":true});
    fixture["content"] = json!([
        {"type":"thinking", "thinking":"sample thought", "signature":"opaque-signature", "future":1},
        {"type":"redacted_thinking", "data":"opaque-data"},
        {"type":"tool_use", "id":"tool_sample", "name":"sample_lookup", "input":{"q":"sample"}},
        {"type":"server_tool_use", "id":"srv_sample", "name":"web_search", "input":{"query":"sample"}},
        {"type":"web_search_tool_result", "tool_use_id":"srv_sample", "content":[
            {"url":"https://research.example/page", "title":"Sample", "encrypted_content":"opaque", "page_age":"1 day"}]},
        {"type":"web_search_tool_result", "tool_use_id":"srv_failed", "content":{
            "type":"web_search_tool_result_error", "error_code":"unavailable"}},
        {"type":"fallback", "model":"claude-sonnet-5-5", "reason":"sample"},
        {"type":"future_block", "payload":{"sample":[1,2,3]}},
        {"type":"text", "text":"sample answer", "citations":[{"type":"web_search_result_location",
            "url":"https://research.example/page", "cited_text":"sample citation", "future":true}]}
    ]);
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&fixture))
        .mount(&server)
        .await;
    let result = provider(&server.uri()).send(&request()).await.unwrap().body;
    assert_eq!(
        result.content,
        fixture["content"].as_array().unwrap().clone()
    );
    assert_eq!(result.usage.iterations, Some(json!(2)));
    assert_eq!(result.usage.inference_geo.as_deref(), Some("global"));
    assert_eq!(result.usage.tokens().web_search_requests, 1);
    assert_eq!(result.usage.tokens().cache_read_tokens, 6);
    assert_eq!(result.usage.tokens().cache_creation_tokens, 3);
    let blocks: Vec<_> = result.blocks().collect();
    assert!(matches!(blocks[0], ContentBlock::Thinking { .. }));
    assert!(matches!(blocks[1], ContentBlock::RedactedThinking { .. }));
    assert!(matches!(blocks[2], ContentBlock::ToolUse { .. }));
    assert!(matches!(blocks[3], ContentBlock::ServerToolUse { .. }));
    assert!(matches!(
        blocks[4],
        ContentBlock::WebSearchToolResult { .. }
    ));
    assert!(matches!(
        blocks[5],
        ContentBlock::WebSearchToolResult { .. }
    ));
    assert!(matches!(blocks[6], ContentBlock::Fallback { .. }));
    assert!(matches!(blocks[7], ContentBlock::Unknown));
    assert!(matches!(blocks[8], ContentBlock::Text { .. }));
    let roundtrip: MessageResponse =
        serde_json::from_value(serde_json::to_value(&result).unwrap()).unwrap();
    assert_eq!(roundtrip.content, result.content);
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(events_for(&fixture).concat(), "text/event-stream"),
        )
        .mount(&server)
        .await;
    let mut req = request();
    req.stream = true;
    let streamed = provider(&server.uri()).send(&req).await.unwrap().body;
    assert_eq!(streamed, result);
}

#[tokio::test]
async fn successful_response_headers_are_available_for_the_gate() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("request-id", "req_success")
                .insert_header("anthropic-ratelimit-input-tokens-limit", "1000")
                .insert_header("anthropic-ratelimit-input-tokens-remaining", "500")
                .set_body_json(message("end_turn")),
        )
        .mount(&server)
        .await;
    let result = provider(&server.uri()).send(&request()).await.unwrap();
    assert_eq!(result.metadata.request_id.as_deref(), Some("req_success"));
    assert_eq!(result.metadata.rate_limits.input_tokens.limit, Some(1000));
    assert_eq!(
        result.metadata.rate_limits.input_tokens.remaining,
        Some(500)
    );
}

#[tokio::test]
async fn send_accumulates_mandatory_streaming_above_16000_tokens() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            events_for(&message("model_context_window_exceeded")).concat(),
            "text/event-stream",
        ))
        .mount(&server)
        .await;
    let mut req = request();
    req.max_tokens = 16_001;
    let result = provider(&server.uri()).send(&req).await.unwrap();
    assert_eq!(
        result.body.stop_reason,
        Some(StopReason::ModelContextWindowExceeded)
    );
    let received = server.received_requests().await.unwrap();
    assert_eq!(received[0].body_json::<Value>().unwrap()["stream"], true);
}
