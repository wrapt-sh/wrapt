//! Tasks and CRM as optional neighbours through the composed app (PL7-0 T4, ADR-0115): with CRM
//! off Tasks keeps working and still hands a retained CRM merge to `tasks.crm_merged`; with Tasks
//! off CRM keeps working, setting a next action answers 503 and changes nothing, and the durable
//! work that needs Tasks waits (a `crm.complete_task` job is snoozed, the `crm.tasks` consumer is
//! held) and finishes after Tasks is enabled. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::TestApp;
use support::integrations::Api;
use wrapt_plugins_api::PluginState;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

/// Writes the state directly and lets the gate read it.
async fn force_state(t: &TestApp, id: &str, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state.as_str())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
}

async fn rest(api: &Api, verb: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
    let (status, _, body) = api.call(Some(&api.maya), verb, uri, body.as_ref()).await;
    (status, body)
}

async fn ok(api: &Api, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
    let (status, body) = rest(api, verb, uri, body).await;
    assert_eq!(status, want, "{verb} {uri}: {body}");
    body
}

async fn count(t: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// Delivers the retained events to every running consumer; nothing may park or block.
async fn drain_events(api: &Api) -> wrapt_testkit::events::DrainReport {
    let report = wrapt_testkit::events::drain(&api.t.app.platform.events, api.t.test.db())
        .await
        .unwrap();
    assert!(
        report.blocked.is_empty() && report.parked.values().all(|n| *n == 0),
        "{report:?}"
    );
    report
}

/// Runs what is due; with `advance` the clock waits out snoozes and retry delays.
async fn drain_jobs(api: &Api, advance: bool) {
    let options = if advance {
        DrainOptions::new().with_clock(api.t.clock.clone())
    } else {
        DrainOptions::new()
    };
    drain_until_idle(&api.t.app.jobs, api.t.test.db(), options)
        .await
        .unwrap();
}

fn sales(title: &str, deal: &str, due: &str) -> Value {
    json!({
        "title": title, "type": "sales", "due_date": due,
        "custom": {"next_action_kind": "follow_up"},
        "source": {"ref": deal}
    })
}

async fn crm_world() -> Api {
    let api = Api::new(&[]).await;
    let company = json!({"name": "Kestrel Robotics", "deal": {}});
    ok(&api, "POST", "/api/v1/companies", Some(company), 201).await;
    api
}

#[tokio::test]
async fn tasks_works_with_crm_off_and_still_processes_a_retained_crm_merge() {
    let api = Api::new(&[]).await;
    for name in ["Kestrel Robotics", "Kestrel Robotics Ltd"] {
        let body = json!({"name": name});
        ok(&api, "POST", "/api/v1/companies", Some(body), 201).await;
    }
    ok(
        &api,
        "POST",
        "/api/v1/tasks",
        Some(json!({"title": "Call Kestrel", "type": "sales", "custom": {"company": "C-2"}})),
        201,
    )
    .await;
    ok(
        &api,
        "POST",
        "/api/v1/companies/C-2:merge",
        Some(json!({"into": "C-1"})),
        200,
    )
    .await;
    // The merge event is retained: Tasks sees it only after CRM is off.
    force_state(&api.t, "crm", PluginState::Disabled).await;
    let (status, _) = rest(&api, "GET", "/api/v1/companies", None).await;
    assert_eq!(status, 404, "CRM routes are gated");

    let report = drain_events(&api).await;
    assert!(report.handled["tasks.crm_merged"] >= 1, "{report:?}");
    let task = ok(&api, "GET", "/api/v1/tasks/T-1", None, 200).await;
    assert_eq!(task["custom"]["company"], "C-1", "{task}");

    // Tasks itself: create, update, list and search.
    ok(
        &api,
        "POST",
        "/api/v1/tasks",
        Some(json!({"title": "Plan the offsite", "type": "sales"})),
        201,
    )
    .await;
    ok(
        &api,
        "PATCH",
        "/api/v1/tasks/T-2",
        Some(json!({"title": "Plan the team offsite"})),
        200,
    )
    .await;
    let list = ok(&api, "GET", "/api/v1/tasks", None, 200).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 2, "{list}");
    drain_events(&api).await;
    let found = ok(
        &api,
        "GET",
        "/api/v1/search?q=offsite&kinds=task",
        None,
        200,
    )
    .await;
    assert!(found.to_string().contains("T-2"), "{found}");
}

