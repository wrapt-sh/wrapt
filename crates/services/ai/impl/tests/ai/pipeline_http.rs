//! The complete pipeline over the real transport, reaching only local wiremock.
#![allow(clippy::unwrap_used)]
use crate::pipeline_support;
use pipeline_support::*;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::method};
use wrapt_ai_api::{AiError, AiService, Lane, Retry, RouteSpec};

#[tokio::test]
async fn real_http_transient_and_429_retries_keep_one_row_and_request_id() {
    let db = database().await;
    for status in [529, 500, 429] {
        let server = MockServer::start().await;
        let attempts = AtomicUsize::new(0);
        Mock::given(method("POST")).respond_with(move|_:&Request|{
            if attempts.fetch_add(1,Ordering::SeqCst)==0 {
                ResponseTemplate::new(status).insert_header("retry-after","0").set_body_json(serde_json::json!({"error":{"type":"api_error","message":"fictional provider error"}}))
            }else {ResponseTemplate::new(200).insert_header("request-id","req_fictional").set_body_json(wire::message("end_turn"))}
        }).mount(&server).await;
        let (ai, r) = make(&db, Arc::new(wire::provider(&server.uri())), g3::ROUTE);
        ai.call(&cx(), r, input()).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].body, requests[1].body);
        assert_eq!(requests[0].headers["user-agent"], "wrapt-ai");
        let row = rows(&db).await.pop().unwrap();
        assert_eq!(row["attempts"], 2);
        assert_eq!(row["request_id"], "req_fictional");
        assert_eq!(row["outcome"], "succeeded");
    }
    assert_eq!(rows(&db).await.len(), 3);
    db.close().await.unwrap();
}
#[tokio::test]
async fn interactive_429_that_cannot_fit_returns_immediately_with_retry_hint() {
    let db = database().await;
    let p = fake(vec![error(429, "7")]);
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            timeout: Duration::from_secs(1),
            ..g3::ROUTE
        },
    );
    let e = ai.call(&cx(), r, input()).await.unwrap_err();
    assert_eq!(
        e,
        AiError::RateLimited {
            retry_after: Duration::from_secs(7)
        }
    );
    assert_eq!(e.retry(), Retry::After(Duration::from_secs(7)));
    assert_eq!(p.requests().len(), 1);
    db.close().await.unwrap();
}
#[tokio::test]
async fn bulk_429_never_retries_and_transport_errors_retry_twice() {
    let db = database().await;
    let p = fake(vec![error(429, "7")]);
    let (ai, r) = make(
        &db,
        p.clone(),
        RouteSpec {
            lane: Lane::Bulk,
            ..g3::ROUTE
        },
    );
    assert!(matches!(
        ai.call(&cx(), r, input()).await,
        Err(AiError::RateLimited { .. })
    ));
    assert_eq!(p.requests().len(), 1);
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    drop(socket);
    let (ai, r) = make(
        &db,
        Arc::new(wire::provider(&format!("http://{addr}"))),
        g3::ROUTE,
    );
    let e = ai.call(&cx(), r, input()).await.unwrap_err();
    assert_eq!(e, AiError::Unavailable);
    assert_eq!(e.retry(), Retry::Backoff);
    assert_eq!(rows(&db).await[1]["attempts"], 3);
    db.close().await.unwrap();
}
