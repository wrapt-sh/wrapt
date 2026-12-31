//! Event ingest in batches (performance audit F5, plan `2026-12-02-threads-event-ingest-batch`).
//!
//! Group A pins today's behaviour of `sandbox::ingest` so the batched rewrite keeps it: one
//! `event_id` twice in a batch, questions the guest cannot resolve, a repeat whose text Postgres
//! rejects, echoes in a mixed batch, the order of domain events, concurrent batches sharing ids
//! and failures in the middle of a batch. Every test here is green on the unchanged code.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_threads::sandbox;
use wrapt_threads_api::EventOrigin;
use wrapt_threads_api::internal::{EventBatchAck, NewEvent};

use super::stream::{batch, ev, live, post};
use super::support::*;

/// The `seq` of each answer, in batch order.
fn seqs(ack: &EventBatchAck) -> Vec<Option<u64>> {
    ack.assigned.iter().map(|a| a.seq).collect()
}

async fn count(fx: &Fx, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn head(fx: &Fx) -> i64 {
    count(fx, "SELECT last_seq FROM threads.thread WHERE number = 1").await
}

async fn status(fx: &Fx) -> String {
    sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

/// The domain events of `TH-1` as `(type, payload.seq)`, in outbox order.
async fn outbox(fx: &Fx) -> Vec<(String, Option<i64>)> {
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT type, payload FROM events.outbox WHERE subject_ref = 'TH-1' ORDER BY id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    rows.into_iter()
        .map(|(t, p)| (t, p.get("seq").and_then(Value::as_i64)))
        .collect()
}

async fn approval_rows(fx: &Fx, id: Uuid) -> Vec<(String, String)> {
    sqlx::query_as("SELECT status, kind FROM threads.approval WHERE id = $1")
        .bind(id)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

fn requested(id: Uuid, kind: &str) -> NewEvent {
    ev(
        "approval.requested",
        json!({"approval_id": id, "call_id": "c_1", "kind": kind, "details": {"tool": "bash"}}),
    )
}

fn resolved(id: Uuid) -> NewEvent {
    ev(
        "approval.resolved",
        json!({"approval_id": id, "decision": "allow_once"}),
    )
}

// ---- A1 -----------------------------------------------------------------------------------

#[tokio::test]
async fn one_event_id_twice_in_a_batch_gets_one_seq() {
    let fx = Fx::new().await;
    live(&fx).await;
    let a = ev("reasoning", json!({"summary": "a"}));
    let b = ev("reasoning", json!({"summary": "b"}));
    let ack = sandbox::ingest(&fx.deps, "th-1", &batch(1, vec![a.clone(), b, a]))
        .await
        .unwrap();
    assert_eq!(seqs(&ack), vec![Some(1), Some(2), Some(1)]);
    assert_eq!(count(&fx, "SELECT count(*) FROM threads.event").await, 2);
    assert_eq!(
        count(&fx, "SELECT count(*) FROM threads.event_receipt").await,
        2
    );
    assert_eq!(fx.sink.seqs(), vec![1, 2]);
}

// ---- A2 -----------------------------------------------------------------------------------

#[tokio::test]
async fn a_question_asked_and_answered_by_the_guest_in_one_batch_stays_open() {
    let fx = Fx::new().await;
    live(&fx).await;
    let id = Uuid::now_v7();
    let ack = sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![requested(id, "question"), resolved(id)]),
    )
    .await
    .unwrap();
    assert_eq!(seqs(&ack), vec![Some(1), None]);
    assert_eq!(
        approval_rows(&fx, id).await,
        vec![("pending".to_owned(), "question".to_owned())]
    );
    assert!(fx.events("threads.approval.resolved").await.is_empty());
}

#[tokio::test]
async fn a_tool_approval_requested_and_resolved_in_one_batch_is_resolved() {
    // The control case of the question test above.
    let fx = Fx::new().await;
    live(&fx).await;
    let id = Uuid::now_v7();
    let ack = sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![requested(id, "tool"), resolved(id)]),
    )
    .await
    .unwrap();
    assert_eq!(seqs(&ack), vec![Some(1), Some(2)]);
    assert_eq!(
        approval_rows(&fx, id).await,
        vec![("resolved".to_owned(), "tool".to_owned())]
    );
    assert_eq!(fx.events("threads.approval.resolved").await.len(), 1);
}

