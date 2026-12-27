#![allow(clippy::unwrap_used)]

use crate::support;

use futures_util::StreamExt;
use serde_json::{Value, json};
use support::{event, events_for, message, provider, request};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
use wrapt_ai::provider::{ErrorClass, Provider, ProviderStreamEvent};

#[tokio::test]
async fn accumulates_text_thinking_signatures_tool_input_and_mid_stream_refusal() {
    let server = MockServer::start().await;
    let mut fixture = message("refusal");
    fixture["content"] = json!([
        {"type":"thinking", "thinking":"sample thought", "signature":"signed"},
        {"type":"tool_use", "id":"tool_sample", "name":"sample_lookup", "input":{"q":"sample"}},
        {"type":"text", "text":"Hello, sample!"}
    ]);
    fixture["stop_details"] = json!({"category":"sample_category"});
    let original = events_for(&fixture);
    let mut events = original[..2].to_vec();
    for (index, initial, deltas) in [
        (
            0,
            json!({"type":"thinking", "thinking":"", "signature":""}),
            vec![
                json!({"type":"thinking_delta","thinking":"sample "}),
                json!({"type":"thinking_delta","thinking":"thought"}),
                json!({"type":"signature_delta","signature":"sig"}),
                json!({"type":"signature_delta","signature":"ned"}),
            ],
        ),
        (
            1,
            json!({"type":"tool_use", "id":"tool_sample", "name":"sample_lookup", "input":{}}),
            vec![
                json!({"type":"input_json_delta","partial_json":"{\"q\":"}),
                json!({"type":"input_json_delta","partial_json":"\"sample\"}"}),
            ],
        ),
        (
            2,
            json!({"type":"text","text":""}),
            vec![
                json!({"type":"text_delta","text":"Hello, "}),
                json!({"type":"text_delta","text":"sample!"}),
            ],
        ),
    ] {
        events.push(event(
            "content_block_start",
            &json!({"type":"content_block_start","index":index,"content_block":initial}),
        ));
        for delta in deltas {
            events.push(event(
                "content_block_delta",
                &json!({"type":"content_block_delta","index":index,"delta":delta}),
            ));
        }
        events.push(event(
            "content_block_stop",
            &json!({"type":"content_block_stop","index":index}),
        ));
    }
    events.extend_from_slice(&original[original.len() - 2..]);
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("request-id", "req_stream_sample")
                .set_body_raw(events.concat(), "text/event-stream"),
        )
        .mount(&server)
        .await;
    let mut stream = provider(&server.uri()).stream(&request()).await.unwrap();
    assert_eq!(
        stream.metadata.request_id.as_deref(),
        Some("req_stream_sample")
    );
    let mut text = Vec::new();
    let mut done = None;
    while let Some(event) = stream.next().await {
        match event.unwrap() {
            ProviderStreamEvent::TextDelta(delta) => text.push(delta),
            ProviderStreamEvent::Done(message) => done = Some(*message),
        }
    }
    assert_eq!(text, ["Hello, ", "sample!"]);
    let expected = serde_json::from_value(fixture).unwrap();
    assert_eq!(done.unwrap(), expected);
}

#[tokio::test]
async fn error_event_is_terminal_and_truncated_or_malformed_streams_fail() {
    let start = events_for(&message("end_turn"))[0].clone();
    let cases = [
        (
            format!(
                "{start}{}{}",
                event(
                    "error",
                    &json!({"type":"error","error":{
            "type":"overloaded_error","message":"private sample text"}})
                ),
                event("message_stop", &json!({"type":"message_stop"}))
            ),
            ErrorClass::Overloaded,
        ),
        (start.clone(), ErrorClass::Protocol),
        (
            format!("{start}event: content_block_delta\ndata: not-json\n\n"),
            ErrorClass::Protocol,
        ),
        (
            format!(
                "{start}{}",
                event(
                    "content_block_delta",
                    &json!({"type":"content_block_delta",
            "index":9,"delta":{"type":"text_delta","text":"sample"}})
                )
            ),
            ErrorClass::Protocol,
        ),
    ];
    for (body, class) in cases {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
            .mount(&server)
            .await;
        let mut stream = provider(&server.uri()).stream(&request()).await.unwrap();
        assert_eq!(stream.next().await.unwrap().unwrap_err().class, class);
        assert!(stream.next().await.is_none());
    }
}

#[tokio::test]
async fn future_deltas_are_ignored_and_citation_deltas_are_kept_for_echo() {
    let fixture = message("end_turn");
    let mut events = events_for(&fixture);
    events.insert(3,event("content_block_delta",&json!({"type":"content_block_delta","index":0,
        "delta":{"type":"citations_delta","citation":{"url":"https://sample.example","cited_text":"sample"}}})));
    events.insert(
        4,
        event(
            "content_block_delta",
            &json!({"type":"content_block_delta","index":0,
        "delta":{"type":"future_delta","sample":true}}),
        ),
    );
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(events.concat(), "text/event-stream"))
        .mount(&server)
        .await;
    let mut req = request();
    req.stream = true;
    let result = provider(&server.uri()).send(&req).await.unwrap();
    assert_eq!(
        result.body.content[0]["citations"][0]["cited_text"],
        "sample"
    );
    assert_ne!(result.body.content[0], Value::Null);
}
