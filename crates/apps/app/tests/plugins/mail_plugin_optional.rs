//! Mail's optional neighbours through the composed app (PL7 Mail plan, tests of task M2): with the
//! CRM, Campaigns or Meetings not enabled, Mail keeps working for every source that does not need
//! them, refuses the ones that do with 503 and the typed reason, and writes nothing; the durable
//! work that needs a neighbour waits and finishes once it is enabled; a pending `outreach.send`
//! proposal waits while Mail is off. Gmail is the fake on loopback. Needs
//! `WRAPT_TEST_DATABASE_URL`.
//!
//! These tests fail until the optional handles of task M2 are built (they need the CRM lane's
//! `crm` optional edge and `outreach.mail_log` in `CONSUMER_NEEDS`, PR 335).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    dead_code
)]

use crate::client;
use crate::support;

use serde_json::{Value, json};
use support::integrations::Session;
use support::{MAYA, TOM, TestApp};
use uuid::Uuid;
use wrapt_plugins_api::PluginState;

use client::{World, body, key, world};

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

async fn create(w: &World, uri: &str, b: Value) -> Value {
    let (status, value, _) = w
        .api
        .call_with(Some(&w.api.maya), "POST", uri, Some(&b), &[])
        .await;
    assert_eq!(status, 201, "{uri}: {value}");
    value
}

/// `C-1` Acme and the person `P-1`.
async fn acme(w: &World) -> (String, String) {
    let company = create(
        w,
        "/api/v1/companies",
        json!({"name": "Acme Example", "domains": ["acme.example"]}),
    )
    .await;
    let person = create(w, "/api/v1/people", json!({"full_name": "Ana Example"})).await;
    (
        company["key"].as_str().unwrap().to_owned(),
        person["key"].as_str().unwrap().to_owned(),
    )
}

fn from(kind: &str, reference: &str) -> Value {
    let mut b = body();
    b["source_ref"] = json!({"kind": kind, "ref": reference});
    b
}

async fn drain(w: &World) {
    for _ in 0..2 {
        wrapt_testkit::events::drain(&w.api.t.app.platform.events, w.api.t.test.db())
            .await
            .unwrap();
    }
}

