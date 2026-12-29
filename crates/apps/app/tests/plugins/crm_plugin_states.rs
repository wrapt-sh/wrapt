//! CRM as a removable plugin through the composed app (PL7 CRM plan T1, part A: state
//! degradation). With CRM `disabled`, in `maintenance` and `purged` (forced through the plugin
//! table; the purge itself is part B) its routes answer 404 `plugin_unavailable`, its MCP tools
//! are absent, search has no `C-`, `D-` or `P-` document and the other modules keep working or
//! degrade with a typed answer; consumers that call CRM are held with their cursor and project
//! after enable; retained CRM subjects never answer a 500; an unavailable CRM export is
//! `Disabled`, never an empty page; the currency guard keeps reading the retained rows (D3).
//! Part B (PL7 CRM plan T1, T3): the real purge handler, its refusals, its idempotency and
//! its enable steps, privacy in every state, currency after a purge and the previous release's
//! start-up check. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::client;
use crate::meetings_world;
use crate::support;

use axum::http::StatusCode;
use meetings_world::{settle, world_with_files as meetings};
use serde_json::{Value, json};
use support::integrations::Api;
use support::mcp::{call, list, pat, tool_names};
use support::{MAYA, TestApp, send, session_cx};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_crm_api::{CrmError, ExportEntity, ExportPage};
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService, PurgeBlocker};
use wrapt_privacy_api::{
    EraseMode, Intake, RequestSource, RequestType, SubjectIdentifiers, SubjectKind,
};
use wrapt_testkit::events::drain;

const HOST: &str = "localhost:5173";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];

/// Every consumer that reads CRM or is CRM's own: held while CRM is not enabled.
const HELD: [&str; 12] = [
    "outreach.mail_log",
    "analytics.crm_sync",
    "meetings.crm_feed",
    "product.company_signals",
    "revenue.signals",
    "crm.tasks",
    "crm.prices",
    "crm.timeline",
    "crm.projects",
    "crm.directory_adopt",
    "crm.directory_merged",
    "crm.directory_unmerged",
];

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

async fn drain_events(api: &Api) -> wrapt_testkit::events::DrainReport {
    drain(&api.t.app.platform.events, api.t.test.db())
        .await
        .unwrap()
}

