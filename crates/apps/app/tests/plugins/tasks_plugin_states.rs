//! Tasks as a removable plugin through the composed app (PL7 Tasks plan T1): with Tasks
//! `disabled`, in `maintenance` and `purged` its routes answer 404 `plugin_unavailable`, its MCP
//! tools are absent and search has no `T-` document, while the other modules keep working:
//! Campaigns, Analytics and A/B Tests skip or refuse their Tasks work with a typed reason and
//! write nothing; the durable work that needs Tasks waits (jobs snooze, consumers are held and keep
//! their cursor) and finishes after Tasks is enabled; the attachment policy and the Projects
//! rollout gate follow the plugin state; a purged Tasks counts as settled for Meetings' purge.
//!
//! The tests in `mod purge` need the real `TasksPluginPurge` (PL7 Tasks plan T3) and fail until
//! it is registered. Everything else belongs to T2. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::meetings_world;
use crate::n1_check;
use crate::support;

use axum::http::StatusCode;
use serde_json::{Value, json};
use support::integrations::Api;
use support::mcp::{list, pat, tool_names};
use support::{MAYA, TestApp, send, session_cx};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{PluginState, PluginsService};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const HOST: &str = "localhost:5173";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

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

async fn count(t: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn world() -> Api {
    Api::new_with_files(&[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081")]).await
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

/// As Tom, a member.
async fn ok_tom(api: &Api, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
    let (status, _, value) = api.call(Some(&api.tom), verb, uri, body.as_ref()).await;
    assert_eq!(status, want, "{verb} {uri}: {value}");
    value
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

async fn settle(api: &Api) {
    drain_jobs(api, false).await;
    drain_events(api).await;
    drain_jobs(api, false).await;
    drain_events(api).await;
}

async fn search_refs(api: &Api, q: &str) -> Vec<String> {
    let (status, body) = rest(api, "GET", &format!("/api/v1/search?q={q}"), None).await;
    assert_eq!(status, 200, "{body}");
    body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|h| h["ref"].as_str().unwrap().to_owned())
        .collect()
}

async fn tools_of(api: &Api) -> Vec<String> {
    let token = pat(&api.t, MAYA).await;
    let res = send(&api.app, list(HOST, Some(&token)), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    tool_names(&support::body_json(res).await)
}

/// The state `refs:resolve` gives for `key` (a ref is never a 500).
async fn ref_state(api: &Api, key: &str) -> String {
    let body = ok(
        api,
        "GET",
        &format!("/api/v1/refs:resolve?refs={key}"),
        None,
        200,
    )
    .await;
    body["items"][0]["state"].as_str().unwrap().to_owned()
}

/// Turns the `campaigns.enabled` gate on for everyone and reloads the settings.
async fn campaigns_on(api: &Api) {
    let value = json!({"all": true, "groups": [], "users": [], "percentage": 0});
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
         VALUES ('campaigns.enabled', $1, 1, $2, now()) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, \
            version = settings.value.version + 1",
    )
    .bind(value)
    .bind(json!({"type": "user", "user_id": MAYA}))
    .execute(api.t.test.admin())
    .await
    .unwrap();
    api.t.app.platform.settings.load().await.unwrap();
}

async fn campaign(api: &Api, name: &str) -> String {
    let body = ok_tom(
        api,
        "POST",
        "/api/v1/campaigns",
        Some(json!({"name": name})),
        201,
    )
    .await;
    body["key"].as_str().unwrap().to_owned()
}

async fn experiment(api: &Api, task: &str) -> (u16, Value) {
    let body = json!({
        "title": "Annual plan first",
        "hypothesis": "If the annual plan is shown first then more teams upgrade because it is cheaper per month.",
        "origin_task": task,
        "surface": "web",
        "results_mode": "manual",
        "variants": [
            {"key": "A", "name": "Monthly first", "description": "Today", "weight": 0.5},
            {"key": "B", "name": "Annual first", "description": "Annual on top", "weight": 0.5}
        ],
        "metrics": [{"name": "Checkout start rate", "role": "primary"}]
    });
    let (status, _, value) = api
        .call(Some(&api.tom), "POST", "/api/v1/ab", Some(&body))
        .await;
    (status, value)
}

/// Deletes a task (the route wants the version it was last read at).
async fn delete_task(api: &Api, key: &str, version: u32) {
    let request = axum::http::Request::builder()
        .method("DELETE")
        .uri(format!("/api/v1/tasks/{key}"))
        .header(axum::http::header::COOKIE, &api.maya.cookie)
        .header(axum::http::header::ORIGIN, support::APP_ORIGIN)
        .header("x-csrf-token", &api.maya.csrf)
        .header(axum::http::header::IF_MATCH, format!("\"{version}\""))
        .body(axum::body::Body::empty())
        .unwrap();
    let res = send(&api.app, request, None).await;
    assert_eq!(res.status(), 204);
}

/// Enqueues `kind` as the module `schema` does.
async fn enqueue(t: &TestApp, schema: wrapt_db::Schema, kind: &'static str, args: &Value) {
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), schema, &cx).await.unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, args))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// A job that has not run: still queued, no attempt used, no error recorded.
async fn untouched(t: &TestApp, kind: &str) {
    let row: (String, i64, Value) =
        sqlx::query_as("SELECT state, attempt, errors FROM jobs.job WHERE kind = $1")
            .bind(kind)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(row.0, "available", "{kind}");
    assert_eq!((row.1, row.2), (0, json!([])), "{kind}");
}

#[tokio::test]
async fn tasks_is_unavailable_and_the_other_modules_work_in_every_state_but_enabled() {
    let api = world().await;
    campaigns_on(&api).await;
    ok(
        &api,
        "POST",
        "/api/v1/tasks",
        Some(json!({"title": "Quarterly planning review"})),
        201,
    )
    .await;
    settle(&api).await;
    assert_eq!(ref_state(&api, "T-1").await, "active", "enabled");
    assert!(
        search_refs(&api, "planning")
            .await
            .contains(&"T-1".to_owned()),
        "enabled: the task is found"
    );

    for (i, state) in STATES.into_iter().enumerate() {
        force_state(&api.t, "tasks", state).await;
        let at = format!("{state:?}");

        // Tasks: routes, tools, search, refs.
        for route in ["/api/v1/tasks/T-1", "/api/v1/tasks"] {
            let (status, body) = rest(&api, "GET", route, None).await;
            assert_eq!(status, 404, "{at} {route}: {body}");
            assert_eq!(body["module_code"], "plugin_unavailable", "{at}: {body}");
        }
        let names = tools_of(&api).await;
        assert!(
            names.iter().all(|n| !n.starts_with("tasks")),
            "{at}: {names:?}"
        );
        assert!(
            search_refs(&api, "planning")
                .await
                .iter()
                .all(|r| !r.starts_with("T-")),
            "{at}"
        );
        assert_eq!(ref_state(&api, "T-1").await, "unavailable", "{at}");

        // The other modules: core (Threads, Loops, the shell), CRM, Meetings, Projects,
        // Campaigns, Analytics and A/B Tests reads.
        for route in [
            "/api/v1/threads",
            "/api/v1/loops",
            "/api/v1/inbox/items",
            "/api/v1/inbox/counts",
            "/api/v1/bootstrap",
            "/api/v1/projects",
            "/api/v1/meetings",
            "/api/v1/campaigns",
            "/api/v1/ab",
        ] {
            ok(&api, "GET", route, None, 200).await;
        }
        let company = json!({"name": format!("Acme {i} Example")});
        ok(&api, "POST", "/api/v1/companies", Some(company), 201).await;
        let name = format!("Campaign during {at}");
        let key = campaign(&api, &name).await;
        ok_tom(
            &api,
            "GET",
            &format!("/api/v1/campaigns/{key}/tasks"),
            None,
            200,
        )
        .await;
    }
}

#[tokio::test]
async fn a_crm_next_action_and_a_loop_run_answer_without_tasks_and_change_nothing() {
    // The regression of PL7-0 (`tasks_crm_optional`, `loops_plugin_gating`), once more with the
    // whole plugin state machine: a next action is a task, so it answers 503 and writes nothing.
    let api = world().await;
    let company = json!({"name": "Kestrel Robotics", "deal": {}});
    ok(&api, "POST", "/api/v1/companies", Some(company), 201).await;
    for state in STATES {
        force_state(&api.t, "tasks", state).await;
        let events = count(&api.t, "SELECT count(*) FROM events.outbox").await;
        let body = json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "r1"});
        let (status, problem) =
            rest(&api, "POST", "/api/v1/deals/D-1:setNextAction", Some(body)).await;
        assert_eq!(status, 503, "{state:?}: {problem}");
        assert_eq!(count(&api.t, "SELECT count(*) FROM tasks.task").await, 0);
        assert_eq!(
            count(&api.t, "SELECT count(*) FROM events.outbox").await,
            events,
            "{state:?}: nothing was emitted"
        );
    }
}

