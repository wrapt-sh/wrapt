//! T7: JSON bodies, query bodies, list queries and merge patch (plan D8).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::{get, patch, post};
use garde::Validate;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use support::{body_json, send, wrapt};
use wrapt_http::{Json, ListQuery, QueryBody};

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct NewWidget {
    #[garde(length(min = 3, max = 20))]
    title: String,
    #[garde(range(min = 1, max = 100))]
    count: u32,
    #[garde(dive)]
    nested: Nested,
    #[garde(custom(no_forbidden_label))]
    #[serde(default)]
    label: Option<String>,
    #[garde(required)]
    #[serde(default)]
    owner: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct Nested {
    #[garde(range(min = 0, max = 10))]
    count: u32,
}

#[allow(clippy::ref_option)]
fn no_forbidden_label(value: &Option<String>, _ctx: &()) -> garde::Result {
    match value.as_deref() {
        Some("forbidden") => Err(garde::Error::new("that label is not allowed")),
        _ => Ok(()),
    }
}

#[derive(Debug, Deserialize, Validate)]
struct Patch {
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[garde(skip)]
    note: Option<Option<String>>,
}

fn router() -> Router {
    async fn create(Json(w): Json<NewWidget>) -> axum::Json<Value> {
        axum::Json(json!({"title": w.title, "count": w.count, "nested": w.nested.count}))
    }
    async fn patch_note(Json(p): Json<Patch>) -> axum::Json<Value> {
        axum::Json(match p.note {
            None => json!("keep"),
            Some(None) => json!("clear"),
            Some(Some(v)) => json!({"set": v}),
        })
    }
    async fn query(QueryBody(q): QueryBody) -> axum::Json<Value> {
        axum::Json(serde_json::to_value(q).unwrap())
    }
    async fn list(ListQuery { q, request }: ListQuery) -> axum::Json<Value> {
        axum::Json(json!({"q": q, "request": request}))
    }
    Router::new()
        .route("/widgets", post(create))
        .route("/widgets/note", patch(patch_note))
        .route("/widgets:query", post(query))
        .route("/widgets-list", get(list))
}

fn valid() -> Value {
    json!({"title": "Brass hinge", "count": 3, "nested": {"count": 2}, "owner": "maya"})
}

fn post_raw(path: &str, content_type: Option<&str>, body: &str) -> Request<Body> {
    let mut b = Request::builder().method("POST").uri(path);
    if let Some(ct) = content_type {
        b = b.header(header::CONTENT_TYPE, ct);
    }
    b.body(Body::from(body.to_owned())).unwrap()
}

async fn problem(req: Request<Body>) -> (StatusCode, Value) {
    let h = wrapt(router());
    let res = send(&h.app, req).await;
    let status = res.status();
    (status, body_json(res).await)
}

#[tokio::test]
async fn a_valid_body_is_accepted() {
    let (status, body) = problem(support::json_request("POST", "/widgets", &valid())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"title": "Brass hinge", "count": 3, "nested": 2})
    );
}

#[rstest]
#[case(None)]
#[case(Some("text/plain"))]
#[case(Some("application/x-www-form-urlencoded"))]
#[tokio::test]
async fn a_body_that_is_not_json_is_a_415(#[case] content_type: Option<&str>) {
    let (status, body) = problem(post_raw("/widgets", content_type, &valid().to_string())).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(body["code"], "unsupported_media_type");
}

