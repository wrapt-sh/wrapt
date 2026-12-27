//! Meetings as a removable plugin through the composed app (PL5 plan T1): with Meetings
//! `disabled`, in `maintenance` and `purged` its routes answer 404 `plugin_unavailable`, its MCP
//! tools are absent and search has no `M-` document, while the other modules keep working; with
//! Tasks or CRM off and Meetings on a process run completes; a purge keeps the tombstones and the
//! retention schedule row but the gate keeps the schedule from running in `purged`; the previous
//! release's start-up check still passes. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::meetings_world;
use crate::n1_check;
use crate::support;

use axum::http::StatusCode;
use meetings_world::{World, settle, world_with_files as world};
use serde_json::{Value, json};
use support::mcp::{list, pat, tool_names};
use support::{MAYA, TestApp, send, session_cx};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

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

/// What `GET /api/v1/search` gives for `q`, as refs (every kind).
async fn search_refs(w: &World, q: &str) -> Vec<String> {
    let uri = format!("/api/v1/search?q={}", q.replace(' ', "%20"));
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

async fn tools_of(w: &World) -> Vec<String> {
    let token = pat(&w.api.t, MAYA).await;
    let res = send(&w.api.app, list(HOST, Some(&token)), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    tool_names(&support::body_json(res).await)
}

/// The state `refs:resolve` gives for `key` (a ref is never a 500).
async fn ref_state(w: &World, key: &str) -> String {
    let uri = format!("/api/v1/refs:resolve?refs={key}");
    let (status, _, body) = w.api.call(Some(&w.maya), "GET", &uri, None).await;
    assert_eq!(status, 200, "{body}");
    body["items"][0]["state"].as_str().unwrap().to_owned()
}

async fn ok(w: &World, verb: &str, uri: &str, body: Option<&Value>, want: u16) -> Value {
    let (status, _, value) = w.api.call(Some(&w.maya), verb, uri, body).await;
    assert_eq!(status, want, "{verb} {uri}: {value}");
    value
}

#[tokio::test]
async fn meetings_is_unavailable_and_the_other_modules_work_in_every_state_but_enabled() {
    let w = world().await;
    let uri = format!("/api/v1/meetings/{}", w.key);
    assert_eq!(
        ref_state(&w, &w.key).await,
        "active",
        "enabled: the M- ref resolves"
    );
    let (status, _, links) = w
        .api
        .call(
            Some(&w.maya),
            "GET",
            &format!("/api/v1/refs/{}/links", w.follow_up),
            None,
        )
        .await;
    assert_eq!(status, 200, "{links}");
    assert!(
        links.to_string().contains(&w.key),
        "enabled: the task links to its meeting: {links}"
    );

    for (i, state) in STATES.into_iter().enumerate() {
        force_state(&w.api.t, "meetings", state).await;
        let at = format!("{state:?}");

        // Meetings: routes, tools and search.
        for route in [uri.as_str(), "/api/v1/meetings"] {
            let (status, _, body) = w.api.call(Some(&w.ben), "GET", route, None).await;
            assert_eq!(status, 404, "{at} {route}: {body}");
            assert_eq!(body["module_code"], "plugin_unavailable", "{at}: {body}");
        }
        let names = tools_of(&w).await;
        assert!(
            names.iter().all(|n| !n.starts_with("meetings_")),
            "{at}: {names:?}"
        );
        for q in ["Weekly", "numbers look better"] {
            let refs = search_refs(&w, q).await;
            assert!(refs.iter().all(|r| !r.starts_with("M-")), "{at}: {refs:?}");
        }
        // Links: the meeting has none to show, and a task's link to it is not listed.
        let (status, _, body) = w
            .api
            .call(
                Some(&w.maya),
                "GET",
                &format!("/api/v1/refs/{}/links", w.key),
                None,
            )
            .await;
        assert_eq!(status, 404, "{at}: {body}");
        let (status, _, body) = w
            .api
            .call(
                Some(&w.maya),
                "GET",
                &format!("/api/v1/refs/{}/links", w.follow_up),
                None,
            )
            .await;
        assert_eq!(status, 200, "{at}: {body}");
        assert!(!body.to_string().contains(&w.key), "{at}: {body}");
        // Refs: unavailable (or not found), never a 500.
        assert_eq!(ref_state(&w, &w.key).await, "unavailable", "{at}");

        // Other modules.
        let task = ok(
            &w,
            "POST",
            "/api/v1/tasks",
            Some(&json!({"title": format!("Task during {at}")})),
            201,
        )
        .await;
        assert!(task["key"].as_str().unwrap().starts_with("T-"), "{task}");
        let company = ok(
            &w,
            "POST",
            "/api/v1/companies",
            Some(&json!({"name": format!("Acme {i} Example")})),
            201,
        )
        .await;
        let company_key = company["key"].as_str().unwrap().to_owned();
        let person = ok(
            &w,
            "POST",
            "/api/v1/people",
            Some(&json!({"full_name": format!("Pat Example {i}")})),
            201,
        )
        .await;
        assert!(
            person["key"].as_str().unwrap().starts_with("P-"),
            "{person}"
        );
        ok(
            &w,
            "GET",
            &format!("/api/v1/companies/{company_key}"),
            None,
            200,
        )
        .await;
        let timeline = ok(
            &w,
            "GET",
            &format!("/api/v1/companies/{company_key}/timeline"),
            None,
            200,
        )
        .await;
        assert!(timeline["items"].is_array(), "{at}: {timeline}");
        ok(&w, "GET", "/api/v1/inbox/items", None, 200).await;
        ok(&w, "GET", "/api/v1/inbox/counts", None, 200).await;
        ok(&w, "GET", "/api/v1/bootstrap", None, 200).await;
        ok(&w, "GET", "/api/v1/tasks", None, 200).await;
    }
}

#[tokio::test]
async fn ab_processes_a_retained_meeting_summarized_event_with_meetings_not_enabled() {
    let w = world().await;
    let t = &w.api.t;
    let events = &t.app.platform.events;
    assert!(
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE type = 'meetings.meeting.summarized'"
        )
        .await
            > 0,
        "the import left the event in the feed"
    );
    for state in [PluginState::Disabled, PluginState::Maintenance] {
        force_state(t, "meetings", state).await;
        // Forget what A/B already did with the event and hand it over again.
        sqlx::query("DELETE FROM experiments.processed_event WHERE consumer = 'ab.meetings'")
            .execute(t.test.admin())
            .await
            .unwrap();
        let report = wrapt_testkit::events::replay(events, t.test.db(), "ab.meetings")
            .await
            .unwrap();
        assert!(report.handled["ab.meetings"] >= 1, "{state:?}: {report:?}");
        assert_eq!(report.parked["ab.meetings"], 0, "{state:?}: {report:?}");
        assert!(report.blocked.is_empty(), "{state:?}: {report:?}");
    }
}

#[tokio::test]
async fn a_meetings_process_run_completes_with_tasks_or_crm_not_enabled() {
    let w = world().await;
    let t = &w.api.t;
    let uri = format!("/api/v1/meetings/{}", w.key);
    // This meeting's own generation: other meetings of the world may be reprocessed meanwhile
    // (a transcript import), which made a `max` over all of them flaky.
    let generation = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT processing_generation FROM meetings.meeting WHERE id = $1",
        )
        .bind(w.id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
    };
    let mut last = generation().await;
    for plugin in ["tasks", "crm"] {
        force_state(t, plugin, PluginState::Disabled).await;
        let regenerate = format!("{uri}:regenerate");
        let key = uuid::Uuid::now_v7().to_string();
        let (status, run, _) = w
            .api
            .call_with(
                Some(&w.ada),
                "POST",
                &regenerate,
                Some(&json!({})),
                &[("Idempotency-Key", &key)],
            )
            .await;
        assert_eq!(status, 202, "{plugin} off: {run}");
        settle(&w.api).await;
        let state: String =
            sqlx::query_scalar("SELECT insights_state FROM meetings.meeting WHERE id = $1")
                .bind(w.id)
                .fetch_one(t.test.admin())
                .await
                .unwrap();
        assert_eq!(state, "done", "{plugin} off: the run completed");
        let now = generation().await;
        assert!(now > last, "{plugin} off: a new generation ran");
        last = now;
        force_state(t, plugin, PluginState::Enabled).await;
    }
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

/// Adds external participants to the Northwind kickoff, advances its input generation and runs
/// the match job once. Returns the meeting's id.
async fn match_northwind_kickoff(w: &World, extra: &[(&str, &str)]) -> uuid::Uuid {
    let t = &w.api.t;
    let id: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM meetings.meeting WHERE source_event_id = 'evt_northwind_kickoff'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    for (email, name) in extra {
        sqlx::query(
            "INSERT INTO meetings.participant (id, meeting_id, display_name, email, internal) \
             VALUES ($1, $2, $3, $4, false) ON CONFLICT DO NOTHING",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(id)
        .bind(name)
        .bind(email)
        .execute(t.test.admin())
        .await
        .unwrap();
    }
    sqlx::query("UPDATE meetings.meeting SET crm_input_gen = crm_input_gen + 1 WHERE id = $1")
        .bind(id)
        .execute(t.test.admin())
        .await
        .unwrap();
    enqueue(
        t,
        wrapt_meetings::CRM_MATCH_KIND,
        &json!({"meeting_id": id}),
    )
    .await;
    settle(&w.api).await;
    id
}

async fn enqueue(t: &TestApp, kind: &'static str, args: &Value) {
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_meetings::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, args))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn meeting_state(t: &TestApp, id: uuid::Uuid) -> String {
    sqlx::query_scalar("SELECT crm_state FROM meetings.meeting WHERE id = $1")
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn meeting_companies(t: &TestApp, id: uuid::Uuid) -> Vec<(String, bool)> {
    sqlx::query_as(
        "SELECT company_ref, is_primary FROM meetings.meeting_company WHERE meeting_id = $1 \
         ORDER BY company_ref",
    )
    .bind(id)
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

async fn linked_people(t: &TestApp, id: uuid::Uuid) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT email, person_ref FROM meetings.participant \
         WHERE meeting_id = $1 AND person_ref IS NOT NULL ORDER BY email",
    )
    .bind(id)
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn meetings_match_known_with_crm_off() {
    let w = world().await;
    let t = &w.api.t;
    // Northwind Traders with one known person; Nils has no CRM person yet.
    let crm = wrapt_app::modules::crm::service(&t.app.platform);
    let system = Ctx::system("test", t.clock.clone());
    crm.create_company(
        &system,
        serde_json::from_value(json!({
            "name": "Northwind Traders", "website": "northwind.example", "relationship": "customer"
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    crm.add_contact(
        &system,
        "C-1",
        serde_json::from_value(json!({
            "person": {"full_name": "Nora Northwind", "emails": [{"email": "nora@northwind.example"}]}
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    // The CRM goes off before Meetings hears of the company, and the Directory serves.
    force_state(t, "crm", PluginState::Disabled).await;
    directory_serves(t).await;
    let people = count(t, "SELECT count(*) FROM crm.person").await;
    let directory_people = count(t, "SELECT count(*) FROM directory.person").await;
    let decisions = count(t, "SELECT count(*) FROM crm.match_decision").await;
    // The world's first match (CRM on) already suggested the domains it did not know.
    let suggestions = count(t, "SELECT count(*) FROM crm.company_suggestion").await;

    // A known person at a known organization, an unknown person at it, a free-mail address and
    // an unknown business domain.
    let id = match_northwind_kickoff(
        &w,
        &[
            ("someone@gmail.com", "Someone"),
            ("visitor@unknown-biz.example", "Visitor"),
        ],
    )
    .await;
    assert_eq!(
        meeting_companies(t, id).await,
        vec![("C-1".to_owned(), true)],
        "the organization is linked"
    );
    assert_eq!(
        linked_people(t, id).await,
        vec![
            ("nils@northwind.example".to_owned(), "P-2".to_owned()),
            ("nora@northwind.example".to_owned(), "P-1".to_owned())
        ],
        "the known person and the one created at the known organization are linked"
    );
    // Since release R2 the Directory creates the person at the known organization (an unadopted
    // record, with its legacy row); the CRM's other work did not happen: no decision, no
    // suggestion, nothing for the free-mail address or the unknown domain.
    assert_eq!(
        count(t, "SELECT count(*) FROM crm.person").await,
        people + 1
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM directory.person").await,
        directory_people + 1
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM crm.person WHERE origin = 'directory'"
        )
        .await,
        1
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM crm.match_decision").await,
        decisions
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM crm.company_suggestion").await,
        suggestions
    );
    // The meeting stays eligible for the CRM.
    assert_eq!(meeting_state(t, id).await, "disabled");

    // The CRM is enabled again: the daily rematch matches it through the CRM, which finds (and
    // adopts) the person at the known organization, suggests the unknown domain and gives the category.
    force_state(t, "crm", PluginState::Enabled).await;
    enqueue(t, wrapt_meetings::CRM_REMATCH_KIND, &json!({})).await;
    settle(&w.api).await;
    assert_eq!(meeting_state(t, id).await, "matched");
    let linked = linked_people(t, id).await;
    let emails: Vec<&str> = linked.iter().map(|(e, _)| e.as_str()).collect();
    assert_eq!(emails, ["nils@northwind.example", "nora@northwind.example"]);
    assert_eq!(
        count(t, "SELECT count(*) FROM crm.person").await,
        people + 1
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM crm.company_suggestion WHERE domain = 'unknown-biz.example'"
        )
        .await,
        1
    );
    let category: String =
        sqlx::query_scalar("SELECT category FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(category, "customer");
}

#[tokio::test]
async fn meetings_wait_for_the_directory_with_crm_off() {
    let w = world().await;
    let t = &w.api.t;
    let crm = wrapt_app::modules::crm::service(&t.app.platform);
    let system = Ctx::system("test", t.clock.clone());
    crm.create_company(
        &system,
        serde_json::from_value(
            json!({"name": "Northwind Traders", "website": "northwind.example"}),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    force_state(t, "crm", PluginState::Disabled).await;
    // The Directory has not been back-filled: it does not serve.
    let gate = wrapt_app::modules::directory::gate(&t.app.platform);
    assert!(!gate.serves(&system).await);
    let id = match_northwind_kickoff(&w, &[]).await;
    assert_eq!(meeting_state(t, id).await, "disabled");
    assert!(meeting_companies(t, id).await.is_empty());
    assert!(linked_people(t, id).await.is_empty());
}

const SERIES_RETENTION: &str = wrapt_meetings::RECORDINGS_SWEEP_KIND;

async fn purge(w: &World) {
    let t = &w.api.t;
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

#[tokio::test]
async fn a_purge_keeps_tombstones_and_the_retention_schedule_row_which_the_gate_stops() {
    let w = world().await;
    let t = &w.api.t;
    purge(&w).await;

    // Entities cleared, tombstones kept; no search document, no queued Meetings job.
    for table in [
        "meeting",
        "participant",
        "transcript_segment",
        "action_item",
    ] {
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM meetings.{table}")).await,
            0,
            "meetings.{table}"
        );
    }
    let tombstone: (String, String) =
        sqlx::query_as("SELECT state, title FROM graph.entity WHERE id = $1")
            .bind(w.id)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(tombstone, ("purged".to_owned(), String::new()));
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'meetings'"
        )
        .await,
        0
    );
    assert!(
        search_refs(&w, "Weekly")
            .await
            .iter()
            .all(|r| !r.starts_with("M-"))
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'meetings.%' \
             AND state IN ('available', 'retryable')"
        )
        .await,
        0
    );

    // The retention schedule row is Jobs' and stays; the gate keeps it from running.
    let schedule = format!("SELECT count(*) FROM jobs.schedule WHERE kind = '{SERIES_RETENTION}'");
    assert_eq!(count(t, &schedule).await, 1, "the schedule row stays");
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
    let retention_jobs = || async {
        count(
            t,
            &format!("SELECT count(*) FROM jobs.job WHERE kind = '{SERIES_RETENTION}'"),
        )
        .await
    };
    sqlx::query("DELETE FROM jobs.job WHERE kind = $1")
        .bind(SERIES_RETENTION)
        .execute(t.test.admin())
        .await
        .unwrap();
    t.clock.advance(jiff::SignedDuration::from_secs(3 * 86_400));
    tick().await;
    assert_eq!(
        retention_jobs().await,
        0,
        "purged: the schedule does not enqueue"
    );
    // A job of the kind that is queued anyway does not run in `purged`.
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_meetings::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(SERIES_RETENTION, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    drain_until_idle(&t.app.jobs, t.test.db(), DrainOptions::new())
        .await
        .unwrap();
    let rows = jobs_of_kind(&t.app.jobs, t.test.db(), SERIES_RETENTION)
        .await
        .unwrap();
    assert!(
        rows.iter()
            .all(|j| format!("{:?}", j.state) == "Available" && j.attempt == 0),
        "the retention job ran in purged: {rows:?}"
    );

    // A restart (`Jobs::sync`): the schedule row is back, and the gate still holds.
    sqlx::query("DELETE FROM jobs.schedule WHERE kind = $1")
        .bind(SERIES_RETENTION)
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(2))
        .await
        .unwrap();
    assert_eq!(
        count(t, &schedule).await,
        1,
        "the restart recreated the schedule"
    );
    sqlx::query("DELETE FROM jobs.job WHERE kind = $1")
        .bind(SERIES_RETENTION)
        .execute(t.test.admin())
        .await
        .unwrap();
    t.clock.advance(jiff::SignedDuration::from_secs(3 * 86_400));
    tick().await;
    assert_eq!(retention_jobs().await, 0, "still gated after the restart");
    n1_check::assert_the_previous_release_starts(&t.test, "meetings").await;
}

#[tokio::test]
async fn a_repeated_purge_of_a_purged_plugin_answers_plugin_not_in_maintenance() {
    let w = world().await;
    purge(&w).await;
    let t = &w.api.t;
    let err = t
        .app
        .platform
        .plugins
        .purge(&admin(t), "meetings", "meetings")
        .await
        .unwrap_err();
    assert_eq!(err, PluginsError::NotInMaintenance);
    let (status, _, body) = w
        .api
        .call(
            Some(&w.maya),
            "POST",
            "/api/v1/plugins/meetings:purge",
            Some(&json!({"confirm": "meetings"})),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["module_code"], "plugin_not_in_maintenance", "{body}");
}
