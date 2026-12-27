//! The audit trail against a real database (plan T12). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Row};
use support::{WIDGETS, ctx, fixture_events, subject, widget_draft};
use uuid::Uuid;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::{CorrelationId, GrantId, RequestId, UserId};
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_events::audit::{self, AuditWriter, AuditWriterConfig};
use wrapt_events::consumers::reset_cursor;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, EventId, EventsError};
use wrapt_testkit::{TestDb, manual_clock};

fn user() -> UserId {
    UserId::from_uuid(Uuid::from_u128(0xA1))
}

fn agent_actor() -> Actor {
    Actor::Agent {
        user_id: user(),
        agent: AgentInfo {
            kind: AgentKind::LoopRun,
            reference: "L-3/run-42".parse().unwrap(),
            grant_id: GrantId::from_uuid(Uuid::from_u128(0xB1)),
            provider: "codex".into(),
        },
    }
}

fn ctx_for(actor: Actor) -> Ctx {
    let principal = Principal::new(actor.user_id(), Role::Member, PrincipalKind::Session);
    Ctx::builder(actor, principal, manual_clock())
        .correlation_id(CorrelationId::from_uuid(Uuid::from_u128(0xC0FFEE)))
        .build()
        .unwrap()
}

fn security(action: &str) -> AuditDraft {
    AuditDraft::new(AuditCategory::Security, action, AuditOutcome::Success)
}

#[derive(Debug)]
struct Entry {
    category: String,
    action: String,
    actor: Value,
    actor_user_id: Option<Uuid>,
    agent_ref: Option<String>,
    subject_ref: Option<String>,
    subject_id: Option<Uuid>,
    outcome: String,
    ip: Option<String>,
    user_agent: Option<String>,
    request_id: Option<String>,
    correlation_id: Option<Uuid>,
    event_id: Option<Uuid>,
    details: Value,
}

async fn rows(test: &TestDb, table: &str) -> Vec<Entry> {
    sqlx::query(AssertSqlSafe(format!(
        "SELECT category, action, actor, actor_user_id, agent_ref, subject_ref, subject_id, \
         outcome, host(ip), user_agent, request_id, correlation_id, event_id, details \
         FROM {table} ORDER BY occurred_at, action"
    )))
    .fetch_all(test.admin())
    .await
    .unwrap()
    .into_iter()
    .map(|r| Entry {
        category: r.get(0),
        action: r.get(1),
        actor: r.get(2),
        actor_user_id: r.get(3),
        agent_ref: r.get(4),
        subject_ref: r.get(5),
        subject_id: r.get(6),
        outcome: r.get(7),
        ip: r.get(8),
        user_agent: r.get(9),
        request_id: r.get(10),
        correlation_id: r.get(11),
        event_id: r.get(12),
        details: r.get(13),
    })
    .collect()
}

// ---------------------------------------------------------------- record

#[tokio::test]
async fn record_writes_one_row_in_the_callers_transaction() {
    let test = TestDb::new().await.unwrap();
    let request = RequestId::from_uuid(Uuid::from_u128(0xD1));
    let event = EventId::from_uuid(Uuid::from_u128(0xE1));
    let mut draft = security("token.created")
        .subject("WG-1".parse().unwrap(), subject().id)
        .details(
            json!({"token_ref": "TK-9", "scopes": ["tasks.read"], "at": "2026-10-22T13:06:11Z"}),
        );
    draft.ip = Some("203.0.113.7".parse::<IpAddr>().unwrap());
    draft.user_agent = Some("wrapt-cli/1.0".into());
    draft.request_id = Some(request);
    draft.event_id = Some(event);
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx_for(agent_actor()))
        .await
        .unwrap();
    audit::record(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();

    let all = rows(&test, "audit.entry").await;
    assert_eq!(all.len(), 1);
    let r = &all[0];
    assert_eq!(
        (r.category.as_str(), r.action.as_str()),
        ("security", "token.created")
    );
    assert_eq!(r.outcome, "success");
    assert_eq!(r.actor, serde_json::to_value(agent_actor()).unwrap());
    assert_eq!(r.actor_user_id, Some(user().as_uuid()));
    assert_eq!(r.agent_ref.as_deref(), Some("L-3/run-42"));
    assert_eq!(r.subject_ref.as_deref(), Some("WG-1"));
    assert_eq!(r.subject_id, Some(subject().id));
    assert_eq!(r.ip.as_deref(), Some("203.0.113.7"));
    assert_eq!(r.user_agent.as_deref(), Some("wrapt-cli/1.0"));
    assert_eq!(r.request_id.as_deref(), Some(request.to_string().as_str()));
    assert_eq!(r.correlation_id, Some(Uuid::from_u128(0xC0FFEE)));
    assert_eq!(r.event_id, Some(event.as_uuid()));
    assert_eq!(r.details["token_ref"], "TK-9");
    test.close().await.unwrap();
}