#[rstest]
#[case("application/json")]
#[case("application/json; charset=utf-8")]
#[case("Application/JSON")]
#[case("application/merge-patch+json")]
#[case("application/vnd.wrapt.v1+json")]
#[tokio::test]
async fn json_content_types_are_accepted(#[case] content_type: &str) {
    let (status, _) = problem(post_raw(
        "/widgets",
        Some(content_type),
        &valid().to_string(),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{content_type}");
}

#[tokio::test]
async fn malformed_json_is_a_400() {
    let (status, body) = problem(post_raw(
        "/widgets",
        Some("application/json"),
        "{\"title\":",
    ))
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "malformed_request");
    assert_eq!(body["errors"][0]["pointer"], "");
}

#[tokio::test]
async fn an_empty_body_is_malformed() {
    let (status, body) = problem(post_raw("/widgets", Some("application/json"), "")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "malformed_request");
}

#[tokio::test]
async fn a_wrong_type_names_its_json_pointer() {
    let mut v = valid();
    v["nested"]["count"] = json!("two");
    let (status, body) = problem(support::json_request("POST", "/widgets", &v)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "malformed_request");
    assert_eq!(body["errors"][0]["pointer"], "/nested/count");
}

#[tokio::test]
async fn an_unknown_field_lists_the_valid_ones() {
    let mut v = valid();
    v["colour"] = json!("brass");
    let (status, body) = problem(support::json_request("POST", "/widgets", &v)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "unknown_field");
    assert_eq!(body["errors"][0]["pointer"], "/colour");
    assert_eq!(body["errors"][0]["code"], "unknown_field");
    assert_eq!(
        body["valid_fields"],
        json!(["title", "count", "nested", "label", "owner"])
    );

    let mut v = valid();
    v["nested"]["extra"] = json!(1);
    let (_, body) = problem(support::json_request("POST", "/widgets", &v)).await;
    assert_eq!(body["code"], "unknown_field");
    assert_eq!(body["errors"][0]["pointer"], "/nested/extra");
    assert_eq!(body["valid_fields"], json!(["count"]));
}

#[tokio::test]
async fn validation_failures_are_one_error_per_field_with_mapped_codes() {
    let v = json!({
        "title": "ab",
        "count": 500,
        "nested": {"count": 11},
        "label": "forbidden",
    });
    let (status, body) = problem(support::json_request("POST", "/widgets", &v)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "validation_failed");
    let mut errors: Vec<(String, String)> = body["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["pointer"].as_str().unwrap().to_owned(),
                e["code"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    errors.sort();
    assert_eq!(
        errors,
        vec![
            ("/count".to_owned(), "out_of_range".to_owned()),
            ("/label".to_owned(), "invalid".to_owned()),
            ("/nested/count".to_owned(), "out_of_range".to_owned()),
            ("/owner".to_owned(), "required".to_owned()),
            ("/title".to_owned(), "too_short".to_owned()),
        ]
    );
    for e in body["errors"].as_array().unwrap() {
        assert!(!e["message"].as_str().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_too_long_title_is_too_long() {
    let mut v = valid();
    v["title"] = json!("t".repeat(21));
    let (_, body) = problem(support::json_request("POST", "/widgets", &v)).await;
    assert_eq!(body["errors"][0]["code"], "too_long");
    assert_eq!(body["errors"][0]["pointer"], "/title");
}

#[tokio::test]
async fn a_body_over_the_limit_read_by_json_is_a_413() {
    let big = json!({"title": "x".repeat(2 * 1024 * 1024), "count": 1, "nested": {"count": 1}});
    // No Content-Length: the stream is bounded as it is read.
    let stream = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(
        bytes::Bytes::from(serde_json::to_vec(&big).unwrap()),
    )]);
    let req = Request::builder()
        .method("POST")
        .uri("/widgets")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from_stream(stream))
        .unwrap();
    let (status, body) = problem(req).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["code"], "payload_too_large");
}

#[rstest]
#[case(json!({}), "keep")]
#[case(json!({"note": null}), "clear")]
#[case(json!({"note": "call back"}), json!({"set": "call back"}))]
#[tokio::test]
async fn merge_patch_distinguishes_absent_null_and_value(
    #[case] body: Value,
    #[case] expected: impl Into<Value>,
) {
    let h = wrapt(router());
    let req = Request::builder()
        .method("PATCH")
        .uri("/widgets/note")
        .header(header::CONTENT_TYPE, "application/merge-patch+json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = send(&h.app, req).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await, expected.into());
}

#[test]
fn double_option_deserialises_all_three_states() {
    let absent: Patch = serde_json::from_str("{}").unwrap();
    assert_eq!(absent.note, None);
    let cleared: Patch = serde_json::from_str("{\"note\": null}").unwrap();
    assert_eq!(cleared.note, Some(None));
    let set: Patch = serde_json::from_str("{\"note\": \"x\"}").unwrap();
    assert_eq!(set.note, Some(Some("x".to_owned())));
}

async fn query_problem(body: &str) -> (StatusCode, Value) {
    problem(post_raw("/widgets:query", Some("application/json"), body)).await
}

#[tokio::test]
async fn a_valid_query_body_is_parsed() {
    let body = json!({
        "filter": {"and": [{"field": "status", "op": "eq", "value": "open"}]},
        "sort": [{"field": "updated_at", "dir": "desc"}],
        "limit": 25,
        "include_total": true,
    });
    let (status, echoed) = query_problem(&body.to_string()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(echoed["limit"], 25);
    assert_eq!(echoed["include_total"], true);
    assert_eq!(echoed["filter"]["and"][0]["field"], "status");
}

#[tokio::test]
async fn a_limit_out_of_range_is_invalid_query_with_its_pointer() {
    // The KR1 follow-up: `Limit` deserialisation errors map to `invalid_query`.
    let (status, body) = query_problem("{\"limit\": 0}").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "invalid_query");
    assert_eq!(body["errors"][0]["pointer"], "/limit");

    let (_, body) =
        query_problem("{\"group_by\": {\"field\": \"status\", \"per_group_limit\": 500}}").await;
    assert_eq!(body["code"], "invalid_query");
    assert_eq!(body["errors"][0]["pointer"], "/group_by/per_group_limit");
}

#[tokio::test]
async fn an_unknown_top_level_member_is_unknown_field() {
    let (status, body) = query_problem("{\"filtre\": {}}").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "unknown_field");
    assert_eq!(body["errors"][0]["pointer"], "/filtre");
    let valid = body["valid_fields"].as_array().unwrap();
    assert!(valid.contains(&json!("filter")) && valid.contains(&json!("include_total")));
}

#[rstest]
#[case::bad_operator(json!({"filter": {"field": "status", "op": "zzz", "value": "x"}}), "/filter/op")]
#[case::bad_filter_node(json!({"filter": {"and": [], "or": []}}), "/filter")]
#[case::nested_unknown_member(json!({"filter": {"field": "a", "op": "eq", "extra": 1}}), "/filter/extra")]
#[case::wrong_type(json!({"limit": "ten"}), "/limit")]
#[case::bad_sort_dir(json!({"sort": [{"field": "a", "dir": "up"}]}), "/sort/0/dir")]
#[tokio::test]
async fn other_query_body_failures_are_invalid_query(#[case] body: Value, #[case] pointer: &str) {
    let (status, problem) = query_problem(&body.to_string()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(problem["code"], "invalid_query", "{problem}");
    assert_eq!(problem["errors"][0]["pointer"], pointer, "{problem}");
}

#[tokio::test]
async fn a_structurally_too_large_query_is_invalid_query() {
    let conditions: Vec<Value> = (0..21)
        .map(|i| json!({"field": format!("f{i}"), "op": "eq", "value": 1}))
        .collect();
    let (status, body) = query_problem(&json!({"filter": {"and": conditions}}).to_string()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "invalid_query");
}

#[tokio::test]
async fn a_query_body_needs_json() {
    let (status, body) = problem(post_raw("/widgets:query", Some("text/plain"), "{}")).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(body["code"], "unsupported_media_type");
}

async fn list(query: &str) -> (StatusCode, Value) {
    let h = wrapt(router());
    let res = send(&h.app, support::get(&format!("/widgets-list{query}"))).await;
    let status = res.status();
    (status, body_json(res).await)
}

#[tokio::test]
async fn a_list_query_reads_the_standard_parameters() {
    let (status, body) = list("").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["q"], Value::Null);
    assert_eq!(body["request"]["limit"], 50);
    assert_eq!(body["request"].get("sort"), None);

    let (status, body) =
        list("?q=status%3Aopen+-label%3Aold&sort=-priority,updated_at&limit=25&cursor=abc123&include_total=true").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["q"], "status:open -label:old");
    assert_eq!(
        body["request"]["sort"],
        json!([{"field": "priority", "dir": "desc"}, {"field": "updated_at", "dir": "asc"}])
    );
    assert_eq!(body["request"]["limit"], 25);
    assert_eq!(body["request"]["cursor"], "abc123");
    assert_eq!(body["request"]["include_total"], true);
}

#[rstest]
#[case("?limit=0")]
#[case("?limit=201")]
#[case("?limit=abc")]
#[case("?limit=-1")]
#[case("?limit=")]
#[case("?sort=Bad")]
#[case("?sort=a,,b")]
#[case("?include_total=maybe")]
#[case("?colour=brass")]
#[case("?limit=1&limit=2")]
#[case("?cursor=")]
#[tokio::test]
async fn bad_list_parameters_are_invalid_query(#[case] query: &str) {
    let (status, body) = list(query).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    assert_eq!(body["code"], "invalid_query", "{query}");
    assert!(!body["errors"].as_array().unwrap().is_empty(), "{query}");
}