#[tokio::test]
async fn a_request_for_an_old_resolved_approval_inserts_nothing_and_its_resolution_changes_nothing()
{
    let fx = Fx::new().await;
    live(&fx).await;
    let id = Uuid::now_v7();
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![requested(id, "tool"), resolved(id)]),
    )
    .await
    .unwrap();
    let resolved_events = fx.events("threads.approval.resolved").await.len();
    let requested_events = fx.events("threads.approval.requested").await.len();
    assert_eq!((requested_events, resolved_events), (1, 1));
    let ack = sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![requested(id, "tool"), resolved(id)]),
    )
    .await
    .unwrap();
    assert_eq!(seqs(&ack), vec![Some(3), Some(4)], "both events are stored");
    assert_eq!(
        approval_rows(&fx, id).await,
        vec![("resolved".to_owned(), "tool".to_owned())]
    );
    assert_eq!(fx.events("threads.approval.requested").await.len(), 1);
    assert_eq!(fx.events("threads.approval.resolved").await.len(), 1);
}

#[tokio::test]
async fn a_request_naming_another_threads_approval_leaves_that_approval_untouched() {
    let fx = Fx::new().await;
    live(&fx).await;
    fx.start("another goal").await;
    let other: Uuid = sqlx::query_scalar("SELECT id FROM threads.thread WHERE number = 2")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.approval (id, thread_id, generation, kind, request, status)
         VALUES ($1, $2, 1, 'question', '{}'::jsonb, 'pending')",
    )
    .bind(id)
    .bind(other)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let ack = sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![requested(id, "tool"), resolved(id)]),
    )
    .await
    .unwrap();
    assert_eq!(
        seqs(&ack),
        vec![Some(1), Some(2)],
        "the approval is not a question of this thread, so the resolution is stored"
    );
    let rows: Vec<(Uuid, String, String)> =
        sqlx::query_as("SELECT thread_id, status, kind FROM threads.approval WHERE id = $1")
            .bind(id)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![(other, "pending".to_owned(), "question".to_owned())]
    );
    assert!(fx.events("threads.approval.resolved").await.is_empty());
}

// ---- A8 -----------------------------------------------------------------------------------

#[tokio::test]
async fn a_repeat_with_a_text_postgres_rejects_keeps_the_first_receipt() {
    let fx = Fx::new().await;
    live(&fx).await;
    let first = ev("reasoning", json!({}));
    // A chat-origin `message.user` inside a turn without `by` is an echo candidate; its text has
    // U+0000, which Postgres cannot take. It repeats the first event's id, so it never reaches
    // the echo check.
    let mut repeat = ev("message.user", json!({"text": "a\u{0}b"}));
    repeat.event_id = first.event_id;
    let b = batch(1, vec![first, repeat]);
    let ack = sandbox::ingest(&fx.deps, "th-1", &b).await.unwrap();
    assert_eq!(seqs(&ack), vec![Some(1), Some(1)]);
    assert_eq!(count(&fx, "SELECT count(*) FROM threads.event").await, 1);
    assert_eq!(
        count(&fx, "SELECT count(*) FROM threads.event_receipt").await,
        1
    );
    let again = sandbox::ingest(&fx.deps, "th-1", &b).await.unwrap();
    assert_eq!(again, ack);
    assert_eq!(count(&fx, "SELECT count(*) FROM threads.event").await, 1);
}

// ---- A3 -----------------------------------------------------------------------------------

