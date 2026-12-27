//! PF-29: `GET /tasks/{key}` revalidates with a validator that covers the viewer's
//! representation, and never answers one principal with another's `304`.
use super::fixture::{Browser, World};
use crate::support;
use axum::{
    body::Body,
    http::{Request, header},
};
use serde_json::json;

async fn get(
    w: &World,
    who: &Browser,
    key: &str,
    inm: Option<&str>,
) -> (u16, Option<String>, bool) {
    let mut b = Request::builder()
        .uri(format!("/api/v1/tasks/{key}"))
        .header(header::COOKIE, &who.cookie);
    if let Some(inm) = inm {
        b = b.header(header::IF_NONE_MATCH, inm);
    }
    let res = support::send(&w.app, b.body(Body::empty()).unwrap(), None).await;
    let status = res.status().as_u16();
    let etag = res
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if status == 200 {
        assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-cache");
    }
    let bytes = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    (status, etag, bytes.is_empty())
}

#[tokio::test]
async fn a_task_answers_304_to_its_own_validator_and_never_across_a_change_of_access() {
    let w = World::new().await;
    w.create(json!({"title": "Fictional revalidation guide"}))
        .await;
    let (status, etag, _) = get(&w, &w.maya, "T-1", None).await;
    assert_eq!(status, 200);
    let etag = etag.unwrap();
    assert_ne!(etag, "\"1\"", "the validator is more than the version");
    let (status, _, empty) = get(&w, &w.maya, "T-1", Some(&etag)).await;
    assert_eq!((status, empty), (304, true));
    // The bare version never matches.
    assert_eq!(get(&w, &w.maya, "T-1", Some("\"1\"")).await.0, 200);
    // Another principal may share the representation, but it is computed for them first.
    // (a 304 only if their bytes are the same; a 200 carries their own body.)
    assert!(matches!(
        get(&w, &w.tom, "T-1", Some(&etag)).await.0,
        200 | 304
    ));
    // A restricted task is invisible to tom: maya's validator never turns into a 304 for him.
    w.create(json!({"title": "Fictional restricted guide", "visibility": "restricted"}))
        .await;
    let (_, restricted, _) = get(&w, &w.maya, "T-2", None).await;
    assert_eq!(get(&w, &w.tom, "T-2", restricted.as_deref()).await.0, 404);
    assert_eq!(get(&w, &w.tom, "T-2", Some("*")).await.0, 404);
    // A change to the task retires the old validator.
    let (status, body) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/tasks/{key}",
            "/api/v1/tasks/T-1",
            Some(json!({"title": "Fictional revalidation guide, edited"})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(get(&w, &w.maya, "T-1", Some(&etag)).await.0, 200);
}