#[tokio::test]
async fn a_campaign_skips_its_tasks_work_with_tasks_off_and_writes_no_task() {
    let api = world().await;
    campaigns_on(&api).await;
    let key = campaign(&api, "Spring launch").await;
    let on = ok_tom(
        &api,
        "POST",
        &format!("/api/v1/campaigns/{key}/tasks"),
        Some(json!({"title": "Draft the invite"})),
        200,
    )
    .await;
    assert_eq!(on["task_key"], "T-1");
    let tasks = count(&api.t, "SELECT count(*) FROM tasks.task").await;

    for state in STATES {
        force_state(&api.t, "tasks", state).await;
        let (status, _, body) = api
            .call(
                Some(&api.tom),
                "POST",
                &format!("/api/v1/campaigns/{key}/tasks"),
                Some(&json!({"title": format!("Send the invite during {state:?}")})),
            )
            .await;
        assert_eq!(status, 503, "{state:?}: {body}");
        assert_eq!(
            count(&api.t, "SELECT count(*) FROM tasks.task").await,
            tasks,
            "{state:?}: Campaigns wrote no task"
        );
        // The list of the campaign's tasks is empty: nothing of Tasks is shown.
        let listed = ok_tom(
            &api,
            "GET",
            &format!("/api/v1/campaigns/{key}/tasks"),
            None,
            200,
        )
        .await;
        assert_eq!(listed, json!([]), "{state:?}");
        // The campaign itself still reads and writes.
        ok_tom(&api, "GET", &format!("/api/v1/campaigns/{key}"), None, 200).await;
    }
}