#[tokio::test]
async fn an_echo_inside_a_mixed_batch_is_dropped_and_the_rest_numbered() {
    let fx = Fx::new().await;
    live(&fx).await;
    post(&fx, "Fix the build").await;
    let n = head(&fx).await;
    let echo = |text: &str| ev("message.user", json!({"text": text, "attachments": []}));
    let mut console = ev("message.user", json!({"text": "Fix the build, now"}));
    console.origin = EventOrigin::Console;
    let ack = sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                echo("Fix the build"),
                ev("reasoning", json!({})),
                console,
                echo("Fix the build"),
            ],
        ),
    )
    .await
    .unwrap();
    let n = u64::try_from(n).unwrap();
    assert_eq!(seqs(&ack), vec![None, Some(n + 1), Some(n + 2), None]);
    assert_eq!(head(&fx).await, i64::try_from(n + 2).unwrap());
}

// ---- A4 -----------------------------------------------------------------------------------

/// The batch of the order test: bulk messages, a turn, an approval, usage, then a console prompt.
fn mixed() -> Vec<NewEvent> {
    let mut console = ev("message.user", json!({"text": "Please continue"}));
    console.origin = EventOrigin::Console;
    vec![
        ev("message.agent", json!({"text": "one"})),
        ev("turn.started", json!({})),
        ev("message.agent", json!({"text": "two"})),
        ev("message.agent", json!({"text": "three"})),
        requested(Uuid::now_v7(), "tool"),
        ev(
            "usage",
            json!({"model": "m", "input": 1, "cache_read": 0, "cache_write": 0, "output": 2}),
        ),
        ev("message.agent", json!({"text": "four"})),
        ev("turn.completed", json!({"status": "done"})),
        console,
    ]
}

async fn domain_events_of_a_mixed_batch(fx: &Fx) -> Vec<(String, Option<i64>)> {
    let before = outbox(fx).await.len();
    sandbox::ingest(&fx.deps, "th-1", &batch(1, mixed()))
        .await
        .unwrap();
    outbox(fx).await.split_off(before)
}

fn posted(seq: i64) -> (String, Option<i64>) {
    ("threads.message.posted".to_owned(), Some(seq))
}

#[tokio::test]
async fn a_mixed_batch_emits_its_domain_events_in_event_order_on_a_titled_thread() {
    let fx = Fx::new().await;
    live(&fx).await;
    let untitled: bool = sqlx::query_scalar("SELECT untitled FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(!untitled, "the fixture thread is titled");
    let got = domain_events_of_a_mixed_batch(&fx).await;
    let expected = vec![
        posted(1),
        ("threads.thread.status_changed".to_owned(), None),
        posted(3),
        posted(4),
        ("threads.approval.requested".to_owned(), Some(5)),
        posted(7),
        ("threads.thread.status_changed".to_owned(), None),
        posted(9),
    ];
    assert_eq!(got, expected);
}

#[tokio::test]
async fn a_mixed_batch_emits_its_domain_events_in_event_order_on_an_untitled_thread() {
    let fx = Fx::new().await;
    super::chat::live_untitled(&fx).await;
    let got = domain_events_of_a_mixed_batch(&fx).await;
    let expected = vec![
        posted(1),
        ("threads.thread.status_changed".to_owned(), None),
        posted(3),
        posted(4),
        ("threads.approval.requested".to_owned(), Some(5)),
        posted(7),
        ("threads.thread.status_changed".to_owned(), None),
        ("threads.thread.updated".to_owned(), None),
        posted(9),
    ];
    assert_eq!(got, expected);
}

// ---- A5 -----------------------------------------------------------------------------------

#[tokio::test]
async fn concurrent_batches_sharing_event_ids_store_each_once_without_gaps() {
    let fx = Fx::new().await;
    live(&fx).await;
    let shared: Vec<NewEvent> = (0..3).map(|_| ev("reasoning", json!({}))).collect();
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let deps = fx.deps.clone();
        let mut events = shared.clone();
        events.extend((0..3).map(|_| ev("reasoning", json!({}))));
        tasks.push(tokio::spawn(async move {
            sandbox::ingest(&deps, "th-1", &batch(1, events))
                .await
                .unwrap()
        }));
    }
    let mut shared_seqs: Vec<Vec<u64>> = Vec::new();
    for t in tasks {
        let ack = t.await.unwrap();
        let all: Vec<u64> = ack.assigned.iter().map(|a| a.seq.unwrap()).collect();
        shared_seqs.push(all[..3].to_vec());
        let own = &all[3..];
        assert!(
            own.windows(2).all(|w| w[1] == w[0] + 1),
            "the new events of a batch hold a contiguous range in order: {all:?}"
        );
    }
    assert!(
        shared_seqs.windows(2).all(|w| w[0] == w[1]),
        "every batch gets the same seq for a shared id: {shared_seqs:?}"
    );
    assert_eq!(count(&fx, "SELECT count(*) FROM threads.event").await, 15);
    assert_eq!(
        count(&fx, "SELECT count(*) FROM threads.event_receipt").await,
        15
    );
    assert_eq!(head(&fx).await, 15);
    let mut published = fx.sink.seqs();
    published.sort_unstable();
    assert_eq!(published, (1..=15).collect::<Vec<u64>>());
}

