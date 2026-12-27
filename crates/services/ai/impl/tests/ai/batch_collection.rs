#![allow(clippy::unwrap_used)]
use crate::pipeline_support;
use http::HeaderMap;
use pipeline_support::*;
use serde_json::{Value, json};
use std::sync::Arc;
use wrapt_ai::{
    Ai, AiConfig, NoopBodySink, OverrideSource, Registry, metrics::Metrics,
    testing::ScriptedResponse,
};
use wrapt_ai_api::{
    AiError, AiService, BatchId, BatchItem, BatchProcessing, CallInput, Fallback, Lane, RouteSpec,
};

fn spec() -> RouteSpec {
    RouteSpec {
        batchable: true,
        lane: Lane::Pipeline,
        fallback: Fallback::ServerDefault,
        ..g3::ROUTE
    }
}
fn state() -> Value {
    json!({"id":"batch_sample", "processing_status":"ended", "request_counts":{"processing":0,"succeeded":1,"errored":1,"canceled":1,"expired":1}, "ended_at":"2026-10-25T12:00:00Z", "results_url":"https://provider.example/results"})
}
fn status() -> ScriptedResponse {
    ScriptedResponse::json(200, HeaderMap::new(), state())
}
fn item(id: &str) -> BatchItem {
    BatchItem {
        custom_id: id.into(),
        input: input(),
    }
}
fn success(id: &str, stop: &str) -> Value {
    json!({"custom_id":id, "result":{"type":"succeeded","message":wire::message(stop)}})
}
fn errored(id: &str, kind: &str) -> Value {
    json!({"custom_id":id, "result":{"type":"errored","error":{"type":"error","error":{"type":kind,"message":"PRIVATE_PROVIDER_CANARY"}}}})
}
fn result_script(p: &wrapt_ai::testing::FakeProvider, lines: &[Value]) {
    p.push(status());
    p.push(ScriptedResponse::jsonl(
        200,
        HeaderMap::new(),
        lines.iter().map(|v| format!("{v}\n")).collect(),
    ));
}
async fn manifest(db: &wrapt_testkit::TestDb) -> Vec<Value> {
    sqlx::query_scalar("SELECT to_jsonb(i) FROM ai.batch_item i ORDER BY custom_id")
        .fetch_all(db.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn submit_has_no_fallback_or_stream_and_manifest_has_only_attribution() {
    let db = database().await;
    let p = fake(vec![status(), status(), status()]);
    let (ai, r) = make(&db, p.clone(), spec());
    let cx = cx();
    let batch = ai
        .batch_submit(&cx, r, vec![item("a"), item("b")])
        .await
        .unwrap();
    assert_eq!(batch, BatchId("batch_sample".into()));
    let sent = p.requests()[0].clone();
    for request in sent["requests"].as_array().unwrap() {
        assert!(request["params"].get("fallbacks").is_none());
        assert!(request["params"].get("stream").is_none());
    }
    let header: Value = sqlx::query_scalar("SELECT to_jsonb(b) FROM ai.batch b")
        .fetch_one(db.admin())
        .await
        .unwrap();
    assert_eq!(header["actor"], serde_json::to_value(cx.actor()).unwrap());
    assert_eq!(header["item_count"], 2);
    let rows = manifest(&db).await;
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!(row["state"], "pending");
        assert_eq!(row["input_refs"], json!(["N-7"]));
        assert_eq!(row["run_ref"], "L-3/run-2");
        assert_eq!(row.as_object().unwrap().len(), 9);
    }
    assert!(
        !serde_json::to_string(&(header, rows))
            .unwrap()
            .contains("PROMPT_CANARY")
    );
    let s = ai.batch_status(&cx, &batch).await.unwrap();
    assert_eq!(s.processing, BatchProcessing::Ended);
    assert_eq!(s.counts.expired, 1);
    assert!(s.ended.is_some());
    ai.batch_cancel(&cx, &batch).await.unwrap();
    assert_eq!(p.requests().len(), 3);
    db.close().await.unwrap();
}
#[tokio::test]
async fn invalid_submission_is_rejected_before_transport() {
    let db = database().await;
    let p = fake(vec![]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    assert_eq!(
        ai.batch_submit(&cx(), r, vec![item("a")])
            .await
            .unwrap_err(),
        AiError::InvalidRequest
    );
    let (ai, r) = make(&db, p.clone(), spec());
    for items in [
        vec![],
        vec![item("a"), item("a")],
        vec![item("bad.id")],
        vec![item(&"x".repeat(65))],
    ] {
        assert_eq!(
            ai.batch_submit(&cx(), r, items).await.unwrap_err(),
            AiError::InvalidRequest
        );
    }
    let mut classified = item("a");
    classified.input.classes = vec![wrapt_core::principal::DataClass::CrmPii];
    assert!(matches!(
        ai.batch_submit(&cx(), r, vec![classified]).await,
        Err(AiError::ClassNotAllowed { .. })
    ));
    assert!(p.requests().is_empty());
    db.close().await.unwrap();
}
#[tokio::test]
async fn manifest_failure_rolls_back_all_items_and_cancels_accepted_batch() {
    let db = database().await;
    sqlx::query(
        "ALTER TABLE ai.batch_item ADD CONSTRAINT fail_fixture CHECK (custom_id <> 'fail')",
    )
    .execute(db.admin())
    .await
    .unwrap();
    let p = fake(vec![status(), status()]);
    let (ai, r) = make(&db, p.clone(), spec());
    assert_eq!(
        ai.batch_submit(&cx(), r, vec![item("a"), item("fail")])
            .await
            .unwrap_err(),
        AiError::Unavailable
    );
    assert_eq!(p.requests().len(), 2);
    assert!(p.requests()[1].is_null());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM ai.batch")
        .fetch_one(db.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(manifest(&db).await.is_empty());
    db.close().await.unwrap();
}
#[tokio::test]
async fn all_result_types_are_collected_and_repeated_success_keeps_first_id_and_attribution() {
    let db = database().await;
    let p = fake(vec![status()]);
    let (ai, r) = make(&db, p.clone(), spec());
    let submitter = cx();
    let items: Vec<_> = [
        "ok",
        "refused",
        "api",
        "overloaded",
        "invalid",
        "canceled",
        "expired",
        "missing",
        "context",
        "tokens",
    ]
    .into_iter()
    .map(item)
    .collect();
    let batch = ai.batch_submit(&submitter, r, items.clone()).await.unwrap();
    let lines = vec![
        success("ok", "end_turn"),
        success("refused", "refusal"),
        errored("api", "api_error"),
        errored("overloaded", "overloaded_error"),
        errored("invalid", "invalid_request_error"),
        json!({"custom_id":"canceled","result":{"type":"canceled"}}),
        json!({"custom_id":"expired","result":{"type":"expired"}}),
        success("missing", "refusal"),
        success("context", "model_context_window_exceeded"),
        success("tokens", "max_tokens"),
        success("unknown", "end_turn"),
    ];
    result_script(&p, &lines);
    for _ in 0..3 {
        p.push(answer("end_turn", "rerun"));
    }
    let originals: std::collections::HashMap<String, CallInput> = items
        .iter()
        .filter(|i| i.custom_id != "missing")
        .map(|i| {
            let mut input = i.input.clone();
            input
                .variables
                .insert("query".into(), json!("DURABLE_ORIGINAL_CANARY"));
            input.input_refs = vec!["N-999".into()];
            (i.custom_id.clone(), input)
        })
        .collect();
    let caller = cx();
    let results = ai
        .batch_results(&caller, r, &batch, &originals)
        .await
        .unwrap();
    assert_eq!(results.len(), 11);
    let first = results[0].result.as_ref().unwrap();
    assert_eq!(first.provenance.input_refs, vec!["N-7"]);
    for item in &results[1..=3] {
        assert_eq!(item.result.as_ref().unwrap().value, json!("rerun"));
    }
    assert_eq!(results[4].result, Err(AiError::InvalidRequest));
    assert_eq!(results[5].result, Err(AiError::Cancelled));
    assert_eq!(results[6].result, Err(AiError::Unavailable));
    assert_eq!(results[7].result, Err(AiError::MissingOriginal));
    assert_eq!(
        results[8].result,
        Err(AiError::Truncated {
            context_window: true
        })
    );
    assert_eq!(
        results[9].result,
        Err(AiError::Truncated {
            context_window: false
        })
    );
    assert_eq!(results[10].result, Err(AiError::InvalidRequest));
    let saved = rows(&db).await;
    assert_eq!(saved.len(), 6);
    for row in &saved {
        assert_eq!(row["batch_id"], "batch_sample");
        assert_eq!(row["attempts"], 1);
        assert_eq!(
            row["actor"],
            serde_json::to_value(submitter.actor()).unwrap()
        );
        assert_eq!(row["on_behalf_of"], json!(submitter.actor().user_id()));
        assert_eq!(row["input_refs"], json!(["N-7"]));
        assert!(!row["custom_id"].is_null());
        if row["kind"] == "rerun" {
            assert_eq!(row["lane"], "bulk");
        }
    }
    for request in p.requests().iter().skip(3) {
        assert!(request.to_string().contains("DURABLE_ORIGINAL_CANARY"));
        assert_eq!(request["fallbacks"], "default");
    }
    let p2 = fake(vec![]);
    result_script(&p2, &lines);
    let (ai2, r2) = make(&db, p2.clone(), spec());
    let again = ai2
        .batch_results(&caller, r2, &batch, &originals)
        .await
        .unwrap();
    assert_eq!(again[0].result, results[0].result);
    for i in 1..=3 {
        assert_eq!(
            again[i].result,
            Err(AiError::AlreadyCollected {
                ai_call_id: results[i].result.as_ref().unwrap().provenance.ai_call_id
            })
        );
    }
    assert_eq!(rows(&db).await, saved);
    assert_eq!(p2.requests().len(), 2);
    result_script(&p2, &lines);
    ai2.batch_results(&caller, r2, &batch, &originals)
        .await
        .unwrap();
    assert_eq!(rows(&db).await, saved);
    db.close().await.unwrap();
}
#[tokio::test]
async fn concurrent_collectors_claim_one_rerun_and_one_success() {
    let db = database().await;
    let submit = fake(vec![status()]);
    let (ai, r) = make(&db, submit, spec());
    let originals = vec![item("rerun"), item("ok")];
    let batch = ai.batch_submit(&cx(), r, originals.clone()).await.unwrap();
    let lines = vec![success("rerun", "refusal"), success("ok", "end_turn")];
    let p1 = fake(vec![]);
    result_script(&p1, &lines);
    p1.push(answer("end_turn", "once"));
    let p2 = fake(vec![]);
    result_script(&p2, &lines);
    p2.push(answer("end_turn", "once"));
    let (ai1, r1) = make(&db, p1.clone(), spec());
    let (ai2, r2) = make(&db, p2.clone(), spec());
    let cx = cx();
    let (one, two) = tokio::join!(
        ai1.batch_results(&cx, r1, &batch, &originals),
        ai2.batch_results(&cx, r2, &batch, &originals)
    );
    let one = one.unwrap();
    let two = two.unwrap();
    assert_ne!(one[0].result.is_ok(), two[0].result.is_ok());
    let (winner, loser) = if one[0].result.is_ok() {
        (&one[0], &two[0])
    } else {
        (&two[0], &one[0])
    };
    assert_eq!(
        loser.result,
        Err(AiError::AlreadyCollected {
            ai_call_id: winner.result.as_ref().unwrap().provenance.ai_call_id
        })
    );
    assert_eq!(one[1].result, two[1].result);
    assert_eq!(p1.requests().len() + p2.requests().len(), 5);
    assert_eq!(rows(&db).await.len(), 2);
    db.close().await.unwrap();
}

#[tokio::test]
async fn rate_limited_rerun_releases_claim_until_gate_clears() {
    let db = database().await;
    let p = fake(vec![status(), error(429, "7")]);
    let (ai, r) = make(&db, p.clone(), spec());
    let clock = wrapt_testkit::manual_clock();
    let cx = wrapt_testkit::user_ctx(clock.clone());
    let originals = vec![item("refused")];
    let batch = ai.batch_submit(&cx, r, originals.clone()).await.unwrap();
    assert_eq!(
        ai.call(&cx, r, input()).await.unwrap_err(),
        AiError::RateLimited {
            retry_after: std::time::Duration::from_secs(7)
        }
    );
    let lines = vec![success("refused", "refusal")];
    result_script(&p, &lines);
    let blocked = ai.batch_results(&cx, r, &batch, &originals).await.unwrap();
    assert_eq!(
        blocked[0].result,
        Err(AiError::RateLimited {
            retry_after: std::time::Duration::from_secs(7)
        })
    );
    assert_eq!(
        p.requests().len(),
        4,
        "the gate must prevent rerun dispatch"
    );
    assert_eq!(manifest(&db).await[0]["state"], "pending");
    clock.advance(jiff::SignedDuration::from_secs(8));
    result_script(&p, &lines);
    p.push(answer("end_turn", "rerun after snooze"));
    let collected = ai.batch_results(&cx, r, &batch, &originals).await.unwrap();
    let result = collected[0].result.as_ref().unwrap();
    assert_eq!(result.value, json!("rerun after snooze"));
    assert_eq!(p.requests().len(), 7);
    let saved = rows(&db).await;
    assert_eq!(
        saved
            .iter()
            .filter(|row| row["kind"] == "rerun" && row["outcome"] == "succeeded")
            .count(),
        1
    );
    assert_eq!(manifest(&db).await[0]["state"], "collected");
    result_script(&p, &lines);
    let again = ai.batch_results(&cx, r, &batch, &originals).await.unwrap();
    assert_eq!(
        again[0].result,
        Err(AiError::AlreadyCollected {
            ai_call_id: result.provenance.ai_call_id
        })
    );
    assert_eq!(p.requests().len(), 9);
    assert_eq!(rows(&db).await, saved);
    db.close().await.unwrap();
}

#[tokio::test]
async fn broken_results_download_has_no_collection_side_effects() {
    let db = database().await;
    let p = fake(vec![status()]);
    let (ai, r) = make(&db, p.clone(), spec());
    let originals = vec![item("refused")];
    let batch = ai.batch_submit(&cx(), r, originals.clone()).await.unwrap();
    p.push(status());
    p.push(ScriptedResponse::jsonl(
        200,
        HeaderMap::new(),
        format!("{}\n{{broken_json\n", success("refused", "refusal")),
    ));
    // The unfixed collector consumes this response before reaching the broken line.
    p.push(answer("end_turn", "output must not be lost"));
    assert_eq!(
        ai.batch_results(&cx(), r, &batch, &originals)
            .await
            .unwrap_err(),
        AiError::Internal
    );
    assert_eq!(
        p.requests().len(),
        3,
        "download failure must precede rerun dispatch"
    );
    assert!(rows(&db).await.is_empty());
    assert_eq!(manifest(&db).await[0]["state"], "pending");

    let retry = fake(vec![]);
    result_script(&retry, &[success("refused", "refusal")]);
    retry.push(answer("end_turn", "collected after complete download"));
    let (ai, r) = make(&db, retry.clone(), spec());
    let collected = ai
        .batch_results(&cx(), r, &batch, &originals)
        .await
        .unwrap();
    assert_eq!(
        collected[0].result.as_ref().unwrap().value,
        json!("collected after complete download")
    );
    assert_eq!(retry.requests().len(), 3);
    assert_eq!(rows(&db).await.len(), 1);
    db.close().await.unwrap();
}

#[tokio::test]
async fn final_collection_bookkeeping_failure_preserves_rerun_output() {
    let db = database().await;
    sqlx::query("ALTER TABLE ai.batch ADD CONSTRAINT fail_collection CHECK (collected_at IS NULL)")
        .execute(db.admin())
        .await
        .unwrap();
    let p = fake(vec![status()]);
    let (ai, r) = make(&db, p.clone(), spec());
    let originals = vec![item("refused")];
    let batch = ai.batch_submit(&cx(), r, originals.clone()).await.unwrap();
    result_script(&p, &[success("refused", "refusal")]);
    p.push(answer("end_turn", "completed rerun"));
    let collected = ai
        .batch_results(&cx(), r, &batch, &originals)
        .await
        .expect("batch bookkeeping must not discard completed rerun output");
    assert_eq!(
        collected[0].result.as_ref().unwrap().value,
        json!("completed rerun")
    );
    let saved = rows(&db).await;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0]["outcome"], "succeeded");
    result_script(&p, &[success("refused", "refusal")]);
    let again = ai
        .batch_results(&cx(), r, &batch, &originals)
        .await
        .unwrap();
    assert!(matches!(
        again[0].result,
        Err(AiError::AlreadyCollected { .. })
    ));
    assert_eq!(rows(&db).await, saved);
    db.close().await.unwrap();
}

#[tokio::test]
async fn item_collection_bookkeeping_failure_preserves_rerun_output() {
    let db = database().await;
    sqlx::query(
        "ALTER TABLE ai.batch_item ADD CONSTRAINT fail_collection CHECK (state <> 'collected')",
    )
    .execute(db.admin())
    .await
    .unwrap();
    let p = fake(vec![status()]);
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            output: wrapt_ai_api::Output::Json(g3::schema),
            ..spec()
        },
    );
    let originals = vec![item("refused")];
    let batch = ai.batch_submit(&cx(), r, originals.clone()).await.unwrap();
    result_script(&p, &[success("refused", "refusal")]);
    p.push(answer("end_turn", r#"{"answer":"x"}"#));
    p.push(answer("end_turn", r#"{"answer":"valid"}"#));
    let collected = ai
        .batch_results(&cx(), r, &batch, &originals)
        .await
        .unwrap();
    let result = collected[0]
        .result
        .as_ref()
        .expect("item bookkeeping must not discard completed rerun output");
    assert_eq!(result.value, json!({"answer":"valid"}));
    let saved = rows(&db).await;
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[1]["id"], json!(result.provenance.ai_call_id));
    assert_eq!(saved[1]["outcome"], "succeeded");
    result_script(&p, &[success("refused", "refusal")]);
    let again = ai
        .batch_results(&cx(), r, &batch, &originals)
        .await
        .unwrap();
    assert!(matches!(
        again[0].result,
        Err(AiError::AlreadyCollected { .. })
    ));
    assert_eq!(rows(&db).await, saved);
    db.close().await.unwrap();
}

#[tokio::test]
async fn batch_http_shape_uses_real_anthropic_provider() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let db = database().await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages/batches"))
        .respond_with(ResponseTemplate::new(200).set_body_json(state()))
        .mount(&server)
        .await;
    let provider = Arc::new(wire::provider(&server.uri()));
    // Keep the registered route reference for the service's identity check.
    let registration = g3::registration(spec());
    let r = registration.spec;
    let registry = Registry::build([registration], &g3::CAPS).unwrap();
    let ai = Ai::new(
        provider,
        registry,
        db.db().clone(),
        OverrideSource::default(),
        Arc::new(NoopBodySink),
        Arc::new(Metrics::default()),
        AiConfig::default(),
    );
    ai.batch_submit(&cx(), r, vec![item("a")]).await.unwrap();
    let request = server.received_requests().await.unwrap().pop().unwrap();
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert!(body["requests"][0]["params"].get("fallbacks").is_none());
    assert!(body["requests"][0]["params"].get("stream").is_none());
    assert_eq!(request.headers.get("user-agent").unwrap(), "wrapt-ai");
    db.close().await.unwrap();
}

#[tokio::test]
async fn rerun_inherits_direct_call_schema_correction_and_keeps_its_final_call_id() {
    let db = database().await;
    let p = fake(vec![status()]);
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            output: wrapt_ai_api::Output::Json(g3::schema),
            ..spec()
        },
    );
    let original = vec![item("a")];
    let batch = ai.batch_submit(&cx(), r, original.clone()).await.unwrap();
    let lines = vec![success("a", "refusal")];
    result_script(&p, &lines);
    p.push(answer("end_turn", r#"{"answer":"x"}"#));
    p.push(answer("end_turn", r#"{"answer":"valid"}"#));
    let out = ai.batch_results(&cx(), r, &batch, &original).await.unwrap();
    let result = out[0].result.as_ref().unwrap();
    assert_eq!(result.value, json!({"answer":"valid"}));
    let saved = rows(&db).await;
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0]["kind"], "rerun");
    assert_eq!(saved[1]["kind"], "schema_retry");
    assert_eq!(saved[1]["id"], json!(result.provenance.ai_call_id));
    for row in saved {
        assert_eq!(row["batch_id"], "batch_sample");
        assert_eq!(row["custom_id"], "a");
        assert_eq!(row["lane"], "bulk");
    }
    result_script(&p, &lines);
    let repeated = ai.batch_results(&cx(), r, &batch, &original).await.unwrap();
    assert_eq!(
        repeated[0].result,
        Err(AiError::AlreadyCollected {
            ai_call_id: result.provenance.ai_call_id
        })
    );
    assert_eq!(rows(&db).await.len(), 2);
    db.close().await.unwrap();
}
