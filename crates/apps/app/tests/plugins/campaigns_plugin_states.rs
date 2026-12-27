//! Campaigns as a removable plugin through the composed app (PL7 Campaigns plan T1): with the
//! plugin `disabled`, in `maintenance` and `purged` its routes answer 404 `plugin_unavailable`,
//! its MCP tools are absent, search has no `MC-` document and Outreach's campaign-partner source
//! is unavailable, while CRM, Tasks, Analytics, the Inbox and the shell keep working; Analytics,
//! A/B Tests and Tasks off with Campaigns enabled degrade typed; the currency guard keeps
//! blocking while amounts exist; the plugin is `removable`; a purge through the real handler
//! empties the 23 tables, takes the `MC` entities out of the graph, settles the Tasks obligations
//! first and keeps the foreign data; the fence keeps every write path out and makes the purge
//! wait for a writer in flight; privacy erasure keeps working; the previous release's start-up
//! check still passes. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::client;
use crate::n1_check;
use crate::support;

use axum::http::StatusCode;
use serde_json::{Value, json};
use support::integrations::Api;
use support::mcp::{list, pat, tool_names};
use support::{MAYA, TestApp, send, session_cx};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService};
use wrapt_privacy_api::{
    EraseMode, Intake, RequestSource, RequestType, SubjectIdentifiers, SubjectKind,
};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const HOST: &str = "localhost:5173";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];
const PLUGIN: &str = "campaigns";
const FENCE_SET: &str =
    "SELECT count(*) FROM campaigns.purge_fence WHERE purging_since IS NOT NULL";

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

async fn rest(api: &Api, verb: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
    let (status, _, body) = api.call(Some(&api.maya), verb, uri, body.as_ref()).await;
    (status, body)
}

async fn ok(api: &Api, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
    let (status, body) = rest(api, verb, uri, body).await;
    assert_eq!(status, want, "{verb} {uri}: {body}");
    body
}

/// As Tom, a member (the campaigns' owner in these tests).
async fn tom(api: &Api, verb: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
    let (status, _, value) = api.call(Some(&api.tom), verb, uri, body.as_ref()).await;
    (status, value)
}

