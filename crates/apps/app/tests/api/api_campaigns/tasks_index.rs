//! The task index consumer and the campaign tasks routes: replay writes once, an older version
//! is ignored, a task that loses its campaign reference leaves the index, and a task the viewer
//! cannot read is not listed.

use serde_json::{Value, json};

use crate::api_campaigns::client::Api;
use crate::support::TOM;

async fn campaign(api: &Api, body: Value) -> String {
    let r = api.create(&api.tom, body).await;
    assert_eq!(r.status, 201, "{}", r.show());
    r.body["key"].as_str().unwrap().to_owned()
}

async fn add_task(api: &Api, key: &str, title: &str) -> String {
    let r = api
        .send(
            &api.tom,
            "POST",
            key,
            "/tasks",
            &[],
            Some(json!({"title": title})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    r.body["task_key"].as_str().unwrap().to_owned()
}

async fn index_of(api: &Api, task: &str) -> Option<(String, i64)> {
    sqlx::query_as::<_, (String, i64)>(
        "SELECT title, task_version FROM campaigns.task_index WHERE task_key = $1",
    )
    .bind(task)
    .fetch_optional(api.t.test.admin())
    .await
    .unwrap()
}

async fn rename(api: &Api, task: &str, title: &str) {
    let r = api
        .call(
            &api.tom,
            "PATCH",
            "/api/v1/tasks/{key}",
            &format!("/api/v1/tasks/{task}"),
            &[],
            Some(json!({"title": title})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
}

#[tokio::test]
async fn a_campaign_task_is_listed_and_the_consumer_keeps_the_index_current() {
    let api = Api::new().await;
    let key = campaign(&api, json!({"name": "Index me"})).await;
    let task = add_task(&api, &key, "Draft the invite").await;
    api.drain().await;
    let r = api.get(&api.tom, &key, "/tasks").await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body[0]["task_key"], task.as_str());
    assert_eq!(r.body[0]["title"], "Draft the invite");

    // A rename reaches the index through the consumer.
    rename(&api, &task, "Send the invite").await;
    api.drain().await;
    assert_eq!(index_of(&api, &task).await.unwrap().0, "Send the invite");
    let r = api.get(&api.tom, &key, "/tasks").await;
    assert_eq!(r.body[0]["title"], "Send the invite");
}

#[tokio::test]
async fn replaying_the_events_writes_nothing_twice_and_an_older_version_is_ignored() {
    let api = Api::new().await;
    let key = campaign(&api, json!({"name": "Replay"})).await;
    let task = add_task(&api, &key, "Original").await;
    api.drain().await;
    let (_, version) = index_of(&api, &task).await.unwrap();

    // A marker on the row survives a full replay: the same versions are not written again.
    sqlx::query("UPDATE campaigns.task_index SET title = 'marker' WHERE task_key = $1")
        .bind(&task)
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let report = wrapt_testkit::events::replay(
        &api.t.app.platform.events,
        &api.t.app.platform.db,
        wrapt_campaigns::TASKS_CONSUMER,
    )
    .await
    .unwrap();
    assert!(report.blocked.is_empty(), "{report:?}");
    assert_eq!(
        index_of(&api, &task).await.unwrap(),
        ("marker".to_owned(), version)
    );

    // The index holds a newer version than the task's next event: the event is ignored.
    sqlx::query(
        "UPDATE campaigns.task_index SET task_version = 999, title = 'newer' WHERE task_key = $1",
    )
    .bind(&task)
    .execute(api.t.test.admin())
    .await
    .unwrap();
    rename(&api, &task, "Older write").await;
    api.drain().await;
    assert_eq!(
        index_of(&api, &task).await.unwrap(),
        ("newer".to_owned(), 999)
    );
}

#[tokio::test]
async fn a_task_that_loses_its_campaign_reference_or_is_deleted_leaves_the_index() {
    let api = Api::new().await;
    let key = campaign(&api, json!({"name": "Leaving"})).await;
    let kept = add_task(&api, &key, "Stays").await;
    let unref = add_task(&api, &key, "Loses its source").await;
    let doomed = add_task(&api, &key, "Deleted later").await;
    api.drain().await;
    for t in [&kept, &unref, &doomed] {
        assert!(index_of(&api, t).await.is_some(), "{t}");
    }

    // The source reference is not editable through Tasks, so the row is changed underneath it.
    sqlx::query("UPDATE tasks.task SET source_ref = NULL WHERE number = $1")
        .bind(unref.trim_start_matches("T-").parse::<i64>().unwrap())
        .execute(api.t.test.admin())
        .await
        .unwrap();
    rename(&api, &unref, "Now unsourced").await;
    let r = api
        .call(
            &api.tom,
            "DELETE",
            "/api/v1/tasks/{key}",
            &format!("/api/v1/tasks/{doomed}"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 204, "{}", r.show());
    api.drain().await;
    assert!(index_of(&api, &kept).await.is_some());
    assert!(index_of(&api, &unref).await.is_none());
    assert!(index_of(&api, &doomed).await.is_none());
    let r = api.get(&api.tom, &key, "/tasks").await;
    assert_eq!(r.body.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_task_the_viewer_cannot_read_is_not_listed_and_stays_hidden_in_tasks() {
    let api = Api::new().await;
    let key = campaign(&api, json!({"name": "Mixed access"})).await;
    let open = add_task(&api, &key, "Open task").await;
    // A restricted task of the same campaign, made by Tom for himself.
    let r = api
        .task(
            &api.tom,
            json!({"title": "Private task", "type": "mkt", "source": {"ref": key},
                "visibility": "restricted", "principals": [TOM]}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    let private = r.body["key"].as_str().unwrap().to_owned();
    api.drain().await;
    // The index holds both (the consumer reads as the system) ...
    assert!(index_of(&api, &private).await.is_some());
    // ... but each viewer sees what Tasks lets them read.
    let keys = |r: &crate::api_campaigns::client::Reply| -> Vec<String> {
        r.body
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["task_key"].as_str().unwrap().to_owned())
            .collect()
    };
    let tom = api.get(&api.tom, &key, "/tasks").await;
    assert!(
        keys(&tom).contains(&private) && keys(&tom).contains(&open),
        "{}",
        tom.show()
    );
    let ann = api.get(&api.ann, &key, "/tasks").await;
    assert_eq!(keys(&ann), vec![open.clone()], "{}", ann.show());
    // The task itself is not found for a non-member, and not in their task list.
    let r = api
        .call(
            &api.ann,
            "GET",
            "/api/v1/tasks/{key}",
            &format!("/api/v1/tasks/{private}"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 404, "{}", r.show());
}