#[tokio::test]
async fn the_campaign_jobs_that_need_tasks_snooze_and_run_after_enable() {
    let api = world().await;
    campaigns_on(&api).await;
    let key = campaign(&api, "Autumn launch").await;
    force_state(&api.t, "tasks", PluginState::Disabled).await;
    for kind in ["campaigns.cancel_tasks", "campaigns.propagate_acl"] {
        enqueue(&api.t, wrapt_campaigns::SCHEMA, kind, &json!({"key": key})).await;
    }
    drain_jobs(&api, false).await;
    for kind in ["campaigns.cancel_tasks", "campaigns.propagate_acl"] {
        untouched(&api.t, kind).await;
    }
    force_state(&api.t, "tasks", PluginState::Enabled).await;
    drain_jobs(&api, true).await;
    assert_eq!(
        count(
            &api.t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'campaigns.%_acl' \
             OR kind = 'campaigns.cancel_tasks' AND state = 'completed'"
        )
        .await,
        2
    );
}

#[tokio::test]
async fn held_consumers_keep_their_cursor_and_process_after_enable() {
    let api = world().await;
    campaigns_on(&api).await;
    let key = campaign(&api, "Held launch").await;
    ok_tom(
        &api,
        "POST",
        &format!("/api/v1/campaigns/{key}/tasks"),
        Some(json!({"title": "Book the venue"})),
        200,
    )
    .await;
    ok(
        &api,
        "PATCH",
        "/api/v1/tasks/T-1",
        Some(json!({"status": "done"})),
        200,
    )
    .await;
    ok(
        &api,
        "POST",
        "/api/v1/tasks",
        Some(json!({"title": "Throwaway"})),
        201,
    )
    .await;
    delete_task(&api, "T-2", 1).await;
    // The task events are published but not yet delivered.
    force_state(&api.t, "tasks", PluginState::Disabled).await;
    let report = drain_events(&api).await;
    for consumer in [
        "campaigns.tasks",
        "analytics.annotations_tasks",
        "ab.tasks",
        "crm.tasks",
    ] {
        assert_eq!(report.handled[consumer], 0, "held {consumer}: {report:?}");
    }

    force_state(&api.t, "tasks", PluginState::Enabled).await;
    let report = drain_events(&api).await;
    for consumer in ["campaigns.tasks", "analytics.annotations_tasks", "ab.tasks"] {
        assert!(report.handled[consumer] >= 1, "{consumer}: {report:?}");
    }
}

