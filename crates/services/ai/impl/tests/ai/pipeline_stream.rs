#![allow(clippy::unwrap_used)]
use crate::pipeline_support;
use async_trait::async_trait;
use futures_util::{StreamExt, TryStreamExt};
use http::HeaderMap;
use pipeline_support::*;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wrapt_ai::{
    AiConfig, OverrideSource,
    body::{BodyRecord, BodySink, BodySinkError},
    metrics::Metrics,
    testing::ScriptedResponse,
};
use wrapt_ai_api::{AiError, AiService, OnTruncated, Output, RouteSpec, StreamEvent};

fn deltas(stop: &str) -> Vec<String> {
    let mut events = wire::events_for(&wire::message(stop));
    events.insert(3,wire::event("content_block_delta",&json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":" first"}})));
    events
}

fn text_events(stop: &str, text: &str) -> Vec<String> {
    let mut message = wire::message(stop);
    message["content"] = json!([{"type":"text", "text":""}]);
    let mut events = wire::events_for(&message);
    events.insert(
        3,
        wire::event(
            "content_block_delta",
            &json!({
                "type":"content_block_delta", "index":0,
                "delta":{"type":"text_delta", "text":text}
            }),
        ),
    );
    events
}

fn assert_replacement(events: &[StreamEvent], partial: &str, final_text: &str, value: &Value) {
    // Assert the wire contract too, without requiring Reset to exist for the red run.
    let serialized = serde_json::to_value(events).unwrap();
    let serialized = serialized.as_array().unwrap();
    assert_eq!(serialized[0], json!({"TextDelta":partial}));
    assert_eq!(serialized[1], json!("Reset"));
    assert_eq!(serialized[2], json!({"TextDelta":final_text}));
    assert_eq!(events.len(), 4);
    let mut replayed = String::new();
    for event in serialized {
        if event == "Reset" {
            replayed.clear();
        } else if let Some(text) = event.get("TextDelta").and_then(Value::as_str) {
            replayed.push_str(text);
        }
    }
    assert_eq!(replayed, final_text);
    let Some(StreamEvent::Done(done)) = events.last() else {
        panic!("expected final Done event");
    };
    assert_eq!(&done.value, value);
}

#[tokio::test]
async fn stream_transient_retry_resets_partial_text() {
    let db = database().await;
    let mut failed = text_events("end_turn", "Hel");
    failed.truncate(4);
    failed.push(wire::event(
        "error",
        &json!({
            "type":"error", "error":{"type":"overloaded_error", "message":"fictional overload"}
        }),
    ));
    let p = fake(vec![
        ScriptedResponse::sse(200, HeaderMap::new(), failed),
        ScriptedResponse::sse(200, HeaderMap::new(), text_events("end_turn", "Hello")),
    ]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let events: Vec<_> = ai
        .stream(&cx(), r, input())
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_replacement(&events, "Hel", "Hello", &json!("Hello"));
    assert_eq!(p.requests().len(), 2);
    assert_eq!(rows(&db).await[0]["attempts"], 2);
    db.close().await.unwrap();
}

#[tokio::test]
async fn stream_truncation_retry_resets_partial_text() {
    let db = database().await;
    let p = fake(vec![
        ScriptedResponse::sse(200, HeaderMap::new(), text_events("max_tokens", "Hel")),
        ScriptedResponse::sse(200, HeaderMap::new(), text_events("end_turn", "Hello")),
    ]);
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            on_truncated: OnTruncated::RetryOnce { max_tokens: 8000 },
            ..g3::ROUTE
        },
    );
    let events: Vec<_> = ai
        .stream(&cx(), r, input())
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_replacement(&events, "Hel", "Hello", &json!("Hello"));
    assert_eq!(p.requests()[1]["max_tokens"], 8000);
    assert_eq!(rows(&db).await[1]["kind"], "truncation_retry");
    db.close().await.unwrap();
}

#[tokio::test]
async fn stream_schema_retry_resets_invalid_text() {
    let db = database().await;
    let p = fake(vec![
        ScriptedResponse::sse(
            200,
            HeaderMap::new(),
            text_events("end_turn", r#"{"answer":"x"}"#),
        ),
        ScriptedResponse::sse(
            200,
            HeaderMap::new(),
            text_events("end_turn", r#"{"answer":"valid"}"#),
        ),
    ]);
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            output: Output::Json(g3::schema),
            ..g3::ROUTE
        },
    );
    let events: Vec<_> = ai
        .stream(&cx(), r, input())
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_replacement(
        &events,
        r#"{"answer":"x"}"#,
        r#"{"answer":"valid"}"#,
        &json!({"answer":"valid"}),
    );
    assert_eq!(rows(&db).await[1]["kind"], "schema_retry");
    db.close().await.unwrap();
}

#[tokio::test]
async fn stream_retry_without_deltas_emits_no_reset() {
    let db = database().await;
    let p = fake(vec![
        error(529, "0"),
        ScriptedResponse::sse(200, HeaderMap::new(), text_events("end_turn", "Hello")),
    ]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let events: Vec<_> = ai
        .stream(&cx(), r, input())
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0], StreamEvent::TextDelta("Hello".into()));
    assert!(matches!(events[1], StreamEvent::Done(_)));
    assert_eq!(p.requests().len(), 2);
    db.close().await.unwrap();
}