/// `C-1` Kestrel Robotics with an open deal `D-1` worth 900.00, and the person `P-1`.
async fn crm_world() -> Api {
    let api = Api::new_relaxed(&[]).await;
    let company = json!({"name": "Kestrel Robotics", "domains": ["kestrel.example"],
        "deal": {}});
    ok(&api, "POST", "/api/v1/companies", Some(company), 201).await;
    let patch = json!({"value_cents": 90000});
    ok(&api, "PATCH", "/api/v1/deals/D-1", Some(patch), 200).await;
    let person = json!({"full_name": "Mara Example"});
    ok(&api, "POST", "/api/v1/people", Some(person), 201).await;
    drain_events(&api).await;
    api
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

async fn tool_list(api: &Api) -> Vec<String> {
    let token = pat(&api.t, MAYA).await;
    let res = send(&api.app, list(HOST, Some(&token)), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    tool_names(&support::body_json(res).await)
}

#[tokio::test]
async fn crm_routes_tools_and_search_are_unavailable_in_every_state_but_enabled() {
    let api = crm_world().await;
    assert!(
        tool_list(&api).await.iter().any(|n| n.starts_with("crm_")),
        "enabled: the CRM tools are listed"
    );
    let found = search_refs(&api, "Kestrel").await;
    assert!(found.iter().any(|r| r == "C-1"), "enabled: {found:?}");
    let state = ok(&api, "GET", "/api/v1/refs:resolve?refs=C-1", None, 200).await;
    assert_eq!(state["items"][0]["state"], "active", "{state}");

    for state in STATES {
        force_state(&api.t, "crm", state).await;
        let at = format!("{state:?}");
        for route in [
            "/api/v1/companies",
            "/api/v1/companies/C-1",
            "/api/v1/people",
            "/api/v1/deals",
            "/api/v1/deals/D-1",
            "/api/v1/crm/pipelines",
            "/api/v1/crm/export?entity=companies",
        ] {
            let (status, body) = rest(&api, "GET", route, None).await;
            assert_eq!(status, 404, "{at} {route}: {body}");
            assert_eq!(body["module_code"], "plugin_unavailable", "{at}: {body}");
        }
        let (status, body) = rest(
            &api,
            "POST",
            "/api/v1/companies",
            Some(json!({"name": "Falcon Example"})),
        )
        .await;
        assert_eq!(status, 404, "{at}: {body}");
        let names = tool_list(&api).await;
        assert!(
            names.iter().all(|n| !n.starts_with("crm_")),
            "{at}: {names:?}"
        );
        for q in ["Kestrel", "Mara"] {
            let refs = search_refs(&api, q).await;
            assert!(
                refs.iter()
                    .all(|r| !r.starts_with(['C', 'D', 'P']) || !r[1..].starts_with('-')),
                "{at}: {refs:?}"
            );
        }
        // A ref to a CRM entity is unavailable, never a 500; Home, Inbox and bootstrap work. `C-1`
        // belongs to the Directory since release R2 (DR5b), but while the CRM is off it stays
        // unavailable exactly as before (a `directory` row is off when `crm` or `directory` is off;
        // the Directory's own peek is DR5c).
        let state = ok(&api, "GET", "/api/v1/refs:resolve?refs=C-1", None, 200).await;
        assert_eq!(state["items"][0]["state"], "unavailable", "{at}: {state}");
        let (status, body) = rest(&api, "GET", "/api/v1/refs/C-1/links", None).await;
        assert_eq!(status, 404, "{at}: {body}");
        let state = ok(&api, "GET", "/api/v1/refs:resolve?refs=D-1", None, 200).await;
        assert_eq!(state["items"][0]["state"], "unavailable", "{at}: {state}");
        for route in [
            "/api/v1/inbox/items",
            "/api/v1/inbox/counts",
            "/api/v1/bootstrap",
        ] {
            ok(&api, "GET", route, None, 200).await;
        }
    }
    force_state(&api.t, "crm", PluginState::Enabled).await;
    ok(&api, "GET", "/api/v1/companies/C-1", None, 200).await;
}

#[tokio::test]
async fn tasks_crud_works_with_crm_not_enabled() {
    let api = crm_world().await;
    for (i, state) in STATES.into_iter().enumerate() {
        force_state(&api.t, "crm", state).await;
        let at = format!("{state:?}");
        let title = format!("Task during {at}");
        let task = ok(
            &api,
            "POST",
            "/api/v1/tasks",
            Some(json!({"title": title})),
            201,
        )
        .await;
        let key = task["key"].as_str().unwrap().to_owned();
        assert!(key.starts_with("T-"), "{task}");
        ok(
            &api,
            "PATCH",
            &format!("/api/v1/tasks/{key}"),
            Some(json!({"title": format!("{title} edited {i}")})),
            200,
        )
        .await;
        ok(&api, "GET", &format!("/api/v1/tasks/{key}"), None, 200).await;
        let list = ok(&api, "GET", "/api/v1/tasks", None, 200).await;
        assert!(list["items"].as_array().unwrap().len() > i, "{list}");
    }
}

#[tokio::test]
async fn a_meetings_process_run_completes_with_crm_in_every_state() {
    let w = meetings().await;
    let t = &w.api.t;
    let uri = format!("/api/v1/meetings/{}", w.key);
    // The target meeting's own generation: other meetings of the world may be retried meanwhile.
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
    for state in STATES {
        force_state(t, "crm", state).await;
        let key = uuid::Uuid::now_v7().to_string();
        let (status, run, _) = w
            .api
            .call_with(
                Some(&w.ada),
                "POST",
                &format!("{uri}:regenerate"),
                Some(&json!({})),
                &[("Idempotency-Key", &key)],
            )
            .await;
        assert_eq!(status, 202, "{state:?}: {run}");
        settle(&w.api).await;
        let done: String =
            sqlx::query_scalar("SELECT insights_state FROM meetings.meeting WHERE id = $1")
                .bind(w.id)
                .fetch_one(t.test.admin())
                .await
                .unwrap();
        assert_eq!(done, "done", "{state:?}: the run completed");
        let now = generation().await;
        assert!(now > last, "{state:?}: a new generation ran");
        last = now;
    }
}

#[tokio::test]
async fn campaigns_keep_their_crud_lead_creation_is_unavailable_and_the_funnel_omits_crm_stages() {
    let api = crm_world().await;
    let make = |slug: &str| {
        json!({"name": format!("Campaign {slug}"), "type": "webinar", "slug": slug,
            "start": "2026-11-10", "end": "2026-12-10", "channels": ["linkedin"]})
    };
    let first = ok(
        &api,
        "POST",
        "/api/v1/campaigns",
        Some(make("enabled")),
        201,
    )
    .await;
    let key = first["key"].as_str().unwrap().to_owned();
    let funnel = ok(
        &api,
        "GET",
        &format!("/api/v1/campaigns/{key}/funnel"),
        None,
        200,
    )
    .await;
    let stage = |f: &Value, name: &str| {
        f["stages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["key"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("no stage {name} in {f}"))
    };
    assert_eq!(stage(&funnel, "pipeline")["available"], true, "{funnel}");
    let lead = json!({"person_key": "P-1", "evidence": {"text": "Replied to the webinar"}});
    let leads = count(&api.t, "SELECT count(*) FROM campaigns.lead_link").await;

    for (i, state) in STATES.into_iter().enumerate() {
        force_state(&api.t, "crm", state).await;
        let at = format!("{state:?}");
        // CRUD stays.
        let slug = format!("during-{i}");
        ok(&api, "POST", "/api/v1/campaigns", Some(make(&slug)), 201).await;
        ok(&api, "GET", &format!("/api/v1/campaigns/{key}"), None, 200).await;
        ok(&api, "GET", "/api/v1/campaigns", None, 200).await;
        // A lead resolves its person through CRM: typed unavailability, nothing written.
        let (status, body) = rest(
            &api,
            "POST",
            &format!("/api/v1/campaigns/{key}/leads"),
            Some(lead.clone()),
        )
        .await;
        assert_eq!(status, 503, "{at}: {body}");
        assert_eq!(
            count(&api.t, "SELECT count(*) FROM campaigns.lead_link").await,
            leads,
            "{at}: no lead was written"
        );
        // The funnel omits the CRM stages with a reason.
        let funnel = ok(
            &api,
            "GET",
            &format!("/api/v1/campaigns/{key}/funnel"),
            None,
            200,
        )
        .await;
        for name in ["qualified", "pipeline", "won"] {
            let s = stage(&funnel, name);
            assert_eq!(s["available"], false, "{at} {name}: {funnel}");
            assert_eq!(s["unavailable_reason"], "unavailable", "{at} {name}");
        }
        assert_eq!(
            funnel["pipeline_per_spend"]["reason"], "unavailable",
            "{at}"
        );
    }
}

#[tokio::test]
async fn a_mail_from_a_crm_source_answers_unavailable_not_500_and_the_log_is_held_until_enable() {
    let w = client::world().await;
    let api = &w.api;
    let company = ok(
        api,
        "POST",
        "/api/v1/companies",
        Some(json!({"name": "Acme Example", "domains": ["acme.example"]})),
        201,
    )
    .await;
    let person = ok(
        api,
        "POST",
        "/api/v1/people",
        Some(json!({"full_name": "Ana Example"})),
        201,
    )
    .await;
    let (company, person) = (
        company["key"].as_str().unwrap().to_owned(),
        person["key"].as_str().unwrap().to_owned(),
    );
    let mut body = client::body();
    body["source_ref"] = json!({"kind": "crm_person", "ref": person});

    // A mail that left while CRM was enabled, not yet logged.
    let sent = w.send(&api.tom, &client::key(), &body).await;
    assert_eq!(sent.status, 201, "{}", sent.show());
    let rows = w.rows().await;
    let logged = || async {
        count(
            &api.t,
            "SELECT count(*) FROM crm.timeline_item WHERE kind = 'email.sent'",
        )
        .await
    };

    for state in STATES {
        force_state(&api.t, "crm", state).await;
        let at = format!("{state:?}");
        let refused = w.send(&api.tom, &client::key(), &body).await;
        assert_eq!(refused.status, 503, "{at}: {}", refused.show());
        assert_eq!(w.rows().await, rows, "{at}: nothing was sent");
        // The log is held: the cursor stays and no attempt is consumed.
        let report = drain_events(api).await;
        assert_eq!(report.handled["outreach.mail_log"], 0, "{at}: {report:?}");
        assert_eq!(report.parked["outreach.mail_log"], 0, "{at}: {report:?}");
        assert_eq!(logged().await, 0, "{at}");
    }
    force_state(&api.t, "crm", PluginState::Enabled).await;
    let report = drain_events(api).await;
    assert!(report.handled["outreach.mail_log"] >= 1, "{report:?}");
    assert_eq!(logged().await, 1, "projected after enable ({company})");
}

#[tokio::test]
async fn the_crm_ports_other_modules_hold_answer_disabled_and_an_export_is_never_an_empty_page() {
    let api = crm_world().await;
    let p = &api.t.app.platform;
    let cx = wrapt_core::Ctx::system("crm.plugin_states", p.clock.clone());
    let page = |cursor: Option<String>| ExportPage { cursor, limit: 1 };
    // Two companies: the export needs two pages.
    ok(
        &api,
        "POST",
        "/api/v1/companies",
        Some(json!({"name": "Falcon Example", "domains": ["falcon.example"]})),
        201,
    )
    .await;
    let exports = wrapt_app::modules::crm::exports(p, Some(b"pepper".to_vec()));
    let first = exports.companies(None, page(None)).await.unwrap();
    let next = first.next.clone().expect("a second page");

    for state in STATES {
        force_state(&api.t, "crm", state).await;
        let at = format!("{state:?}");
        // Between two export pages CRM becomes unavailable: the second page is Disabled, not
        // an empty page that would make Analytics tombstone every mapping.
        let err = exports.companies(None, page(Some(next.clone()))).await;
        assert!(matches!(err, Err(CrmError::Disabled)), "{at}: {err:?}");
        let err = exports.companies(None, page(None)).await;
        assert!(matches!(err, Err(CrmError::Disabled)), "{at}: {err:?}");
        let err = exports.person_email_keys(None, page(None)).await;
        assert!(matches!(err, Err(CrmError::Disabled)), "{at}: {err:?}");
        let err = exports.company_domains(None, page(None)).await;
        assert!(matches!(err, Err(CrmError::Disabled)), "{at}: {err:?}");

        let service = wrapt_app::modules::crm::service(p);
        for result in [
            service
                .export(&cx, ExportEntity::Companies)
                .await
                .map(|_| ()),
            service.company(&cx, "C-1").await.map(|_| ()),
            service.pipelines(&cx).await.map(|_| ()),
        ] {
            assert!(
                matches!(result, Err(CrmError::Disabled)),
                "{at}: {result:?}"
            );
        }
        // Web and Product's ports.
        let directory = wrapt_app::modules::crm::company_directory(p);
        let r = directory.company_briefs(&cx, &[uuid::Uuid::now_v7()]).await;
        assert!(matches!(r, Err(CrmError::Disabled)), "{at}: {r:?}");
        let feed = wrapt_app::modules::crm::signal_feed(p);
        let fact = wrapt_crm_api::CompanyFact::ProductAccount(wrapt_crm_api::ProductAccountFact {
            fact_id: wrapt_crm_api::FactId {
                event_id: uuid::Uuid::now_v7(),
                part: String::new(),
            },
            account: wrapt_crm_api::AccountRef {
                namespace: "acme".to_owned(),
                account_id: "acct-1".to_owned(),
            },
            name: "Kestrel Robotics".to_owned(),
            created: true,
            admin_domains: Vec::new(),
            members: 3,
            occurred_at: p.clock.now(),
        });
        let r = feed.apply(&cx, fact).await;
        assert!(matches!(r, Err(CrmError::Disabled)), "{at}: {r:?}");
    }
    force_state(&api.t, "crm", PluginState::Enabled).await;
    exports.companies(None, page(Some(next))).await.unwrap();
}

#[tokio::test]
async fn consumers_that_call_crm_are_held_in_every_state_and_name_real_consumers() {
    let api = crm_world().await;
    let p = &api.t.app.platform;
    let names: Vec<String> = p
        .events
        .consumer_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    for consumer in HELD {
        assert!(
            names.iter().any(|n| n == consumer),
            "{consumer} is registered"
        );
        assert!(
            p.plugin_gate.consumer_runs(consumer),
            "enabled: {consumer} runs"
        );
    }
    for state in STATES {
        force_state(&api.t, "crm", state).await;
        for consumer in HELD {
            assert!(
                !p.plugin_gate.consumer_runs(consumer),
                "{state:?}: {consumer} is held"
            );
        }
    }
}

#[tokio::test]
async fn crm_consumers_keep_their_cursor_and_project_after_enable() {
    let api = crm_world().await;
    // Events that Analytics' sync and CRM's own task projection consume.
    ok(
        &api,
        "POST",
        "/api/v1/tasks",
        Some(
            json!({"title": "Call Kestrel", "type": "sales", "due_date": "2026-11-25",
            "custom": {"next_action_kind": "follow_up"}, "source": {"ref": "D-1"}}),
        ),
        201,
    )
    .await;
    ok(
        &api,
        "PATCH",
        "/api/v1/tasks/T-1",
        Some(json!({"due_date": "2026-11-29"})),
        200,
    )
    .await;
    ok(
        &api,
        "POST",
        "/api/v1/companies",
        Some(json!({"name": "Falcon Example", "domains": ["falcon.example"]})),
        201,
    )
    .await;
    let cursor = |consumer: &'static str| {
        let t = &api.t;
        async move {
            count(
                t,
                &format!(
                    "SELECT coalesce(max(last_feed_seq), 0) FROM events.consumer WHERE name = '{consumer}'"
                ),
            )
            .await
        }
    };
    let before = (
        cursor("crm.tasks").await,
        cursor("analytics.crm_sync").await,
    );
    force_state(&api.t, "crm", PluginState::Disabled).await;
    let report = drain_events(&api).await;
    for consumer in ["crm.tasks", "analytics.crm_sync", "crm.timeline"] {
        assert_eq!(report.handled[consumer], 0, "held {consumer}: {report:?}");
        assert_eq!(report.parked[consumer], 0, "held {consumer}: {report:?}");
    }
    assert!(report.blocked.is_empty(), "{report:?}");
    assert_eq!(
        (
            cursor("crm.tasks").await,
            cursor("analytics.crm_sync").await
        ),
        before,
        "the cursors stay"
    );
    assert_eq!(
        count(&api.t, "SELECT count(*) FROM events.dead_letter").await,
        0,
        "nothing is parked"
    );
    force_state(&api.t, "crm", PluginState::Enabled).await;
    let report = drain_events(&api).await;
    assert!(report.handled["crm.tasks"] >= 1, "{report:?}");
    assert!(report.handled["analytics.crm_sync"] >= 1, "{report:?}");
    let due: Option<String> =
        sqlx::query_scalar("SELECT due_date::text FROM crm.linked_task WHERE task_key = 'T-1'")
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(due.as_deref(), Some("2026-11-29"));
}

#[tokio::test]
async fn retained_crm_subjects_never_answer_a_500_with_crm_not_enabled() {
    let api = crm_world().await;
    // A comment, an unsnoozed notice and a pending review item made while CRM was enabled.
    let comment = json!({"subject": "C-1", "body_md": "Fictional note for the account team"});
    ok(&api, "POST", "/api/v1/comments", Some(comment.clone()), 201).await;
    ok(
        &api,
        "PATCH",
        "/api/v1/deals/D-1",
        Some(json!({"owner_id": support::TOM.to_string()})),
        200,
    )
    .await;
    drain_events(&api).await;
    let (status, tom) = {
        let (s, _, b) = api
            .call(Some(&api.tom), "GET", "/api/v1/inbox/items", None)
            .await;
        (s, b)
    };
    assert_eq!(status, 200, "{tom}");
    let notices = |v: &Value| {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["type_id"].as_str().is_some_and(|t| t.starts_with("crm.")))
            .count()
    };
    assert!(
        notices(&tom) >= 1,
        "enabled: the assignment notice is listed: {tom}"
    );
    let token = pat(&api.t, MAYA).await;
    let propose = || {
        call(
            HOST,
            Some(&token),
            "review_propose",
            json!({"kind": "crm.field",
                "payload": {"target_ref": "C-1", "changes": {"source": "annual report"},
                    "base_version": 1},
                "idempotency_key": "crm-state-1"}),
        )
    };
    let refused = |body: &Value| body.to_string().contains("unregistered proposal kind");
    let body = support::body_json(send(&api.app, propose(), None).await).await;
    assert!(!refused(&body), "enabled: the kind is known: {body}");

    for state in STATES {
        force_state(&api.t, "crm", state).await;
        let at = format!("{state:?}");
        // The subject is retained: a new comment is refused as unavailable (the shell's prefix gate), reads do not fail.
        let (status, body) = rest(&api, "POST", "/api/v1/comments", Some(comment.clone())).await;
        assert!(
            status == 503 || (400..500).contains(&status),
            "{at}: a comment on a retained subject is refused: {status} {body}"
        );
        let (status, _, body) = api
            .call(Some(&api.tom), "GET", "/api/v1/inbox/items", None)
            .await;
        assert_eq!(status, 200, "{at}: {body}");
        ok(&api, "GET", "/api/v1/inbox/counts", None, 200).await;
        // A contact that no other plugin knows does not exist while the CRM is not enabled
        // (ADR-0126 section 9), and with it its comments; a deal's stay readable.
        ok(&api, "GET", "/api/v1/comments?subject=C-1", None, 404).await;
        ok(&api, "GET", "/api/v1/comments?subject=D-1", None, 200).await;
        // The review kind is not creatable while the plugin is not enabled.
        let body = support::body_json(send(&api.app, propose(), None).await).await;
        assert!(refused(&body), "{at}: the kind is refused: {body}");
        let (status, body) = rest(&api, "GET", "/api/v1/review/proposals", None).await;
        assert_eq!(status, 200, "{at}: {body}");
    }
}

#[tokio::test]
async fn the_currency_guard_keeps_reading_the_retained_deal_amounts() {
    let api = crm_world().await;
    let change = json!({"currency": "EUR"});
    for state in [PluginState::Disabled, PluginState::Maintenance] {
        force_state(&api.t, "crm", state).await;
        let (status, body) = rest(
            &api,
            "POST",
            "/api/v1/projects/default:changeCurrency",
            Some(change.clone()),
        )
        .await;
        assert_eq!(status, 409, "{state:?}: {body}");
        assert_eq!(body["code"], "project.currency_has_amounts", "{body}");
        assert_eq!(body["module"], "crm", "{body}");
    }
    // The start-up check still knows the amounts.
    let p = &api.t.app.platform;
    let held = wrapt_app::modules::crm::stored_amounts(p)
        .holds_amounts()
        .await;
    assert!(held.unwrap(), "the retained amounts are still reported");
}

// ---- part B: purge, privacy ----------------------------------------------------------------------

use crate::n1_check;

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

/// The world over an in-memory object store (the privacy requests need the tombstone ledger),
/// with the person `P-2` (an address of her own) added and the `crm.pii` class granted to Maya.
async fn crm_world_files() -> Api {
    let api = Api::new_with_files(&[]).await;
    let company = json!({"name": "Kestrel Robotics", "domains": ["kestrel.example"], "deal": {}});
    ok(&api, "POST", "/api/v1/companies", Some(company), 201).await;
    ok(
        &api,
        "PATCH",
        "/api/v1/deals/D-1",
        Some(json!({"value_cents": 90000})),
        200,
    )
    .await;
    api.t
        .app
        .platform
        .identity
        .grant_data_class(
            &session_cx(&api.t, MAYA, Role::Admin, 60),
            wrapt_identity::GrantTarget::User(MAYA),
            wrapt_core::principal::DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    let person = json!({"full_name": "Mara Example",
        "emails": [{"email": "mara@kestrel.example", "primary": true}]});
    ok(&api, "POST", "/api/v1/people", Some(person), 201).await;
    drain_events(&api).await;
    api
}

async fn state_of(t: &TestApp, id: &str) -> String {
    sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = $1")
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn purge_view(t: &TestApp) -> Result<wrapt_plugins_api::PluginView, PluginsError> {
    t.app.platform.plugins.purge(&admin(t), "crm", "crm").await
}

async fn blockers(t: &TestApp) -> Vec<PurgeBlocker> {
    match purge_view(t).await {
        Err(PluginsError::PurgeBlocked(b)) => b,
        other => panic!("expected a blocked purge, got {other:?}"),
    }
}

/// Every table of the `crm` schema but the fence and the migration history.
async fn crm_tables(t: &TestApp) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'crm' AND table_name NOT LIKE '\\_%' \
           AND table_name <> 'purge_fence' ORDER BY table_name",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

async fn crm_rows_left(t: &TestApp) -> Vec<(String, i64)> {
    let mut left = Vec::new();
    for table in crm_tables(t).await {
        let n = count(t, &format!("SELECT count(*) FROM crm.{table}")).await;
        if n > 0 {
            left.push((table, n));
        }
    }
    left
}

async fn run_all_jobs(api: &Api) {
    wrapt_testkit::jobs::drain_until_idle(
        &api.t.app.jobs,
        &api.t.app.platform.db,
        wrapt_testkit::jobs::DrainOptions::new(),
    )
    .await
    .unwrap();
}

async fn enqueue(api: &Api, draft: wrapt_jobs::JobDraft) {
    let t = &api.t;
    let cx = Ctx::system("test", t.clock.clone());
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_crm::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn the_crm_has_a_purge_handler_and_a_purge_deletes_everything_it_owns() {
    let api = crm_world_files().await;
    let t = &api.t;
    // A first erasure leaves a tombstone key, so `erasure_key` and `erased_identifier` have rows.
    let handler = t
        .app
        .platform
        .privacy
        .registry()
        .unwrap()
        .handler("crm")
        .unwrap();
    let cx = wrapt_privacy_api::PrivacyCtx::system(
        "crm",
        t.clock.clone(),
        wrapt_privacy_api::LegalHolds::empty(),
        None,
    );
    let mut who = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    who.person_refs = vec!["P-1".to_owned()];
    handler.erase(&cx, &who, EraseMode::Delete).await.unwrap();
    ok(
        &api,
        "POST",
        "/api/v1/people",
        Some(json!({"full_name": "Noor Example"})),
        201,
    )
    .await;
    drain_events(&api).await;
    // Queued CRM work and unpublished CRM events exist before the purge.
    enqueue(&api, wrapt_jobs::JobDraft::new("crm.reconcile", &json!({}))).await;
    assert!(count(t, "SELECT count(*) FROM crm.company").await > 0);
    assert!(count(t, "SELECT count(*) FROM crm.deal").await > 0);
    assert!(count(t, "SELECT count(*) FROM crm.person").await > 0);
    assert!(count(t, "SELECT count(*) FROM crm.erasure_key").await > 0);

    force_state(t, "crm", PluginState::Maintenance).await;
    let view = purge_view(t).await.unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(state_of(t, "crm").await, "purged");

    assert_eq!(crm_rows_left(t).await, Vec::<(String, i64)>::new());
    assert!(crm_tables(t).await.len() >= 36, "{:?}", crm_tables(t).await);
    // The graph keeps the tombstones and nothing live.
    assert!(count(t, "SELECT count(*) FROM graph.entity WHERE module = 'crm'").await > 0);
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM graph.entity WHERE module = 'crm' AND state NOT IN ('purged', 'erased')"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM graph.entity WHERE module = 'crm' AND title <> '' AND state IN ('purged', 'erased')"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'crm'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'crm.%' \
             AND state IN ('available', 'retryable', 'scheduled')"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE module = 'crm' AND feed_seq IS NULL"
        )
        .await,
        0
    );
    // CRM uses no stored files and no integration streams: no owner prefix exists.
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM files.object WHERE owner_prefix LIKE 'crm/%'"
        )
        .await,
        0
    );
    // The fence stays set and the schema and its history stay.
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM crm.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        1
    );
    n1_check::assert_the_previous_release_starts(&t.test, "crm").await;
}