#[tokio::test]
async fn record_as_uses_the_given_actor_and_keeps_the_correlation_id() {
    let test = TestDb::new().await.unwrap();
    // The transaction is opened by the system (as identity does before anyone signed in), and
    // the row names the user.
    let system = Ctx::system("identity", manual_clock());
    let mut tx = Tx::begin(test.db(), WIDGETS, &system).await.unwrap();
    let actor = Actor::User { user_id: user() };
    audit::record_as(&mut tx, &actor, security("session.signed_in"))
        .await
        .unwrap();
    let draft = AuditDraft::new(AuditCategory::AgentCall, "x", AuditOutcome::Success);
    let refused = audit::record_as(&mut tx, &actor, draft).await.unwrap_err();
    assert!(matches!(refused, EventsError::AuditAgentCall));
    tx.commit().await.unwrap();

    let all = rows(&test, "audit.entry").await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].actor, serde_json::to_value(&actor).unwrap());
    assert_eq!(all[0].actor_user_id, Some(user().as_uuid()));
    assert_eq!(
        all[0].correlation_id,
        Some(system.correlation_id().as_uuid())
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_user_actor_has_no_agent_ref_and_a_rollback_leaves_nothing() {
    let test = TestDb::new().await.unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    audit::record(&mut tx, security("sign_in")).await.unwrap();
    tx.commit().await.unwrap();
    let all = rows(&test, "audit.entry").await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].agent_ref, None);
    assert_eq!(all[0].subject_ref, None);
    assert_eq!(all[0].details, json!({}));

    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    audit::record(&mut tx, security("sign_out")).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(rows(&test, "audit.entry").await.len(), 1);
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_gate_refuses_content_and_writes_nothing() {
    let test = TestDb::new().await.unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    let draft = security("x").details(json!({"a": {"b": ["ok", "ok", "ada@example.test"]}}));
    let error = audit::record(&mut tx, draft).await.unwrap_err();
    match &error {
        EventsError::AuditContent { path } => assert_eq!(path, "$.a.b[2]"),
        other => panic!("unexpected {other}"),
    }
    assert!(!error.to_string().contains("ada@"), "never the value");
    tx.rollback().await.unwrap();
    assert!(rows(&test, "audit.entry").await.is_empty());
    test.close().await.unwrap();
}

#[tokio::test]
async fn an_agent_call_draft_is_refused_by_record() {
    let test = TestDb::new().await.unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    let draft = AuditDraft::new(AuditCategory::AgentCall, "mcp.call", AuditOutcome::Success);
    let error = audit::record(&mut tx, draft).await.unwrap_err();
    assert!(matches!(error, EventsError::AuditAgentCall), "{error}");
    tx.rollback().await.unwrap();
    test.close().await.unwrap();
}

// ---------------------------------------------------------------- the writer

fn config(capacity: usize, flush_every: Duration) -> AuditWriterConfig {
    AuditWriterConfig {
        capacity,
        flush_every,
        max_batch: 500,
    }
}