async fn email_items(w: &World, company: &str) -> usize {
    let (status, _, value) = w
        .api
        .call(
            Some(&w.api.maya),
            "GET",
            &format!("/api/v1/companies/{company}/timeline"),
            None,
        )
        .await;
    assert_eq!(status, 200, "{value}");
    value["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == "email.sent")
        .count()
}

#[tokio::test]
async fn with_the_crm_off_a_crm_sourced_mail_is_refused_typed_and_writes_nothing() {
    let w = world().await;
    let (_, person) = acme(&w).await;
    force_state(&w.api.t, "crm", PluginState::Disabled).await;
    for (kind, reference) in [("crm_person", person.as_str()), ("crm_company", "C-1")] {
        let r = w.send(&w.api.tom, &key(), &from(kind, reference)).await;
        assert_eq!(r.status, 503, "{kind}: {}", r.show());
        assert_eq!(r.reason(), "crm_unavailable", "{kind}: {}", r.show());
    }
    assert_eq!(w.rows().await, 0, "no claim was written");
    assert!(w.fake.sent_messages().is_empty(), "no mail left");
    // A send with no CRM source, and the reads, keep working.
    let r = w.send(&w.api.tom, &key(), &body()).await;
    assert_eq!(r.status, 201, "{}", r.show());
    let list = w.get(&w.api.tom, client::MESSAGES, client::MESSAGES).await;
    assert_eq!(list.status, 200, "{}", list.show());
}

/// Makes the Directory serve: the CRM's rows copied and a full drift run clean (the gate opens).
async fn directory_serves(t: &TestApp) {
    let system = wrapt_core::Ctx::system("test", t.clock.clone());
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

#[tokio::test]
async fn mail_lookup_without_directory() {
    let w = world().await;
    let t = &w.api.t;
    let (_, person) = acme(&w).await;
    let system = wrapt_core::Ctx::system("test", t.clock.clone());
    // The Directory is enabled but does not serve (no back-fill) and the CRM is on: the CRM
    // answers.
    let gate = wrapt_app::modules::directory::gate(&t.app.platform);
    assert!(!gate.serves(&system).await);
    let r = w
        .send(&w.api.tom, &key(), &from("crm_person", &person))
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    // The Directory is disabled, which takes the CRM down with it: a CRM-sourced mail answers the
    // typed `crm_unavailable` and a mail that is not CRM-sourced still goes.
    let sent = w.rows().await;
    force_state(t, "directory", PluginState::Disabled).await;
    force_state(t, "crm", PluginState::Disabled).await;
    for (kind, reference) in [("crm_person", person.as_str()), ("crm_company", "C-1")] {
        let r = w.send(&w.api.tom, &key(), &from(kind, reference)).await;
        assert_eq!(r.status, 503, "{kind}: {}", r.show());
        assert_eq!(r.reason(), "crm_unavailable", "{kind}: {}", r.show());
    }
    assert_eq!(w.rows().await, sent, "no claim was written");
    let r = w.send(&w.api.tom, &key(), &body()).await;
    assert_eq!(r.status, 201, "{}", r.show());
}

#[tokio::test]
async fn mail_lookup_with_crm_off() {
    let w = world().await;
    let t = &w.api.t;
    let (_, person) = acme(&w).await;
    force_state(t, "crm", PluginState::Disabled).await;
    directory_serves(t).await;
    // The Directory serves: a draft from a known CRM person and from a known company passes the
    // source check.
    for (kind, reference) in [("crm_person", person.as_str()), ("crm_company", "C-1")] {
        let r = w.send(&w.api.tom, &key(), &from(kind, reference)).await;
        assert_eq!(r.status, 201, "{kind}: {}", r.show());
    }
    // An unknown key is still not found.
    let r = w
        .send(&w.api.tom, &key(), &from("crm_person", "P-99"))
        .await;
    assert_eq!(r.status, 404, "{}", r.show());
    // The mail log is a CRM write: held while the CRM is off.
    drain(&w).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM outreach.processed_event WHERE consumer = 'outreach.mail_log'"
        )
        .await,
        0,
        "the consumer is held"
    );
}

#[tokio::test]
async fn with_the_crm_off_the_mail_log_is_held_with_its_cursor_and_applies_after_enable() {
    let w = world().await;
    let t = &w.api.t;
    let (company, person) = acme(&w).await;
    assert_eq!(
        w.send(&w.api.tom, &key(), &from("crm_person", &person))
            .await
            .status,
        201
    );
    force_state(t, "crm", PluginState::Disabled).await;
    drain(&w).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM outreach.processed_event WHERE consumer = 'outreach.mail_log'"
        )
        .await,
        0,
        "the consumer is held: nothing was recorded"
    );
    force_state(t, "crm", PluginState::Enabled).await;
    drain(&w).await;
    assert_eq!(email_items(&w, &company).await, 1, "the held fact applied");
}