async fn ok_tom(api: &Api, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
    let (status, value) = tom(api, verb, uri, body).await;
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

async fn settle(api: &Api) {
    drain_jobs(api, false).await;
    wrapt_testkit::events::drain(&api.t.app.platform.events, api.t.test.db())
        .await
        .unwrap();
    drain_jobs(api, false).await;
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

/// The app with the gate on, a CRM company and person, a campaign owned by Tom with a spend
/// entry, a tracked link, a Tasks task, a partner with feedback and a lead; events and jobs
/// settled. Returns the campaign key and the person key.
struct World {
    api: Api,
    key: String,
    person: String,
}

async fn world() -> World {
    let api = Api::new_with_files(&[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081")]).await;
    campaigns_on(&api).await;
    ok(
        &api,
        "POST",
        "/api/v1/companies",
        Some(json!({"name": "Kestrel Robotics", "domains": ["kestrel.example"]})),
        201,
    )
    .await;
    let person = ok(
        &api,
        "POST",
        "/api/v1/people",
        Some(json!({"full_name": "Nia Fictional"})),
        201,
    )
    .await;
    let person = person["key"].as_str().unwrap().to_owned();
    let made = ok_tom(
        &api,
        "POST",
        "/api/v1/campaigns",
        Some(json!({"name": "Zebracorn webinar", "type": "webinar"})),
        201,
    )
    .await;
    let key = made["key"].as_str().unwrap().to_owned();
    let uri = format!("/api/v1/campaigns/{key}");
    ok_tom(
        &api,
        "POST",
        &format!("{uri}/spend"),
        Some(json!({"date": "2026-11-12",
            "amount": {"amount_minor": 125_000, "currency": "USD"},
            "channel": "linkedin", "note": "Sponsored posts"})),
        201,
    )
    .await;
    ok_tom(
        &api,
        "POST",
        &format!("{uri}/links"),
        Some(json!({"destination_url": "https://www.example.com/webinar",
            "utm_source": "linkedin", "utm_medium": "social"})),
        201,
    )
    .await;
    ok_tom(
        &api,
        "POST",
        &format!("{uri}/tasks"),
        Some(json!({"title": "Draft the invite"})),
        200,
    )
    .await;
    let partner = ok_tom(
        &api,
        "POST",
        &format!("{uri}/partners"),
        Some(json!({"person_key": person, "outlet": "Fictional Blog"})),
        201,
    )
    .await;
    ok_tom(
        &api,
        "POST",
        &format!(
            "{uri}/partners/{}/feedback",
            partner["id"].as_str().unwrap()
        ),
        Some(json!({"quote": "The importer saved us a day.", "source": "Call"})),
        201,
    )
    .await;
    ok_tom(
        &api,
        "POST",
        &format!("{uri}/leads"),
        Some(json!({"person_key": person, "evidence": {"text": "Replied to the webinar"}})),
        201,
    )
    .await;
    settle(&api).await;
    World { api, key, person }
}

impl World {
    fn t(&self) -> &TestApp {
        &self.api.t
    }
}

/// The campaign tables, from the catalog (the purge empties them; `purge_fence` is not data and
/// the eleven built-in templates are configuration).
async fn data_tables(t: &TestApp) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'campaigns' \
         AND table_type = 'BASE TABLE' AND table_name NOT IN ('purge_fence', '_sqlx_migrations') \
         ORDER BY 1",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

async fn rows_left(t: &TestApp) -> Vec<(String, i64)> {
    let mut left = Vec::new();
    for table in data_tables(t).await {
        let filter = if table == "template" {
            " WHERE NOT built_in"
        } else {
            ""
        };
        let n = count(
            t,
            &format!("SELECT count(*) FROM campaigns.\"{table}\"{filter}"),
        )
        .await;
        if n > 0 {
            left.push((table, n));
        }
    }
    left
}

async fn total_rows(t: &TestApp) -> i64 {
    let mut n = 0;
    for table in data_tables(t).await {
        n += count(t, &format!("SELECT count(*) FROM campaigns.\"{table}\"")).await;
    }
    n
}

async fn purge(w: &World) {
    let t = w.t();
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap_or_else(|e| panic!("the purge failed: {e:?}"));
    assert_eq!(view.state, PluginState::Purged);
}

async fn set_fence(t: &TestApp, on: bool) {
    let sql = if on {
        "UPDATE campaigns.purge_fence SET purging_since = now()"
    } else {
        "UPDATE campaigns.purge_fence SET purging_since = NULL"
    };
    sqlx::query(sql).execute(t.test.admin()).await.unwrap();
}

async fn enqueue(t: &TestApp, kind: &str, args: &Value) {
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_campaigns::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, args))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

// ---- the states ----------------------------------------------------------------------------------

#[tokio::test]
async fn campaigns_is_unavailable_and_the_other_modules_work_in_every_state_but_enabled() {
    let w = world().await;
    let api = &w.api;
    assert_eq!(
        ref_state(api, &w.key).await,
        "active",
        "enabled: it resolves"
    );
    assert!(
        search_refs(api, "zebracorn")
            .await
            .iter()
            .any(|r| r.starts_with("MC-")),
        "enabled: search has the campaign"
    );
    assert!(
        tools_of(api)
            .await
            .iter()
            .any(|n| n.starts_with("campaigns_")),
        "enabled: the tools are listed"
    );
    ok(api, "GET", "/api/v1/campaigns", None, 200).await;

    for (i, state) in STATES.into_iter().enumerate() {
        force_state(w.t(), PLUGIN, state).await;
        let at = format!("{state:?}");
        for route in [
            "/api/v1/campaigns".to_owned(),
            format!("/api/v1/campaigns/{}", w.key),
            format!("/api/v1/campaigns/{}/partners", w.key),
            format!("/api/v1/campaigns/{}/leads", w.key),
            "/api/v1/campaigns/currency".to_owned(),
            "/api/v1/campaigns/import/accounts".to_owned(),
            "/api/v1/campaigns/import/connectors".to_owned(),
            "/api/v1/campaigns/import/objects".to_owned(),
            format!("/api/v1/campaigns/{}/import", w.key),
            "/api/v1/campaigns/import/runs".to_owned(),
            "/api/v1/campaigns/import/unattributed".to_owned(),
        ] {
            let (status, body) = tom(api, "GET", &route, None).await;
            assert_eq!(status, 404, "{at} {route}: {body}");
            assert_eq!(body["module_code"], "plugin_unavailable", "{at}: {body}");
        }
        let (status, body) = tom(
            api,
            "POST",
            "/api/v1/campaigns",
            Some(json!({"name": "Written while off"})),
        )
        .await;
        assert_eq!(status, 404, "{at}: {body}");
        let names = tools_of(api).await;
        assert!(
            names.iter().all(|n| !n.starts_with("campaigns_")),
            "{at}: {names:?}"
        );
        assert!(
            search_refs(api, "zebracorn")
                .await
                .iter()
                .all(|r| !r.starts_with("MC-")),
            "{at}"
        );
        assert_eq!(ref_state(api, &w.key).await, "unavailable", "{at}");

        // The other modules: Tasks keeps the campaign-sourced task readable, the CRM reads and
        // writes, Analytics, the Inbox, the shell, Projects.
        let task = ok(api, "GET", "/api/v1/tasks/T-1", None, 200).await;
        assert_eq!(task["key"], "T-1", "{at}");
        let company = ok(
            api,
            "POST",
            "/api/v1/companies",
            Some(json!({"name": format!("Acme {i} Example")})),
            201,
        )
        .await;
        ok(
            api,
            "GET",
            &format!("/api/v1/companies/{}", company["key"].as_str().unwrap()),
            None,
            200,
        )
        .await;
        ok(
            api,
            "GET",
            &format!("/api/v1/people/{}", w.person),
            None,
            200,
        )
        .await;
        ok(
            api,
            "POST",
            "/api/v1/tasks",
            Some(json!({"title": format!("Task during {at}")})),
            201,
        )
        .await;
        for route in [
            "/api/v1/analytics/catalog/metrics",
            "/api/v1/inbox/items",
            "/api/v1/inbox/counts",
            "/api/v1/bootstrap",
            "/api/v1/projects",
            "/api/v1/loops",
            "/api/v1/ab",
        ] {
            ok(api, "GET", route, None, 200).await;
        }
        // A comment on a retained campaign: unavailable, not forbidden and not created.
        if state != PluginState::Purged {
            let (status, body) = rest(
                api,
                "POST",
                "/api/v1/comments",
                Some(json!({"subject": w.key, "body_md": "Hello"})),
            )
            .await;
            assert_eq!(status, 503, "{at}: {body}");
        }
    }
}

#[tokio::test]
async fn jobs_and_consumers_of_campaigns_idle_in_every_state_but_enabled() {
    let w = world().await;
    let t = w.t();
    // Owed work: an access change, a launch annotation, a daily reminder.
    enqueue(t, "campaigns.annotate_launch", &json!({"key": w.key})).await;
    enqueue(t, "campaigns.date_reminders", &json!({})).await;
    enqueue(t, "campaigns.pacing", &json!({})).await;
    for state in STATES {
        force_state(t, PLUGIN, state).await;
        let before = total_rows(t).await;
        drain_jobs(&w.api, false).await;
        assert_eq!(
            count(
                t,
                "SELECT count(*) FROM jobs.job WHERE kind LIKE 'campaigns.%' \
                 AND state IN ('completed', 'failed', 'cancelled')"
            )
            .await,
            0,
            "{state:?}: no campaigns job ran"
        );
        assert_eq!(total_rows(t).await, before, "{state:?}");
    }
}

#[tokio::test]
async fn retained_events_do_not_park_or_block_any_consumer_while_campaigns_is_not_enabled() {
    let w = world().await;
    let t = w.t();
    for state in STATES {
        force_state(t, PLUGIN, state).await;
        // A Tasks event and a CRM person event arrive while Campaigns is off.
        ok(
            &w.api,
            "POST",
            "/api/v1/tasks",
            Some(json!({"title": format!("Task during {state:?}")})),
            201,
        )
        .await;
        let report = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
            .await
            .unwrap();
        assert!(
            report.blocked.is_empty() && report.parked.values().all(|n| *n == 0),
            "{state:?}: {report:?}"
        );
        assert_eq!(
            report.handled.get("campaigns.tasks").copied().unwrap_or(0),
            0,
            "{state:?}: the Campaigns consumers are held, their cursors stay"
        );
    }
}

// ---- Outreach ---------------------------------------------------------------------------------------

fn partner_mail(partner: &str) -> Value {
    let mut b = client::body();
    b["source_ref"] = json!({"kind": "campaign_partner", "ref": partner});
    b
}

#[tokio::test]
async fn a_campaign_partner_mail_source_is_unavailable_and_a_normal_mail_still_goes_while_campaigns_is_not_enabled()
 {
    let w = client::world().await;
    campaigns_on(&w.api).await;
    let person = ok(
        &w.api,
        "POST",
        "/api/v1/people",
        Some(json!({"full_name": "Ana Example"})),
        201,
    )
    .await;
    let made = ok_tom(
        &w.api,
        "POST",
        "/api/v1/campaigns",
        Some(json!({"name": "Podcast tour", "type": "pr"})),
        201,
    )
    .await;
    let mc = made["key"].as_str().unwrap().to_owned();
    let partner = ok_tom(
        &w.api,
        "POST",
        &format!("/api/v1/campaigns/{mc}/partners"),
        Some(json!({"person_key": person["key"], "outlet": "Fictional Blog"})),
        201,
    )
    .await;
    let id = partner["id"].as_str().unwrap().to_owned();
    let sent = w.send(&w.api.tom, &client::key(), &partner_mail(&id)).await;
    assert_eq!(sent.status, 201, "enabled: {}", sent.body);

    for state in STATES {
        force_state(&w.api.t, PLUGIN, state).await;
        let rows = w.rows().await;
        let mails = w.fake.sent_messages().len();
        let r = w.send(&w.api.tom, &client::key(), &partner_mail(&id)).await;
        assert_eq!(r.status, 503, "{state:?}: {}", r.body);
        assert_eq!(w.rows().await, rows, "{state:?}: nothing was stored");
        assert_eq!(
            w.fake.sent_messages().len(),
            mails,
            "{state:?}: nothing was sent"
        );
        // A mail that names no campaign source is unaffected.
        let ok_send = w.send(&w.api.tom, &client::key(), &client::body()).await;
        assert_eq!(ok_send.status, 201, "{state:?}: {}", ok_send.body);
    }
}

#[tokio::test]
async fn the_partner_mail_log_is_a_no_op_while_campaigns_is_not_enabled_and_the_crm_log_still_runs()
{
    let w = client::world().await;
    campaigns_on(&w.api).await;
    let company = ok(
        &w.api,
        "POST",
        "/api/v1/companies",
        Some(json!({"name": "Acme Example", "domains": ["acme.example"]})),
        201,
    )
    .await;
    let person = ok(
        &w.api,
        "POST",
        "/api/v1/people",
        Some(json!({"full_name": "Ana Example"})),
        201,
    )
    .await;
    let made = ok_tom(
        &w.api,
        "POST",
        "/api/v1/campaigns",
        Some(json!({"name": "Podcast tour", "type": "pr"})),
        201,
    )
    .await;
    let mc = made["key"].as_str().unwrap().to_owned();
    let partner = ok_tom(
        &w.api,
        "POST",
        &format!("/api/v1/campaigns/{mc}/partners"),
        Some(json!({"person_key": person["key"], "outlet": "Fictional Blog"})),
        201,
    )
    .await;
    let id = partner["id"].as_str().unwrap().to_owned();
    let sent = w.send(&w.api.tom, &client::key(), &partner_mail(&id)).await;
    assert_eq!(sent.status, 201, "{}", sent.body);
    // The campaign goes away before the mail's events are consumed.
    force_state(&w.api.t, PLUGIN, PluginState::Disabled).await;
    for _ in 0..2 {
        wrapt_testkit::events::drain(&w.api.t.app.platform.events, w.api.t.test.db())
            .await
            .unwrap();
    }
    assert_eq!(
        count(
            &w.api.t,
            "SELECT count(*) FROM campaigns.partner_event WHERE kind = 'mail_sent'"
        )
        .await,
        0,
        "no history entry is written while Campaigns is off"
    );
    let (status, _, timeline) = w
        .api
        .call(
            Some(&w.api.tom),
            "GET",
            &format!(
                "/api/v1/companies/{}/timeline",
                company["key"].as_str().unwrap()
            ),
            None,
        )
        .await;
    assert_eq!(status, 200, "{timeline}");
}

// ---- optional neighbours off with Campaigns enabled ------------------------------------------------------

/// A planned campaign (not trackable, so no goal is needed), ready to launch.
async fn planned_campaign(w: &World) -> String {
    ok(
        &w.api,
        "POST",
        "/api/v1/analytics/catalog/metrics",
        Some(json!({"spec": {
            "slug": "webinar_signups", "name": "Webinar signups", "source": "product",
            "namespace": "toucan", "type": "unique", "unit": "account",
            "event": "signed_up", "grain": "week"}})),
        201,
    )
    .await;
    let metrics = ok(
        &w.api,
        "GET",
        "/api/v1/analytics/catalog/metrics",
        None,
        200,
    )
    .await;
    let metric = metrics["items"][0]["key"].as_str().unwrap().to_owned();
    let made = ok_tom(
        &w.api,
        "POST",
        "/api/v1/campaigns",
        Some(
            json!({"name": "Autumn webinar", "type": "webinar", "start": "2026-11-01",
            "end": "2026-11-30", "channels": ["linkedin"]}),
        ),
        201,
    )
    .await;
    let key = made["key"].as_str().unwrap().to_owned();
    let (status, body, _) = w
        .api
        .call_with(
            Some(&w.api.tom),
            "PATCH",
            &format!("/api/v1/campaigns/{key}"),
            Some(&json!({"not_trackable_reason": "Printed flyers only"})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    // A goal row, as a catalog metric of another deployment would leave it (the metric catalog
    // needs ClickHouse here): the launch guard wants one.
    sqlx::query(
        "INSERT INTO campaigns.goal (campaign_id, version, metric_key, model, target, due_date, \
         set_by, set_at) SELECT id, 1, $2, 'influenced', 100, '2026-12-31', owner_id, now() \
         FROM campaigns.campaign WHERE number = $1",
    )
    .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .bind(&metric)
    .execute(w.t().test.admin())
    .await
    .unwrap();
    let (status, body) = act(&w.api, &key, "plan").await;
    assert_eq!(status, 200, "{body}");
    key
}
async fn act(api: &Api, key: &str, action: &str) -> (u16, Value) {
    let uri = format!("/api/v1/campaigns/{key}");
    let current = ok_tom(api, "GET", &uri, None, 200).await;
    let version = current["version"].as_u64().unwrap_or(1);
    let (status, body, _) = api
        .call_with(
            Some(&api.tom),
            "POST",
            &format!("{uri}:{action}"),
            Some(&json!({})),
            &[("if-match", &format!("\"{version}\""))],
        )
        .await;
    (status, body)
}

#[tokio::test]
async fn with_analytics_off_campaigns_reads_degrade_and_the_launch_annotation_waits() {
    let w = world().await;
    let t = w.t();
    let key = planned_campaign(&w).await;
    // The launch is made while Analytics is on; its annotation job has not run yet.
    let (status, body) = act(&w.api, &key, "launch").await;
    assert_eq!(status, 200, "{body}");
    force_state(t, "analytics", PluginState::Disabled).await;
    let uri = format!("/api/v1/campaigns/{key}");
    // Reads answer: the measurement, the funnel, the goals and the campaign itself.
    for route in [
        uri.clone(),
        format!("{uri}/goals"),
        format!("{uri}/measurement"),
        format!("{uri}/funnel"),
        format!("{uri}/experiment"),
    ] {
        let (status, body) = tom(&w.api, "GET", &route, None).await;
        assert_eq!(status, 200, "{route}: {body}");
    }
    // The annotation is Analytics' and waits.
    drain_jobs(&w.api, false).await;
    assert_eq!(
        count(t, "SELECT count(*) FROM analytics.annotation").await,
        0
    );
    assert!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind = 'campaigns.annotate_launch' \
             AND state IN ('available', 'retryable') AND errors = '[]'::jsonb"
        )
        .await
            >= 1,
        "the annotation job waits without failing"
    );
    force_state(t, "analytics", PluginState::Enabled).await;
    drain_jobs(&w.api, true).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM analytics.annotation WHERE dedupe_key LIKE 'campaign-launch:%'"
        )
        .await,
        1,
        "the annotation is made after Analytics is back"
    );
}

/// The graph title of the campaign's launch annotation (the entity is readable by the whole
/// organization, so its title is what an unauthorized reader sees, ADR-0069).
async fn annotation_title(t: &TestApp) -> String {
    sqlx::query_scalar(
        "SELECT e.title FROM graph.entity e JOIN analytics.annotation a ON a.id = e.id \
         WHERE a.dedupe_key LIKE 'campaign-launch:%'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn restricting_a_launched_campaign_while_analytics_is_off_keeps_the_acl_job_until_the_annotation_is_retitled()
 {
    let w = world().await;
    let t = w.t();
    let key = planned_campaign(&w).await;
    let (status, body) = act(&w.api, &key, "launch").await;
    assert_eq!(status, 200, "{body}");
    drain_jobs(&w.api, false).await;
    assert!(
        annotation_title(t).await.contains("Autumn webinar"),
        "the org-visible annotation carries the campaign's name"
    );
    force_state(t, "analytics", PluginState::Disabled).await;
    let uri = format!("/api/v1/campaigns/{key}");
    let current = ok_tom(&w.api, "GET", &uri, None, 200).await;
    let (status, body, _) = w
        .api
        .call_with(
            Some(&w.api.tom),
            "PATCH",
            &uri,
            Some(&json!({"visibility": "restricted"})),
            &[(
                "if-match",
                &format!("\"{}\"", current["version"].as_u64().unwrap()),
            )],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    drain_jobs(&w.api, false).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind = 'campaigns.propagate_acl' \
             AND state = 'completed'"
        )
        .await,
        0,
        "the access job is not completed while the annotation cannot be retitled"
    );
    force_state(t, "analytics", PluginState::Enabled).await;
    drain_jobs(&w.api, true).await;
    assert_eq!(
        annotation_title(t).await,
        "Restricted change",
        "the annotation no longer reveals the restricted campaign"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind = 'campaigns.propagate_acl' \
             AND state = 'completed'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn with_ab_tests_off_the_experiment_link_is_refused_and_reads_degrade() {
    let w = world().await;
    let t = w.t();
    force_state(t, "ab-tests", PluginState::Disabled).await;
    let uri = format!("/api/v1/campaigns/{}", w.key);
    let (status, body) = tom(&w.api, "GET", &format!("{uri}/experiment"), None).await;
    assert_eq!(status, 200, "{body}");
    let before = total_rows(t).await;
    let (status, body, _) = w
        .api
        .call_with(
            Some(&w.api.tom),
            "POST",
            &format!("{uri}:setExperiment"),
            Some(&json!({"experiment": "AB-1"})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert!(status >= 400, "{status} {body}");
    assert_eq!(total_rows(t).await, before, "nothing was written");
    ok_tom(&w.api, "GET", &uri, None, 200).await;
}

#[tokio::test]
async fn with_tasks_off_a_campaign_keeps_working_and_its_tasks_work_waits() {
    let w = world().await;
    let t = w.t();
    force_state(t, "tasks", PluginState::Disabled).await;
    let uri = format!("/api/v1/campaigns/{}", w.key);
    let (status, body) = tom(
        &w.api,
        "POST",
        &format!("{uri}/tasks"),
        Some(json!({"title": "Written while Tasks is off"})),
    )
    .await;
    assert_eq!(status, 503, "{body}");
    let (status, body) = tom(
        &w.api,
        "POST",
        &format!("{uri}/spend"),
        Some(json!({"date": "2026-11-13",
            "amount": {"amount_minor": 5_000, "currency": "USD"}, "channel": "linkedin"})),
    )
    .await;
    assert_eq!(status, 201, "campaign-only work continues: {body}");
}

#[tokio::test]
async fn with_the_crm_off_campaign_only_work_continues_crm_writes_answer_503_and_consumers_are_held()
 {
    let w = world().await;
    let t = w.t();
    force_state(t, "crm", PluginState::Disabled).await;
    let uri = format!("/api/v1/campaigns/{}", w.key);
    ok_tom(&w.api, "GET", &uri, None, 200).await;
    let partners = ok_tom(&w.api, "GET", &format!("{uri}/partners"), None, 200).await;
    // A name the CRM cannot give degrades to the stored key, not an error.
    let first = &partners["items"][0]["person"];
    assert_eq!(first["name"], first["key"], "{partners}");
    let leads = total_rows(t).await;
    let (status, body) = tom(
        &w.api,
        "POST",
        &format!("{uri}/leads"),
        Some(json!({"person_key": w.person, "evidence": {"text": "Another reply"}})),
    )
    .await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["reason"], "crm_unavailable", "{body}");
    assert_eq!(total_rows(t).await, leads, "nothing changed");
    let (status, _) = tom(
        &w.api,
        "POST",
        &format!("{uri}/spend"),
        Some(json!({"date": "2026-11-13",
            "amount": {"amount_minor": 5_000, "currency": "USD"}, "channel": "linkedin"})),
    )
    .await;
    assert_eq!(status, 201, "campaign-only work continues");
    let report = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
    for consumer in [
        "campaigns.touch",
        "campaigns.merged",
        "campaigns.partner_merge",
    ] {
        assert_eq!(
            report.handled.get(consumer).copied().unwrap_or(0),
            0,
            "{consumer}"
        );
    }
    assert!(report.blocked.is_empty() && report.parked.values().all(|n| *n == 0));
}

/// Makes the Directory serve: the CRM's rows copied and a full drift run clean (the gate opens).
async fn directory_serves(t: &TestApp) {
    let system = Ctx::system("test", t.clock.clone());
    let job = wrapt_app::modules::crm::directory_backfill(&t.app.platform);
    assert!(job.run(&system, 7, || false).await.unwrap().done);
    let drift = wrapt_app::modules::directory::drift_checker(&t.app.platform);
    assert_eq!(
        drift
            .check(&system, wrapt_directory::DriftMode::Full)
            .await
            .unwrap()
            .drift,
        0
    );
    let gate = wrapt_app::modules::directory::gate(&t.app.platform);
    assert!(gate.serves(&system).await, "the Directory serves");
}

/// A CRM person who holds `alex@kestrel.example`.
async fn alex_known(t: &TestApp) {
    let system = Ctx::system("campaigns.attendee_tests", t.clock.clone());
    let person: wrapt_crm_api::CreatePerson = serde_json::from_value(json!({
        "full_name": "Alex Known", "emails": [{"email": "alex@kestrel.example", "primary": true}]
    }))
    .unwrap();
    wrapt_app::modules::crm::service(&t.app.platform)
        .create_person(&system, person)
        .await
        .unwrap();
}

/// Tom may see personal data (the attendee import asks for it).
async fn grant_pii_to_tom(t: &TestApp) {
    use wrapt_core::principal::DataClass;
    use wrapt_identity::GrantTarget;
    t.app
        .platform
        .identity
        .grant_data_class(
            &admin(t),
            GrantTarget::User(support::TOM),
            DataClass::CrmPii,
            "test grant",
            None,
        )
        .await
        .unwrap();
}

async fn import_attendees(w: &World, csv: &str) -> (u16, Value) {
    tom(
        &w.api,
        "POST",
        &format!("/api/v1/campaigns/{}/attendees:import", w.key),
        Some(json!({"csv": csv, "source_label": "Autumn summit"})),
    )
    .await
}

#[tokio::test]
async fn campaign_link_known_person_with_crm_off() {
    let w = world().await;
    let t = w.t();
    alex_known(t).await;
    grant_pii_to_tom(t).await;
    force_state(t, "crm", PluginState::Disabled).await;
    directory_serves(t).await;
    let people = count(t, "SELECT count(*) FROM crm.person").await;
    let directory_people = count(t, "SELECT count(*) FROM directory.person").await;
    let leads = total_rows(t).await;

    let csv = "email,name\nalex@kestrel.example,Alex\nunknown@kestrel.example,Who\n";
    let (status, body) = import_attendees(&w, csv).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["linked"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["linked"][0]["row"], 2, "{body}");
    assert_eq!(body["linked"][0]["person_key"], "P-2", "{body}");
    // An unknown address is returned unmatched: nothing is created.
    assert_eq!(body["suggested"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["suggested"][0]["email"], "unknown@kestrel.example");
    assert_eq!(count(t, "SELECT count(*) FROM crm.person").await, people);
    assert_eq!(
        count(t, "SELECT count(*) FROM directory.person").await,
        directory_people
    );
    assert_eq!(total_rows(t).await, leads + 1, "one lead was written");
    // The other CRM-gated paths stay gated: a lead by key still answers 503.
    let uri = format!("/api/v1/campaigns/{}", w.key);
    let (status, body) = tom(
        &w.api,
        "POST",
        &format!("{uri}/leads"),
        Some(json!({"person_key": w.person, "evidence": {"text": "Another reply"}})),
    )
    .await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["reason"], "crm_unavailable", "{body}");
}

#[tokio::test]
async fn campaign_waits_for_the_directory_with_crm_off() {
    let w = world().await;
    let t = w.t();
    alex_known(t).await;
    grant_pii_to_tom(t).await;
    force_state(t, "crm", PluginState::Disabled).await;
    // The Directory has not been back-filled: it does not serve, and the import answers as before.
    let gate = wrapt_app::modules::directory::gate(&t.app.platform);
    assert!(!gate.serves(&Ctx::system("test", t.clock.clone())).await);
    let leads = total_rows(t).await;
    let (status, body) = import_attendees(&w, "email,name\nalex@kestrel.example,Alex\n").await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["reason"], "crm_unavailable", "{body}");
    assert_eq!(total_rows(t).await, leads, "nothing changed");
}

// ---- the currency guard -------------------------------------------------------------------------------

#[tokio::test]
async fn the_currency_guard_blocks_while_amounts_exist_in_every_state_but_purged() {
    let w = world().await;
    let t = w.t();
    async fn change(w: &World) -> (u16, Value) {
        rest(
            &w.api,
            "POST",
            "/api/v1/projects/default:changeCurrency",
            Some(json!({"currency": "EUR"})),
        )
        .await
    }
    for state in [
        PluginState::Enabled,
        PluginState::Disabled,
        PluginState::Maintenance,
    ] {
        force_state(t, PLUGIN, state).await;
        let (status, body) = change(&w).await;
        assert_eq!(status, 409, "{state:?}: {body}");
        assert_eq!(
            body["code"], "project.currency_has_amounts",
            "{state:?}: {body}"
        );
        assert_eq!(body["module"], "campaigns", "{state:?}: {body}");
    }
    purge(&w).await;
    let (status, body) = change(&w).await;
    assert_eq!(status, 200, "after a purge no amount remains: {body}");
}

#[tokio::test]
async fn project_adoption_reports_complete_while_campaigns_is_not_enabled() {
    let w = world().await;
    let t = w.t();
    for state in STATES {
        force_state(t, PLUGIN, state).await;
        let (status, body) = rest(&w.api, "GET", "/api/v1/projects/default", None).await;
        assert_eq!(status, 200, "{state:?}: {body}");
        let not_ready = body["not_ready"].as_array().cloned().unwrap_or_default();
        assert!(
            not_ready.iter().all(|n| n["what"] != "campaigns"),
            "{state:?}: {body}"
        );
    }
}

// ---- the purge -----------------------------------------------------------------------------------------

#[tokio::test]
async fn a_purge_through_the_real_handler_deletes_everything_and_keeps_the_foreign_data() {
    let w = world().await;
    let t = w.t();
    assert!(
        rows_left(t).await.len() >= 8,
        "several tables hold rows: {:?}",
        rows_left(t).await
    );
    let id: Uuid = sqlx::query_scalar("SELECT id FROM campaigns.campaign LIMIT 1")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'campaigns'"
        )
        .await
            >= 1
    );
    enqueue(t, "campaigns.pacing", &json!({})).await;
    let people = count(t, "SELECT count(*) FROM crm.person").await;
    let tasks = count(t, "SELECT count(*) FROM tasks.task").await;
    let settings = count(t, "SELECT count(*) FROM settings.value").await;

    purge(&w).await;
    assert!(rows_left(t).await.is_empty(), "{:?}", rows_left(t).await);
    assert_eq!(
        count(t, "SELECT count(*) FROM campaigns.purge_fence").await,
        1
    );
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
            "SELECT count(*) FROM graph.entity WHERE module = 'campaigns' AND state <> 'purged'"
        )
        .await,
        0,
        "no MC entity other than the tombstones"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM graph.link l JOIN graph.entity e \
             ON e.id IN (l.from_id, l.to_id) WHERE e.module = 'campaigns' \
             OR l.kind IN ('sourced_from', 'partner_of')"
        )
        .await,
        0,
        "no sourced_from or partner_of link"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'campaigns.%' \
             AND state IN ('available', 'retryable')"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE module = 'campaigns' AND feed_seq IS NULL"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'campaigns'"
        )
        .await,
        0
    );
    assert_eq!(count(t, "SELECT count(*) FROM crm.person").await, people);
    assert_eq!(count(t, "SELECT count(*) FROM tasks.task").await, tasks);
    assert_eq!(
        count(t, "SELECT count(*) FROM settings.value").await,
        settings
    );
    let state: String =
        sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = 'campaigns'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "purged");
    assert_eq!(ref_state(&w.api, &w.key).await, "unavailable");
    ok(
        &w.api,
        "GET",
        &format!("/api/v1/people/{}", w.person),
        None,
        200,
    )
    .await;
    n1_check::assert_the_previous_release_starts(&t.test, "campaigns").await;
}