#[tokio::test]
async fn after_a_purge_a_reindex_and_the_reconcile_job_recreate_no_search_document_or_row() {
    let api = crm_world_files().await;
    let t = &api.t;
    force_state(t, "crm", PluginState::Maintenance).await;
    purge_view(t).await.unwrap();
    enqueue(&api, wrapt_search::BackfillMode::Full.reindex_draft(None)).await;
    enqueue(&api, wrapt_jobs::JobDraft::new("crm.reconcile", &json!({}))).await;
    run_all_jobs(&api).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'crm'"
        )
        .await,
        0,
        "no document, the `crm.pii` person documents included"
    );
    for term in ["Kestrel", "Mara", "mara@kestrel.example"] {
        assert!(
            search_refs(&api, term)
                .await
                .iter()
                .all(|r| !(r.starts_with("C-") || r.starts_with("D-") || r.starts_with("P-"))),
            "{term}"
        );
    }
    assert_eq!(crm_rows_left(t).await, Vec::<(String, i64)>::new());
}

#[tokio::test]
async fn a_repeated_purge_is_not_in_maintenance_over_the_service_and_rest_and_the_handler_is_idempotent()
 {
    let api = crm_world_files().await;
    let t = &api.t;
    force_state(t, "crm", PluginState::Maintenance).await;
    purge_view(t).await.unwrap();
    assert_eq!(
        purge_view(t).await.unwrap_err(),
        PluginsError::NotInMaintenance
    );
    let (status, body) = rest(
        &api,
        "POST",
        "/api/v1/plugins/crm:purge",
        Some(json!({"confirm": "crm"})),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["module_code"], "plugin_not_in_maintenance", "{body}");
    // The handler itself, called again directly, answers success and changes nothing.
    let handler = t
        .app
        .platform
        .plugin_purges
        .get("crm")
        .expect("a CRM purge handler");
    let cx = admin(t);
    for _ in 0..2 {
        handler
            .purge(wrapt_plugins_api::PurgeCtx {
                plugin: "crm",
                cx: &cx,
            })
            .await
            .unwrap();
    }
    assert_eq!(crm_rows_left(t).await, Vec::<(String, i64)>::new());
    assert_eq!(state_of(t, "crm").await, "purged");
}