#[tokio::test]
async fn with_campaigns_off_a_partner_source_is_unavailable_and_the_partner_leg_waits() {
    let w = world().await;
    let t = &w.api.t;
    let (_, person) = acme(&w).await;
    let campaign = create(
        &w,
        "/api/v1/campaigns",
        json!({"name": "Podcast tour", "type": "pr"}),
    )
    .await;
    let campaign = campaign["key"].as_str().unwrap().to_owned();
    let partner = create(
        &w,
        &format!("/api/v1/campaigns/{campaign}/partners"),
        json!({"person_key": person, "outlet": "Fictional Blog"}),
    )
    .await;
    let partner_id = partner["id"].as_str().unwrap().to_owned();
    // The control: a partner source works while Campaigns is enabled.
    let sent = w
        .send(&w.api.tom, &key(), &from("campaign_partner", &partner_id))
        .await;
    assert_eq!(sent.status, 201, "{}", sent.show());
    force_state(t, "campaigns", PluginState::Disabled).await;
    let r = w
        .send(&w.api.tom, &key(), &from("campaign_partner", &partner_id))
        .await;
    assert_eq!(r.status, 503, "{}", r.show());
    // The partner history leg of the first mail waits (no attempt burned) and applies after enable.
    drain(&w).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM campaigns.partner_event WHERE kind = 'mail_sent'"
        )
        .await,
        0
    );
    force_state(t, "campaigns", PluginState::Enabled).await;
    drain(&w).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM campaigns.partner_event WHERE kind = 'mail_sent'"
        )
        .await,
        1,
        "the deferred partner fact applied once Campaigns was enabled"
    );
}

#[tokio::test]
async fn with_meetings_off_a_meeting_source_is_unavailable() {
    let w = world().await;
    force_state(&w.api.t, "meetings", PluginState::Disabled).await;
    let r = w.send(&w.api.tom, &key(), &from("meeting", "M-1")).await;
    assert_eq!(r.status, 503, "{}", r.show());
    assert_eq!(w.rows().await, 0);
}

// ---- a pending proposal while Mail is off -------------------------------------------------------------

const PROPOSALS: &str = "/api/v1/review/proposals";

async fn file_proposal(w: &World, owner: &Session) -> (String, i64) {
    file_proposal_from(w, owner, Value::Null).await
}