#[tokio::test]
async fn a_b_tests_refuse_a_new_test_without_tasks_and_still_read_existing_ones() {
    let api = world().await;
    let task = ok(
        &api,
        "POST",
        "/api/v1/tasks",
        Some(json!({"title": "Test the pricing page"})),
        201,
    )
    .await;
    let (status, existing) = experiment(&api, task["key"].as_str().unwrap()).await;
    assert_eq!(status, 201, "{existing}");
    let key = existing["key"].as_str().unwrap().to_owned();
    let experiments = count(&api.t, "SELECT count(*) FROM experiments.experiment").await;
    let events = count(&api.t, "SELECT count(*) FROM events.outbox").await;

    for state in STATES {
        force_state(&api.t, "tasks", state).await;
        let (status, body) = experiment(&api, "T-1").await;
        assert_eq!(status, 503, "{state:?}: {body}");
        assert!(
            body.to_string().contains("tasks_unavailable"),
            "{state:?}: the typed reason: {body}"
        );
        assert_eq!(
            count(&api.t, "SELECT count(*) FROM experiments.experiment").await,
            experiments,
            "{state:?}: nothing was written"
        );
        assert_eq!(
            count(&api.t, "SELECT count(*) FROM events.outbox").await,
            events,
            "{state:?}: nothing was emitted"
        );
        // Reading and listing keep working, with the origin task's key and title.
        let read = ok_tom(&api, "GET", &format!("/api/v1/ab/{key}"), None, 200).await;
        assert_eq!(read["origin_task"]["key"], "T-1", "{state:?}: {read}");
        let listed = ok_tom(&api, "GET", "/api/v1/ab", None, 200).await;
        assert_eq!(listed["items"].as_array().unwrap().len(), 1, "{state:?}");
    }
}

/// A stopped experiment with manual results, ready to decide.
async fn stopped_experiment(api: &Api) -> String {
    let task = ok(
        api,
        "POST",
        "/api/v1/tasks",
        Some(json!({"title": "Test the pricing page"})),
        201,
    )
    .await;
    let (status, made) = experiment(api, task["key"].as_str().unwrap()).await;
    assert_eq!(status, 201, "{made}");
    let key = made["key"].as_str().unwrap().to_owned();
    sqlx::query(
        "UPDATE experiments.experiment SET status = 'stopped', stopped_at = now(), \
         started_at = now() - interval '14 days', stop_reason = 'end_date' WHERE number = $1",
    )
    .bind(key.trim_start_matches("AB-").parse::<i64>().unwrap())
    .execute(api.t.test.admin())
    .await
    .unwrap();
    let results = json!({"metrics": [{
        "metric": "Checkout start rate", "role": "primary",
        "arms": [
            {"variant_key": "A", "units": 4812, "conversions": 196},
            {"variant_key": "B", "units": 4790, "conversions": 221}
        ]
    }]});
    ok_tom(
        api,
        "PATCH",
        &format!("/api/v1/ab/{key}/manual-results"),
        Some(results),
        200,
    )
    .await;
    key
}