#[tokio::test]
async fn a_purge_is_idempotent_after_a_mid_way_failure_and_a_repeat_on_a_purged_plugin_is_refused()
{
    let w = world().await;
    let t = w.t();
    // A failure half way: the fence is set and a few tables were emptied by hand, as a purge that
    // stopped would leave them; the retry finishes.
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    set_fence(t, true).await;
    sqlx::query("DELETE FROM campaigns.partner_feedback")
        .execute(t.test.admin())
        .await
        .unwrap();
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert!(rows_left(t).await.is_empty());
    let err = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap_err();
    assert_eq!(err, PluginsError::NotInMaintenance);
    let (status, body) = rest(
        &w.api,
        "POST",
        "/api/v1/plugins/campaigns:purge",
        Some(json!({"confirm": "campaigns"})),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["module_code"], "plugin_not_in_maintenance", "{body}");
    let err = t
        .app
        .platform
        .plugins
        .enable(&admin(t), PLUGIN)
        .await
        .unwrap_err();
    assert!(matches!(err, PluginsError::InvalidState(_)), "{err:?}");
    assert!(!t.app.platform.plugin_gate.module_enabled("campaigns"));
}

#[tokio::test]
async fn a_running_job_fails_the_purge_the_fence_stays_set_and_the_retry_succeeds() {
    let w = world().await;
    let t = w.t();
    enqueue(t, "campaigns.pacing", &json!({})).await;
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = 'campaigns.pacing'")
        .execute(t.test.admin())
        .await
        .unwrap();
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let err = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap_err();
    assert!(matches!(err, PluginsError::PurgeFailed), "{err:?}");
    let state: String =
        sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = 'campaigns'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "maintenance");
    assert_eq!(count(t, FENCE_SET).await, 1, "the fence stays set");
    assert!(
        total_rows(t).await > 11,
        "nothing was deleted before the job ended"
    );
    sqlx::query("UPDATE jobs.job SET state = 'completed' WHERE kind = 'campaigns.pacing'")
        .execute(t.test.admin())
        .await
        .unwrap();
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
}