// ---- A6 -----------------------------------------------------------------------------------

/// The batch of the failure tests: a turn, a message, usage, bulk events. `middle` is the kind
/// of the fourth event.
fn failing_batch(middle: &str) -> Vec<NewEvent> {
    vec![
        ev("turn.started", json!({})),
        ev("message.agent", json!({"text": "hello"})),
        ev(
            "usage",
            json!({"model": "m", "input": 1, "cache_read": 0, "cache_write": 0, "output": 2}),
        ),
        ev(middle, json!({})),
        ev("message.agent", json!({"text": "bye"})),
    ]
}

async fn trap(fx: &Fx, table: &str) {
    for sql in [
        "CREATE FUNCTION threads.t_fail() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test failure'; END $$".to_owned(),
        format!("CREATE TRIGGER t_fail BEFORE INSERT ON threads.{table} FOR EACH ROW EXECUTE FUNCTION threads.t_fail()"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(fx.test.admin()).await.unwrap();
    }
}

async fn untrap(fx: &Fx, table: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP TRIGGER t_fail ON threads.{table}"
    )))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// What a clean batch leaves: the answer, the domain events, the status, the stored events and
/// the published `seq`s.
async fn clean_run(
    events: Vec<NewEvent>,
) -> (Vec<Option<u64>>, Vec<(String, Option<i64>)>, String) {
    let fx = Fx::new().await;
    live(&fx).await;
    let before = outbox(&fx).await.len();
    let ack = sandbox::ingest(&fx.deps, "th-1", &batch(1, events))
        .await
        .unwrap();
    assert_eq!(fx.sink.seqs(), vec![1, 2, 3, 4, 5]);
    let new = outbox(&fx).await.split_off(before);
    (seqs(&ack), new, status(&fx).await)
}

/// Runs `bad` (which must fail), checks nothing is left, then `clean` and compares it with a
/// never-failed run.
async fn fails_then_retries(
    bad: Vec<NewEvent>,
    clean: Vec<NewEvent>,
    table: Option<&str>,
    undo: impl AsyncFn(&Fx),
) {
    let (want_seqs, want_outbox, want_status) = clean_run(clean.clone()).await;
    assert_eq!(want_seqs, vec![Some(1), Some(2), Some(3), Some(4), Some(5)]);

    let fx = Fx::new().await;
    live(&fx).await;
    if let Some(table) = table {
        trap(&fx, table).await;
    }
    let before = outbox(&fx).await;
    let status_before = status(&fx).await;
    let result = sandbox::ingest(&fx.deps, "th-1", &batch(1, bad)).await;
    assert!(result.is_err(), "the batch must fail");
    for (table, sql) in [
        ("event", "SELECT count(*) FROM threads.event"),
        (
            "event_receipt",
            "SELECT count(*) FROM threads.event_receipt",
        ),
        ("event_blob", "SELECT count(*) FROM threads.event_blob"),
    ] {
        assert_eq!(count(&fx, sql).await, 0, "{table}");
    }
    assert_eq!(head(&fx).await, 0);
    assert!(fx.sink.seqs().is_empty(), "nothing is published");
    assert_eq!(outbox(&fx).await, before, "no domain event of the attempt");
    assert_eq!(status(&fx).await, status_before);
    assert_eq!(
        count(&fx, "SELECT count(*) FROM threads.thread_usage").await,
        0
    );

    undo(&fx).await;
    let ack = sandbox::ingest(&fx.deps, "th-1", &batch(1, clean))
        .await
        .unwrap();
    assert_eq!(seqs(&ack), want_seqs);
    assert_eq!(fx.sink.seqs(), vec![1, 2, 3, 4, 5], "published once");
    assert_eq!(outbox(&fx).await.split_off(before.len()), want_outbox);
    assert_eq!(status(&fx).await, want_status);
    assert_eq!(head(&fx).await, 5);
}

