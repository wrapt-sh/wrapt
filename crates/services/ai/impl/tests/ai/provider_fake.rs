#![allow(clippy::unwrap_used)]

use crate::support;

use futures_util::StreamExt;
use http::HeaderMap;
use support::{events_for, message, request};
use wrapt_ai::provider::{Provider, ProviderStreamEvent};
use wrapt_ai::testing::{FakeProvider, ScriptedResponse};

#[tokio::test]
async fn scripts_json_sse_jsonl_and_errors_and_records_only_bodies() {
    let mut headers = HeaderMap::new();
    headers.insert("retry-after", "7".parse().unwrap());
    let fake = FakeProvider::new(vec![
        ScriptedResponse::json(200, HeaderMap::new(), message("end_turn")),
        ScriptedResponse::sse(200, HeaderMap::new(), events_for(&message("refusal"))),
        ScriptedResponse::jsonl(
            200,
            HeaderMap::new(),
            "{\"custom_id\":\"sample\",\"result\":{\"type\":\"expired\"}}\n".into(),
        ),
        ScriptedResponse::json(
            429,
            headers,
            serde_json::json!({"error":{"type":"rate_limit_error","message":support::KEY}}),
        ),
    ]);
    assert_eq!(
        fake.send(&request()).await.unwrap().body.stop_reason,
        Some(wrapt_ai_api::StopReason::EndTurn)
    );
    let mut stream = fake.stream(&request()).await.unwrap();
    let mut completed = false;
    while let Some(event) = stream.next().await {
        if let ProviderStreamEvent::Done(message) = event.unwrap() {
            assert_eq!(message.stop_reason, Some(wrapt_ai_api::StopReason::Refusal));
            completed = true;
        }
    }
    assert!(completed);
    let mut results = fake
        .batch_results("https://provider.example/results")
        .await
        .unwrap();
    assert_eq!(results.next().await.unwrap().unwrap().custom_id, "sample");
    assert!(results.next().await.is_none());
    assert_eq!(
        fake.send(&request()).await.unwrap_err().retry_after,
        Some(std::time::Duration::from_secs(7))
    );
    assert!(fake.send(&request()).await.is_err());
    let recorded = fake.requests();
    assert_eq!(recorded.len(), 5);
    assert_eq!(recorded[0]["model"], "claude-opus-5-5");
    assert_eq!(recorded[1]["stream"], true);
    assert!(
        !serde_json::to_string(&recorded)
            .unwrap()
            .contains(support::KEY)
    );
    assert!(!format!("{fake:?}").contains(support::KEY));
}
