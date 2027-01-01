//! Loops with Tasks and Notes off through the composed app (PL7-0, ADR-0115): the template list
//! follows the real plugin gate, and the Loops seeder runs without Notes. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::Value;
use support::{
    MAYA, TestApp, authenticate, body_json, build_on, config, grant_platform_roles, http_app,
    load_fixture_people, send,
};
use wrapt_app::ProcessRole;
use wrapt_app::seed::{self, Dataset};
use wrapt_core::time::Clock;
use wrapt_plugins_api::PluginState;
use wrapt_testkit::TestDb;

/// The plugins' templates are one list for the whole process: no other test uses this plugin's id.
const TASKS_PLUGIN: &str = "acme-gate-pack";
const TASKS_TEMPLATE_ID: &str = "plugin:acme-gate-pack/task_ideas";

const TASKS_TEMPLATE: &str = r#"id = "task_ideas"
rev = 1
name = "Task ideas"
description = "Suggests tasks every Monday."
class = "agent"

[trigger]
cron = "0 8 * * 1"
timezone = "UTC"
catch_up = "none"

[writes]
tools = ["tasks.create"]

[output]
policy = "review"
task_mode = "suggest"

[requires]
modules = ["tasks"]
"#;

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

async fn app() -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[]);
    build_on(test, cfg, ProcessRole::Worker, vec![]).await
}

async fn templates(t: &TestApp) -> Vec<Value> {
    let http = http_app(t);
    let mut start = wrapt_identity::StartSession::new(MAYA, wrapt_identity::SignInMethod::Dev);
    start.auth_time = Some(t.clock.now());
    let session = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    authenticate(t, &cookie).await;
    let request = Request::builder()
        .method("GET")
        .uri("/api/v1/loop-templates")
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let response = send(&http, request, None).await;
    assert_eq!(response.status().as_u16(), 200);
    body_json(response).await["items"]
        .as_array()
        .unwrap()
        .clone()
}

fn needs(items: &[Value], id: &str, module: &str) -> bool {
    let want = format!("module {module}");
    items.iter().find(|t| t["id"] == id).unwrap()["missing"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == want.as_str())
}

fn available(items: &[Value], id: &str) -> bool {
    items.iter().find(|t| t["id"] == id).unwrap()["available"]
        .as_bool()
        .unwrap()
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn templates_follow_the_real_gate_for_notes_and_tasks() {
    let t = app().await;
    load_fixture_people(&t).await;
    // No shipped template needs Tasks, so an invented plugin brings one.
    wrapt_loops::register_plugin_templates(TASKS_PLUGIN, &[TASKS_TEMPLATE.to_owned()]).unwrap();
    let all = templates(&t).await;
    assert!(available(&all, "weekly_digest"));
    assert!(!needs(&all, TASKS_TEMPLATE_ID, "tasks"));

    force_state(&t, "notes", PluginState::Disabled).await;
    let items = templates(&t).await;
    assert!(!available(&items, "weekly_digest"));
    assert!(!needs(&items, TASKS_TEMPLATE_ID, "tasks"));

    force_state(&t, "notes", PluginState::Enabled).await;
    force_state(&t, "tasks", PluginState::Maintenance).await;
    let items = templates(&t).await;
    assert!(
        available(&items, "weekly_digest"),
        "the digest needs Notes only"
    );
    assert!(needs(&items, TASKS_TEMPLATE_ID, "tasks"));

    force_state(&t, "tasks", PluginState::Enabled).await;
    assert!(!needs(&templates(&t).await, TASKS_TEMPLATE_ID, "tasks"));
}

#[tokio::test]
async fn the_loops_seeder_runs_with_notes_off_and_seeds_no_digest() {
    let t = app().await;
    support::sync_jobs(&t).await;
    force_state(&t, "notes", PluginState::Disabled).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    let digests: i64 =
        sqlx::query_scalar("SELECT count(*) FROM loops.loop WHERE name = 'Weekly work digest'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(digests, 0);
}
