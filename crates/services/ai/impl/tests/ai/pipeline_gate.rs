#![allow(clippy::unwrap_used)]
use crate::pipeline_support;
use http::HeaderMap;
use pipeline_support::*;
use std::{sync::Arc, time::Duration};
use wrapt_ai::testing::ScriptedResponse;
use wrapt_ai_api::{AiError, AiService, Lane, Retry, RouteSpec};
use wrapt_core::{Ctx, time::SystemClock};

#[tokio::test]
async fn pipeline_429_is_shared_across_instances_without_a_second_request() {
    let db = database().await;
    let p = fake(vec![error(429, "7")]);
    let spec = RouteSpec {
        lane: Lane::Pipeline,
        ..g3::ROUTE
    };
    let (ai, r) = make(&db, p.clone(), spec);
    let cx = cx();
    let e = ai.call(&cx, r, input()).await.unwrap_err();
    assert_eq!(
        e,
        AiError::RateLimited {
            retry_after: Duration::from_secs(7)
        }
    );
    assert_eq!(e.retry(), Retry::After(Duration::from_secs(7)));
    let blocked: wrapt_core::Timestamp =
        sqlx::query_scalar("SELECT blocked_until FROM ai.rate_gate")
            .fetch_one(db.admin())
            .await
            .unwrap();
    assert_eq!(
        blocked.as_microsecond(),
        cx.now().as_microsecond() + 7_000_000
    );
    let p2 = fake(vec![answer("end_turn", "must not send")]);
    let (ai2, r) = make(&db, p2.clone(), spec);
    assert_eq!(ai2.call(&cx, r, input()).await.unwrap_err(), e);
    assert!(p2.requests().is_empty());
    assert_eq!(p.requests().len(), 1);
    db.close().await.unwrap();
}
#[tokio::test]
async fn interactive_429_waits_and_succeeds_in_the_same_row() {
    let db = database().await;
    let p = fake(vec![error(429, "1"), answer("end_turn", "ok")]);
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    let cx = Ctx::system("fictional-test", Arc::new(SystemClock));
    let start = tokio::time::Instant::now();
    ai.call(&cx, r, input()).await.unwrap();
    assert!(start.elapsed() >= Duration::from_secs(1));
    assert_eq!(p.requests().len(), 2);
    assert_eq!(rows(&db).await[0]["attempts"], 2);
    db.close().await.unwrap();
}
#[tokio::test]
async fn reserves_are_learned_from_headers_and_expire_by_the_ctx_clock() {
    let db = database().await;
    let p = fake(vec![]);
    let clock = wrapt_testkit::manual_clock();
    let cx = wrapt_testkit::user_ctx(clock.clone());
    let reset =
        wrapt_core::Timestamp::from_microsecond(cx.now().as_microsecond() + 10_000_000).unwrap();
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("anthropic-ratelimit-input-tokens-limit", "100".to_owned()),
        ("anthropic-ratelimit-input-tokens-remaining", "19".into()),
        ("anthropic-ratelimit-input-tokens-reset", reset.to_string()),
        ("anthropic-ratelimit-requests-limit", "60".into()),
        ("anthropic-ratelimit-requests-remaining", "58".into()),
        ("anthropic-ratelimit-requests-reset", reset.to_string()),
    ] {
        headers.insert(name, value.parse().unwrap());
    }
    p.push(ScriptedResponse::json(
        200,
        headers,
        wire::message("end_turn"),
    ));
    let (ai, r) = make(&db, p.clone(), g3::ROUTE);
    ai.call(&cx, r, input()).await.unwrap();
    for lane in [Lane::Bulk, Lane::Pipeline] {
        let (ai, r) = make(&db, p.clone(), RouteSpec { lane, ..g3::ROUTE });
        assert!(matches!(
            ai.call(&cx, r, input()).await,
            Err(AiError::RateLimited { .. })
        ));
    }
    assert_eq!(p.requests().len(), 1);
    p.push(answer("end_turn", "interactive"));
    ai.call(&cx, r, input()).await.unwrap();
    clock.advance(jiff::SignedDuration::from_secs(11));
    p.push(answer("end_turn", "expired"));
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            lane: Lane::Bulk,
            ..g3::ROUTE
        },
    );
    ai.call(&cx, r, input()).await.unwrap();
    let gate: serde_json::Value = sqlx::query_scalar("SELECT to_jsonb(g) FROM ai.rate_gate g")
        .fetch_one(db.admin())
        .await
        .unwrap();
    assert_eq!(gate["requests_limit"], 60);
    db.close().await.unwrap();
}
#[tokio::test]
async fn bulk_reserve_is_fifty_percent_pipeline_reserve_twenty_percent() {
    let db = database().await;
    let cx = cx();
    sqlx::query("INSERT INTO ai.rate_gate (provider,model,blocked_until,input_tokens_limit,input_tokens_remaining,input_tokens_reset,updated_at) VALUES ('fake','claude-opus-5-5',$1,100,49,$2,$1)")
        .bind(cx.now()).bind(wrapt_core::Timestamp::from_microsecond(cx.now().as_microsecond()+10_000_000).unwrap()).execute(db.admin()).await.unwrap();
    let p = fake(vec![answer("end_turn", "ok")]);
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            lane: Lane::Bulk,
            ..g3::ROUTE
        },
    );
    assert!(matches!(
        ai.call(&cx, r, input()).await,
        Err(AiError::RateLimited { .. })
    ));
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            lane: Lane::Pipeline,
            ..g3::ROUTE
        },
    );
    ai.call(&cx, r, input()).await.unwrap();
    db.close().await.unwrap();
}
#[tokio::test]
async fn whole_call_timeout_cancels_the_http_request_and_finishes_the_row() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
    let db = database().await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(10))
                .set_body_json(wire::message("end_turn")),
        )
        .mount(&server)
        .await;
    let (ai, r) = make(
        &db,
        Arc::new(wire::provider(&server.uri())),
        RouteSpec {
            timeout: Duration::from_secs(1),
            ..g3::ROUTE
        },
    );
    assert_eq!(
        ai.call(&cx(), r, input()).await.unwrap_err(),
        AiError::Timeout
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let rows = finished_rows(&db).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["outcome"], "timeout");
    assert_eq!(rows[0]["error_code"], "timeout");
    assert!(!rows[0]["finished_at"].is_null());
    db.close().await.unwrap();
}
