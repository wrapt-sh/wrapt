//! The `project` query parameter extractor.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use axum::extract::FromRequestParts;
use axum::http::Request;
use wrapt_http::ProjectParam;

async fn read(uri: &str) -> Result<ProjectParam, u16> {
    let (mut parts, ()) = Request::builder().uri(uri).body(()).unwrap().into_parts();
    ProjectParam::from_request_parts(&mut parts, &())
        .await
        .map_err(|e| {
            axum::response::IntoResponse::into_response(e)
                .status()
                .as_u16()
        })
}

#[tokio::test]
async fn reads_the_parameter_once() {
    assert_eq!(read("/x").await.unwrap(), ProjectParam(None));
    assert_eq!(read("/x?other=1").await.unwrap(), ProjectParam(None));
    assert_eq!(
        read("/x?a=1&project=halcyon").await.unwrap(),
        ProjectParam(Some("halcyon".into()))
    );
    assert_eq!(
        read("/x?project=all").await.unwrap().as_deref(),
        Some("all")
    );
    assert_eq!(read("/x?project=a&project=b").await, Err(400));
}

#[tokio::test]
async fn the_query_wins_over_the_body() {
    let q = ProjectParam(Some("a".into()));
    assert_eq!(q.or(Some("b")), Some("a"));
    assert_eq!(ProjectParam(None).or(Some("b")), Some("b"));
    assert_eq!(ProjectParam(None).or(None), None);
}