async fn intake(t: &TestApp) -> Uuid {
    let mut identifiers = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    identifiers.emails = vec!["rowan.vale@wrapt.example".to_owned()];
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

#[tokio::test]
async fn the_purge_is_refused_for_an_open_request_a_legal_hold_and_a_pending_external_deletion() {
    let api = crm_world_files().await;
    let t = &api.t;
    force_state(t, "crm", PluginState::Maintenance).await;

    // An open privacy request.
    let request = intake(t).await;
    assert!(
        blockers(t)
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::OpenPrivacyRequest { count: 1 })),
    );
    assert!(count(t, "SELECT count(*) FROM crm.company").await > 0);
    t.app
        .platform
        .privacy
        .reject(&admin(t), request, "not a real request")
        .await
        .unwrap();

    // A legal hold on a company.
    let hold = t
        .app
        .platform
        .privacy
        .place_hold(&admin(t), "C-1", "litigation")
        .await
        .unwrap();
    assert!(
        blockers(t)
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::LegalHold { count } if *count >= 1)),
    );
    assert!(count(t, "SELECT count(*) FROM crm.company").await > 0);
    t.app
        .platform
        .privacy
        .release_hold(&admin(t), hold.id, "case closed")
        .await
        .unwrap();

    // A finished erasure whose crm task still waits for an external deletion.
    let request = intake(t).await;
    t.app
        .platform
        .privacy
        .verify(&admin(t), request)
        .await
        .unwrap();
    run_all_jobs(&api).await;
    sqlx::query(
        "UPDATE privacy.request_task SET status = 'waiting' WHERE request_id = $1 AND module = 'crm'",
    )
    .bind(request)
    .execute(t.test.admin())
    .await
    .unwrap();
    assert!(blockers(t).await.iter().any(|b| matches!(
        b,
        PurgeBlocker::PendingExternalDeletion { store, count: 1 } if store == "crm"
    )),);
    assert_eq!(state_of(t, "crm").await, "maintenance");
    sqlx::query(
        "UPDATE privacy.request_task SET status = 'done' WHERE request_id = $1 AND module = 'crm'",
    )
    .bind(request)
    .execute(t.test.admin())
    .await
    .unwrap();
    assert_eq!(purge_view(t).await.unwrap().state, PluginState::Purged);
}