#[tokio::test]
async fn stream_pause_turn_continuation_keeps_text_without_reset() {
    let db = database().await;
    let p = fake(vec![
        ScriptedResponse::sse(200, HeaderMap::new(), text_events("pause_turn", "Hel")),
        ScriptedResponse::sse(200, HeaderMap::new(), text_events("end_turn", "lo")),
    ]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let events: Vec<_> = ai
        .stream(&cx(), r, input())
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0], StreamEvent::TextDelta("Hel".into()));
    assert_eq!(events[1], StreamEvent::TextDelta("lo".into()));
    assert!(matches!(events[2], StreamEvent::Done(_)));
    assert_eq!(p.requests()[1]["messages"][1]["content"][0]["text"], "Hel");
    db.close().await.unwrap();
}

#[tokio::test]
async fn stream_yields_text_and_done_and_call_above_threshold_uses_sse() {
    let db = database().await;
    let p = fake(vec![
        ScriptedResponse::sse(200, HeaderMap::new(), deltas("end_turn")),
        ScriptedResponse::sse(200, HeaderMap::new(), deltas("end_turn")),
    ]);
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            max_tokens: 16001,
            ..g3::ROUTE
        },
    );
    let mut s = ai.stream(&cx(), r, input()).await.unwrap();
    assert_eq!(
        s.next().await.unwrap().unwrap(),
        StreamEvent::TextDelta(" first".into())
    );
    assert!(matches!(
        s.next().await.unwrap().unwrap(),
        StreamEvent::Done(_)
    ));
    assert!(s.next().await.is_none());
    ai.call(&cx(), r, input()).await.unwrap();
    assert!(p.requests().iter().all(|r| r["stream"] == true));
    assert_eq!(rows(&db).await.len(), 2);
    db.close().await.unwrap();
}
#[tokio::test]
async fn stream_context_exhaustion_is_terminal_without_retry() {
    let db = database().await;
    let p = fake(vec![ScriptedResponse::sse(
        200,
        HeaderMap::new(),
        deltas("model_context_window_exceeded"),
    )]);
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            on_truncated: OnTruncated::RetryOnce { max_tokens: 8000 },
            ..g3::ROUTE
        },
    );
    let mut s = ai.stream(&cx(), r, input()).await.unwrap();
    assert!(matches!(
        s.next().await.unwrap(),
        Ok(StreamEvent::TextDelta(_))
    ));
    assert_eq!(
        s.next().await.unwrap().unwrap_err(),
        AiError::Truncated {
            context_window: true
        }
    );
    assert!(s.next().await.is_none());
    assert_eq!(p.requests().len(), 1);
    db.close().await.unwrap();
}
#[tokio::test]
async fn dropping_stream_cancels_upstream_and_finishes_its_record() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
    let db = database().await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(10))
                .set_body_string(deltas("end_turn").concat())
                .insert_header("content-type", "text/event-stream"),
        )
        .mount(&server)
        .await;
    let (ai, r) = make(&db, Arc::new(wire::provider(&server.uri())), g3::ROUTE);
    let s = ai.stream(&cx(), r, input()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while rows(&db).await.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(s);
    tokio::time::timeout(Duration::from_secs(2), async {
        while rows(&db).await[0]["finished_at"].is_null() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(rows(&db).await[0]["outcome"], "cancelled");
    db.close().await.unwrap();
}
#[derive(Default)]
struct Sink {
    records: Mutex<Vec<BodyRecord>>,
    fail: bool,
}
#[async_trait]
impl BodySink for Sink {
    async fn store(&self, r: BodyRecord) -> Result<(), BodySinkError> {
        self.records.lock().unwrap().push(r);
        if self.fail {
            Err(BodySinkError)
        } else {
            Ok(())
        }
    }
}
#[tokio::test]
async fn body_sink_is_content_only_and_failure_does_not_fail_call() {
    let db = database().await;
    let sink = Arc::new(Sink {
        fail: true,
        ..Default::default()
    });
    let metrics = Arc::new(Metrics::default());
    let (ai, r) = configured(
        &db,
        fake(vec![answer("end_turn", "fictional response")]),
        g3::ROUTE,
        OverrideSource::default(),
        sink.clone(),
        metrics.clone(),
        AiConfig::default(),
    );
    let result = ai.call(&cx(), r, input()).await.unwrap();
    let records = sink.records.lock().unwrap().clone();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].ai_call_id, result.provenance.ai_call_id);
    assert_eq!(records[0].route, r.id);
    assert!(records[0].data_classes.is_empty());
    let serialized = serde_json::to_string(&records[0]).unwrap();
    assert!(serialized.contains("PROMPT_CANARY"));
    assert!(!serialized.contains(wire::KEY));
    assert!(records[0].response.is_ok());
    let m = metrics.snapshot();
    assert_eq!(
        m.calls_total[&(r.id.into(), "claude-opus-5-5".into(), "succeeded".into())],
        1
    );
    assert_eq!(
        m.tokens_total[&(r.id.into(), "claude-opus-5-5".into(), "cache_read".into())],
        6
    );
    assert_eq!(m.latency_seconds[r.id].count, 1);
    db.close().await.unwrap();
}
#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Buffer {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
#[tokio::test]
async fn spans_and_metrics_include_required_fields_without_content() {
    use tracing::instrument::WithSubscriber;
    let db = database().await;
    let output = Buffer::default();
    let buf = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
        .with_writer(move || buf.clone())
        .finish();
    let metrics = Arc::new(Metrics::default());
    let (ai, r) = configured(
        &db,
        fake(vec![answer("end_turn", "RESPONSE_CANARY_fictional")]),
        g3::ROUTE,
        OverrideSource::default(),
        Arc::new(wrapt_ai::body::NoopBodySink),
        metrics,
        AiConfig::default(),
    );
    ai.call(&cx(), r, input())
        .with_subscriber(subscriber)
        .await
        .unwrap();
    let text = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
    for field in [
        "gen_ai.chat",
        "gen_ai.system",
        "gen_ai.operation.name",
        "gen_ai.request.model",
        "gen_ai.response.model",
        "gen_ai.request.max_tokens",
        "gen_ai.response.id",
        "gen_ai.response.finish_reasons",
        "gen_ai.usage.input_tokens",
        "gen_ai.usage.output_tokens",
        "wrapt.route",
        "wrapt.prompt_version",
        "wrapt.lane",
        "wrapt.stop_reason",
        "wrapt.refusal_category",
        "wrapt.ai_call_id",
        "ai_calls_total",
        "ai_tokens_total",
        "ai_latency_seconds",
    ] {
        assert!(text.contains(field), "missing {field}: {text}");
    }
    for secret in [
        "PROMPT_CANARY",
        "RESPONSE_CANARY",
        "PRIVATE_provider_canary",
        wire::KEY,
    ] {
        assert!(!text.contains(secret));
    }
    db.close().await.unwrap();
}