#[tokio::test]
async fn a_decision_made_without_tasks_keeps_its_follow_ups_pending_and_creates_them_once() {
    let api = world().await;
    let key = stopped_experiment(&api).await;
    let tasks = count(&api.t, "SELECT count(*) FROM tasks.task").await;

    force_state(&api.t, "tasks", PluginState::Disabled).await;
    let decided = ok_tom(
        &api,
        "POST",
        &format!("/api/v1/ab/{key}:decide"),
        Some(json!({"outcome": "ship", "variant_key": "B",
                    "rationale": "Annual first is safe to roll out."})),
        200,
    )
    .await;
    assert_eq!(decided["experiment"]["status"], "decided", "{decided}");
    assert_eq!(decided["tasks"], json!([]), "no task without Tasks");
    assert_eq!(
        count(&api.t, "SELECT count(*) FROM tasks.task").await,
        tasks
    );

    // The job waits: still queued, no attempt used, however often it is offered.
    drain_jobs(&api, false).await;
    untouched(&api.t, "ab.decision_follow_ups").await;
    force_state(&api.t, "tasks", PluginState::Maintenance).await;
    drain_jobs(&api, false).await;
    untouched(&api.t, "ab.decision_follow_ups").await;

    force_state(&api.t, "tasks", PluginState::Enabled).await;
    drain_jobs(&api, true).await;
    drain_jobs(&api, true).await;
    assert_eq!(
        count(&api.t, "SELECT count(*) FROM tasks.task").await,
        tasks + 1,
        "the rollout task, once"
    );
    assert_eq!(
        count(
            &api.t,
            "SELECT count(*) FROM jobs.job WHERE kind = 'ab.decision_follow_ups' \
             AND state = 'completed'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn the_attachment_policy_follows_the_plugin_state() {
    let api = world().await;
    ok(
        &api,
        "POST",
        "/api/v1/tasks",
        Some(json!({"title": "With a screenshot"})),
        201,
    )
    .await;
    let register = json!({
        "filename": "logo.png", "content_type": "image/png", "size": 150,
        "purpose": "attachment", "owner_ref": "T-1",
    });
    let uploads = || async { count(&api.t, "SELECT count(*) FROM files.upload").await };
    let before = uploads().await;
    ok(
        &api,
        "POST",
        "/api/v1/files/uploads",
        Some(register.clone()),
        201,
    )
    .await;
    assert_eq!(uploads().await, before + 1);
    for state in STATES {
        force_state(&api.t, "tasks", state).await;
        let (status, body) = rest(
            &api,
            "POST",
            "/api/v1/files/uploads",
            Some(register.clone()),
        )
        .await;
        assert!(
            matches!(status, 403 | 404),
            "{state:?}: the Files API refuses an attachment to a task: {status} {body}"
        );
        assert_eq!(uploads().await, before + 1, "{state:?}: nothing registered");
    }
}

#[tokio::test]
async fn a_tasks_plugin_that_is_not_enabled_counts_as_ready_for_the_projects_rollout() {
    let api = world().await;
    // A task entity without a project (a pre-adoption row): the rollout gate lists Tasks as not
    // ready.
    ok(
        &api,
        "POST",
        "/api/v1/tasks",
        Some(json!({"title": "Unscoped"})),
        201,
    )
    .await;
    sqlx::query("UPDATE graph.entity SET project_id = NULL WHERE module = 'tasks'")
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let activate = || async {
        let (status, body) = rest(&api, "POST", "/api/v1/projects:activateIsolation", None).await;
        (status, body.to_string())
    };
    let (status, body) = activate().await;
    assert_eq!(status, 409, "enabled: an unscoped task blocks: {body}");
    assert!(body.contains("tasks"), "{body}");
    for state in STATES {
        force_state(&api.t, "tasks", state).await;
        let (_, body) = activate().await;
        assert!(
            !body.contains("\"tasks\""),
            "{state:?}: Tasks is not asked: {body}"
        );
    }
}

#[tokio::test]
async fn a_meetings_purge_settles_its_task_obligations_after_tasks_was_purged() {
    let w = meetings_world::world_with_files().await;
    let t = &w.api.t;
    // The follow-up and agenda tasks exist; Tasks is gone, its rows with it.
    force_state(t, "tasks", PluginState::Purged).await;
    force_state(t, "meetings", PluginState::Maintenance).await;
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), "meetings", "meetings")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM meetings.action_item WHERE c1_pending IS NOT NULL"
        )
        .await,
        0,
        "the obligations are settled against the tombstones"
    );
}

#[tokio::test]
async fn a_meetings_purge_still_waits_while_tasks_is_only_disabled() {
    let w = meetings_world::world_with_files().await;
    let t = &w.api.t;
    let meetings = count(t, "SELECT count(*) FROM meetings.meeting").await;
    for state in [PluginState::Disabled, PluginState::Maintenance] {
        force_state(t, "tasks", state).await;
        force_state(t, "meetings", PluginState::Maintenance).await;
        let result = t
            .app
            .platform
            .plugins
            .purge(&admin(t), "meetings", "meetings")
            .await;
        assert!(result.is_err(), "{state:?}: the purge waits for Tasks");
        assert!(
            count(
                t,
                "SELECT count(*) FROM meetings.action_item WHERE c1_pending IS NOT NULL"
            )
            .await
                > 0,
            "{state:?}: the obligations stay"
        );
        assert_eq!(
            count(t, "SELECT count(*) FROM meetings.meeting").await,
            meetings,
            "{state:?}: nothing was deleted before the wait"
        );
    }
}

