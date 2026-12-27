//! Mail as a removable plugin through the composed app (PL7 Mail plan M1; plugin id `mail`, module
//! namespace `outreach`): with the plugin `disabled`, in `maintenance` and `purged` its routes
//! answer 404 `plugin_unavailable`, its MCP tools are absent and `MD` references are unavailable
//! while the CRM, Campaigns, Integrations, the Inbox and the shell keep working; the plugin is
//! `removable` and declares Meetings optional; a purge empties the four `outreach.*` tables, takes
//! the `MD` entities out of the graph (tombstones stay), cancels its queued jobs and keeps the
//! Integrations rows; a legal hold on a send request's source and an undelivered mail-log fact stop
//! the purge; a running job fails the purge while the fence keeps every write path out; a send
//! held in the provider call makes the purge wait; the previous release's start-up check still
//! passes. Gmail is the fake on loopback and never sends real mail. Needs
//! `WRAPT_TEST_DATABASE_URL`.
//!
//! The tests of PL7 Mail plan task M2 (optional CRM and Campaigns handles) are in
//! `mail_plugin_optional.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    dead_code
)]

use crate::client;
use crate::n1_check;
use crate::support;

use std::sync::Arc;

use serde_json::{Value, json};
use support::integrations::Session;
use support::mcp::{self, AgentCreds, AgentProfile, tool_names};
use support::{MAYA, TOM, TestApp, body_json, send, session_cx};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService};

use client::{World, body, key, world};

const PLUGIN: &str = "mail";
const MODULE: &str = "outreach";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];
const SANDBOX_HOST: &str = "localhost:8081";

/// Every table of the `outreach` schema the purge empties (`purge_fence` is not data).
const MAIL_TABLES: [&str; 4] = ["send_request", "draft", "apply_ledger", "processed_event"];

const FENCE_SET: &str = "SELECT count(*) FROM outreach.purge_fence WHERE purging_since IS NOT NULL";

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

/// Enables Mail through the service (its enable step clears the purge fence a failed purge left)
/// and waits, bounded, for the gate to open.
async fn enable_mail(t: &TestApp) {
    t.app
        .platform
        .plugins
        .enable(&admin(t), PLUGIN)
        .await
        .unwrap();
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled(MODULE) && waited < 100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled(MODULE), "the gate opened");
}

async fn rest(w: &World, who: &Session, verb: &str, uri: &str, b: Option<&Value>) -> (u16, Value) {
    let (status, _, value) = w.api.call(Some(who), verb, uri, b).await;
    (status, value)
}

async fn ok(w: &World, verb: &str, uri: &str, b: Option<&Value>, want: u16) -> Value {
    let (status, value) = rest(w, &w.api.maya, verb, uri, b).await;
    assert_eq!(status, want, "{verb} {uri}: {value}");
    value
}

/// An agent of Tom with the mail toolsets.
async fn agent(w: &World) -> AgentCreds {
    mcp::agent_with_subject(
        &w.api.t,
        TOM,
        "sandbox-mail",
        "TH-7",
        AgentProfile {
            toolsets: &["outreach", "outreach-write"],
            scopes: &[
                "outreach:read",
                "outreach:write",
                "review:read",
                "review:write",
            ],
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*": {"mode": "review"}}),
        },
    )
    .await
}

