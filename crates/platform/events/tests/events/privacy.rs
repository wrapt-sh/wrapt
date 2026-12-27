//! The events and audit privacy functions (SV7 G4): outbox and activity redaction, the activity
//! export, and the audit network trim on the DDL pool. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::{E1, E2, ctx, ok, role_denied};
use uuid::Uuid;
use wrapt_core::privacy::{Done, DoneKind};
use wrapt_core::time::Timestamp;
use wrapt_events::{AUDIT_SCHEMA, audit_privacy, privacy};
use wrapt_testkit::TestDb;

const EMAIL: &str = "rowan.vale@wrapt.example";
const USER_A: &str = "00000000-0000-7000-8000-0000000000a1";
const USER_B: &str = "00000000-0000-7000-8000-0000000000b2";

fn redact_text(s: &str) -> Option<String> {
    s.contains(EMAIL).then(|| s.replace(EMAIL, "[erased]"))
}

fn redact_json(v: &mut Value) -> bool {
    match v {
        Value::String(s) => redact_text(s).is_some_and(|n| {
            *s = n;
            true
        }),
        Value::Array(a) => a.iter_mut().fold(false, |c, x| redact_json(x) | c),
        Value::Object(o) => o.values_mut().fold(false, |c, x| redact_json(x) | c),
        _ => false,
    }
}

fn patterns() -> Vec<String> {
    vec![format!("%{EMAIL}%")]
}

fn sum(done: &[Done], store: &str, kind: DoneKind) -> u64 {
    done.iter()
        .filter(|d| d.store == store && d.kind == kind)
        .map(|d| d.count)
        .sum()
}

async fn outbox(test: &TestDb, id: &str, payload: &str, facets: &str) {
    ok(
        test.admin(),
        &format!(
            "INSERT INTO events.outbox (id, occurred_at, type, schema_version, module, actor, \
             subject_ref, subject_id, payload, facets, acl, correlation_id) VALUES ('{id}', now(), \
             'widgets.widget.created', 1, 'widgets', '{{}}', 'WG-1', '{E1}', '{payload}', \
             '{facets}', '{{}}', '{E2}')"
        ),
    )
    .await;
}

async fn activity(test: &TestDb, summary: &str, data: &str, actor: &str) {
    let id = Uuid::now_v7();
    ok(
        test.admin(),
        &format!(
            "INSERT INTO events.activity (id, event_id, occurred_at, subject_id, subject_ref, actor, \
             actor_user_id, kind, data, summary, visibility, acl_principals) VALUES ('{id}', '{}', now(), \
             '{E1}', 'WG-1', '{{}}', '{actor}', 'widgets.widget.created', '{data}', '{summary}', 'org', '{{}}')",
            Uuid::now_v7()
        ),
    )
    .await;
}

#[tokio::test]
async fn outbox_and_activity_are_redacted_and_other_rows_are_left_alone() {
    let test = TestDb::new().await.unwrap();
    let cx = ctx();
    let (o1, o2) = (
        "00000000-0000-7000-8000-0000000000c1",
        "00000000-0000-7000-8000-0000000000c2",
    );
    outbox(
        &test,
        o1,
        &format!(r#"{{"title":"Call {EMAIL} back","n":3}}"#),
        &format!(r#"{{"who":"{EMAIL}"}}"#),
    )
    .await;
    outbox(&test, o2, r#"{"title":"Other"}"#, "null").await;
    activity(
        &test,
        &format!("{EMAIL} created a widget"),
        &format!(r#"{{"by":"{EMAIL}"}}"#),
        USER_A,
    )
    .await;
    activity(&test, "Someone else did it", "{}", USER_B).await;

    let found = privacy::find(test.db(), &cx, &patterns(), &[USER_A.parse().unwrap()])
        .await
        .unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "events.outbox" && f.relation == "text" && f.count == 1)
    );
    assert!(
        found
            .iter()
            .any(|f| f.store == "events.activity" && f.relation == "text" && f.count == 1)
    );
    assert!(
        found
            .iter()
            .any(|f| f.store == "events.activity" && f.relation == "actor" && f.count == 1)
    );

    let done = privacy::erase(test.db(), &cx, &patterns(), &redact_text, &redact_json)
        .await
        .unwrap();
    assert_eq!(sum(&done, "events.outbox", DoneKind::Redacted), 1);
    assert_eq!(sum(&done, "events.activity", DoneKind::Redacted), 1);

    let (payload, facets): (Value, Option<Value>) =
        sqlx::query_as("SELECT payload, facets FROM events.outbox WHERE id = $1")
            .bind(o1.parse::<Uuid>().unwrap())
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(payload, json!({"title": "Call [erased] back", "n": 3}));
    assert_eq!(facets, Some(json!({"who": "[erased]"})));
    let other: Value = sqlx::query_scalar("SELECT payload FROM events.outbox WHERE id = $1")
        .bind(o2.parse::<Uuid>().unwrap())
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(other, json!({"title": "Other"}));
    let summaries: Vec<String> =
        sqlx::query_scalar("SELECT summary FROM events.activity ORDER BY summary")
            .fetch_all(test.admin())
            .await
            .unwrap();
    assert_eq!(
        summaries,
        ["[erased] created a widget", "Someone else did it"]
    );
    let data: Value =
        sqlx::query_scalar("SELECT data FROM events.activity WHERE actor_user_id = $1")
            .bind(USER_A.parse::<Uuid>().unwrap())
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(data, json!({"by": "[erased]"}));

    let again = privacy::erase(test.db(), &cx, &patterns(), &redact_text, &redact_json)
        .await
        .unwrap();
    assert_eq!(again.iter().map(|d| d.count).sum::<u64>(), 0);
}

#[tokio::test]
async fn the_activity_export_carries_the_row_acl() {
    let test = TestDb::new().await.unwrap();
    activity(&test, "Rowan did a thing", "{}", USER_A).await;
    activity(&test, "Not theirs", "{}", USER_B).await;
    let sections = privacy::export(test.db(), &ctx(), &[USER_A.parse().unwrap()])
        .await
        .unwrap();
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].rows.len(), 1);
    let row = &sections[0].rows[0];
    assert_eq!(row.data["summary"], "Rowan did a thing");
    let acl = row.access.as_ref().unwrap();
    assert!(!acl.restricted);
}