// ---- Tasks obligations ----------------------------------------------------------------------------------

/// A restricted campaign whose access change has not reached its task, and a stopped one whose
/// cancel has not run (no jobs were drained).
async fn owed(w: &World) -> (String, String) {
    let t = w.t();
    let uri = format!("/api/v1/campaigns/{}", w.key);
    let current = ok_tom(&w.api, "GET", &uri, None, 200).await;
    let version = current["version"].as_u64().unwrap();
    let (status, body, _) = w
        .api
        .call_with(
            Some(&w.api.tom),
            "PATCH",
            &uri,
            Some(&json!({"visibility": "restricted"})),
            &[("if-match", &format!("\"{version}\""))],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM tasks.task WHERE visibility = 'restricted'"
        )
        .await,
        0,
        "the job has not run"
    );
    let stopped = ok_tom(
        &w.api,
        "POST",
        "/api/v1/campaigns",
        Some(
            json!({"name": "Stopped one", "type": "pr", "start": "2026-11-01",
            "end": "2026-11-30", "channels": ["blog"]}),
        ),
        201,
    )
    .await;
    let stopped = stopped["key"].as_str().unwrap().to_owned();
    let task = ok_tom(
        &w.api,
        "POST",
        &format!("/api/v1/campaigns/{stopped}/tasks"),
        Some(json!({"title": "Open task of a stopped campaign"})),
        200,
    )
    .await;
    // A draft cannot be stopped by the lifecycle; mark the pending cancel as a stop leaves it.
    sqlx::query(
        "UPDATE campaigns.campaign SET status = 'stopped', stop_cancel_pending = true, \
         stop_by = owner_id WHERE number = $1",
    )
    .bind(stopped.trim_start_matches("MC-").parse::<i64>().unwrap())
    .execute(t.test.admin())
    .await
    .unwrap();
    (stopped, task["task_key"].as_str().unwrap().to_owned())
}