#[tokio::test]
async fn the_writer_routes_agent_calls_and_flushes_on_demand_and_at_shutdown() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let (writer, task) =
        events.audit_writer(test.db().clone(), config(100, Duration::from_secs(3600)));
    let cx = ctx_for(agent_actor());
    writer.record_async(
        &cx,
        security("token.revoked").details(json!({"token_ref": "TK-1"})),
    );
    writer.record_async(
        &cx,
        AuditDraft::new(
            AuditCategory::SensitiveRead,
            "customer.export",
            AuditOutcome::Denied,
        ),
    );
    let mut call = AuditDraft::new(
        AuditCategory::AgentCall,
        "mcp.tasks.get",
        AuditOutcome::Success,
    )
    .subject("T-205".parse().unwrap(), Uuid::from_u128(0x205));
    call.ip = Some("2001:db8::1".parse().unwrap());
    writer.record_async(&cx, call);
    assert!(
        rows(&test, "audit.entry").await.is_empty(),
        "nothing before the flush"
    );
    writer.flush().await;

    let entries = rows(&test, "audit.entry").await;
    let calls = rows(&test, "audit.agent_call").await;
    assert_eq!(entries.len(), 2);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].action, "mcp.tasks.get");
    assert_eq!(calls[0].category, "agent_call");
    assert_eq!(calls[0].agent_ref.as_deref(), Some("L-3/run-42"));
    assert_eq!(calls[0].actor_user_id, Some(user().as_uuid()));
    assert_eq!(calls[0].correlation_id, Some(Uuid::from_u128(0xC0FFEE)));
    assert_eq!(calls[0].subject_ref.as_deref(), Some("T-205"));
    assert_eq!(calls[0].ip.as_deref(), Some("2001:db8::1"));
    assert_eq!(
        calls[0].request_id.as_deref(),
        Some(cx.request_id().to_string().as_str()),
        "the request id defaults to the context's"
    );
    let mut actions: Vec<_> = entries.iter().map(|r| r.action.as_str()).collect();
    actions.sort_unstable();
    assert_eq!(actions, ["customer.export", "token.revoked"]);

    // Shutdown flushes what is buffered and stops the task.
    writer.record_async(&cx, security("late"));
    writer.shutdown().await;
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rows(&test, "audit.entry").await.len(), 3);
    assert_eq!(events.metrics().snapshot().audit_async_dropped_total, 0);
    test.close().await.unwrap();
}

async fn outage_writer(test: &TestDb) -> (AuditWriter, tokio::task::JoinHandle<()>) {
    let events = fixture_events();
    sqlx::query("REVOKE INSERT ON audit.entry FROM harness_audit")
        .execute(test.admin())
        .await
        .unwrap();
    let (writer, task) =
        events.audit_writer(test.db().clone(), config(100, Duration::from_millis(50)));
    writer.record_async(&ctx_for(agent_actor()), security("during.outage"));
    // The periodic flush starts failing and keeps retrying.
    tokio::time::sleep(Duration::from_millis(600)).await;
    (writer, task)
}

#[tokio::test]
async fn shutdown_interrupts_a_failing_flush_and_gives_up() {
    let test = TestDb::new().await.unwrap();
    let (writer, task) = outage_writer(&test).await;
    tokio::time::timeout(Duration::from_secs(10), writer.shutdown())
        .await
        .expect("shutdown must not wait for the database");
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
    assert!(rows(&test, "audit.entry").await.is_empty());
    test.close().await.unwrap();
}

#[tokio::test]
async fn shutdown_lands_the_retried_batch_once_the_database_is_back() {
    let test = TestDb::new().await.unwrap();
    let (writer, task) = outage_writer(&test).await;
    sqlx::query("GRANT INSERT ON audit.entry TO harness_audit")
        .execute(test.admin())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), writer.shutdown())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
    let all = rows(&test, "audit.entry").await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].action, "during.outage");
    test.close().await.unwrap();
}