async fn audit_with_network(test: &TestDb, table: &str, id: &str, at: &str, actor: &str) {
    ok(
        test.admin(),
        &format!(
            "INSERT INTO {table} (id, occurred_at, category, action, actor, actor_user_id, outcome, ip, user_agent) \
             VALUES ('{id}', '{at}', 'security', 'sign_in', '{{}}', '{actor}', 'success', '203.0.113.9', 'Fictional/1.0')"
        ),
    )
    .await;
}

async fn network(test: &TestDb, table: &str, id: &str) -> (Option<String>, Option<String>) {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT host(ip), user_agent FROM {table} WHERE id = $1"
    )))
    .bind(id.parse::<Uuid>().unwrap())
    .fetch_one(test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn audit_trim_touches_only_old_rows_and_the_audit_role_still_cannot_update() {
    let test = TestDb::new().await.unwrap();
    let (old, new, call) = (
        "00000000-0000-7000-8000-0000000000d1",
        "00000000-0000-7000-8000-0000000000d2",
        "00000000-0000-7000-8000-0000000000d3",
    );
    audit_with_network(&test, "audit.entry", old, "2026-01-01T00:00:00Z", USER_A).await;
    audit_with_network(&test, "audit.entry", new, "2026-06-01T00:00:00Z", USER_A).await;
    audit_with_network(
        &test,
        "audit.agent_call",
        call,
        "2026-01-01T00:00:00Z",
        USER_B,
    )
    .await;

    let cutoff: Timestamp = "2026-03-01T00:00:00Z".parse().unwrap();
    let (entries, calls) = audit_privacy::trim_network(test.admin(), cutoff)
        .await
        .unwrap();
    assert_eq!((entries, calls), (1, 1));
    assert_eq!(network(&test, "audit.entry", old).await, (None, None));
    assert_eq!(network(&test, "audit.agent_call", call).await, (None, None));
    assert_eq!(
        network(&test, "audit.entry", new).await,
        (
            Some("203.0.113.9".to_owned()),
            Some("Fictional/1.0".to_owned())
        )
    );
    // The append-only role is unchanged.
    role_denied(&test, &AUDIT_SCHEMA, "UPDATE audit.entry SET ip = NULL").await;
    role_denied(&test, &AUDIT_SCHEMA, "DELETE FROM audit.entry").await;
}

#[tokio::test]
async fn audit_erase_nulls_the_subjects_network_data_and_keeps_every_row() {
    let test = TestDb::new().await.unwrap();
    let (a, b) = (
        "00000000-0000-7000-8000-0000000000e1",
        "00000000-0000-7000-8000-0000000000e2",
    );
    audit_with_network(&test, "audit.entry", a, "2026-06-01T00:00:00Z", USER_A).await;
    audit_with_network(&test, "audit.entry", b, "2026-06-01T00:00:00Z", USER_B).await;
    let ids = [USER_A.parse::<Uuid>().unwrap()];

    let found = audit_privacy::find(test.db(), &ctx(), &ids).await.unwrap();
    assert_eq!(found.len(), 1);
    let sections = audit_privacy::export(test.db(), &ctx(), &ids)
        .await
        .unwrap();
    assert_eq!(sections[0].rows[0].data["action"], "sign_in");

    let done = audit_privacy::erase_network(test.admin(), &ids)
        .await
        .unwrap();
    assert_eq!(sum(&done, "audit.entry", DoneKind::Pseudonymized), 1);
    assert_eq!(network(&test, "audit.entry", a).await, (None, None));
    assert!(network(&test, "audit.entry", b).await.0.is_some());
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.entry")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 2);
    let again = audit_privacy::erase_network(test.admin(), &ids)
        .await
        .unwrap();
    assert_eq!(again.iter().map(|d| d.count).sum::<u64>(), 0);
}

#[tokio::test]
async fn the_activity_export_carries_every_class_of_a_multi_class_entry() {
    let test = TestDb::new().await.unwrap();
    activity(&test, "Rowan did a classed thing", "{}", USER_A).await;
    ok(
        test.admin(),
        "UPDATE events.activity SET data_class = 'revenue', data_classes = ARRAY['revenue', 'crm.pii']",
    )
    .await;
    let sections = privacy::export(test.db(), &ctx(), &[USER_A.parse().unwrap()])
        .await
        .unwrap();
    let acl = sections[0].rows[0].access.as_ref().unwrap();
    assert_eq!(acl.data_class.as_deref(), Some("revenue"));
    assert_eq!(acl.data_classes, ["revenue", "crm.pii"]);
}
