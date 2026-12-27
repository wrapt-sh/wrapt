//! System endpoint access control and response contracts.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::json;
use support::admin::{audit_count, check, post};
use support::settings::SettingsApi;
#[tokio::test]
async fn reads_are_admin_only_and_match_openapi() {
    let api = SettingsApi::new().await;
    check(
        &api,
        support::get("/api/v1/admin/search/kinds"),
        "/api/v1/admin/search/kinds",
        401,
    )
    .await;
    check(
        &api,
        api.tom.request("GET", "/api/v1/admin/search/kinds", None),
        "/api/v1/admin/search/kinds",
        403,
    )
    .await;
    let body = check(
        &api,
        api.maya.request("GET", "/api/v1/admin/search/kinds", None),
        "/api/v1/admin/search/kinds",
        200,
    )
    .await;
    assert!(body["items"].is_array());
}

#[tokio::test]
async fn reindex_validates_kinds_enqueues_once_and_audits() {
    let api = SettingsApi::new().await;
    support::admin::sync_jobs(&api).await;
    let path = "/api/v1/admin/search:reindex";
    check(
        &api,
        post(
            &api,
            path,
            Some(json!({"kinds":["nonexistent"],"mode":"full"})),
        ),
        path,
        422,
    )
    .await;
    for body in [
        json!({"mode":"invalid"}),
        json!({"mode":"full","unexpected":true}),
    ] {
        check(&api, post(&api, path, Some(body)), path, 400).await;
    }
    assert_eq!(audit_count(&api, "search.reindex.requested").await, 0);
    let body = check(
        &api,
        post(&api, path, Some(json!({"mode":"missing"}))),
        path,
        202,
    )
    .await;
    let id: uuid::Uuid = body["job_id"].as_str().unwrap().parse().unwrap();
    let (kind, queue, args): (String, String, serde_json::Value) =
        sqlx::query_as("SELECT kind,queue,args FROM jobs.job WHERE id=$1")
            .bind(id)
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!((kind.as_str(), queue.as_str()), ("search.backfill", "bulk"));
    assert_eq!(args, json!({"mode":"missing"}));
    assert_eq!(audit_count(&api, "search.reindex.requested").await, 1);
}

#[tokio::test]
async fn search_kind_metadata_default_full_scope_and_enqueue_rollback() {
    let api = SettingsApi::new().await;
    support::admin::sync_jobs(&api).await;
    let list = "/api/v1/admin/search/kinds";
    let path = "/api/v1/admin/search:reindex";
    let body = check(&api, api.maya.request("GET", list, None), list, 200).await;
    assert!(!body["items"].as_array().unwrap().is_empty());
    let kind = body["items"][0]["kind"].as_str().unwrap();
    assert_eq!(body["items"][0]["running"], false);
    sqlx::query("INSERT INTO search.backfill(kind,run_id,lease_until,run_started_at,completed_at,cleanup_blocked,updated_at) VALUES($1,$2,$3,$4,$4,true,$4)")
        .bind(kind).bind(uuid::Uuid::from_u128(1))
        .bind(wrapt_core::Timestamp::from_jiff(wrapt_core::time::Clock::now(&*api.t.clock).as_jiff().checked_add(jiff::SignedDuration::from_hours(1)).unwrap()))
        .bind(wrapt_core::time::Clock::now(&*api.t.clock)).execute(api.t.test.admin()).await.unwrap();
    let status = check(&api, api.maya.request("GET", list, None), list, 200).await;
    assert_eq!(status["items"][0]["running"], true);
    assert_eq!(status["items"][0]["cleanup_blocked"], true);
    let body = check(
        &api,
        post(&api, path, Some(json!({"kinds":[kind,kind]}))),
        path,
        202,
    )
    .await;
    let id: uuid::Uuid = body["job_id"].as_str().unwrap().parse().unwrap();
    let args: serde_json::Value = sqlx::query_scalar("SELECT args FROM jobs.job WHERE id=$1")
        .bind(id)
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(args, json!({"mode":"full","kinds":[kind]}));
    let routes = [
        ("GET", list, list, None),
        ("POST", path, path, Some(json!({"mode":"full"}))),
    ];
    support::admin::agents_refused(&api, &routes).await;
    check(
        &api,
        api.tom.request("POST", path, Some(json!({"mode":"full"}))),
        path,
        403,
    )
    .await;
    sqlx::raw_sql("REVOKE INSERT ON audit.entry FROM harness_jobs")
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let response = support::send(
        &api.app,
        post(&api, path, Some(json!({"mode":"full"}))),
        None,
    )
    .await;
    assert_eq!(response.status(), 500);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs.job WHERE kind='search.backfill'")
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(count, 1);
    assert_eq!(audit_count(&api, "search.reindex.requested").await, 1);
    sqlx::raw_sql("GRANT INSERT ON audit.entry TO harness_jobs")
        .execute(api.t.test.admin())
        .await
        .unwrap();
    support::admin::maintenance(&api).await;
    check(
        &api,
        post(&api, path, Some(json!({"mode":"full"}))),
        path,
        503,
    )
    .await;
}