#[tokio::test]
async fn crm_works_with_tasks_off_and_a_next_action_answers_503_and_changes_nothing() {
    let api = crm_world().await;
    force_state(&api.t, "tasks", PluginState::Disabled).await;

    // The rest of CRM keeps working.
    let person = json!({"full_name": "Mara Example"});
    ok(&api, "POST", "/api/v1/people", Some(person), 201).await;
    let patch = json!({"name": "Kestrel Robotics Inc"});
    ok(&api, "PATCH", "/api/v1/companies/C-1", Some(patch), 200).await;
    ok(&api, "GET", "/api/v1/deals/D-1", None, 200).await;
    let second = json!({"name": "Falcon Example", "deal": {}});
    ok(&api, "POST", "/api/v1/companies", Some(second), 201).await;
    let deals = ok(&api, "GET", "/api/v1/deals", None, 200).await;
    assert_eq!(deals["items"].as_array().unwrap().len(), 2, "{deals}");

    let before = ok(&api, "GET", "/api/v1/deals/D-1", None, 200).await;
    let events = count(&api.t, "SELECT count(*) FROM events.outbox").await;
    let body = json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "r1"});
    let (status, problem) = rest(&api, "POST", "/api/v1/deals/D-1:setNextAction", Some(body)).await;
    assert_eq!(status, 503, "{problem}");
    assert_eq!(count(&api.t, "SELECT count(*) FROM tasks.task").await, 0);
    assert_eq!(
        count(&api.t, "SELECT count(*) FROM crm.linked_task").await,
        0
    );
    assert_eq!(
        count(&api.t, "SELECT count(*) FROM events.outbox").await,
        events,
        "nothing was emitted"
    );
    let after = ok(&api, "GET", "/api/v1/deals/D-1", None, 200).await;
    assert_eq!(after["next_action"], before["next_action"]);
    assert_eq!(after["version"], before["version"], "the deal is untouched");

    // With Tasks back the same request creates the task.
    force_state(&api.t, "tasks", PluginState::Enabled).await;
    let body = json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "r1"});
    let deal = ok(
        &api,
        "POST",
        "/api/v1/deals/D-1:setNextAction",
        Some(body),
        200,
    )
    .await;
    assert_eq!(deal["next_action"]["task_key"], "T-1", "{deal}");
}

#[tokio::test]
async fn a_complete_task_job_queued_while_tasks_is_off_waits_and_completes_after_enable() {
    let api = crm_world().await;
    let body = json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "r1"});
    ok(
        &api,
        "POST",
        "/api/v1/deals/D-1:setNextAction",
        Some(body),
        200,
    )
    .await;
    let close = json!({"outcome": "won", "next_actions": "complete"});
    ok(&api, "POST", "/api/v1/deals/D-1:close", Some(close), 200).await;
    let job = "SELECT state FROM jobs.job WHERE kind = 'crm.complete_task'";
    assert_eq!(
        count(
            &api.t,
            "SELECT count(*) FROM jobs.job WHERE kind = 'crm.complete_task' AND state = 'available'"
        )
        .await,
        1
    );

    force_state(&api.t, "tasks", PluginState::Disabled).await;
    drain_jobs(&api, false).await;
    let row: (String, i64, Value) = sqlx::query_as(
        "SELECT state, attempt, errors FROM jobs.job WHERE kind = 'crm.complete_task'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    // Snoozed: still queued, no attempt used, no error recorded.
    assert_eq!(row.0, "available", "{job}");
    assert_eq!((row.1, row.2), (0, json!([])));

    force_state(&api.t, "tasks", PluginState::Enabled).await;
    drain_jobs(&api, true).await;
    let task = ok(&api, "GET", "/api/v1/tasks/T-1", None, 200).await;
    assert_eq!(task["status"], "done", "{task}");
    assert_eq!(
        count(
            &api.t,
            "SELECT count(*) FROM jobs.job WHERE kind = 'crm.complete_task' AND state = 'completed'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn the_crm_tasks_consumer_is_held_while_tasks_is_off_and_projects_after_enable() {
    let api = crm_world().await;
    ok(
        &api,
        "POST",
        "/api/v1/tasks",
        Some(sales("Call Jonas", "D-1", "2026-11-05")),
        201,
    )
    .await;
    ok(
        &api,
        "PATCH",
        "/api/v1/tasks/T-1",
        Some(json!({"due_date": "2026-11-20"})),
        200,
    )
    .await;
    // The task events are published but not yet projected.
    force_state(&api.t, "tasks", PluginState::Disabled).await;
    let report = drain_events(&api).await;
    assert_eq!(report.handled["crm.tasks"], 0, "held: {report:?}");
    assert_eq!(
        count(&api.t, "SELECT count(*) FROM crm.linked_task").await,
        0
    );

    force_state(&api.t, "tasks", PluginState::Enabled).await;
    let report = drain_events(&api).await;
    assert!(report.handled["crm.tasks"] >= 1, "{report:?}");
    let deal = ok(&api, "GET", "/api/v1/deals/D-1", None, 200).await;
    assert_eq!(deal["next_action"]["task_key"], "T-1", "{deal}");
    assert_eq!(deal["next_action"]["due"], "2026-11-20", "{deal}");
    let due: Option<String> =
        sqlx::query_scalar("SELECT due_date::text FROM crm.linked_task WHERE task_key = 'T-1'")
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(due.as_deref(), Some("2026-11-20"));
}