#[tokio::test]
async fn a_running_crm_job_fails_the_purge_until_it_has_ended() {
    let api = crm_world_files().await;
    let t = &api.t;
    force_state(t, "crm", PluginState::Maintenance).await;
    // `crm.complete_task` writes to Tasks outside a CRM transaction: while one runs (here a
    // job row in the running state, as a worker paused just before its cross-module write
    // leaves it) the purge cannot succeed.
    enqueue(
        &api,
        wrapt_jobs::JobDraft::new(
            "crm.complete_task",
            &json!({"task_id": Uuid::now_v7(), "task_key": "T-1"}),
        ),
    )
    .await;
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = 'crm.complete_task'")
        .execute(t.test.admin())
        .await
        .unwrap();
    let err = purge_view(t).await.unwrap_err();
    assert!(matches!(err, PluginsError::PurgeFailed), "{err:?}");
    assert_eq!(state_of(t, "crm").await, "maintenance");
    assert!(
        count(t, "SELECT count(*) FROM crm.company").await > 0,
        "nothing was deleted"
    );

    sqlx::query("UPDATE jobs.job SET state = 'completed' WHERE kind = 'crm.complete_task'")
        .execute(t.test.admin())
        .await
        .unwrap();
    assert_eq!(purge_view(t).await.unwrap().state, PluginState::Purged);
}