#[tokio::test]
async fn a_failure_mid_batch_leaves_nothing_and_the_retry_numbers_from_the_same_point() {
    // The database's `char_length(kind) BETWEEN 1 AND 100` check fails at the event insert.
    let long = "k".repeat(101);
    let mut clean = failing_batch("custom.kind");
    let mut bad = failing_batch(&long);
    // The retry carries the same event ids.
    for (b, c) in bad.iter_mut().zip(clean.iter_mut()) {
        b.event_id = c.event_id;
    }
    fails_then_retries(bad, clean, None, async |_| {}).await;
}

#[tokio::test]
async fn a_failure_after_the_event_insert_leaves_nothing_and_the_retry_numbers_the_same() {
    let clean = failing_batch("custom.kind");
    fails_then_retries(clean.clone(), clean, Some("event_receipt"), async |fx| {
        untrap(fx, "event_receipt").await;
    })
    .await;
}

#[tokio::test]
async fn a_failure_in_the_reactions_rolls_back_the_status_change_too() {
    let clean = failing_batch("custom.kind");
    fails_then_retries(clean.clone(), clean, Some("thread_usage"), async |fx| {
        untrap(fx, "thread_usage").await;
    })
    .await;
}

// ---- Group B: statement counts (red until the ingest is batched) --------------------------

/// How many captured statements contain `needle`.
fn with(statements: &[String], needle: &str) -> usize {
    statements.iter().filter(|s| s.contains(needle)).count()
}

/// The per-kind counts of a capture, for assertion messages.
fn tally(statements: &[String]) -> String {
    format!(
        "total {}, reservation {}, event insert {}, receipt insert {}, blob insert {}, \
         receipt lookup {}, usage {}, outbox {}, subagent {}",
        statements.len(),
        with(statements, "SET last_seq"),
        with(statements, "INSERT INTO threads.event ("),
        with(statements, "INSERT INTO threads.event_receipt"),
        with(statements, "INSERT INTO threads.event_blob"),
        with(statements, "FROM threads.event_receipt"),
        with(statements, "thread_usage"),
        with(statements, "wrapt_api_v1.event_publish"),
        with(statements, "threads.subagent"),
    )
}

/// A console prompt first, `n` units of bulk kinds (reasoning, tool calls and results, agent
/// messages, usage, a delta and an unknown kind), and one event with a field over 64 KB.
fn bulk(n: usize) -> Vec<NewEvent> {
    let mut console = ev("message.user", json!({"text": "Please continue"}));
    console.origin = EventOrigin::Console;
    let mut events = vec![console];
    for i in 0..n {
        events.extend([
            ev("reasoning", json!({"summary": format!("step {i}")})),
            ev(
                "tool.call",
                json!({"call_id": format!("c{i}"), "tool": "bash"}),
            ),
            ev(
                "tool.result",
                json!({"call_id": format!("c{i}"), "ok": true}),
            ),
            ev("message.agent", json!({"text": format!("note {i}")})),
            ev(
                "usage",
                json!({"model": "m", "input": 1, "cache_read": 0, "cache_write": 0, "output": 2}),
            ),
            ev("message.agent.delta", json!({"msg_id": "m1", "text": "he"})),
            ev("custom.kind", json!({"i": i})),
        ]);
    }
    events.push(ev(
        "tool.result",
        json!({"call_id": "big", "output": "x".repeat(70_000)}),
    ));
    events
}

