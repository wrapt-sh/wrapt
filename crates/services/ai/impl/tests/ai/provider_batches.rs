#![allow(clippy::unwrap_used)]

use crate::support;

use futures_util::StreamExt;
use serde_json::{Value, json};
use support::{message, provider, request};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path},
};
use wrapt_ai::provider::{BatchRequest, BatchRequestItem, BatchResult, Provider};
use wrapt_ai_api::{BatchId, BatchProcessing, StopReason};

fn batch(results_url: &str) -> Value {
    json!({"id":"msgbatch_sample", "type":"message_batch", "processing_status":"ended",
        "request_counts":{"processing":0,"succeeded":1,"errored":1,"canceled":1,"expired":1},
        "ended_at":"2026-10-25T12:00:00Z", "results_url":results_url, "unknown":true})
}

#[tokio::test]
async fn create_get_stream_all_jsonl_result_types_and_cancel() {
    let server = MockServer::start().await;
    let url = format!(
        "{}/v1/messages/batches/msgbatch_sample/results",
        server.uri()
    );
    for (verb, endpoint) in [
        ("POST", "/v1/messages/batches"),
        ("GET", "/v1/messages/batches/msgbatch_sample"),
        ("POST", "/v1/messages/batches/msgbatch_sample/cancel"),
    ] {
        Mock::given(method(verb))
            .and(path(endpoint))
            .and(header("user-agent", "wrapt-ai"))
            .respond_with(ResponseTemplate::new(200).set_body_json(batch(&url)))
            .expect(1)
            .mount(&server)
            .await;
    }
    let lines = [
        json!({"custom_id":"succeeded", "result":{"type":"succeeded","message":message("model_context_window_exceeded")}}),
        json!({"custom_id":"errored", "result":{"type":"errored","error":{"type":"error",
            "error":{"type":"overloaded_error","message":support::KEY}}}}),
        json!({"custom_id":"canceled", "result":{"type":"canceled"}}),
        json!({"custom_id":"expired", "result":{"type":"expired"}}),
    ];
    let jsonl = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\r\n");
    Mock::given(method("GET"))
        .and(path("/v1/messages/batches/msgbatch_sample/results"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("request-id", "req_batch_results")
                .set_body_raw(jsonl, "application/x-jsonl"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider(&server.uri());
    let mut params = request();
    params.stream = true;
    let created = provider
        .batch_create(&BatchRequest {
            requests: vec![BatchRequestItem {
                custom_id: "sample_1".into(),
                params,
            }],
        })
        .await
        .unwrap();
    assert_eq!(created.body.id, BatchId("msgbatch_sample".into()));
    let status = provider.batch_get(&created.body.id).await.unwrap();
    assert_eq!(status.body.processing_status, BatchProcessing::Ended);
    assert_eq!(status.body.request_counts.expired, 1);
    let mut results = provider
        .batch_results(status.body.results_url.as_deref().unwrap())
        .await
        .unwrap();
    assert_eq!(
        results.metadata.request_id.as_deref(),
        Some("req_batch_results")
    );
    let mut items = Vec::new();
    while let Some(item) = results.next().await {
        items.push(item.unwrap());
    }
    assert_eq!(
        items
            .iter()
            .map(|item| item.custom_id.as_str())
            .collect::<Vec<_>>(),
        ["succeeded", "errored", "canceled", "expired"]
    );
    match &items[0].result {
        BatchResult::Succeeded { message } => assert_eq!(
            message.stop_reason,
            Some(StopReason::ModelContextWindowExceeded)
        ),
        _ => panic!("expected success"),
    }
    match &items[1].result {
        BatchResult::Errored { error } => {
            assert!(!format!("{error:?} {error}").contains(support::KEY));
        }
        _ => panic!("expected error"),
    }
    assert!(matches!(items[2].result, BatchResult::Canceled));
    assert!(matches!(items[3].result, BatchResult::Expired));
    provider.batch_cancel(&created.body.id).await.unwrap();
    let received = server.received_requests().await.unwrap();
    let create = received
        .iter()
        .find(|req| req.url.path() == "/v1/messages/batches")
        .unwrap();
    let body: Value = create.body_json().unwrap();
    let params = body["requests"][0]["params"].as_object().unwrap();
    assert!(!params.contains_key("stream"));
    assert!(!params.contains_key("fallbacks"));
    assert!(!params.contains_key("speed"));
    assert!(!create.headers.contains_key("anthropic-beta"));
}

#[tokio::test]
async fn results_urls_cannot_send_credentials_to_another_origin_and_ids_are_path_segments() {
    let server = MockServer::start().await;
    let provider = provider(&server.uri());
    assert!(
        provider
            .batch_results("https://untrusted.example/results")
            .await
            .is_err()
    );
    assert!(
        provider
            .batch_get(&BatchId("../messages?key=sample".into()))
            .await
            .is_err()
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}
