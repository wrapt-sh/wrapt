//! MCP request replay records expire after exactly their 24-hour retention horizon.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

#[tokio::test]
async fn retention_deletes_only_tool_requests_older_than_24_hours() {
    let fx = support::Fx::new().await;
    for (key, hours) in [("old", -25), ("boundary", -24), ("recent", -23)] {
        sqlx::query("INSERT INTO shell.tool_request (actor_key,idempotency_key,tool,request_hash,result,created_at) VALUES ('fictional-actor',$1,'comments.create','hash','{}',$2)")
            .bind(key).bind(fx.in_hours(hours)).execute(fx.test.admin()).await.unwrap();
    }
    let cx = fx.system_ctx();
    wrapt_shell::purge_expired(
        &fx.deps,
        &cx,
        wrapt_shell::Cutoffs::policy(cx.now()),
        &wrapt_privacy_api::LegalHolds::empty(),
    )
    .await
    .unwrap();
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT idempotency_key FROM shell.tool_request ORDER BY idempotency_key",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(keys, ["boundary", "recent"]);
}