#[tokio::test]
async fn a_meetings_purge_treats_a_missing_task_as_settled() {
    let w = meetings_world::world_with_files().await;
    let t = &w.api.t;
    // Tasks is enabled but the task rows are gone (an external deletion): not found is settled.
    sqlx::query("TRUNCATE tasks.task CASCADE")
        .execute(t.test.admin())
        .await
        .unwrap();
    force_state(t, "meetings", PluginState::Maintenance).await;
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), "meetings", "meetings")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
}

/// PL7 Tasks plan T3: the real purge handler. These fail until `TasksPluginPurge` is registered
/// (today `plugin_purge_unsupported`).
mod purge {
    use super::*;

    async fn purge(api: &Api) -> PluginState {
        let t = &api.t;
        force_state(t, "tasks", PluginState::Maintenance).await;
        t.app
            .platform
            .plugins
            .purge(&admin(t), "tasks", "tasks")
            .await
            .unwrap()
            .state
    }

    /// Purges, sweeping the files between the attempts a purge asks for (a fresh pending upload
    /// keeps `remaining` above zero until `files.sweep` has run: the Boards change to Files).
    async fn purge_with_sweep(api: &Api) -> PluginState {
        let t = &api.t;
        force_state(t, "tasks", PluginState::Maintenance).await;
        for _ in 0..4 {
            match t
                .app
                .platform
                .plugins
                .purge(&admin(t), "tasks", "tasks")
                .await
            {
                Ok(view) => return view.state,
                Err(wrapt_plugins_api::PluginsError::PurgeFailed) => {
                    // The erased upload's bytes are removed after the upload URL lifetime.
                    t.clock.advance(jiff::SignedDuration::from_hours(3));
                    let jobs = t.app.platform.late_jobs.get().unwrap();
                    let cx = Ctx::system("test", t.clock.clone());
                    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_files::SCHEMA, &cx)
                        .await
                        .unwrap();
                    jobs.enqueue(&mut tx, JobDraft::new("files.sweep", &json!({})))
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                    drain_jobs(api, false).await;
                }
                Err(other) => panic!("the purge failed: {other:?}"),
            }
        }
        panic!("the purge never finished");
    }

    async fn with_tasks(api: &Api) {
        for title in ["Quarterly planning review", "Ship the changelog"] {
            ok(
                api,
                "POST",
                "/api/v1/tasks",
                Some(json!({"title": title})),
                201,
            )
            .await;
        }
        settle(api).await;
    }

    #[tokio::test]
    async fn a_purge_empties_every_tasks_table_and_keeps_the_tombstones() {
        let api = world().await;
        with_tasks(&api).await;
        let id: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM tasks.task ORDER BY number LIMIT 1")
                .fetch_one(api.t.test.admin())
                .await
                .unwrap();
        assert_eq!(purge(&api).await, PluginState::Purged);
        let t = &api.t;
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT table_name::text FROM information_schema.tables \
             WHERE table_schema = 'tasks' AND table_type = 'BASE TABLE' \
               AND table_name NOT LIKE '\\_sqlx%' AND table_name NOT LIKE '%purge_fence%'",
        )
        .fetch_all(t.test.admin())
        .await
        .unwrap();
        assert!(!tables.is_empty());
        for table in tables {
            assert_eq!(
                count(t, &format!("SELECT count(*) FROM tasks.\"{table}\"")).await,
                0,
                "tasks.{table}"
            );
        }
        let tombstone: (String, String) =
            sqlx::query_as("SELECT state, title FROM graph.entity WHERE id = $1")
                .bind(id)
                .fetch_one(t.test.admin())
                .await
                .unwrap();
        assert_eq!(tombstone, ("purged".to_owned(), String::new()));
        assert_eq!(
            count(
                t,
                "SELECT count(*) FROM search.document WHERE module = 'tasks'"
            )
            .await,
            0
        );
        assert_eq!(
            count(
                t,
                "SELECT count(*) FROM jobs.job WHERE kind LIKE 'tasks.%' \
                 AND state IN ('available', 'retryable')"
            )
            .await,
            0
        );
        assert_eq!(
            count(
                t,
                "SELECT count(*) FROM events.outbox WHERE type LIKE 'tasks.%' \
                 AND published_at IS NULL"
            )
            .await,
            0
        );
        n1_check::assert_the_previous_release_starts(&api.t.test, "tasks").await;
    }

    #[tokio::test]
    async fn a_repeated_purge_answers_plugin_not_in_maintenance() {
        let api = world().await;
        with_tasks(&api).await;
        assert_eq!(purge(&api).await, PluginState::Purged);
        let (status, body) = rest(
            &api,
            "POST",
            "/api/v1/plugins/tasks:purge",
            Some(json!({"confirm": "tasks"})),
        )
        .await;
        assert_eq!(status, 409, "{body}");
        assert_eq!(body["module_code"], "plugin_not_in_maintenance", "{body}");
    }

    #[tokio::test]
    async fn the_other_modules_read_a_purged_task_as_not_found() {
        let api = world().await;
        let task = ok(
            &api,
            "POST",
            "/api/v1/tasks",
            Some(json!({"title": "Test the pricing page"})),
            201,
        )
        .await;
        let (status, made) = experiment(&api, task["key"].as_str().unwrap()).await;
        assert_eq!(status, 201, "{made}");
        let key = made["key"].as_str().unwrap().to_owned();
        assert_eq!(purge(&api).await, PluginState::Purged);
        let read = ok_tom(&api, "GET", &format!("/api/v1/ab/{key}"), None, 200).await;
        assert_eq!(read["origin_task"]["key"], "T-1", "{read}");
        assert_eq!(ref_state(&api, "T-1").await, "unavailable");
    }

    /// Review finding 1: the provider's read ends before the indexer commits, so a first-time
    /// indexed task could commit after a purge. The purge now waits for the whole indexing.
    #[tokio::test]
    async fn an_index_paused_after_its_provider_read_leaves_no_document_after_a_purge() {
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::sync::Notify;
        let api = world().await;
        let task = ok(
            &api,
            "POST",
            "/api/v1/tasks",
            Some(json!({"title": "Quarterly planning review"})),
            201,
        )
        .await;
        let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM tasks.task WHERE number = 1")
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
        assert!(task["key"].is_string());
        let docs = "SELECT count(*) FROM search.document WHERE module = 'tasks'";
        assert_eq!(count(&api.t, docs).await, 0, "nothing was indexed yet");
        let paused = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let hooks = wrapt_search::IndexHooks {
            after_documents: Some({
                let (paused, release) = (paused.clone(), release.clone());
                Arc::new(move |_| {
                    let (paused, release) = (paused.clone(), release.clone());
                    Box::pin(async move {
                        paused.notify_one();
                        release.notified().await;
                    })
                })
            }),
            ..Default::default()
        };
        let providers = api.t.app.platform.search_providers.clone();
        let indexer = providers.indexer(api.t.test.db()).with_hooks(hooks);
        let provider = providers.by_prefix("T").unwrap().clone();
        let cx = Ctx::system("tasks.tests.index", api.t.app.platform.clock.clone());
        let index = tokio::spawn(async move {
            indexer
                .index_entity(&cx, provider.as_ref(), id)
                .await
                .unwrap();
        });
        tokio::time::timeout(Duration::from_secs(20), paused.notified())
            .await
            .expect("the indexer read the task");
        let purge = purge(&api);
        tokio::pin!(purge);
        // Today the purge finishes while the indexer is paused; once it waits for the whole
        // indexing it is still blocked after this wait (it must stay
        // under the five-second statement timeout of its wait for the fence).
        let mut early = None;
        tokio::select! {
            state = &mut purge => early = Some(state),
            () = tokio::time::sleep(Duration::from_secs(4)) => {}
        }
        release.notify_one();
        tokio::time::timeout(Duration::from_secs(30), index)
            .await
            .expect("the indexer finishes")
            .unwrap();
        let state = match early {
            Some(state) => state,
            None => tokio::time::timeout(Duration::from_secs(60), purge)
                .await
                .expect("the purge finishes"),
        };
        assert_eq!(state, PluginState::Purged);
        assert_eq!(
            count(&api.t, docs).await,
            0,
            "no document survives the purge"
        );
    }
    /// Review finding 2: the attachment policy's check ended before Files inserted the file, so
    /// an upload authorized before the purge could land after both Files sweeps. The test holds
    /// the upload between its authorization and its insert (a table lock the insert waits for).
    #[tokio::test]
    async fn an_upload_paused_between_authorization_and_insert_leaves_no_file_after_a_purge() {
        use std::time::Duration;
        let api = world().await;
        ok(
            &api,
            "POST",
            "/api/v1/tasks",
            Some(json!({"title": "With a screenshot"})),
            201,
        )
        .await;
        let mut lock = api.t.test.admin().begin().await.unwrap();
        sqlx::query("LOCK TABLE files.object IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await
            .unwrap();
        let register = rest(
            &api,
            "POST",
            "/api/v1/files/uploads",
            Some(json!({
                "filename": "logo.png", "content_type": "image/png", "size": 150,
                "purpose": "attachment", "owner_ref": "T-1",
            })),
        );
        let scenario = async {
            // The upload is authorized and waits for the lock.
            tokio::time::sleep(Duration::from_secs(1)).await;
            let purge = purge_with_sweep(&api);
            tokio::pin!(purge);
            // Today the purge finishes around the paused upload; once the policy holds the
            // fence through the Files transaction it is still blocked after this wait (under
            // the five-second statement timeouts of both).
            let mut early = None;
            tokio::select! {
                state = &mut purge => early = Some(state),
                () = tokio::time::sleep(Duration::from_millis(2500)) => {}
            }
            lock.commit().await.unwrap();
            match early {
                Some(state) => state,
                None => tokio::time::timeout(Duration::from_secs(60), purge)
                    .await
                    .expect("the purge finishes"),
            }
        };
        let (_registered, state) = tokio::join!(register, scenario);
        assert_eq!(state, PluginState::Purged);
        assert_eq!(
            count(
                &api.t,
                "SELECT count(*) FROM files.object \
                 WHERE starts_with(owner_prefix, 'tasks/task/') AND status = 'pending'"
            )
            .await,
            0,
            "no pending upload survives the purge"
        );
    }

    /// A purge that stopped in the middle, an enable, and a process that ends between the commit of
    /// "enabled" and the step that takes the fences away: the next start does what is left.
    #[tokio::test]
    async fn the_next_start_takes_the_fence_of_an_unfinished_enable_away() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        const FENCES: &str = "SELECT (SELECT count(*) FROM wrapt_foundation_v1.fence WHERE module = 'tasks') \
             + (SELECT count(*) FROM tasks.purge_fence WHERE purging_since IS NOT NULL)";
        let api = world().await;
        let t = &api.t;
        let platform = &t.app.platform;
        let title = json!({"title": "Ship the changelog"});
        ok(&api, "POST", "/api/v1/tasks", Some(title), 201).await;
        force_state(t, "tasks", PluginState::Maintenance).await;
        for fence in [
            "SELECT wrapt_api_v1.fence_set('tasks')",
            "INSERT INTO tasks.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
             ON CONFLICT (id) DO UPDATE SET purging_since = EXCLUDED.purging_since",
        ] {
            sqlx::query(fence).execute(t.test.admin()).await.unwrap();
        }
        // A start while the purge can go on leaves them.
        platform.load_plugin_states().await;
        assert_eq!(count(t, FENCES).await, 2);

        let (stopped, ran) = (
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicBool::new(false)),
        );
        {
            let (stopped, ran) = (stopped.clone(), ran.clone());
            platform.plugin_gate.wrap_enable("tasks", move |inner| {
                Arc::new(move |started| {
                    ran.store(true, Ordering::SeqCst);
                    if stopped.load(Ordering::SeqCst) {
                        return Box::pin(async { Ok(()) });
                    }
                    inner(started)
                })
            });
        }
        platform.plugins.enable(&admin(t), "tasks").await.unwrap();
        for _ in 0..100 {
            if platform.plugin_gate.module_enabled("tasks") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(ran.load(Ordering::SeqCst));
        assert_eq!(count(t, FENCES).await, 2, "enabled, with both fences");

        stopped.store(false, Ordering::SeqCst);
        platform.load_plugin_states().await;
        assert_eq!(count(t, FENCES).await, 0);
        let upload = json!({"filename": "logo.png", "content_type": "image/png", "size": 150,
            "purpose": "attachment", "owner_ref": "T-1"});
        ok(&api, "POST", "/api/v1/files/uploads", Some(upload), 201).await;
    }
}