async fn file_proposal_from(w: &World, owner: &Session, source_ref: Value) -> (String, i64) {
    let p = &w.api.t.app.platform;
    let cx = wrapt_core::Ctx::system("outreach.tests", p.clock.clone());
    let (draft, md) = wrapt_outreach::testkit::drafts::seed(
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
    .unwrap();
    let b = json!({
        "kind": "outreach.send",
        "target_ref": md,
        "payload": {
            "to": ["ana@acme.example"], "cc": [],
            "subject": "Hello from the example team",
            "text": "Hi Ana, a short note.",
            "source_ref": source_ref, "subject_refs": [],
            "on_behalf_of": TOM.as_uuid(),
        },
        "rationale_md": "A short introduction.",
        "reviewers": [TOM.as_uuid()],
        "idempotency_key": Uuid::now_v7().to_string(),
    });
    let (status, value, _) = w
        .api
        .call_with(Some(owner), "POST", PROPOSALS, Some(&b), &[])
        .await;
    assert_eq!(status, 201, "{value}");
    let key = value["key"].as_str().unwrap().to_owned();
    wrapt_outreach::testkit::drafts::set_proposal(&p.db, &cx, draft, &key)
        .await
        .unwrap();
    (key, value["version"].as_i64().unwrap())
}

async fn approve(w: &World, key: &str, version: i64) -> (u16, Value) {
    let tag = format!("\"{version}\"");
    let (status, value, _) = w
        .api
        .call_with(
            Some(&w.api.tom),
            "POST",
            &format!("{PROPOSALS}/{key}:approve"),
            Some(&json!({})),
            &[("If-Match", tag.as_str())],
        )
        .await;
    (status, value)
}

#[tokio::test]
async fn a_pending_send_proposal_waits_while_mail_is_off_sends_nothing_and_applies_after_enable() {
    let w = world().await;
    let t = &w.api.t;
    let (key_, version) = file_proposal(&w, &w.api.tom).await;
    force_state(t, "mail", PluginState::Disabled).await;
    let (status, value) = approve(&w, &key_, version).await;
    assert!(status >= 400, "the approval is refused: {status} {value}");
    assert!(w.fake.sent_messages().is_empty(), "nothing was sent");
    assert_eq!(
        count(t, "SELECT count(*) FROM outreach.apply_ledger").await,
        0
    );
    force_state(t, "mail", PluginState::Enabled).await;
    // The proposal is still pending (the refusal changed nothing); its current version approves.
    let (_, _, current) = w
        .api
        .call(
            Some(&w.api.tom),
            "GET",
            &format!("{PROPOSALS}/{key_}"),
            None,
        )
        .await;
    assert_eq!(current["state"], "pending", "{current}");
    let version = current["version"].as_i64().unwrap();
    let (status, value) = approve(&w, &key_, version).await;
    assert_eq!(status, 200, "{value}");
    assert_eq!(w.fake.sent_messages().len(), 1);
}

#[tokio::test]
async fn a_purge_waits_for_a_deferred_mail_log_and_the_crm_timeline_keeps_the_entry() {
    use wrapt_plugins_api::{PluginsError, PluginsService};
    let w = world().await;
    let t = &w.api.t;
    let (company, person) = acme(&w).await;
    assert_eq!(
        w.send(&w.api.tom, &key(), &from("crm_person", &person))
            .await
            .status,
        201
    );
    // The CRM is off: the log fact is held (cursor kept), so the purge stops before it deletes
    // the claim the fact is read from.
    force_state(t, "crm", PluginState::Disabled).await;
    drain(&w).await;
    force_state(t, "mail", PluginState::Maintenance).await;
    let cx = support::session_cx(t, MAYA, wrapt_core::principal::Role::Admin, 0);
    let err = t
        .app
        .platform
        .plugins
        .purge(&cx, "mail", "mail")
        .await
        .unwrap_err();
    assert_eq!(err, PluginsError::PurgeFailed);
    assert_eq!(w.rows().await, 1, "nothing was deleted");
    // The CRM and Mail are enabled again: the fact is delivered, and the purge succeeds.
    force_state(t, "crm", PluginState::Enabled).await;
    let cx2 = cx.clone();
    t.app.platform.plugins.enable(&cx2, "mail").await.unwrap();
    let gate = &t.app.platform.plugin_gate;
    for _ in 0..100 {
        if gate.module_enabled("outreach") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    drain(&w).await;
    assert_eq!(email_items(&w, &company).await, 1);
    force_state(t, "mail", PluginState::Maintenance).await;
    let view = t
        .app
        .platform
        .plugins
        .purge(&cx, "mail", "mail")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(w.rows().await, 0);
    assert_eq!(
        email_items(&w, &company).await,
        1,
        "the CRM timeline keeps the entry"
    );
}

#[tokio::test]
async fn with_the_crm_off_approving_a_crm_sourced_send_leaves_the_proposal_pending_and_burns_no_attempt()
 {
    let w = world().await;
    let t = &w.api.t;
    let (_, person) = acme(&w).await;
    let (key_, version) =
        file_proposal_from(&w, &w.api.tom, json!({"kind": "crm_person", "ref": person})).await;
    force_state(t, "crm", PluginState::Disabled).await;
    let (status, value) = approve(&w, &key_, version).await;
    assert!(status >= 400, "the approval is declined: {status} {value}");
    assert!(w.fake.sent_messages().is_empty(), "nothing was sent");
    assert_eq!(
        count(t, "SELECT count(*) FROM outreach.apply_ledger").await,
        0,
        "no attempt was recorded"
    );
    let (_, _, current) = w
        .api
        .call(
            Some(&w.api.tom),
            "GET",
            &format!("{PROPOSALS}/{key_}"),
            None,
        )
        .await;
    assert_eq!(current["state"], "pending", "{current}");
    assert_eq!(current["version"].as_i64(), Some(version), "unchanged");
    // The CRM is back: the same proposal approves and sends.
    force_state(t, "crm", PluginState::Enabled).await;
    let (status, value) = approve(&w, &key_, version).await;
    assert_eq!(status, 200, "{value}");
    assert_eq!(w.fake.sent_messages().len(), 1);
}