#[tokio::test]
async fn a_purge_settles_pending_tasks_obligations_through_the_tasks_api_and_is_idempotent() {
    let w = world().await;
    let t = w.t();
    let (_, open) = owed(&w).await;
    purge(&w).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM tasks.task WHERE visibility = 'restricted'"
        )
        .await,
        1,
        "the surviving task keeps the campaign's access"
    );
    let status: String = sqlx::query_scalar("SELECT status FROM tasks.task WHERE number = $1")
        .bind(open.trim_start_matches("T-").parse::<i64>().unwrap())
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        status, "canceled",
        "the stopped campaign's open task was cancelled"
    );
    assert!(rows_left(t).await.is_empty());
}

#[tokio::test]
async fn the_purge_keeps_its_obligations_and_fails_retryably_while_tasks_is_only_disabled() {
    let w = world().await;
    let t = w.t();
    owed(&w).await;
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    force_state(t, "tasks", PluginState::Disabled).await;
    let err = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap_err();
    assert!(matches!(err, PluginsError::PurgeFailed), "{err:?}");
    assert!(
        count(
            t,
            "SELECT count(*) FROM campaigns.campaign WHERE stop_cancel_pending"
        )
        .await
            >= 1,
        "the row that records the obligation stays"
    );
    force_state(t, "tasks", PluginState::Enabled).await;
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
}