/// A live, titled thread and the statements of one ingest of `bulk(n)`; the batch is returned
/// with the fixture so a test can resend it.
async fn captured_ingest(n: usize) -> (Fx, Vec<NewEvent>, Vec<String>) {
    let fx = Fx::new().await;
    live(&fx).await;
    let untitled: bool = sqlx::query_scalar("SELECT untitled FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(!untitled, "the title claim must not run in these tests");
    let events = bulk(n);
    let capture = wrapt_testkit::statements::capture();
    sandbox::ingest(&fx.deps, "th-1", &batch(1, events.clone()))
        .await
        .unwrap();
    let statements = capture.finish();
    (fx, events, statements)
}

#[tokio::test]
async fn ingest_costs_the_same_statements_for_7_and_70_events() {
    let (_, _, small) = captured_ingest(1).await;
    let (_, _, large) = captured_ingest(10).await;
    assert_eq!(
        small.len(),
        large.len(),
        "statements for 1 unit ({}) and for 10 units ({})",
        tally(&small),
        tally(&large)
    );
    for (size, statements) in [("1 unit", &small), ("10 units", &large)] {
        let t = tally(statements);
        assert_eq!(with(statements, "SET last_seq"), 1, "{size}: {t}");
        assert_eq!(
            with(statements, "INSERT INTO threads.event ("),
            1,
            "{size}: {t}"
        );
        assert_eq!(
            with(statements, "INSERT INTO threads.event_receipt"),
            1,
            "{size}: {t}"
        );
        assert_eq!(
            with(statements, "INSERT INTO threads.event_blob"),
            1,
            "{size}: {t}"
        );
        assert_eq!(
            with(statements, "FROM threads.event_receipt"),
            1,
            "{size}: {t}"
        );
        assert!(with(statements, "thread_usage") <= 1, "{size}: {t}");
        assert_eq!(
            with(statements, "wrapt_api_v1.event_publish"),
            1,
            "{size}: {t}"
        );
        assert_eq!(with(statements, "threads.subagent"), 0, "{size}: {t}");
    }
}

/// `bulk(n)` with a subagent in every unit (TC7): its start, an event inside it, and, in every
/// other unit, its end, so some stay running.
fn bulk_with_subagents(n: usize) -> Vec<NewEvent> {
    let mut events = bulk(n);
    for i in 0..n {
        let id = format!("u{i}");
        events.push(ev(
            "tool.started",
            json!({"call_id": id, "family": "subagent", "name": "Agent",
                   "input": {"subagent_type": "Explore", "description": format!("look {i}")}}),
        ));
        let mut inside = ev("reasoning", json!({"summary": "inside"}));
        inside.parent = Some(id.clone());
        events.push(inside);
        if i % 2 == 0 {
            events.push(ev(
                "tool.completed",
                json!({"call_id": id, "status": "ok", "family": "subagent", "name": "Agent"}),
            ));
        }
    }
    events
}

#[tokio::test]
async fn subagents_cost_one_statement_more_at_any_size() {
    for n in [1, 10] {
        let (_, _, plain) = captured_ingest(n).await;
        let fx = Fx::new().await;
        live(&fx).await;
        let capture = wrapt_testkit::statements::capture();
        sandbox::ingest(&fx.deps, "th-1", &batch(1, bulk_with_subagents(n)))
            .await
            .unwrap();
        let statements = capture.finish();
        let t = tally(&statements);
        assert_eq!(
            statements.len(),
            plain.len() + 1,
            "{n} units: with subagents ({t}), without ({})",
            tally(&plain)
        );
        assert_eq!(with(&statements, "threads.subagent"), 1, "{n} units: {t}");
        // The subagents' domain events share the one outbox write.
        assert_eq!(
            with(&statements, "wrapt_api_v1.event_publish"),
            1,
            "{n} units: {t}"
        );
        let projected: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.subagent")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(projected, i64::try_from(n).unwrap());
    }
}

/// Whether a statement writes (a `SELECT ... FOR UPDATE` does not count). The shared tables are
/// written through functions; the two that only read are named.
fn writes(statement: &str) -> bool {
    let head = statement.trim_start().to_uppercase();
    ["INSERT", "UPDATE", "DELETE"]
        .iter()
        .any(|w| head.starts_with(w))
        || (statement.contains("wrapt_api_v1.")
            && !["source_resolve(", "source_find("]
                .iter()
                .any(|read| statement.contains(read)))
}

#[tokio::test]
async fn a_retried_batch_costs_the_same_statements_at_any_size() {
    let mut counts = Vec::new();
    for n in [1, 10] {
        let (fx, events, _) = captured_ingest(n).await;
        let stored = count(&fx, "SELECT count(*) FROM threads.event").await;
        let capture = wrapt_testkit::statements::capture();
        sandbox::ingest(&fx.deps, "th-1", &batch(1, events))
            .await
            .unwrap();
        let statements = capture.finish();
        assert!(
            !statements.iter().any(|s| writes(s)),
            "a retry writes nothing: {statements:?}"
        );
        assert_eq!(
            count(&fx, "SELECT count(*) FROM threads.event").await,
            stored
        );
        counts.push(statements);
    }
    assert_eq!(
        counts[0].len(),
        counts[1].len(),
        "statements of a retry for 1 unit ({}) and for 10 units ({})",
        tally(&counts[0]),
        tally(&counts[1])
    );
    for statements in &counts {
        assert_eq!(
            with(statements, "FROM threads.event_receipt"),
            1,
            "{}",
            tally(statements)
        );
    }
}

#[tokio::test]
async fn a_loop_run_batch_marks_the_session_once() {
    let fx = Fx::new().await;
    super::loop_host::running(&fx).await;
    let events = (0..5)
        .map(|i| ev("message.agent", json!({"text": format!("note {i}")})))
        .collect();
    let capture = wrapt_testkit::statements::capture();
    sandbox::ingest(&fx.deps, "th-1", &batch(1, events))
        .await
        .unwrap();
    let statements = capture.finish();
    // The UPDATE that marks it; the row read carries the column too (TC3).
    assert_eq!(
        with(&statements, "SET session_started"),
        1,
        "{}",
        tally(&statements)
    );
}

#[tokio::test]
async fn a_started_threads_batch_writes_no_session_mark() {
    let fx = Fx::new().await;
    super::loop_host::running(&fx).await;
    let first = (0..2)
        .map(|i| ev("message.agent", json!({"text": format!("note {i}")})))
        .collect();
    sandbox::ingest(&fx.deps, "th-1", &batch(1, first))
        .await
        .unwrap();
    // The session started: a later batch of the thread issues no marking statement (TC3: every
    // thread kind is marked, once per thread, not once per batch).
    let later = (2..4)
        .map(|i| ev("message.agent", json!({"text": format!("note {i}")})))
        .collect();
    let capture = wrapt_testkit::statements::capture();
    sandbox::ingest(&fx.deps, "th-1", &batch(1, later))
        .await
        .unwrap();
    let statements = capture.finish();
    assert_eq!(
        with(&statements, "SET session_started"),
        0,
        "{}",
        tally(&statements)
    );
}

#[tokio::test]
async fn a_batch_of_console_prompts_on_an_untitled_thread_claims_the_title_once() {
    let fx = Fx::new().await;
    super::chat::live_untitled(&fx).await;
    let events = (0..5)
        .map(|i| {
            let mut e = ev("message.user", json!({"text": format!("prompt {i}")}));
            e.origin = EventOrigin::Console;
            e
        })
        .collect();
    let capture = wrapt_testkit::statements::capture();
    sandbox::ingest(&fx.deps, "th-1", &batch(1, events))
        .await
        .unwrap();
    let statements = capture.finish();
    assert_eq!(
        with(&statements, "SET untitled = false"),
        1,
        "{}",
        tally(&statements)
    );
}