#[tokio::test]
async fn sink_receives_stable_error_code_and_refusal_metrics_include_category() {
    let db = database().await;
    let mut refused = wire::message("refusal");
    refused["stop_details"] = json!({"category":"fictional_safety"});
    let p = fake(vec![
        ScriptedResponse::json(200, HeaderMap::new(), refused),
        error(401, "0"),
    ]);
    let sink = Arc::new(Sink::default());
    let metrics = Arc::new(Metrics::default());
    let (ai, r) = configured(
        &db,
        p,
        g3::ROUTE,
        OverrideSource::default(),
        sink.clone(),
        metrics.clone(),
        AiConfig::default(),
    );
    assert_eq!(
        ai.call(&cx(), r, input()).await.unwrap_err(),
        AiError::Refused {
            category: Some("fictional_safety".into())
        }
    );
    assert_eq!(ai.call(&cx(), r, input()).await.unwrap_err(), AiError::Auth);
    let records = sink.records.lock().unwrap().clone();
    assert!(records[0].response.is_ok());
    assert_eq!(records[1].response, Err("auth".into()));
    assert_eq!(
        metrics.snapshot().refusals_total[&(r.id.into(), "fictional_safety".into())],
        1
    );
    db.close().await.unwrap();
}

struct PendingSink;
#[async_trait]
impl BodySink for PendingSink {
    async fn store(&self, _record: BodyRecord) -> Result<(), BodySinkError> {
        std::future::pending().await
    }
}

#[tokio::test]
async fn route_timeout_also_bounds_a_body_sink_that_never_completes() {
    let db = database().await;
    let (ai, r) = configured(
        &db,
        fake(vec![answer("end_turn", "ok")]),
        RouteSpec {
            timeout: Duration::from_secs(1),
            ..g3::ROUTE
        },
        OverrideSource::default(),
        Arc::new(PendingSink),
        Arc::new(Metrics::default()),
        AiConfig::default(),
    );
    let result = tokio::time::timeout(Duration::from_secs(3), ai.call(&cx(), r, input())).await;
    assert_eq!(result.unwrap().unwrap_err(), AiError::Timeout);
    let rows = finished_rows(&db).await;
    assert_eq!(rows[0]["outcome"], "timeout");
    assert!(!rows[0]["finished_at"].is_null());
    db.close().await.unwrap();
}