async fn agent_tools(w: &World, a: &AgentCreds) -> Vec<String> {
    let app = wrapt_app::http::sandbox_app(&w.api.t.app).unwrap();
    let res = send(
        &app,
        mcp::request(
            SANDBOX_HOST,
            Some(&a.token),
            Some(&a.sandbox),
            "tools/list",
            None,
            json!({}),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    tool_names(&body_json(res).await)
}

async fn call_tool(w: &World, a: &AgentCreds, tool: &str, args: Value) -> Value {
    let app = wrapt_app::http::sandbox_app(&w.api.t.app).unwrap();
    let res = send(
        &app,
        mcp::request(
            SANDBOX_HOST,
            Some(&a.token),
            Some(&a.sandbox),
            "tools/call",
            Some(tool),
            json!({"name": tool, "arguments": args}),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    body_json(res).await
}

async fn ref_state(w: &World, key: &str) -> String {
    let b = ok(
        w,
        "GET",
        &format!("/api/v1/refs:resolve?refs={key}"),
        None,
        200,
    )
    .await;
    b["items"][0]["state"].as_str().unwrap().to_owned()
}

async fn drain_events(w: &World) {
    for _ in 0..2 {
        wrapt_testkit::events::drain(&w.api.t.app.platform.events, w.api.t.test.db())
            .await
            .unwrap();
    }
}

async fn enqueue(t: &TestApp, kind: &'static str) {
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_outreach::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// `C-1` Acme and the person `P-1` in the CRM.
async fn acme(w: &World) -> (String, String) {
    let company = ok(
        w,
        "POST",
        "/api/v1/companies",
        Some(&json!({"name": "Acme Example", "domains": ["acme.example"]})),
        201,
    )
    .await;
    let person = ok(
        w,
        "POST",
        "/api/v1/people",
        Some(&json!({"full_name": "Ana Example"})),
        201,
    )
    .await;
    (
        company["key"].as_str().unwrap().to_owned(),
        person["key"].as_str().unwrap().to_owned(),
    )
}

/// A body sent from the CRM person `person`.
fn from_person(person: &str) -> Value {
    let mut b = body();
    b["source_ref"] = json!({"kind": "crm_person", "ref": person});
    b
}

/// A draft with its `MD` entity, for Tom.
async fn seed_draft(w: &World) -> (uuid::Uuid, String) {
    let p = &w.api.t.app.platform;
    let cx = Ctx::system("outreach.tests", p.clock.clone());
    wrapt_outreach::testkit::drafts::seed(
        &p.db,
        &p.graph,
        &cx,
        &wrapt_outreach::testkit::drafts::Seed {
            on_behalf_of: TOM.as_uuid(),
            to: &["ana@acme.example"],
            subject: "Hello from the example team",
            body: "Hi Ana, a short note.",
            readers: &[MAYA.as_uuid()],
        },
    )
    .await
    .unwrap()
}

/// The world with one sent mail from a CRM person, one draft, an apply-ledger row, the events
/// delivered (so the consumers recorded their dedupe rows) and a queued job.
async fn seeded() -> (World, String, String) {
    let w = world().await;
    let (company, person) = acme(&w).await;
    let sent = w.send(&w.api.tom, &key(), &from_person(&person)).await;
    assert_eq!(sent.status, 201, "{}", sent.show());
    seed_draft(&w).await;
    sqlx::query(
        "INSERT INTO outreach.apply_ledger (proposal_id, operation, result) \
         VALUES ($1, 'send', '{}'::jsonb)",
    )
    .bind(uuid::Uuid::now_v7())
    .execute(w.api.t.test.admin())
    .await
    .unwrap();
    drain_events(&w).await;
    (w, company, person)
}

// ---- states ------------------------------------------------------------------------------------------

#[tokio::test]
async fn mail_is_unavailable_and_the_other_modules_work_in_every_state_but_enabled() {
    let w = world().await;
    let (_, _) = acme(&w).await;
    let a = agent(&w).await;
    let (_, md) = seed_draft(&w).await;
    ok(&w, "GET", "/api/v1/outreach/messages", None, 200).await;
    ok(&w, "GET", "/api/v1/outreach/drafts", None, 200).await;
    assert!(
        agent_tools(&w, &a)
            .await
            .iter()
            .any(|n| n.starts_with("outreach")),
        "enabled: the mail tools are listed"
    );
    assert_eq!(ref_state(&w, &md).await, "active", "enabled");

    for (i, state) in STATES.into_iter().enumerate() {
        force_state(&w.api.t, PLUGIN, state).await;
        let at = format!("{state:?}");
        // Mail: routes, tools, references.
        for (verb, route) in [
            ("GET", "/api/v1/outreach/messages"),
            ("GET", "/api/v1/outreach/drafts"),
            ("POST", "/api/v1/outreach/messages"),
        ] {
            let b = (verb == "POST").then(body);
            let (status, value) = rest(&w, &w.api.tom, verb, route, b.as_ref()).await;
            assert_eq!(status, 404, "{at} {route}: {value}");
            assert_eq!(value["module_code"], "plugin_unavailable", "{at}: {value}");
        }
        let names = agent_tools(&w, &a).await;
        assert!(
            names.iter().all(|n| !n.starts_with("outreach")),
            "{at}: {names:?}"
        );
        assert_eq!(ref_state(&w, &md).await, "unavailable", "{at}");

        // The others: the CRM, Campaigns, Integrations, the Inbox, the review queue, the shell.
        for route in [
            "/api/v1/campaigns",
            "/api/v1/integrations/connections",
            "/api/v1/inbox/items",
            "/api/v1/inbox/counts",
            "/api/v1/review/proposals",
            "/api/v1/bootstrap",
            "/api/v1/loops",
            "/api/v1/threads",
            "/api/v1/meetings",
        ] {
            ok(&w, "GET", route, None, 200).await;
        }
        let company = json!({"name": format!("Kestrel {i} Example")});
        let c = ok(&w, "POST", "/api/v1/companies", Some(&company), 201).await;
        let ckey = c["key"].as_str().unwrap();
        ok(&w, "GET", &format!("/api/v1/companies/{ckey}"), None, 200).await;
        ok(
            &w,
            "GET",
            &format!("/api/v1/companies/{ckey}/timeline"),
            None,
            200,
        )
        .await;
    }
    // Enabled again: the routes work (the state is only a state).
    force_state(&w.api.t, PLUGIN, PluginState::Enabled).await;
    ok(&w, "GET", "/api/v1/outreach/messages", None, 200).await;
}

// ---- purge -------------------------------------------------------------------------------------------

async fn purge(w: &World) {
    let t = &w.api.t;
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

const MD_LIVE: &str = "SELECT count(*) FROM graph.entity WHERE prefix = 'MD' AND state <> 'purged'";
const MD_ALL: &str = "SELECT count(*) FROM graph.entity WHERE prefix = 'MD'";

#[tokio::test]
async fn a_purge_empties_the_mail_tables_and_the_graph_and_keeps_integrations_and_the_crm_facts() {
    let (w, company, _) = seeded().await;
    let t = &w.api.t;
    enqueue(t, "outreach.sweep").await;
    for table in ["send_request", "draft", "apply_ledger", "processed_event"] {
        assert!(
            count(t, &format!("SELECT count(*) FROM outreach.{table}")).await > 0,
            "outreach.{table} starts with a row"
        );
    }
    assert_eq!(count(t, MD_LIVE).await, 1);
    let connections = count(t, "SELECT count(*) FROM integrations.connection").await;
    let receipts = count(t, "SELECT count(*) FROM integrations.action_receipt").await;
    assert!(connections > 0 && receipts > 0);
    let timeline = count(
        t,
        "SELECT count(*) FROM crm.timeline_item WHERE kind = 'email.sent'",
    )
    .await;
    assert_eq!(
        timeline, 1,
        "the mail fact reached the CRM before the purge"
    );
    let settings = count(t, "SELECT count(*) FROM settings.value").await;

    purge(&w).await;
    for table in MAIL_TABLES {
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM outreach.{table}")).await,
            0,
            "outreach.{table}"
        );
    }
    assert_eq!(
        count(t, MD_LIVE).await,
        0,
        "the entities have no live content"
    );
    assert!(
        count(t, MD_ALL).await > 0,
        "the tombstones and reserved keys stay"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'outreach.%' \
             AND state IN ('available', 'retryable')"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE module = 'outreach' AND feed_seq IS NULL"
        )
        .await,
        0,
        "no unpublished outreach event remains"
    );
    // Integrations' rows, the CRM's timeline and the settings are not Mail's.
    assert_eq!(
        count(t, "SELECT count(*) FROM integrations.connection").await,
        connections
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM integrations.action_receipt").await,
        receipts
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM settings.value").await,
        settings
    );
    // CRM-owned facts stay readable without Mail.
    let items = ok(
        &w,
        "GET",
        &format!("/api/v1/companies/{company}/timeline"),
        None,
        200,
    )
    .await;
    assert!(
        items["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "email.sent"),
        "the CRM timeline keeps the mail_sent fact: {items}"
    );
    n1_check::assert_the_previous_release_starts(&t.test, "outreach").await;
}

#[tokio::test]
async fn a_purge_also_takes_out_the_graph_entity_of_a_draft_that_retention_deleted() {
    let (w, _, _) = seeded().await;
    let t = &w.api.t;
    assert_eq!(count(t, MD_LIVE).await, 1);
    // Retention expiry deletes a closed draft's row (`DELETE FROM outreach.draft ...`) and leaves
    // its graph entity, whose title holds the email subject.
    sqlx::query("DELETE FROM outreach.draft")
        .execute(t.test.admin())
        .await
        .unwrap();
    assert_eq!(count(t, "SELECT count(*) FROM outreach.draft").await, 0);
    assert_eq!(count(t, MD_LIVE).await, 1, "the entity outlives its row");
    purge(&w).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM graph.entity WHERE module = 'outreach' AND state <> 'purged'"
        )
        .await,
        0,
        "no Mail entity keeps content after the purge"
    );
}

#[tokio::test]
async fn a_purge_is_idempotent_and_a_repeat_on_a_purged_plugin_is_refused() {
    let (w, _, _) = seeded().await;
    let t = &w.api.t;
    purge(&w).await;
    // Again, from maintenance: the same handler finds nothing to do.
    purge(&w).await;
    let err = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap_err();
    assert_eq!(err, PluginsError::NotInMaintenance);
}

#[tokio::test]
async fn a_running_job_fails_the_purge_the_fence_stays_set_and_the_retry_succeeds() {
    let (w, _, _) = seeded().await;
    let t = &w.api.t;
    enqueue(t, "outreach.sweep").await;
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = 'outreach.sweep'")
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
    assert!(
        matches!(err, PluginsError::PurgeFailed),
        "a running job fails the purge: {err:?}"
    );
    assert_eq!(count(t, FENCE_SET).await, 1, "the fence stays set");
    assert!(count(t, "SELECT count(*) FROM outreach.send_request").await > 0);
    sqlx::query("UPDATE jobs.job SET state = 'completed' WHERE kind = 'outreach.sweep'")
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
    assert_eq!(
        count(t, "SELECT count(*) FROM outreach.send_request").await,
        0
    );
}

#[tokio::test]
async fn a_legal_hold_on_a_send_requests_source_stops_the_purge_and_deletes_nothing() {
    let (w, company, _) = seeded().await;
    let t = &w.api.t;
    // The send request was written from a CRM person; it has no `MD` entity, so the generic
    // held-entity count does not see it. Hold the source entity.
    let source: uuid::Uuid = sqlx::query_scalar(
        "SELECT visibility_entity_id FROM outreach.send_request WHERE visibility_entity_id IS NOT NULL",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    let _ = company;
    sqlx::query(
        "INSERT INTO privacy.legal_hold (id, entity_id, entity_ref, reason, placed_by, placed_at) \
         VALUES ($1, $2, 'P-1', 'a fictional dispute', $3, now())",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(source)
    .bind(MAYA.as_uuid())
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
    assert!(
        matches!(
            err,
            PluginsError::PurgeFailed | PluginsError::PurgeBlocked(_)
        ),
        "a held source stops the purge: {err:?}"
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM outreach.send_request").await,
        1,
        "nothing was deleted"
    );
    assert_eq!(count(t, MD_LIVE).await, 1, "no entity was purged");
    sqlx::query("UPDATE privacy.legal_hold SET released_at = now(), released_by = $1, release_reason = 'done'")
        .bind(MAYA.as_uuid())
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

#[tokio::test]
async fn a_parked_mail_log_delivery_stops_the_purge_until_it_is_resolved() {
    let (w, _, _) = seeded().await;
    let t = &w.api.t;
    // The consumer is at the head (the default Park policy advanced its cursor past a failed
    // delivery); the delivery of the email fact is parked, unresolved.
    let (event, seq): (uuid::Uuid, i64) = sqlx::query_as(
        "SELECT id, feed_seq FROM events.outbox \
         WHERE type = 'integrations.action.executed' AND payload ->> 'kind' = 'email'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO events.dead_letter (id, consumer, event_id, feed_seq, reason, error, attempts) \
         VALUES ($1, 'outreach.mail_log', $2, $3, 'failed', 'the CRM was down', 3)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(event)
    .bind(seq)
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
    assert!(
        matches!(
            err,
            PluginsError::PurgeFailed | PluginsError::PurgeBlocked(_)
        ),
        "a parked delivery stops the purge: {err:?}"
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM outreach.send_request").await,
        1,
        "nothing was deleted"
    );
    sqlx::query("UPDATE events.dead_letter SET resolved_at = now()")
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

// ---- the fence ---------------------------------------------------------------------------------------

/// Sets or clears the purge fence directly (the plugin stays enabled: the fence alone must keep
/// the writes out, across processes and whatever the gate says).
async fn set_fence(t: &TestApp, on: bool) {
    sqlx::query(if on {
        "UPDATE outreach.purge_fence SET purging_since = now()"
    } else {
        "UPDATE outreach.purge_fence SET purging_since = NULL"
    })
    .execute(t.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_fenced_send_and_a_fenced_draft_are_refused_and_write_nothing() {
    let w = world().await;
    let t = &w.api.t;
    let (_, person) = acme(&w).await;
    let a = agent(&w).await;
    set_fence(t, true).await;
    let sent = w.send(&w.api.tom, &key(), &from_person(&person)).await;
    assert_eq!(sent.status, 503, "{}", sent.show());
    assert!(w.fake.sent_messages().is_empty(), "no mail left");
    assert_eq!(w.rows().await, 0);
    let drafted = call_tool(
        &w,
        &a,
        "outreach_draft",
        json!({"to": ["ana@acme.example"], "subject": "Hi", "body_md": "Hello",
               "idempotency_key": "fenced-1"}),
    )
    .await;
    assert_eq!(drafted["result"]["isError"], true, "{drafted}");
    assert_eq!(count(t, "SELECT count(*) FROM outreach.draft").await, 0);
    assert_eq!(count(t, MD_ALL).await, 0, "no entity was registered");
    // Reads work (they are not fenced); after the fence clears the writes work again.
    ok(&w, "GET", "/api/v1/outreach/messages", None, 200).await;
    set_fence(t, false).await;
    assert_eq!(
        w.send(&w.api.tom, &key(), &from_person(&person))
            .await
            .status,
        201
    );
}

#[tokio::test]
async fn a_fenced_sweep_changes_nothing() {
    let (w, _, _) = seeded().await;
    let t = &w.api.t;
    // A stale `sending` claim the sweeper would settle.
    sqlx::query(
        "UPDATE outreach.send_request SET status = 'sending', updated_at = now() - interval '1 hour', \
         created_at = now() - interval '1 hour'",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    set_fence(t, true).await;
    enqueue(t, "outreach.sweep").await;
    let _ = wrapt_testkit::jobs::drain_until_idle(
        &t.app.jobs,
        t.test.db(),
        wrapt_testkit::jobs::DrainOptions::new(),
    )
    .await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM outreach.send_request WHERE status = 'sending'"
        )
        .await,
        1,
        "the fenced sweep wrote nothing"
    );
}

#[tokio::test]
async fn a_fenced_mail_log_delivery_is_deferred_and_applies_once_the_fence_is_cleared() {
    let w = world().await;
    let t = &w.api.t;
    let (company, person) = acme(&w).await;
    set_fence(t, false).await;
    assert_eq!(
        w.send(&w.api.tom, &key(), &from_person(&person))
            .await
            .status,
        201
    );
    set_fence(t, true).await;
    for round in 0..6 {
        let report = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
            .await
            .unwrap();
        assert!(
            report.parked.values().all(|n| *n == 0),
            "{round}: nothing is parked: {report:?}"
        );
    }
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM crm.timeline_item WHERE kind = 'email.sent'"
        )
        .await,
        0,
        "nothing was logged under the fence"
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM outreach.processed_event").await,
        0,
        "the event is not recorded as processed"
    );
    set_fence(t, false).await;
    drain_events(&w).await;
    let items = ok(
        &w,
        "GET",
        &format!("/api/v1/companies/{company}/timeline"),
        None,
        200,
    )
    .await;
    assert_eq!(
        items["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["kind"] == "email.sent")
            .count(),
        1,
        "the fact was not lost: {items}"
    );
}

#[tokio::test]
async fn a_failed_purge_then_enable_clears_the_fence() {
    let (w, _, _) = seeded().await;
    let t = &w.api.t;
    enqueue(t, "outreach.sweep").await;
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = 'outreach.sweep'")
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
    while !gate.module_enabled(MODULE) && waited < 100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled(MODULE), "the gate opened");
    assert_eq!(count(t, FENCE_SET).await, 0, "enable clears the fence");
    ok(&w, "GET", "/api/v1/outreach/messages", None, 200).await;
}

#[tokio::test]
async fn a_paused_enable_does_not_reopen_the_gate_or_clear_the_fence_after_a_remove_and_a_purge() {
    use tokio::sync::Notify;
    let (w, _, _) = seeded().await;
    let t = &w.api.t;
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
    assert!(!gate.module_enabled(MODULE), "the gate stays closed");
    assert_eq!(
        count(t, FENCE_SET).await,
        1,
        "the stale enable did not clear the purge fence"
    );
}

#[tokio::test]
async fn a_purge_waits_for_a_send_held_in_the_provider_call_and_nothing_is_written_after_it() {
    let w = Arc::new(world().await);
    let t = &w.api.t;
    let (_, person) = acme(&w).await;
    // Hold the receipts table: the provider call stops inside Integrations' receipt write, after
    // Mail's claim committed and while Mail holds the fence.
    let mut holder = t.test.admin().begin().await.unwrap();
    sqlx::query("LOCK TABLE integrations.action_receipt IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let sender = {
        let w = w.clone();
        let b = from_person(&person);
        tokio::spawn(async move { w.send(&w.api.tom, &key(), &b).await.status })
    };
    let mut blocked = 0;
    for _ in 0..100 {
        blocked = count(
            t,
            "SELECT count(*) FROM pg_stat_activity \
             WHERE wait_event_type = 'Lock' AND query LIKE '%action_receipt%' \
               AND query NOT LIKE '%pg_stat_activity%'",
        )
        .await;
        if blocked > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(blocked > 0, "the send reached the provider call");

    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let plugins = t.app.platform.plugins.clone();
    let cx = admin(t);
    let purge = tokio::spawn(async move { plugins.purge(&cx, PLUGIN, PLUGIN).await });
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert!(!purge.is_finished(), "the purge waits for the held send");

    holder.commit().await.unwrap();
    let status = tokio::time::timeout(std::time::Duration::from_secs(30), sender)
        .await
        .expect("the send finished")
        .unwrap();
    assert_eq!(status, 201, "the admitted send completed");
    // The purge went on once the send was recorded; the sent mail's log fact is not delivered
    // yet, so the settle step (0b) stops it before anything is deleted.
    let first = tokio::time::timeout(std::time::Duration::from_secs(60), purge)
        .await
        .expect("the purge finished once the send ended")
        .unwrap();
    assert_eq!(first.unwrap_err(), PluginsError::PurgeFailed);
    assert_eq!(count(t, FENCE_SET).await, 1, "the fence stays set");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM outreach.send_request WHERE status = 'sent'"
        )
        .await,
        1,
        "the admitted send was recorded inside the hold"
    );
    // Delivered (Mail is enabled for the delivery), then the purge goes through.
    enable_mail(t).await;
    drain_events(&w).await;
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(
        count(t, "SELECT count(*) FROM outreach.send_request").await,
        0
    );
}

#[tokio::test]
async fn the_fence_hold_outlives_the_idle_in_transaction_timeout() {
    // A send held in the provider call for longer than the session's idle-in-transaction timeout
    // keeps the fence row locked: a purge cannot take it.
    let w = Arc::new(world().await);
    let t = &w.api.t;
    let (_, person) = acme(&w).await;
    // Every new session of this database ends after one idle second in a transaction; the
    // sessions that exist already are closed, so the app's pool reconnects under the setting.
    let name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "ALTER DATABASE \"{name}\" SET idle_in_transaction_session_timeout = '1s'"
    )))
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE datname = current_database() AND pid <> pg_backend_pid()",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    // Proof that the setup took effect: a fresh session in a transaction is ended after a second.
    {
        use sqlx::Connection;
        let mut probe = sqlx::PgConnection::connect_with(&t.test.connect_options())
            .await
            .unwrap();
        let seen: String = sqlx::query_scalar("SHOW idle_in_transaction_session_timeout")
            .fetch_one(&mut probe)
            .await
            .unwrap();
        assert_eq!(seen, "1s", "the timeout is in force for new sessions");
        sqlx::query("BEGIN").execute(&mut probe).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
        assert!(
            sqlx::query("SELECT 1").execute(&mut probe).await.is_err(),
            "an idle transaction does not outlive the timeout"
        );
    }
    let mut holder = t.test.admin().begin().await.unwrap();
    // The test's own blocker is exempt from the timeout it set for the sessions of the app.
    sqlx::query("SET LOCAL idle_in_transaction_session_timeout = 0")
        .execute(&mut *holder)
        .await
        .unwrap();
    sqlx::query("LOCK TABLE integrations.action_receipt IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let sender = {
        let w = w.clone();
        let b = from_person(&person);
        tokio::spawn(async move { w.send(&w.api.tom, &key(), &b).await.status })
    };
    tokio::time::sleep(std::time::Duration::from_millis(3000)).await;
    let taken = sqlx::query("SELECT 1 FROM outreach.purge_fence WHERE id FOR UPDATE NOWAIT")
        .execute(t.test.admin())
        .await;
    let error = taken.expect_err("the held send still holds the fence row after the idle timeout");
    assert_eq!(
        error
            .as_database_error()
            .and_then(|e| e.code().map(|c| c.to_string()))
            .as_deref(),
        Some("55P03"),
        "the row is locked (not a missing table): {error}"
    );
    holder.commit().await.unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(30), sender)
        .await
        .expect("the send finished");
}

// ---- privacy under the fence --------------------------------------------------------------------------

#[tokio::test]
async fn erasure_still_works_under_the_fence() {
    use wrapt_privacy_api::{
        EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
    };
    let (w, _, _) = seeded().await;
    let t = &w.api.t;
    assert_eq!(
        count(
            t,
            &format!(
                "SELECT count(*) FROM outreach.send_request WHERE sender_user_id = '{}'",
                TOM.as_uuid()
            )
        )
        .await,
        1
    );
    set_fence(t, true).await;
    let cx = PrivacyCtx::system(MODULE, t.clock.clone(), LegalHolds::default(), None);
    let handler = wrapt_outreach::OutreachPrivacy::new(t.app.platform.db.clone());
    let mut subject = SubjectIdentifiers::new(SubjectKind::Staff);
    subject.user_ids = vec![TOM.as_uuid()];
    handler
        .erase(&cx, &subject.normalized(), EraseMode::Pseudonymize)
        .await
        .expect("erasure is exempt from the fence");
    assert_eq!(
        count(
            t,
            &format!(
                "SELECT count(*) FROM outreach.send_request WHERE sender_user_id = '{}'",
                TOM.as_uuid()
            )
        )
        .await,
        0,
        "the subject's rows were erased under the fence"
    );
}

async fn fence_time(t: &TestApp) -> wrapt_core::Timestamp {
    sqlx::query_scalar("SELECT purging_since FROM outreach.purge_fence")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_second_purge_attempt_restamps_the_fence_and_a_stale_enable_cannot_clear_it() {
    let (w, _, _) = seeded().await;
    let t = &w.api.t;
    enqueue(t, "outreach.sweep").await;
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = 'outreach.sweep'")
        .execute(t.test.admin())
        .await
        .unwrap();
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let attempt = || async {
        t.app
            .platform
            .plugins
            .purge(&admin(t), PLUGIN, PLUGIN)
            .await
            .unwrap_err()
    };
    assert!(matches!(attempt().await, PluginsError::PurgeFailed));
    let t1 = fence_time(t).await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(matches!(attempt().await, PluginsError::PurgeFailed));
    let t2 = fence_time(t).await;
    assert!(
        t2.as_jiff() > t1.as_jiff(),
        "a retried purge advances the fence time"
    );
    let db = &t.app.platform.db;
    let cx = admin(t);
    let between =
        wrapt_core::Timestamp::from_jiff(t1.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_outreach::clear_purge_fence_before(db, &cx, between)
        .await
        .unwrap();
    assert_eq!(
        count(t, FENCE_SET).await,
        1,
        "a stale enable leaves the restamped fence set"
    );
    let after =
        wrapt_core::Timestamp::from_jiff(t2.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_outreach::clear_purge_fence_before(db, &cx, after)
        .await
        .unwrap();
    assert_eq!(count(t, FENCE_SET).await, 0);
}