#[tokio::test]
async fn a_purge_that_fails_on_tasks_keeps_the_queued_work_so_enabling_again_still_settles_it() {
    let w = world().await;
    let t = w.t();
    let (stopped, open) = owed(&w).await;
    enqueue(t, "campaigns.cancel_tasks", &json!({"key": stopped})).await;
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    force_state(t, "tasks", PluginState::Disabled).await;
    let plugins = &t.app.platform.plugins;
    let err = plugins.purge(&admin(t), PLUGIN, PLUGIN).await.unwrap_err();
    assert!(matches!(err, PluginsError::PurgeFailed), "{err:?}");
    // Back: Campaigns first, then Tasks.
    plugins.enable(&admin(t), PLUGIN).await.unwrap();
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("campaigns") && waited < 100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("campaigns"), "the gate opened");
    force_state(t, "tasks", PluginState::Enabled).await;
    drain_jobs(&w.api, true).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM tasks.task WHERE visibility = 'restricted'"
        )
        .await,
        1,
        "the pending access change reached the task"
    );
    let status: String = sqlx::query_scalar("SELECT status FROM tasks.task WHERE number = $1")
        .bind(open.trim_start_matches("T-").parse::<i64>().unwrap())
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "canceled", "the pending cancel was carried out");
}

#[tokio::test]
async fn with_tasks_already_purged_the_campaigns_purge_settles_cleanly() {
    let w = world().await;
    let t = w.t();
    owed(&w).await;
    force_state(t, "tasks", PluginState::Purged).await;
    purge(&w).await;
    assert!(rows_left(t).await.is_empty());
}