#[tokio::test]
async fn flush_waits_for_records_queued_while_a_batch_was_retrying() {
    let test = TestDb::new().await.unwrap();
    let (writer, task) = outage_writer(&test).await; // record A is retrying
    writer.record_async(&ctx_for(agent_actor()), security("queued.during.retry"));
    let mut flush = Box::pin(writer.flush());
    tokio::select! {
        () = &mut flush => panic!("flush returned during the outage"),
        () = tokio::time::sleep(Duration::from_millis(400)) => {}
    }
    sqlx::query("GRANT INSERT ON audit.entry TO harness_audit")
        .execute(test.admin())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), &mut flush)
        .await
        .expect("flush returns once the database is back");
    let mut actions: Vec<_> = rows(&test, "audit.entry")
        .await
        .into_iter()
        .map(|r| r.action)
        .collect();
    actions.sort();
    assert_eq!(actions, ["during.outage", "queued.during.retry"]);
    drop(flush);
    writer.shutdown().await;
    task.await.unwrap();
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_writer_flushes_by_itself_every_interval() {
    let test = TestDb::new().await.unwrap();
    let (writer, task) =
        AuditWriter::spawn(test.db().clone(), config(100, Duration::from_millis(50)));
    writer.record_async(&ctx(), security("sign_in"));
    let start = std::time::Instant::now();
    while rows(&test, "audit.entry").await.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10), "no flush");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    writer.shutdown().await;
    task.await.unwrap();
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_full_channel_drops_and_counts() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    // Capacity 1 and no flush for an hour: one record sits in the buffer, one in the channel.
    let (writer, task) =
        events.audit_writer(test.db().clone(), config(1, Duration::from_secs(3600)));
    let cx = ctx();
    for i in 0..20 {
        writer.record_async(&cx, security(&format!("a{i}")));
    }
    let dropped = events.metrics().snapshot().audit_async_dropped_total;
    assert!((1..=19).contains(&dropped), "dropped {dropped}");
    assert_eq!(
        writer.metrics().snapshot().audit_async_dropped_total,
        dropped
    );
    writer.shutdown().await;
    task.await.unwrap();
    let stored = rows(&test, "audit.entry").await.len() as u64;
    assert!(stored >= 1);
    assert_eq!(stored + dropped, 20);
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_gated_draft_is_dropped_without_counting_as_a_full_channel() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let (writer, task) =
        events.audit_writer(test.db().clone(), config(10, Duration::from_secs(3600)));
    let cx = ctx();
    writer.record_async(
        &cx,
        security("bad").details(json!({"url": "https://example.test/x"})),
    );
    writer.record_async(&cx, security("good"));
    writer.shutdown().await;
    task.await.unwrap();
    let all = rows(&test, "audit.entry").await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].action, "good");
    assert_eq!(events.metrics().snapshot().audit_async_dropped_total, 0);
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_async_row_carries_the_contexts_time() {
    let test = TestDb::new().await.unwrap();
    let (writer, task) =
        AuditWriter::spawn(test.db().clone(), config(10, Duration::from_secs(3600)));
    let cx = ctx();
    let at: Timestamp = cx.now();
    writer.record_async(&cx, security("t"));
    writer.shutdown().await;
    task.await.unwrap();
    let same: bool = sqlx::query_scalar("SELECT occurred_at = $1::timestamptz FROM audit.entry")
        .bind(at.to_string())
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert!(same);
    test.close().await.unwrap();
}

// ---------------------------------------------------------------- audit.domain_writes

