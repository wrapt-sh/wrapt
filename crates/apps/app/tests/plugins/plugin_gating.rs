//! The plugin runtime gate through the composed app (PL1b, ADR-0115, plan task 4 and amendments
//! A2, A3, A5, A6, A8): with a plugin not enabled its REST routes answer 404 `plugin_unavailable`,
//! its collaboration socket is refused, its MCP tools are absent, its search hits are excluded,
//! its jobs, event consumers and schedules do not run (retention does), and its review kinds are
//! refused; its rows stay, and enabling it again restores everything. With every plugin enabled
//! the pre-existing routes and tools equal the baseline taken from `main`. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[cfg(feature = "bundled-plugins")]
use crate::meetings_world;
use crate::support;

use std::collections::BTreeSet;

use axum::http::StatusCode;
#[cfg(feature = "bundled-plugins")]
use meetings_world::{World, drain_events, settle, world};
use serde_json::{Value, json};
use support::integrations::Api;
use support::mcp::{self, call, list, pat, tool_names};
use support::{MAYA, TestApp, app_with, get_with, http_app, load_fixture_people, send, session_cx};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{PluginState, PluginsService};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

/// Runs what is due; the clock stays, so a job a gate keeps waiting does not loop the drain.
async fn drain_due(t: &TestApp) {
    drain_until_idle(&t.app.jobs, t.test.db(), DrainOptions::new())
        .await
        .unwrap();
}

/// A `Host` the public listener accepts: the authority of the app origin.
const HOST: &str = "localhost:5173";
const PHRASE: &str = "numbers look better";

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

async fn disable(t: &TestApp, id: &str) {
    t.app.platform.plugins.disable(&admin(t), id).await.unwrap();
}

