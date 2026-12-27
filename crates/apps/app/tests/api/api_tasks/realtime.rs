//! Real Tasks collection changes and comment activity notices through a composed WebSocket.
use super::fixture::World;
use crate::support::{self, TOM, realtime::Ws};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use wrapt_app::{
    http::{HttpOptions, Readiness},
    realtime::ServerRealtime,
};
use wrapt_realtime::{Broadcaster, Notifier};

#[tokio::test]
async fn task_changes_reach_collection_subscribers_and_comments_reach_activity_and_subscribe_authors()
 {
    let w = World::new().await;
    w.create(json!({"title":"Fictional realtime work"})).await;
    w.drain().await;
    let realtime = ServerRealtime::new(&w.t.app).unwrap();
    w.t.app.install_activity_notifier(Arc::new(Notifier::new(
        realtime.broadcaster() as Arc<dyn Broadcaster>
    )));
    realtime.start();
    let ready = Readiness::new();
    ready.set_ready();
    let app = wrapt_app::http::app(
        &w.t.app,
        HttpOptions {
            readiness: ready,
            realtime: Some(realtime.handle().clone()),
            ..HttpOptions::default()
        },
    )
    .unwrap();
    let (addr, stop, server) = support::serve_tcp(app).await;
    support::realtime::wait_ready(addr).await;
    let mut ws = Ws::connect(addr, Some(support::APP_ORIGIN), Some(&w.maya.cookie))
        .await
        .unwrap();
    let welcome = ws
        .hello(&[("tasks", "collection:tasks"), ("activity", "activity:T-1")])
        .await;
    assert_eq!(welcome["t"], "welcome", "{welcome}");
    let (status, task) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/tasks/{key}",
            "/api/v1/tasks/T-1",
            Some(json!({"priority":"high"})),
        )
        .await;
    assert_eq!(status, 200, "{task}");
    w.drain().await;
    let change = ws
        .until(Duration::from_secs(10), |f| {
            f["t"] == "change" && f["ref"] == "T-1" && f["version"] == task["version"]
        })
        .await;
    assert_eq!(change["subs"], json!(["tasks"]));
    assert_eq!(change["op"], "updated");
    let (status, comment) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/comments",
            "/api/v1/comments",
            Some(json!({"subject":"T-1","body_md":"Fictional launch discussion"})),
        )
        .await;
    assert_eq!(status, 201, "{comment}");
    w.drain().await;
    // Activity currently has a realtime read contract, with no REST list in this checkout.
    let (id, summary, data): (uuid::Uuid, String, serde_json::Value) = sqlx::query_as(
        "SELECT id,summary,data FROM events.activity WHERE subject_ref='T-1' AND kind='commented'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(summary, "Commented on [[T-1]]");
    assert_eq!(data["comment_id"], comment["id"]);
    let notify = ws
        .until(Duration::from_secs(10), |f| {
            f["t"] == "notify" && f["sub"] == "activity" && f["id"] == id.to_string()
        })
        .await;
    assert_eq!(notify["kind"], "activity.entry.created");
    assert_eq!(notify["ref"], "T-1");
    let reason:String=sqlx::query_scalar("SELECT reason FROM tasks.subscription WHERE task_id=(SELECT id FROM tasks.task WHERE number=1) AND user_id=$1").bind(TOM.as_uuid()).fetch_one(w.t.test.admin()).await.unwrap();
    assert_eq!(reason, "commented");
    ws.stream.close(None).await.unwrap();
    stop.cancel();
    server.await.unwrap().unwrap();
    realtime.shutdown().await;
}