#[tokio::test]
async fn domain_writes_records_every_event_once() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let mut tx = Tx::begin(test.db(), WIDGETS, &ctx_for(agent_actor()))
            .await
            .unwrap();
        ids.push(events.emit(&mut tx, widget_draft()).await.unwrap());
        tx.commit().await.unwrap();
    }
    events
        .publisher(test.db().clone(), ctx())
        .publish_batch()
        .await
        .unwrap();
    let runner = || {
        events
            .consumer_runner("audit.domain_writes", test.db().clone(), ctx())
            .unwrap()
    };
    let out = runner().run_once().await.unwrap();
    assert_eq!((out.handled, out.parked), (3, 0));

    let all = sqlx::query(
        "SELECT a.action, a.actor, a.actor_user_id, a.agent_ref, a.subject_ref, a.subject_id, \
         a.outcome, a.event_id, a.correlation_id = o.correlation_id, a.details, a.occurred_at = o.occurred_at \
         FROM audit.entry a JOIN events.outbox o ON o.id = a.event_id \
         WHERE a.category = 'domain_write' ORDER BY a.occurred_at, a.id",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(all.len(), 3);
    for (row, id) in all.iter().zip(&ids) {
        assert_eq!(row.get::<String, _>(0), support::WIDGET_CREATED);
        assert_eq!(
            row.get::<Value, _>(1),
            serde_json::to_value(agent_actor()).unwrap()
        );
        assert_eq!(row.get::<Uuid, _>(2), user().as_uuid());
        assert_eq!(
            row.get::<Option<String>, _>(3).as_deref(),
            Some("L-3/run-42")
        );
        assert_eq!(row.get::<Option<String>, _>(4).as_deref(), Some("WG-1"));
        assert_eq!(row.get::<Uuid, _>(5), subject().id);
        assert_eq!(row.get::<String, _>(6), "success");
        assert_eq!(row.get::<Uuid, _>(7), id.as_uuid());
        assert!(row.get::<bool, _>(8), "the event's correlation id");
        assert_eq!(row.get::<Value, _>(9), json!({"schema_version": 1}));
        assert!(row.get::<bool, _>(10), "the event's occurred_at");
    }
    // A cursor reset and a rerun adds none.
    reset_cursor(test.db(), &ctx(), "audit.domain_writes", 0)
        .await
        .unwrap();
    let out = runner().run_once().await.unwrap();
    assert_eq!(out.handled, 3);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE category = 'domain_write'")
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(count, 3);
    test.close().await.unwrap();
}

// ---------------------------------------------------------------- envelope-only delivery

fn broken_upcast(_: Value) -> Result<Value, wrapt_events::UpcastError> {
    Err(wrapt_events::UpcastError::new("boom"))
}

#[tokio::test]
async fn domain_writes_audits_an_event_whose_upcaster_fails() {
    use support::{GADGET_UPDATED, GADGETS, GadgetUpdatedV1, GadgetUpdatedV2};
    use wrapt_events::{ConsumerSpec, EventFilter, EventSpec, Events, ModuleEvents, OnFailure};
    let test = TestDb::new().await.unwrap();
    // The event is stored at version 1 by a binary that knows only version 1.
    let emitter = Events::builder()
        .module(ModuleEvents {
            schema: GADGETS,
            module: "gadgets",
            emitter: wrapt_events::Emitter::Module,
            events: vec![EventSpec::new(GADGET_UPDATED).version::<GadgetUpdatedV1>(1)],
            describer: None,
        })
        .build()
        .unwrap();
    let draft = wrapt_events::EventDraft::new(
        GADGET_UPDATED,
        subject(),
        &GadgetUpdatedV1 { title: "t".into() },
        wrapt_events::AclSnapshot::org(),
    )
    .unwrap();
    let mut tx = Tx::begin(test.db(), GADGETS, &ctx()).await.unwrap();
    emitter.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
    emitter
        .publisher(test.db().clone(), ctx())
        .publish_batch()
        .await
        .unwrap();

    // The binary that reads it has an upcaster that fails.
    let seen = Arc::new(Seen);
    let events = Events::builder()
        .module(ModuleEvents {
            schema: GADGETS,
            module: "gadgets",
            emitter: wrapt_events::Emitter::Module,
            events: vec![
                EventSpec::new(GADGET_UPDATED)
                    .version::<GadgetUpdatedV1>(1)
                    .version_upcast::<GadgetUpdatedV2>(2, broken_upcast),
            ],
            describer: None,
        })
        .consumer(
            ConsumerSpec::new("fx.normal", EventFilter::All, seen).on_failure(OnFailure::Park),
        )
        .build()
        .unwrap();
    let run = |name: &'static str| {
        events
            .consumer_runner(name, test.db().clone(), ctx())
            .unwrap()
    };
    let out = run("audit.domain_writes").run_once().await.unwrap();
    assert_eq!((out.handled, out.parked), (1, 0));
    let out = run("fx.normal").run_once().await.unwrap();
    assert_eq!((out.handled, out.parked), (0, 1));
    let failed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.dead_letter WHERE consumer = 'fx.normal' AND reason = 'failed'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(failed, 1);
    let count = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit.entry WHERE category = 'domain_write'",
        )
        .fetch_one(test.admin())
        .await
        .unwrap()
    };
    assert_eq!(count().await, 1);
    let details: Value =
        sqlx::query_scalar("SELECT details FROM audit.entry WHERE category = 'domain_write'")
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(details, json!({"schema_version": 1}));
    reset_cursor(test.db(), &ctx(), "audit.domain_writes", 0)
        .await
        .unwrap();
    run("audit.domain_writes").run_once().await.unwrap();
    assert_eq!(count().await, 1, "a rerun adds none");
    test.close().await.unwrap();
}

