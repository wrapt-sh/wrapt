//! The composed Inbox resolves and raises Tasks events in one transaction and survives replay.
use super::fixture::{Browser, World};
use crate::support::{MAYA, TOM};
use serde_json::{Value, json};
use wrapt_core::Ctx;
use wrapt_tasks_api::{CreateTask, SuggestionPatch};

async fn items(w: &World, who: &Browser, kind: &str) -> Vec<Value> {
    let (status, body) = w
        .call(
            who,
            "GET",
            "/api/v1/inbox/items",
            "/api/v1/inbox/items",
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["type_id"] == kind)
        .cloned()
        .collect()
}
async fn suggestion(w: &World) -> wrapt_tasks_api::Task {
    w.create(json!({"title":"Fictional source"})).await;
    let producer = Ctx::system("tasks.tests.producer", w.t.clock.clone());
    let input:CreateTask=serde_json::from_value(json!({"title":"Private content never used in notices","mode":"suggest","assignee_hint":TOM,"source":{"ref":"T-1","owner":MAYA}})).unwrap();
    wrapt_tasks::service(w.deps())
        .create(&producer, input)
        .await
        .unwrap()
}
async fn snapshot(w: &World) -> (i64, i64, i64) {
    sqlx::query_as("SELECT (SELECT count(*) FROM shell.inbox_item), (SELECT count(*) FROM shell.inbox_occurrence), (SELECT count(*) FROM events.outbox WHERE type LIKE 'inbox.%')").fetch_one(w.t.test.admin()).await.unwrap()
}
async fn replay(w: &World) {
    let before = snapshot(w).await;
    let report = wrapt_testkit::events::replay(
        &w.t.app.platform.events,
        &w.t.app.platform.db,
        "inbox.items",
    )
    .await
    .unwrap();
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    assert_eq!(snapshot(w).await, before);
}

#[test]
fn shell_registry_builds_with_all_tasks_types_describers_and_conditions() {
    let mut builder = wrapt_shell::register_shell_types(wrapt_shell::ShellRegistry::builder());
    for spec in wrapt_tasks::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, d) in wrapt_tasks::inbox_describers() {
        builder = builder.describer(kind, d);
    }
    for (kind, c) in wrapt_tasks::condition_checks(wrapt_tasks::LateTasks::new()) {
        builder = builder.condition(kind, c);
    }
    let registry = builder.build().unwrap();
    // The shell's own types include MCP2's `inbox.agent_fyi` and `inbox.agent_decision`.
    assert_eq!(registry.specs().count(), 14);
}
#[tokio::test]
async fn assignment_reaches_only_the_new_assignee_and_self_assignment_is_silent() {
    let w = World::new().await;
    w.create(json!({"title":"Secret assignment title","assignee_id":TOM}))
        .await;
    w.create(json!({"title":"Secret self assignment","assignee_id":MAYA}))
        .await;
    w.drain().await;
    let tom = items(&w, &w.tom, "tasks.assigned").await;
    assert_eq!(tom.len(), 1, "{tom:?}");
    assert_eq!(tom[0]["title"], "You were assigned T-1");
    assert_eq!(tom[0]["body_md"], "");
    assert!(items(&w, &w.maya, "tasks.assigned").await.is_empty());
    replay(&w).await;
}
#[tokio::test]
async fn system_suggestion_raises_for_the_hint_and_acceptance_resolves_it() {
    let w = World::new().await;
    let task = suggestion(&w).await;
    w.drain().await;
    assert_eq!(items(&w, &w.tom, "tasks.suggested").await.len(), 1);
    assert!(items(&w, &w.maya, "tasks.suggested").await.is_empty());
    let (status, body) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/tasks/{key}:accept",
            &format!("/api/v1/tasks/{}:accept", task.key),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.drain().await;
    assert!(items(&w, &w.tom, "tasks.suggested").await.is_empty());
    replay(&w).await;
}
#[tokio::test]
async fn producer_hint_change_moves_the_item_and_restoration_reopens_it_without_replay_duplicates()
{
    let w = World::new().await;
    let task = suggestion(&w).await;
    w.drain().await;
    assert_eq!(items(&w, &w.tom, "tasks.suggested").await.len(), 1);
    let producer = Ctx::system("tasks.tests.producer", w.t.clock.clone());
    wrapt_tasks::service(w.deps())
        .update_suggestion(
            &producer,
            &task.key,
            SuggestionPatch {
                assignee_hint: Some(Some(MAYA)),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    w.drain().await;
    assert!(items(&w, &w.tom, "tasks.suggested").await.is_empty());
    assert_eq!(items(&w, &w.maya, "tasks.suggested").await.len(), 1);
    replay(&w).await;
    let (status, body) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/tasks/{key}:dismiss",
            &format!("/api/v1/tasks/{}:dismiss", task.key),
            Some(json!({"reason":"dismissed"})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.drain().await;
    assert!(items(&w, &w.maya, "tasks.suggested").await.is_empty());
    let (status, body) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/tasks/{key}:restore",
            &format!("/api/v1/tasks/{}:restore", task.key),
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.drain().await;
    assert_eq!(items(&w, &w.maya, "tasks.suggested").await.len(), 1);
    replay(&w).await;
}
#[tokio::test]
async fn description_mentions_raise_tasks_mentions_without_quoting_content() {
    let w = World::new().await;
    w.create(
        json!({"title":"Secret title","description_md":"Secret discussion for @tom and @maya"}),
    )
    .await;
    w.drain().await;
    let tom = items(&w, &w.tom, "tasks.mentioned").await;
    assert_eq!(tom.len(), 1, "{tom:?}");
    assert_eq!(tom[0]["title"], "You were mentioned in T-1");
    assert_eq!(tom[0]["body_md"], "");
    assert!(items(&w, &w.maya, "tasks.mentioned").await.is_empty());
    let (status, task) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/tasks/{key}",
            "/api/v1/tasks/T-1",
            None,
        )
        .await;
    assert_eq!(status, 200, "{task}");
    assert_eq!(task["subscribed"], true);
    replay(&w).await;
}