async fn enable(t: &TestApp, id: &str) {
    t.app.platform.plugins.enable(&admin(t), id).await.unwrap();
    if id == "meetings" || id == "notes" {
        // The gate opens once Meetings' enable step (clearing its purge fence) has run on a
        // spawned task: a bounded wait.
        for _ in 0..100 {
            if t.app.platform.plugin_gate.module_enabled(id) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
}

/// Writes the state directly (`maintenance` has no route for a plugin that is not removable) and lets
/// the gate read it.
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

#[cfg(feature = "bundled-plugins")]
async fn find(w: &World, q: &str) -> Vec<String> {
    let uri = format!("/api/v1/search?q={}&kinds=meeting", q.replace(' ', "%20"));
    let (status, _, body) = w.api.call(Some(&w.ben), "GET", &uri, None).await;
    assert_eq!(status, 200, "{body}");
    body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|h| h["ref"].as_str().unwrap().to_owned())
        .collect()
}

async fn count(t: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[cfg(feature = "bundled-plugins")]
async fn tools_of(w: &World) -> Vec<String> {
    let token = pat(&w.api.t, MAYA).await;
    let res = send(&w.api.app, list(HOST, Some(&token)), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    tool_names(&support::body_json(res).await)
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_disabled_plugins_routes_tools_and_search_hits_are_gated_and_enabling_restores_them() {
    let w = world().await;
    let uri = format!("/api/v1/meetings/{}", w.key);
    let meetings_rows = count(&w.api.t, "SELECT count(*) FROM meetings.meeting").await;
    assert!(meetings_rows > 0);

    // Enabled: everything answers.
    let (status, _, body) = w.api.call(Some(&w.ben), "GET", &uri, None).await;
    assert_eq!(status, 200, "{body}");
    assert!(find(&w, PHRASE).await.contains(&w.key));
    assert!(tools_of(&w).await.contains(&"meetings_list".to_owned()));

    disable(&w.api.t, "meetings").await;

    // REST: 404 with the stable code; other plugins' routes are untouched.
    let (status, _, body) = w.api.call(Some(&w.ben), "GET", &uri, None).await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["module_code"], "plugin_unavailable", "{body}");
    let (status, _, _) = w.api.call(Some(&w.ben), "GET", "/api/v1/tasks", None).await;
    assert_eq!(status, 200);
    // Platform routes are never gated.
    let (status, _, _) = w
        .api
        .call(Some(&w.maya), "GET", "/api/v1/plugins", None)
        .await;
    assert_eq!(status, 200);

    // Search: the indexed hit is excluded (the documents stay indexed).
    assert!(!find(&w, PHRASE).await.contains(&w.key));
    assert!(!find(&w, "Weekly").await.contains(&w.key));
    assert!(
        count(
            &w.api.t,
            "SELECT count(*) FROM search.document WHERE module = 'meetings'"
        )
        .await
            > 0
    );

    // MCP: the tools are absent from the list and refused when called by name.
    let names = tools_of(&w).await;
    assert!(
        names.iter().all(|n| !n.starts_with("meetings_")),
        "meetings tools listed: {names:?}"
    );
    assert!(names.contains(&"tasks_get".to_owned()));
    let token = pat(&w.api.t, MAYA).await;
    let res = send(
        &w.api.app,
        call(HOST, Some(&token), "meetings_list", json!({})),
        None,
    )
    .await;
    let body = support::body_json(res).await;
    assert_eq!(body["error"]["code"], -32602, "{body}");

    // Rows remain.
    assert_eq!(
        count(&w.api.t, "SELECT count(*) FROM meetings.meeting").await,
        meetings_rows
    );

    enable(&w.api.t, "meetings").await;

    let (status, _, body) = w.api.call(Some(&w.ben), "GET", &uri, None).await;
    assert_eq!(status, 200, "{body}");
    assert!(find(&w, PHRASE).await.contains(&w.key), "the hit returns");
    assert!(tools_of(&w).await.contains(&"meetings_list".to_owned()));
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_disabled_plugins_consumers_are_not_delivered_to_until_it_is_enabled_again() {
    let w = world().await;
    let t = &w.api.t;
    // Ben accepts one suggested task; the action item follows (consumer `meetings.task_state`).
    let (status, _, _) = w
        .api
        .call(
            Some(&w.ben),
            "POST",
            &format!("/api/v1/tasks/{}:accept", w.follow_up),
            Some(&json!({})),
        )
        .await;
    assert_eq!(status, 200);
    settle(&w.api).await;
    let item = |t: &TestApp, task: String| {
        let pool = t.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT task_status FROM meetings.action_item WHERE task_ref = $1",
            )
            .bind(task)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(item(t, w.follow_up.clone()).await, "open");

    disable(t, "meetings").await;
    // The task is done in Tasks while Meetings is off.
    let (status, _, task) = w
        .api
        .call(
            Some(&w.ben),
            "GET",
            &format!("/api/v1/tasks/{}", w.follow_up),
            None,
        )
        .await;
    assert_eq!(status, 200, "{task}");
    let (status, _, body) = w
        .api
        .call(
            Some(&w.ben),
            "PATCH",
            &format!("/api/v1/tasks/{}", w.follow_up),
            Some(&json!({"status": "done", "expected_version": task["version"]})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let report = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
    assert_eq!(report.handled["meetings.task_state"], 0, "not delivered");
    assert_eq!(
        item(t, w.follow_up.clone()).await,
        "open",
        "the item did not follow"
    );
    // The consumer of a plugin that stays enabled runs.
    assert!(report.handled.contains_key("activity"));

    enable(t, "meetings").await;
    drain_events(&w.api).await;
    assert_eq!(
        item(t, w.follow_up.clone()).await,
        "done",
        "the consumer catches up from its cursor"
    );
}

#[cfg(feature = "bundled-plugins")]
async fn enqueue(t: &TestApp, kind: &str) {
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_meetings::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

const SERIES_HORIZON: &str = "meetings.series_horizon";

async fn attempts(t: &TestApp, kind: &str) -> Vec<(String, i64)> {
    jobs_of_kind(&t.app.jobs, t.test.db(), kind)
        .await
        .unwrap()
        .into_iter()
        .map(|j| (format!("{:?}", j.state), j.attempt))
        .collect()
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_disabled_plugins_jobs_do_not_run_but_its_retention_job_does() {
    let api = Api::new(&[]).await;
    let t = &api.t;
    let retention = wrapt_meetings::RECORDINGS_SWEEP_KIND;
    sqlx::query("DELETE FROM jobs.job WHERE kind = ANY($1)")
        .bind(vec![SERIES_HORIZON.to_owned(), retention.to_owned()])
        .execute(t.test.admin())
        .await
        .unwrap();

    for state in [PluginState::Disabled, PluginState::Maintenance] {
        force_state(t, "meetings", state).await;
        enqueue(t, SERIES_HORIZON).await;
        enqueue(t, retention).await;
        drain_due(t).await;
        // The gated job was claimed at most to be put back: no attempt is spent and it waits.
        let gated = attempts(t, SERIES_HORIZON).await;
        assert!(
            gated.iter().all(|(s, a)| s == "Available" && *a == 0),
            "{state:?}: the job ran: {gated:?}"
        );
        // The retention job is not gated: it left `available` (it ran).
        let kept = attempts(t, retention).await;
        assert!(
            kept.iter().all(|(s, _)| s != "Available"),
            "{state:?}: the retention job did not run: {kept:?}"
        );
        sqlx::query("DELETE FROM jobs.job WHERE kind = $1")
            .bind(retention)
            .execute(t.test.admin())
            .await
            .unwrap();
    }

    // Enabled again: the waiting job runs once its release delay has passed.
    force_state(t, "meetings", PluginState::Enabled).await;
    t.clock.advance(jiff::SignedDuration::from_secs(120));
    drain_due(t).await;
    let ran = attempts(t, SERIES_HORIZON).await;
    assert!(
        ran.iter().all(|(s, _)| s != "Available"),
        "the job did not run after enabling: {ran:?}"
    );
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_disabled_plugins_schedules_do_not_enqueue_but_its_retention_schedule_does() {
    let api = Api::new(&[]).await;
    let t = &api.t;
    let retention = wrapt_meetings::RECORDINGS_SWEEP_KIND;
    let jobs_of = |kind: &'static str| async move {
        count(
            t,
            &format!("SELECT count(*) FROM jobs.job WHERE kind = '{kind}'"),
        )
        .await
    };
    let tick = || async {
        let cx = Ctx::system("test", t.clock.clone());
        t.app
            .jobs
            .scheduler(
                t.test.db().clone(),
                cx,
                wrapt_jobs::SchedulerConfig::default(),
            )
            .tick()
            .await
            .unwrap();
    };
    sqlx::query("DELETE FROM jobs.job WHERE kind = ANY($1)")
        .bind(vec![SERIES_HORIZON.to_owned(), retention.to_owned()])
        .execute(t.test.admin())
        .await
        .unwrap();
    disable(t, "meetings").await;
    // Every daily schedule is due after three days.
    t.clock.advance(jiff::SignedDuration::from_secs(3 * 86_400));
    tick().await;
    assert_eq!(
        jobs_of(SERIES_HORIZON).await,
        0,
        "the schedule did not enqueue"
    );
    assert!(
        jobs_of(retention).await >= 1,
        "the retention schedule enqueued"
    );

    enable(t, "meetings").await;
    tick().await;
    assert!(jobs_of(SERIES_HORIZON).await >= 1, "enqueued once enabled");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_disabled_plugins_collaboration_socket_is_refused() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let (app, _tasks) = support::http_app_with_extensions(&t);
    let cookie = support::sign_in(&app, MAYA).await;
    let res = send(&app, get_with("/api/v1/collab", &cookie), None).await;
    let enabled = res.status();
    assert_ne!(enabled, StatusCode::NOT_FOUND, "the socket route exists");

    disable(&t, "notes").await;
    let res = send(&app, get_with("/api/v1/collab", &cookie), None).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let body = support::body_json(res).await;
    assert_eq!(body["module_code"], "plugin_unavailable", "{body}");

    enable(&t, "notes").await;
    let res = send(&app, get_with("/api/v1/collab", &cookie), None).await;
    assert_eq!(res.status(), enabled);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_disabled_plugins_review_kinds_are_not_creatable() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let token = pat(&t, MAYA).await;
    let propose = || {
        call(
            HOST,
            Some(&token),
            "review_propose",
            json!({
                "kind": "meetings.add_draft",
                "payload": {},
                "idempotency_key": "gate-1"
            }),
        )
    };
    let refused = |body: &Value| body.to_string().contains("unregistered proposal kind");

    let body = support::body_json(send(&app, propose(), None).await).await;
    assert!(!refused(&body), "enabled: the kind is known: {body}");

    disable(&t, "meetings").await;
    let body = support::body_json(send(&app, propose(), None).await).await;
    assert!(refused(&body), "disabled: the kind is refused: {body}");

    enable(&t, "meetings").await;
    let body = support::body_json(send(&app, propose(), None).await).await;
    assert!(!refused(&body), "enabled again: {body}");
}

/// The baseline taken from `main` before the gate (A8).
fn baseline() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/plugin_gating_baseline.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn strings(v: &Value) -> BTreeSet<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect()
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn with_every_plugin_enabled_the_routes_and_tools_equal_the_baseline_plus_the_plugins_additions()
 {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let base = baseline();

    // OpenAPI operations.
    let doc = serde_json::to_value(wrapt_app::http::document(&t.app).unwrap()).unwrap();
    let ops: BTreeSet<String> = doc["paths"]
        .as_object()
        .unwrap()
        .iter()
        .flat_map(|(path, item)| {
            item.as_object()
                .unwrap()
                .keys()
                .filter(|m| {
                    ["get", "post", "put", "patch", "delete", "head", "options"]
                        .contains(&m.as_str())
                })
                .map(move |m| format!("{} {path}", m.to_uppercase()))
        })
        .collect();
    let (added, rest): (BTreeSet<String>, BTreeSet<String>) = ops.into_iter().partition(|o| {
        let path = o.split(' ').nth(1).unwrap();
        path.starts_with("/api/v1/plugins")
            || path.starts_with("/api/v1/marketplaces")
            || path.starts_with("/api/v1/me/plugin-prefs")
    });
    assert_eq!(
        rest,
        strings(&base["operations"]),
        "pre-existing operations"
    );
    assert!(!added.is_empty(), "the plugins routes are new");

    // The tool list of a PAT.
    let token = pat(&t, MAYA).await;
    let res = send(&app, list(HOST, Some(&token)), None).await;
    let mut names: BTreeSet<String> = tool_names(&support::body_json(res).await)
        .into_iter()
        .collect();
    assert!(names.remove("plugins_list"), "plugins.list is new");
    assert_eq!(names, strings(&base["tools"]), "pre-existing tools");
}

/// The context of a sandbox agent holding `scopes` only, as the sandbox listener authenticates it.
async fn agent_cx_with(t: &TestApp, scopes: &'static [&'static str]) -> Ctx {
    use std::sync::Arc;
    use wrapt_core::auth::{Authenticator, Authorization, Credentials, Listener};
    use wrapt_core::time::Clock;
    let creds = mcp::agent_with(
        t,
        MAYA,
        "sbx-plugins",
        mcp::AgentProfile {
            toolsets: &["core"],
            scopes,
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*": {"mode": "review"}}),
        },
    )
    .await;
    let who = Authenticator::authenticate(
        &t.app.platform.identity,
        &Credentials {
            listener: Listener::Sandbox,
            session: None,
            authorization: Some(Authorization::Bearer(creds.token)),
            client_ip: None,
            sandbox: Some(creds.sandbox),
        },
    )
    .await
    .unwrap();
    let clock: Arc<dyn Clock> = t.clock.clone();
    Ctx::builder(who.actor(), (*who.principal).clone(), clock)
        .build()
        .unwrap()
}

async fn agent_cx(t: &TestApp) -> Ctx {
    agent_cx_with(t, &["plugins:read"]).await
}

/// Least privilege (ADR-0115 A3, narrowed): `plugins:read` is implicit for a person's PAT only. A
/// sandbox agent with no explicit grant sees no `plugins_list` and cannot call it.
#[tokio::test]
async fn a_sandboxed_agent_gets_no_implicit_plugins_read() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let agent = agent_cx_with(&t, &[]).await;
    let tools = &t.app.platform.tools;
    let names: Vec<String> = tools
        .tools(&agent)
        .await
        .into_iter()
        .map(|i| i.wire_name)
        .collect();
    assert!(!names.contains(&"plugins_list".to_owned()), "{names:?}");
    assert!(tools.call(&agent, "plugins_list", json!({})).await.is_err());
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn plugins_list_gives_people_the_summary_and_an_explicit_agent_grant_cannot_administer() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let token = pat(&t, MAYA).await;

    // A person (PAT) lists with the limited fields.
    let res = send(
        &app,
        call(HOST, Some(&token), "plugins_list", json!({})),
        None,
    )
    .await;
    let body = support::body_json(res).await;
    let content = mcp::ok_content(&body);
    let plugins = content["plugins"].as_array().unwrap();
    // The first-party plugins, seeded installed and enabled. The
    // opt-in `meta-ads-connector` (CM6a) and `linkedin-ads-connector` (CM6c) have no row until an
    // admin installs them, so they are not listed.
    assert_eq!(plugins.len(), 16);
    for p in plugins {
        let keys: BTreeSet<&str> = p.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            BTreeSet::from([
                "id",
                "name",
                "version",
                "tier",
                "kind",
                "state",
                "removable"
            ]),
            "{p}"
        );
    }
    let meetings = plugins.iter().find(|p| p["id"] == "meetings").unwrap();
    assert_eq!(meetings["state"], "enabled");
    disable(&t, "meetings").await;
    let res = send(
        &app,
        call(HOST, Some(&token), "plugins_list", json!({})),
        None,
    )
    .await;
    let body = support::body_json(res).await;
    let meetings = mcp::ok_content(&body)["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "meetings")
        .unwrap()
        .clone();
    assert_eq!(meetings["state"], "disabled");

    // An agent holding `plugins:read` explicitly (never implicitly, see the next test) lists, and
    // is denied the administration.
    let agent = agent_cx(&t).await;
    let tools = &t.app.platform.tools;
    let names: Vec<String> = tools
        .tools(&agent)
        .await
        .into_iter()
        .map(|i| i.wire_name)
        .collect();
    assert!(names.contains(&"plugins_list".to_owned()), "{names:?}");
    let out = tools.call(&agent, "plugins_list", json!({})).await.unwrap();
    assert_eq!(out.value["plugins"].as_array().unwrap().len(), 16);
    let plugins = &t.app.platform.plugins;
    assert!(matches!(
        plugins.enable(&agent, "meetings").await,
        Err(wrapt_plugins_api::PluginsError::Forbidden)
    ));
    assert!(matches!(
        plugins.disable(&agent, "tasks").await,
        Err(wrapt_plugins_api::PluginsError::Forbidden)
    ));
    assert!(matches!(
        plugins.purge(&agent, "meetings", "meetings").await,
        Err(wrapt_plugins_api::PluginsError::Forbidden)
    ));
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_disabled_analytics_still_enqueues_its_erasure_jobs_but_not_its_other_schedules() {
    let api = Api::new(&[]).await;
    let t = &api.t;
    let erasure = [
        wrapt_analytics::ERASURE_DELETE_KIND,
        wrapt_analytics::ERASURE_PURGE_KIND,
    ];
    sqlx::query("DELETE FROM jobs.job WHERE kind LIKE 'analytics.%'")
        .execute(t.test.admin())
        .await
        .unwrap();
    for state in [PluginState::Disabled, PluginState::Maintenance] {
        force_state(t, "analytics", state).await;
        // Make the three schedules due now (a long-overdue schedule would be skipped as a
        // misfire).
        sqlx::query("UPDATE jobs.schedule SET next_run_at = $1 WHERE kind = ANY($2)")
            .bind(wrapt_core::Timestamp::from_jiff(
                wrapt_core::Clock::now(&*t.clock).as_jiff() - jiff::SignedDuration::from_secs(1),
            ))
            .bind(vec![
                "analytics.erasure_delete".to_owned(),
                "analytics.erasure_purge".to_owned(),
                "analytics.optimize".to_owned(),
            ])
            .execute(t.test.admin())
            .await
            .unwrap();
        let cx = Ctx::system("test", t.clock.clone());
        // A tick locks one batch (100) of the due schedules, oldest first, and every schedule the
        // app registers is due at this clock: tick until the batches have covered them all.
        let scheduler = t.app.jobs.scheduler(
            t.test.db().clone(),
            cx,
            wrapt_jobs::SchedulerConfig::default(),
        );
        for _ in 0..3 {
            scheduler.tick().await.unwrap();
        }
        for kind in erasure {
            let n = count(
                t,
                &format!("SELECT count(*) FROM jobs.job WHERE kind = '{kind}'"),
            )
            .await;
            assert!(n >= 1, "{kind} was not enqueued in {state:?}");
        }
        let others = count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'analytics.%' \
             AND kind NOT IN ('analytics.erasure_delete', 'analytics.erasure_purge', 'analytics.salts',              'analytics.retention_logs')",
        )
        .await;
        assert_eq!(
            others, 0,
            "another analytics schedule enqueued in {state:?}"
        );
        sqlx::query("DELETE FROM jobs.job WHERE kind LIKE 'analytics.%'")
            .execute(t.test.admin())
            .await
            .unwrap();
    }
    // The job gate agrees (dispatch, not only enqueue).
    force_state(t, "analytics", PluginState::Disabled).await;
    for kind in erasure {
        assert!(t.app.platform.plugin_gate.job_runs(kind), "{kind} gated");
    }
    assert!(!t.app.platform.plugin_gate.job_runs("analytics.optimize"));
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_failed_initial_state_load_denies_plugin_activity_until_a_load_succeeds() {
    let api = Api::new(&[]).await;
    let t = &api.t;
    let gate = &t.app.platform.plugin_gate;
    assert!(gate.module_enabled("meetings"), "fixture starts enabled");
    // The read fails: the table is not there.
    sqlx::query("ALTER TABLE plugins.plugin RENAME TO plugin_away")
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.load_plugin_states().await;
    assert!(!gate.module_enabled("meetings"), "route origin");
    assert!(!gate.name_enabled("meetings.some_tool"), "tool or consumer");
    assert!(!gate.job_runs(SERIES_HORIZON), "job kind");
    assert!(gate.module_enabled("plugins"), "the platform itself passes");
    assert!(gate.name_enabled("jobs.workflow_signal"), "platform job");

    sqlx::query("ALTER TABLE plugins.plugin_away RENAME TO plugin")
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.load_plugin_states().await;
    assert!(gate.module_enabled("meetings"), "enabled after a load");
    disable(t, "meetings").await;
    assert!(!gate.module_enabled("meetings"), "matches the states");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_refresh_that_read_before_a_change_cannot_undo_it() {
    let api = Api::new(&[]).await;
    let t = &api.t;
    let gate = &t.app.platform.plugin_gate;
    // A refresh starts reading while Meetings is enabled ...
    let started = gate.begin_refresh();
    let stale = vec![("meetings".to_owned(), PluginState::Enabled)];
    // ... a disable commits and its hook updates the gate ...
    disable(t, "meetings").await;
    assert!(!gate.module_enabled("meetings"));
    // ... and only then does the stale read land.
    gate.install(started, stale);
    assert!(
        !gate.module_enabled("meetings"),
        "the stale refresh undid the disable"
    );
    // A read that starts after the change is authoritative again (another process enabled it).
    let started = gate.begin_refresh();
    gate.install(started, vec![("meetings".to_owned(), PluginState::Enabled)]);
    assert!(gate.module_enabled("meetings"));
}