struct Seen;

impl wrapt_events::EventHandler for Seen {
    fn handle<'a>(
        &'a self,
        _: &'a wrapt_events::HandlerCtx,
        _: &'a wrapt_events::Event,
    ) -> futures_core::future::BoxFuture<'a, Result<(), wrapt_events::HandlerError>> {
        Box::pin(async { Ok(()) })
    }
}

// ---------------------------------------------------------------- flush barrier

#[tokio::test]
async fn flush_returns_under_continuous_writes_with_everything_before_it_written() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let (writer, task) =
        events.audit_writer(test.db().clone(), config(10_000, Duration::from_secs(3600)));
    let writer = Arc::new(writer);
    let stop = Arc::new(AtomicBool::new(false));
    let producer = {
        let (writer, stop) = (writer.clone(), stop.clone());
        tokio::spawn(async move {
            let cx = ctx_for(agent_actor());
            while !stop.load(Ordering::Relaxed) {
                writer.record_async(&cx, security("background"));
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    let cx = ctx_for(agent_actor());
    for i in 0..5 {
        writer.record_async(&cx, security(&format!("before.{i}")));
    }
    tokio::time::timeout(Duration::from_secs(5), writer.flush())
        .await
        .expect("flush must not starve behind a steady producer");
    let all = rows(&test, "audit.entry").await;
    for i in 0..5 {
        let name = format!("before.{i}");
        assert!(all.iter().any(|r| r.action == name), "{name} is written");
    }
    stop.store(true, Ordering::Relaxed);
    producer.await.unwrap();
    Arc::into_inner(writer).unwrap().shutdown().await;
    task.await.unwrap();
    test.close().await.unwrap();
}

#[tokio::test]
async fn flush_returns_when_the_channel_is_full() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let (writer, task) =
        events.audit_writer(test.db().clone(), config(2, Duration::from_secs(3600)));
    let cx = ctx_for(agent_actor());
    for i in 0..6 {
        writer.record_async(&cx, security(&format!("burst.{i}")));
    }
    tokio::time::timeout(Duration::from_secs(5), writer.flush())
        .await
        .expect("flush returns although the channel was full");
    let written = rows(&test, "audit.entry").await.len() as u64;
    let dropped = events.metrics().snapshot().audit_async_dropped_total;
    assert!(written >= 1);
    assert_eq!(
        written + dropped,
        6,
        "every record was written or counted as dropped"
    );
    writer.shutdown().await;
    task.await.unwrap();
    test.close().await.unwrap();
}