// ---- the fence ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn with_the_fence_set_and_the_plugin_enabled_every_write_path_writes_nothing() {
    let w = world().await;
    let t = w.t();
    let uri = format!("/api/v1/campaigns/{}", w.key);
    let person = ok(
        &w.api,
        "POST",
        "/api/v1/people",
        Some(json!({"full_name": "Omar Fictional"})),
        201,
    )
    .await;
    // The control: with the fence open the writes work.
    ok_tom(
        &w.api,
        "POST",
        &format!("{uri}/spend"),
        Some(json!({"date": "2026-11-14",
            "amount": {"amount_minor": 1_000, "currency": "USD"}, "channel": "linkedin"})),
        201,
    )
    .await;
    set_fence(t, true).await;
    let rows = total_rows(t).await;
    let outbox = count(
        t,
        "SELECT count(*) FROM events.outbox WHERE module = 'campaigns'",
    )
    .await;
    let attempts = [
        (
            "POST",
            "/api/v1/campaigns".to_owned(),
            json!({"name": "During a purge"}),
        ),
        (
            "POST",
            format!("{uri}/partners"),
            json!({"person_key": person["key"], "outlet": "Late Blog"}),
        ),
        (
            "POST",
            format!("{uri}/leads"),
            json!({"person_key": person["key"], "evidence": {"text": "Late reply"}}),
        ),
        (
            "POST",
            format!("{uri}/spend"),
            json!({"date": "2026-11-15",
                "amount": {"amount_minor": 2_000, "currency": "USD"}, "channel": "linkedin"}),
        ),
        (
            "POST",
            format!("{uri}/links"),
            json!({"destination_url": "https://www.example.com/late",
                "utm_source": "linkedin", "utm_medium": "social"}),
        ),
        (
            "POST",
            format!("{uri}/tasks"),
            json!({"title": "Late task"}),
        ),
    ];
    for (verb, route, body) in attempts {
        let (status, body) = tom(&w.api, verb, &route, Some(body)).await;
        assert!(
            status >= 400,
            "{route}: the write must be refused: {status} {body}"
        );
    }
    assert_eq!(total_rows(t).await, rows, "nothing was written");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE module = 'campaigns'"
        )
        .await,
        outbox,
        "nothing was emitted"
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM tasks.task").await,
        1,
        "only the world's task exists: no task was created under the fence"
    );
    // Reads still work.
    ok_tom(&w.api, "GET", &uri, None, 200).await;
    set_fence(t, false).await;
    ok_tom(
        &w.api,
        "POST",
        &format!("{uri}/spend"),
        Some(json!({"date": "2026-11-15",
            "amount": {"amount_minor": 2_000, "currency": "USD"}, "channel": "linkedin"})),
        201,
    )
    .await;
}

#[tokio::test]
async fn a_fenced_seed_and_a_fenced_job_write_nothing() {
    let w = world().await;
    let t = w.t();
    set_fence(t, true).await;
    let rows = total_rows(t).await;
    enqueue(t, "campaigns.date_reminders", &json!({})).await;
    enqueue(t, "campaigns.readouts_due", &json!({})).await;
    enqueue(t, "campaigns.pacing", &json!({})).await;
    enqueue(t, "campaigns.access_reminders", &json!({})).await;
    enqueue(t, "campaigns.annotate_launch", &json!({"key": w.key})).await;
    enqueue(t, "campaigns.propagate_acl", &json!({"key": w.key})).await;
    enqueue(t, "campaigns.cancel_tasks", &json!({"key": w.key})).await;
    enqueue(t, "campaigns.project_backfill", &json!({})).await;
    drain_jobs(&w.api, false).await;
    assert_eq!(total_rows(t).await, rows);
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'campaigns.%' \
             AND state IN ('completed', 'failed', 'cancelled')"
        )
        .await,
        0,
        "every job waits (snoozed), none finished or failed"
    );
}