#[tokio::test]
async fn enabling_crm_again_clears_the_purge_fence_and_a_purged_crm_cannot_be_enabled() {
    let api = crm_world_files().await;
    let t = &api.t;
    force_state(t, "crm", PluginState::Maintenance).await;
    // A purge that failed half way leaves the fence set.
    sqlx::query("UPDATE crm.purge_fence SET purging_since = now()")
        .execute(t.test.admin())
        .await
        .unwrap();
    let plugins = &t.app.platform.plugins;
    plugins.enable(&admin(t), "crm").await.unwrap();
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("crm") && waited < 100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("crm"), "the gate opened");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM crm.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        0
    );
    // Writes work again.
    let person = json!({"full_name": "Idris Example"});
    ok(&api, "POST", "/api/v1/people", Some(person), 201).await;

    // After a purge the plugin cannot be enabled.
    plugins.disable(&admin(t), "crm").await.unwrap();
    plugins.remove(&admin(t), "crm").await.unwrap();
    purge_view(t).await.unwrap();
    assert!(plugins.enable(&admin(t), "crm").await.is_err());
    assert!(!gate.module_enabled("crm"));
    assert_eq!(state_of(t, "crm").await, "purged");
}

#[tokio::test]
async fn a_paused_enable_does_not_reopen_the_gate_or_clear_the_fence_after_a_remove_and_a_purge() {
    use std::sync::Arc;
    use tokio::sync::Notify;
    let api = crm_world_files().await;
    let t = &api.t;
    force_state(t, "crm", PluginState::Maintenance).await;
    let gate = &t.app.platform.plugin_gate;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    {
        let (entered, release) = (entered.clone(), release.clone());
        gate.wrap_enable("crm", move |inner| {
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
    plugins.enable(&admin(t), "crm").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
        .await
        .expect("the enable step started");
    plugins.disable(&admin(t), "crm").await.unwrap();
    plugins.remove(&admin(t), "crm").await.unwrap();
    assert_eq!(purge_view(t).await.unwrap().state, PluginState::Purged);
    release.notify_one();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!gate.module_enabled("crm"), "the gate stays closed");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM crm.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        1,
        "the stale enable did not clear the purge fence"
    );
}

#[tokio::test]
async fn privacy_finds_exports_and_erases_in_disabled_and_maintenance_and_answers_empty_when_purged()
 {
    let api = crm_world_files().await;
    let t = &api.t;
    let handler = t
        .app
        .platform
        .privacy
        .registry()
        .unwrap()
        .handler("crm")
        .unwrap();
    let cx = wrapt_privacy_api::PrivacyCtx::system(
        "crm",
        t.clock.clone(),
        wrapt_privacy_api::LegalHolds::empty(),
        None,
    );
    let who = |email: &str| {
        let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
        s.emails = vec![email.to_owned()];
        s
    };
    ok(
        &api,
        "POST",
        "/api/v1/people",
        Some(json!({"full_name": "Sana Example", "emails": [{"email": "sana@kestrel.example"}]})),
        201,
    )
    .await;
    for (state, email) in [
        (PluginState::Disabled, "mara@kestrel.example"),
        (PluginState::Maintenance, "sana@kestrel.example"),
    ] {
        force_state(t, "crm", state).await;
        let found = handler.find(&cx, &who(email)).await.unwrap();
        assert!(
            found.iter().any(|f| f.store == "crm.person"),
            "{state:?}: {found:?}"
        );
        let bundle = handler.export(&cx, &who(email)).await.unwrap();
        assert!(!bundle.sections.is_empty(), "{state:?}");
        let report = handler
            .erase(&cx, &who(email), EraseMode::Delete)
            .await
            .unwrap();
        assert!(report.total_changed() > 0, "{state:?}: {report:?}");
        assert!(handler.find(&cx, &who(email)).await.unwrap().is_empty());
    }
    force_state(t, "crm", PluginState::Maintenance).await;
    purge_view(t).await.unwrap();
    assert!(
        handler
            .find(&cx, &who("mara@kestrel.example"))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        handler
            .export(&cx, &who("mara@kestrel.example"))
            .await
            .unwrap()
            .sections
            .is_empty()
    );
    let report = handler
        .erase(&cx, &who("mara@kestrel.example"), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(report.total_changed(), 0);
}

#[tokio::test]
async fn the_currency_can_be_set_after_a_purge_and_nothing_reports_a_missing_guard() {
    let api = crm_world_files().await;
    let t = &api.t;
    force_state(t, "crm", PluginState::Maintenance).await;
    purge_view(t).await.unwrap();
    ok(
        &api,
        "POST",
        "/api/v1/projects/default:changeCurrency",
        Some(json!({"currency": "EUR"})),
        200,
    )
    .await;
    let held = wrapt_app::modules::crm::stored_amounts(&t.app.platform)
        .holds_amounts()
        .await;
    assert!(!held.unwrap(), "a purged CRM holds no amounts");
}

/// Jobs that call CRM are held, like their consumers, while CRM is not
/// enabled: a queued `analytics.crm_sync` neither runs nor burns an attempt on `Disabled`, and it
/// runs after the enable.
#[tokio::test]
async fn jobs_that_call_crm_are_held_without_burning_attempts_and_run_after_enable() {
    let api = crm_world().await;
    let p = &api.t.app.platform;
    const JOBS: [&str; 2] = ["analytics.crm_sync", "web.company_signals"];
    for job in JOBS {
        assert!(p.plugin_gate.job_runs(job), "enabled: {job} runs");
    }
    for state in STATES {
        force_state(&api.t, "crm", state).await;
        for job in JOBS {
            assert!(!p.plugin_gate.job_runs(job), "{state:?}: {job} is held");
        }
    }
    force_state(&api.t, "crm", PluginState::Disabled).await;
    enqueue(
        &api,
        wrapt_jobs::JobDraft::new("analytics.crm_sync", &json!({"full": true})),
    )
    .await;
    run_all_jobs(&api).await;
    let (state, attempt): (String, i64) = sqlx::query_as(
        "SELECT state, attempt FROM jobs.job WHERE kind = 'analytics.crm_sync' ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        (state.as_str(), attempt),
        ("available", 0),
        "held, untouched"
    );
    force_state(&api.t, "crm", PluginState::Enabled).await;
    // A held job is pushed a little into the future; the manual clock catches up with it.
    wrapt_testkit::jobs::drain_until_idle(
        &api.t.app.jobs,
        &api.t.app.platform.db,
        wrapt_testkit::jobs::DrainOptions {
            clock: Some(api.t.clock.clone()),
            ..wrapt_testkit::jobs::DrainOptions::new()
        },
    )
    .await
    .unwrap();
    let (state, attempt): (String, i64) = sqlx::query_as(
        "SELECT state, attempt FROM jobs.job WHERE kind = 'analytics.crm_sync' ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        state, "completed",
        "ran after the enable (attempt {attempt})"
    );
}