#[tokio::test]
async fn a_purge_waits_for_a_writer_that_holds_the_fence_row_and_then_runs() {
    use std::sync::Arc;
    let w = Arc::new(world().await);
    force_state(w.t(), PLUGIN, PluginState::Maintenance).await;
    // An admitted writer: a transaction that holds the fence row FOR SHARE, as every write path
    // does while it is in flight.
    let mut writer = w.t().test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM campaigns.purge_fence WHERE id FOR SHARE")
        .execute(&mut *writer)
        .await
        .unwrap();
    let purging = {
        let w = w.clone();
        tokio::spawn(async move {
            let t = w.t();
            t.app
                .platform
                .plugins
                .purge(&admin(t), PLUGIN, PLUGIN)
                .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    assert!(
        !purging.is_finished(),
        "the purge waits for the writer in flight"
    );
    writer.rollback().await.unwrap();
    let view = tokio::time::timeout(std::time::Duration::from_secs(60), purging)
        .await
        .expect("the purge finished once the writer ended")
        .unwrap()
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
}

#[tokio::test]
async fn the_fence_hold_outlives_the_idle_in_transaction_timeout() {
    use std::sync::Arc;
    let w = Arc::new(world().await);
    force_state(w.t(), PLUGIN, PluginState::Maintenance).await;
    sqlx::raw_sql("ALTER ROLE harness_app SET idle_in_transaction_session_timeout = '700ms'")
        .execute(w.t().test.admin())
        .await
        .unwrap();
    // The hold takes the fence row and lifts its own idle timeout, as the fence module does for a
    // write that makes an outbound call.
    let mut holder = w.t().test.admin().begin().await.unwrap();
    sqlx::query("SET LOCAL idle_in_transaction_session_timeout = 0")
        .execute(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM campaigns.purge_fence WHERE id FOR SHARE")
        .execute(&mut *holder)
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let purging = {
        let w = w.clone();
        tokio::spawn(async move {
            let t = w.t();
            t.app
                .platform
                .plugins
                .purge(&admin(t), PLUGIN, PLUGIN)
                .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert!(!purging.is_finished(), "the hold still holds the fence row");
    holder.rollback().await.unwrap();
    purging.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_failed_purge_then_enable_clears_the_fence_before_the_gate_opens() {
    let w = world().await;
    let t = w.t();
    enqueue(t, "campaigns.pacing", &json!({})).await;
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = 'campaigns.pacing'")
        .execute(t.test.admin())
        .await
        .unwrap();
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    t.app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap_err();
    assert_eq!(count(t, FENCE_SET).await, 1);
    t.app
        .platform
        .plugins
        .enable(&admin(t), PLUGIN)
        .await
        .unwrap();
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("campaigns") && waited < 100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("campaigns"), "the gate opened");
    assert_eq!(count(t, FENCE_SET).await, 0, "enable clears the fence");
    ok_tom(
        &w.api,
        "POST",
        &format!("/api/v1/campaigns/{}/spend", w.key),
        Some(json!({"date": "2026-11-16",
            "amount": {"amount_minor": 1_000, "currency": "USD"}, "channel": "linkedin"})),
        201,
    )
    .await;
}

#[tokio::test]
async fn a_stale_enable_does_not_clear_a_later_purges_fence() {
    use std::sync::Arc;
    use tokio::sync::Notify;
    let w = world().await;
    let t = w.t();
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let gate = &t.app.platform.plugin_gate;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    {
        let (entered, release) = (entered.clone(), release.clone());
        gate.wrap_enable(PLUGIN, move |inner| {
            Arc::new(move |started| {
                let (inner, entered, release) = (inner.clone(), entered.clone(), release.clone());
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    inner(started).await
                })
            })
        });
    }
    let plugins = &t.app.platform.plugins;
    plugins.enable(&admin(t), PLUGIN).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
        .await
        .expect("the enable step started");
    plugins.disable(&admin(t), PLUGIN).await.unwrap();
    plugins.remove(&admin(t), PLUGIN).await.unwrap();
    let view = plugins.purge(&admin(t), PLUGIN, PLUGIN).await.unwrap();
    assert_eq!(view.state, PluginState::Purged);
    release.notify_one();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!gate.module_enabled("campaigns"), "the gate stays closed");
    assert_eq!(
        count(t, FENCE_SET).await,
        1,
        "the stale enable did not clear the purge fence"
    );
}

#[tokio::test]
async fn a_stale_enable_does_not_clear_the_fence_of_a_purge_that_retried_an_already_fenced_one() {
    use std::sync::Arc;
    use tokio::sync::Notify;
    let w = world().await;
    let t = w.t();
    // A first purge fails (a running job) and leaves the fence set, stamped T1.
    enqueue(t, "campaigns.pacing", &json!({})).await;
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = 'campaigns.pacing'")
        .execute(t.test.admin())
        .await
        .unwrap();
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let plugins = &t.app.platform.plugins;
    plugins.purge(&admin(t), PLUGIN, PLUGIN).await.unwrap_err();
    assert_eq!(count(t, FENCE_SET).await, 1);
    // An enable starts after T1 and stalls before it clears the fence.
    let gate = &t.app.platform.plugin_gate;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    {
        let (entered, release) = (entered.clone(), release.clone());
        gate.wrap_enable(PLUGIN, move |inner| {
            Arc::new(move |started| {
                let (inner, entered, release) = (inner.clone(), entered.clone(), release.clone());
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    inner(started).await
                })
            })
        });
    }
    plugins.enable(&admin(t), PLUGIN).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
        .await
        .expect("the enable step started");
    // The job ends; the plugin is removed and purged again while the enable is stalled.
    sqlx::query("UPDATE jobs.job SET state = 'completed' WHERE kind = 'campaigns.pacing'")
        .execute(t.test.admin())
        .await
        .unwrap();
    plugins.disable(&admin(t), PLUGIN).await.unwrap();
    plugins.remove(&admin(t), PLUGIN).await.unwrap();
    let view = plugins.purge(&admin(t), PLUGIN, PLUGIN).await.unwrap();
    assert_eq!(view.state, PluginState::Purged);
    release.notify_one();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!gate.module_enabled("campaigns"), "the gate stays closed");
    assert_eq!(
        count(t, FENCE_SET).await,
        1,
        "the stale enable did not clear the second purge's fence"
    );
}

// ---- privacy ---------------------------------------------------------------------------------------------------

async fn intake(t: &TestApp, person: &str) -> Uuid {
    let identifiers = SubjectIdentifiers {
        kind: SubjectKind::ExternalPerson,
        user_ids: vec![],
        emails: vec![],
        names: vec![],
        handles: vec![],
        person_refs: vec![person.to_owned()],
        visitor_ids: vec![],
        stripe_customer_ids: vec![],
        user_ids_by_namespace: Default::default(),
        anonymous_ids_by_namespace: Default::default(),
    };
    t.app
        .platform
        .privacy
        .intake(
            &admin(t),
            Intake {
                request_type: RequestType::Erasure,
                subject_kind: SubjectKind::ExternalPerson,
                identifiers,
                erase_mode: Some(EraseMode::Delete),
                source: RequestSource::Admin,
                received_at: None,
                notes: None,
            },
        )
        .await
        .unwrap()
        .id
}

async fn erase(t: &TestApp, person: &str) -> String {
    let id = intake(t, person).await;
    t.app.platform.privacy.verify(&admin(t), id).await.unwrap();
    for _ in 0..3 {
        drain_until_idle(
            &t.app.jobs,
            t.test.db(),
            DrainOptions::new().with_clock(t.clock.clone()),
        )
        .await
        .unwrap();
    }
    sqlx::query_scalar("SELECT status FROM privacy.request WHERE id = $1")
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn erasure_of_a_person_completes_with_the_fence_set_and_while_disabled_or_in_maintenance() {
    for state in [PluginState::Disabled, PluginState::Maintenance] {
        let w = world().await;
        let t = w.t();
        force_state(t, PLUGIN, state).await;
        set_fence(t, true).await;
        assert!(count(t, "SELECT count(*) FROM campaigns.lead_link").await >= 1);
        let status = erase(t, &w.person).await;
        assert_eq!(status, "completed", "{state:?}");
        assert_eq!(
            count(t, "SELECT count(*) FROM campaigns.lead_link").await,
            0,
            "{state:?}: the person's lead link is gone"
        );
        assert_eq!(
            count(
                t,
                "SELECT count(*) FROM campaigns.partner WHERE person_key IS NOT NULL"
            )
            .await,
            0,
            "{state:?}: the partner row is wiped"
        );
    }
}

#[tokio::test]
async fn after_a_purge_erasure_of_the_same_person_is_a_no_op_without_error() {
    let w = world().await;
    let t = w.t();
    purge(&w).await;
    let status = erase(t, &w.person).await;
    assert_eq!(status, "completed");
}

// ---- search ----------------------------------------------------------------------------------------------------

#[tokio::test]
async fn an_in_flight_first_index_cannot_recreate_documents_after_the_purge() {
    let w = world().await;
    let t = w.t();
    purge(&w).await;
    // The indexer reruns for every campaign id the provider lists after the purge: nothing.
    let provider = wrapt_campaigns::search_provider(t.test.db().clone());
    let cx = Ctx::system("test.search", t.clock.clone());
    assert!(
        provider
            .list_ids(&cx, "campaign", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    settle(&w.api).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'campaigns'"
        )
        .await,
        0
    );
}
