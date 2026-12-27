//! The document actor and its persistence (WK2a E3, plan D7): loading, the flush, frame
//! acknowledgements, the limits, failures and uncertain commits, the write barrier, unloading and
//! the memory budget. Editors are in-memory fakes that talk to the registry.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::semicolon_if_nothing_returned
)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{Notify, watch};
use uuid::Uuid;
use wrapt_notes::collab::{
    ClosedReason, CollabConfig, CollabHooks, CommitFault, CommitSite, Inbound, LoadError,
    LoadOptions, OpenError, ReadOnlyReason, Retire, load_document,
};
use yrs::updates::encoder::Encode;
use yrs::{GetString, ReadTxn, Text, Transact};

use crate::support::collab::{Client, Collab, eventually_async, fast, stored_text, update_rows};
use crate::support::{Fx, user};

fn who(n: u128) -> Uuid {
    user(n).as_uuid()
}

/// Test seams: faults popped per flush commit, a gate that holds the transaction open, an
/// artificial delay, and counters of concurrent commits.
struct Hooks {
    faults: Mutex<VecDeque<CommitFault>>,
    gate: watch::Sender<bool>,
    entered: Notify,
    delay_ms: AtomicUsize,
    active: AtomicUsize,
    max_active: AtomicUsize,
}

impl Hooks {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            faults: Mutex::new(VecDeque::new()),
            gate: watch::channel(true).0,
            entered: Notify::new(),
            delay_ms: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
        })
    }

    fn close_gate(&self) {
        self.gate.send_replace(false);
    }

    fn open_gate(&self) {
        self.gate.send_replace(true);
    }

    fn fault(&self, fault: CommitFault) {
        self.faults.lock().unwrap().push_back(fault);
    }
}

#[async_trait]
impl CollabHooks for Hooks {
    async fn before_commit(&self, _site: CommitSite, _note: Uuid) {
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(now, Ordering::SeqCst);
        self.entered.notify_waiters();
        let delay = self.delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay as u64)).await;
        }
        let mut gate = self.gate.subscribe();
        let _ = gate.wait_for(|open| *open).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
    }

    fn commit_fault(&self, _site: CommitSite, _note: Uuid) -> CommitFault {
        self.faults.lock().unwrap().pop_front().unwrap_or_default()
    }
}

fn with_hooks(hooks: &Arc<Hooks>, mut config: CollabConfig) -> CollabConfig {
    let hooks: Arc<dyn CollabHooks> = hooks.clone();
    config.hooks = Some(hooks);
    config
}

/// A document built from `steps`, with the update each step produced (client id fixed).
fn source(steps: &[&str]) -> (yrs::Doc, Vec<Vec<u8>>) {
    let doc = wrapt_doc_format::yjs::new_doc(Some(77));
    let updates = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&updates);
    doc.observe_update_v1("src", move |_, e| {
        sink.lock().unwrap().push(e.update.clone())
    })
    .unwrap();
    let text = doc.get_or_insert_text("t");
    for step in steps {
        let len = text.get_string(&doc.transact()).chars().count() as u32;
        text.insert(&mut doc.transact_mut(), len, step);
    }
    let all = updates.lock().unwrap().clone();
    (doc, all)
}

async fn insert_update(fx: &Fx, note: Uuid, bytes: &[u8]) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO notes.doc_update (note_id, update, actor_ids, created_at)
         VALUES ($1, $2, ARRAY[$3]::uuid[], now()) RETURNING seq",
    )
    .bind(note)
    .bind(bytes)
    .bind(who(2))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_document_loads_from_its_snapshot_and_the_updates_after_it() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let (_, updates) = source(&["Hello", " brave", " world"]);
    // The snapshot holds the first update; the row it folded is still in the table (ignored).
    let first = insert_update(&fx, note, &updates[0]).await;
    insert_update(&fx, note, &updates[1]).await;
    let last = insert_update(&fx, note, &updates[2]).await;
    let (snapshot_doc, _) = source(&["Hello"]);
    let state =
        zstd::bulk::compress(&wrapt_doc_format::yjs::encode_state(&snapshot_doc), 3).unwrap();
    sqlx::query(
        "INSERT INTO notes.doc_snapshot (note_id, upto_seq, state, state_vector, created_at)
         VALUES ($1, $2, $3, ''::bytea, now())",
    )
    .bind(note)
    .bind(first)
    .bind(state)
    .execute(fx.test.admin())
    .await
    .unwrap();

    let collab = Collab::leader(&fx.deps, fast()).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    assert_eq!(client.info.as_ref().unwrap().doc_seq, last);
    assert_eq!(client.text(), "Hello brave world");
    // The loader reads the same view.
    assert_eq!(stored_text(&fx, note).await, "Hello brave world");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loading_a_missing_or_trashed_note_is_not_found() {
    let fx = Fx::new().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let err = collab.registry().open(Uuid::now_v7()).await.unwrap_err();
    assert!(matches!(err, OpenError::NotFound), "{err}");
    let note = fx.page().await;
    sqlx::query(
        "UPDATE notes.note SET deleted_at = now(), trash_batch = gen_random_uuid() WHERE id = $1",
    )
    .bind(note)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let err = collab.registry().open(note).await.unwrap_err();
    assert!(matches!(err, OpenError::NotFound), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_standby_cannot_open_documents() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let collab = Collab::start(&fx.deps, fast());
    let err = collab.registry().open(note).await.unwrap_err();
    assert!(matches!(err, OpenError::NotLeader), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_is_flushed_within_the_interval_and_then_acknowledged() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut config = fast();
    config.flush_interval = Duration::from_millis(400);
    let collab = Collab::leader(&fx.deps, config).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "Fictional text").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        update_rows(&fx, note).await.is_empty(),
        "not flushed before the interval"
    );
    client.pump();
    assert_eq!(client.persisted, 0);
    client.await_persisted(1, Duration::from_secs(3)).await;
    let rows = update_rows(&fx, note).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].actors, vec![who(2)]);
    assert_eq!(stored_text(&fx, note).await, "Fictional text");
    // The client hint was written.
    let hints: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM notes.doc_client WHERE note_id = $1 AND actor_id = $2",
    )
    .bind(note)
    .bind(who(2))
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(hints, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_write_is_in_flight_and_commits_keep_the_buffer_order() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = Hooks::new();
    hooks.delay_ms.store(150, Ordering::SeqCst);
    let mut config = with_hooks(&hooks, fast());
    config.flush_interval = Duration::from_millis(20);
    let collab = Collab::leader(&fx.deps, config).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    for (i, ch) in ["a", "b", "c", "d", "e"].iter().enumerate() {
        client.insert(i as u32, ch).await;
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    client.await_persisted(5, Duration::from_secs(10)).await;
    assert_eq!(
        hooks.max_active.load(Ordering::SeqCst),
        1,
        "one write in flight"
    );
    let rows = update_rows(&fx, note).await;
    assert!(
        rows.len() >= 2,
        "the slowed flush batched but wrote more than once"
    );
    assert!(rows.windows(2).all(|w| w[0].seq < w[1].seq));
    assert_eq!(stored_text(&fx, note).await, "abcde");
    // Acknowledgements only grow.
    assert!(
        client.acks.windows(2).all(|w| w[0] < w[1]),
        "{:?}",
        client.acks
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_only_update_is_acknowledged_after_its_flush_commits() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = Hooks::new();
    let collab = Collab::leader(&fx.deps, with_hooks(&hooks, fast())).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "abc").await;
    client.await_persisted(1, Duration::from_secs(3)).await;

    // The next flush is held inside its transaction.
    hooks.close_gate();
    let entered = hooks.entered.notified();
    tokio::pin!(entered);
    entered.as_mut().enable();
    client.delete(1, 1).await;
    tokio::time::timeout(Duration::from_secs(3), entered)
        .await
        .expect("the flush started");
    client.pump_for(Duration::from_millis(200)).await;
    assert_eq!(
        client.persisted, 1,
        "the deletion is not acknowledged before it commits"
    );
    // (The loader would wait for the held transaction; the table shows only the first row.)
    assert_eq!(update_rows(&fx, note).await.len(), 1);
    hooks.open_gate();
    client.await_persisted(2, Duration::from_secs(3)).await;
    assert_eq!(stored_text(&fx, note).await, "ac");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frames_that_change_nothing_during_a_flush_are_acknowledged_when_it_commits() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = Hooks::new();
    let collab = Collab::leader(&fx.deps, with_hooks(&hooks, fast())).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "abc").await;
    client.await_persisted(1, Duration::from_secs(3)).await;

    hooks.close_gate();
    let entered = hooks.entered.notified();
    tokio::pin!(entered);
    entered.as_mut().enable();
    let update = client.insert(3, "d").await;
    tokio::time::timeout(Duration::from_secs(3), entered)
        .await
        .expect("the flush started");
    // While the flush is held: a duplicate of the update and an empty SyncStep2 change nothing.
    client.send(Inbound::Update(update)).await;
    let empty = yrs::Doc::new()
        .transact()
        .encode_state_as_update_v1(&yrs::StateVector::default());
    client.send(Inbound::Step2(empty)).await;
    client.pump_for(Duration::from_millis(200)).await;
    assert_eq!(
        client.persisted, 1,
        "nothing is acknowledged before the commit"
    );
    hooks.open_gate();
    client.await_persisted(3, Duration::from_secs(3)).await;
    assert_eq!(stored_text(&fx, note).await, "abcd");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deletion_lost_in_a_crash_is_resent_by_the_resyncing_client_and_acknowledged() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut config = fast();
    config.flush_interval = Duration::from_millis(100);
    let collab = Collab::leader(&fx.deps, config).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "abc").await;
    client.await_persisted(1, Duration::from_secs(3)).await;

    // The deletion is applied, but the leader dies before the flush.
    collab.registry().retire_all(Retire::Crash).await;
    // (Sent after the crash: the actor is gone, nothing acknowledges it.)
    client.doc.get_or_insert_text("t");
    {
        let text = client.doc.get_or_insert_text("t");
        text.remove_range(&mut client.doc.transact_mut(), 1, 1);
    }
    client.pump_for(Duration::from_millis(300)).await;
    assert_eq!(client.persisted, 1);
    assert_eq!(client.text(), "ac");
    assert_eq!(
        stored_text(&fx, note).await,
        "abc",
        "the deletion never reached the database"
    );

    // The client reconnects and resyncs: its SyncStep2 carries the whole delete set.
    client.session = {
        let (session, rx) = wrapt_notes::collab::SessionHandle::channel(who(2));
        client.rx = rx;
        session
    };
    client.join(collab.registry(), true, true).await;
    client.await_persisted(1, Duration::from_secs(3)).await;
    assert_eq!(stored_text(&fx, note).await, "ac");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acknowledgements_of_an_earlier_flush_come_first_and_never_exceed_the_committed_frames() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = Hooks::new();
    hooks.delay_ms.store(120, Ordering::SeqCst);
    let mut config = with_hooks(&hooks, fast());
    config.flush_interval = Duration::from_millis(20);
    let collab = Collab::leader(&fx.deps, config).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    for i in 0..6_u32 {
        client.insert(i, "x").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Every acknowledgement received so far is backed by the database.
        client.pump();
        let stored = stored_text(&fx, note).await.chars().count() as u64;
        assert!(
            client.persisted <= stored,
            "acknowledged {} but only {stored} frames are stored",
            client.persisted
        );
    }
    client.await_persisted(6, Duration::from_secs(10)).await;
    assert!(
        client.acks.windows(2).all(|w| w[0] < w[1]),
        "{:?}",
        client.acks
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_no_op_frame_behind_another_sessions_buffered_identical_update_waits_for_that_flush() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut config = fast();
    config.flush_interval = Duration::from_millis(500);
    let collab = Collab::leader(&fx.deps, config).await;
    let mut a = Client::new(note, who(2));
    let mut b = Client::new(note, who(3));
    a.join(collab.registry(), true, false).await;
    b.join(collab.registry(), true, false).await;
    let update = a.insert(0, "same").await;
    // B sends exactly the same update (already applied: a no-op for the document).
    b.send(Inbound::Update(update)).await;
    a.pump_for(Duration::from_millis(100)).await;
    b.pump();
    assert_eq!(
        (a.persisted, b.persisted),
        (0, 0),
        "nothing is acknowledged before the flush"
    );
    a.await_persisted(1, Duration::from_secs(3)).await;
    b.await_persisted(1, Duration::from_secs(3)).await;
    assert_eq!(
        update_rows(&fx, note).await.len(),
        1,
        "the no-op wrote nothing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_large_updates_become_two_rows_in_one_transaction_acknowledged_together() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut config = fast();
    config.flush_interval = Duration::from_millis(500);
    let collab = Collab::leader(&fx.deps, config).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    let big = "x".repeat(1_500_000);
    client.insert(0, &big).await;
    client.insert(1_500_000, &big).await;
    client.await_persisted(2, Duration::from_secs(10)).await;
    let rows = update_rows(&fx, note).await;
    assert_eq!(rows.len(), 2, "merged rows stay under 2 MB");
    assert_eq!(rows[0].xmin, rows[1].xmin, "one transaction");
    assert_eq!(client.acks, vec![2], "acknowledged together");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_5_mb_first_sync_step2_is_accepted_but_a_second_one_and_a_3_mb_update_end_the_session() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let collab = Collab::leader(&fx.deps, fast()).await;

    // The first SyncStep2 after a join may carry a long offline period.
    let mut offline = Client::new(note, who(2));
    offline.handle = None;
    {
        let text = offline.doc.get_or_insert_text("t");
        text.insert(&mut offline.doc.transact_mut(), 0, &"y".repeat(5_000_000));
    }
    offline.join(collab.registry(), true, true).await;
    offline.await_persisted(1, Duration::from_secs(15)).await;
    assert!(offline.closed.is_empty());

    // A later SyncStep2 obeys the 2 MB limit.
    let (second, _) = source(&[&"z".repeat(3_000_000)]);
    let diff = second
        .transact()
        .encode_diff_v1(&yrs::StateVector::default());
    offline.send(Inbound::Step2(diff)).await;
    offline.pump_for(Duration::from_millis(300)).await;
    assert_eq!(offline.closed, vec![ClosedReason::Resync]);

    // So does a 3 MB Update frame.
    let mut other = Client::new(note, who(3));
    other.join(collab.registry(), true, false).await;
    let big = "w".repeat(3_000_000);
    other.insert(0, &big).await;
    other.pump_for(Duration::from_millis(300)).await;
    assert_eq!(other.closed, vec![ClosedReason::Resync]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flush_failing_before_commit_keeps_the_updates_and_retries() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = Hooks::new();
    hooks.fault(CommitFault::FailBeforeCommit);
    hooks.fault(CommitFault::FailBeforeCommit);
    let collab = Collab::leader(&fx.deps, with_hooks(&hooks, fast())).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "kept").await;
    client.pump_for(Duration::from_millis(100)).await;
    assert_eq!(client.persisted, 0);
    client.await_persisted(1, Duration::from_secs(10)).await;
    assert_eq!(stored_text(&fx, note).await, "kept");
    assert_eq!(
        update_rows(&fx, note).await.len(),
        1,
        "failed attempts left no rows"
    );
    assert!(client.socket_closes.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failures_for_longer_than_the_bound_close_the_sockets_with_1013() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = Hooks::new();
    for _ in 0..200 {
        hooks.fault(CommitFault::FailBeforeCommit);
    }
    let mut config = with_hooks(&hooks, fast());
    config.fail_close_after = Duration::from_millis(400);
    let collab = Collab::leader(&fx.deps, config).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "x").await;
    eventually_async(Duration::from_secs(10), || {
        client.pump();
        let done = client.socket_closes == vec![1013];
        async move { done }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_uncertain_commit_retires_the_actor_and_the_next_join_sees_the_committed_state() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = Hooks::new();
    hooks.fault(CommitFault::FailAfterCommit);
    let collab = Collab::leader(&fx.deps, with_hooks(&hooks, fast())).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    let first = client.handle.clone().unwrap();
    client.insert(0, "committed anyway").await;
    eventually_async(Duration::from_secs(5), || {
        client.pump();
        let done = client.socket_closes == vec![1013];
        async move { done }
    })
    .await;
    assert_eq!(
        client.persisted, 0,
        "an uncertain commit acknowledges nothing"
    );
    assert!(first.is_gone(), "the actor retired");
    // Postgres holds the truth.
    assert_eq!(stored_text(&fx, note).await, "committed anyway");
    let mut again = Client::new(note, who(3));
    again.join(collab.registry(), true, false).await;
    assert_eq!(again.text(), "committed anyway");
    assert_ne!(again.handle.as_ref().unwrap().note_id(), Uuid::nil());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_load_waits_for_an_open_write_transaction_and_sees_its_commit() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = Hooks::new();
    let collab = Collab::leader(&fx.deps, with_hooks(&hooks, fast())).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;

    hooks.close_gate();
    let entered = hooks.entered.notified();
    tokio::pin!(entered);
    entered.as_mut().enable();
    client.insert(0, "late").await;
    tokio::time::timeout(Duration::from_secs(3), entered)
        .await
        .expect("the flush holds its transaction");

    // The replacement load waits for the barrier.
    let db = fx.test.db().clone();
    let load = tokio::spawn(async move { load_document(&db, note, &LoadOptions::default()).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        !load.is_finished(),
        "the load waits for the write transaction"
    );
    hooks.open_gate();
    let loaded = tokio::time::timeout(Duration::from_secs(5), load)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = loaded.doc.get_or_insert_text("t");
    assert_eq!(
        text.get_string(&loaded.doc.transact()),
        "late",
        "the commit is visible"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_load_waiting_for_a_transaction_that_rolls_back_does_not_see_its_rows() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = Hooks::new();
    let mut config = with_hooks(&hooks, fast());
    config.retry_initial = Duration::from_secs(30);
    config.retry_max = Duration::from_secs(30);
    let collab = Collab::leader(&fx.deps, config).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;

    hooks.close_gate();
    hooks.fault(CommitFault::FailBeforeCommit);
    let entered = hooks.entered.notified();
    tokio::pin!(entered);
    entered.as_mut().enable();
    client.insert(0, "never").await;
    tokio::time::timeout(Duration::from_secs(3), entered)
        .await
        .expect("the flush holds its transaction");
    let db = fx.test.db().clone();
    let load = tokio::spawn(async move { load_document(&db, note, &LoadOptions::default()).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!load.is_finished());
    hooks.open_gate();
    let loaded = tokio::time::timeout(Duration::from_secs(5), load)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = loaded.doc.get_or_insert_text("t");
    assert_eq!(
        text.get_string(&loaded.doc.transact()),
        "",
        "the rolled back rows are not seen"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_load_waiting_longer_than_the_bound_fails() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = Hooks::new();
    let collab = Collab::leader(&fx.deps, with_hooks(&hooks, fast())).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    hooks.close_gate();
    let entered = hooks.entered.notified();
    tokio::pin!(entered);
    entered.as_mut().enable();
    client.insert(0, "held").await;
    tokio::time::timeout(Duration::from_secs(3), entered)
        .await
        .unwrap();
    let options = LoadOptions {
        lock_timeout: Duration::from_millis(300),
        ..LoadOptions::default()
    };
    let err = load_document(fx.test.db(), note, &options)
        .await
        .unwrap_err();
    assert!(matches!(err, LoadError::Timeout), "{err}");
    // A replacement actor opened through the registry would fail the same way.
    hooks.open_gate();
    client.await_persisted(1, Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_document_unloads_and_loads_again_on_demand() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut config = fast();
    config.idle_unload = Duration::from_millis(300);
    let collab = Collab::leader(&fx.deps, config).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "kept").await;
    client.await_persisted(1, Duration::from_secs(3)).await;
    let handle = client.handle.clone().unwrap();
    // With a session the actor stays.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!handle.is_gone());
    handle.leave(client.id()).await.unwrap();
    eventually_async(Duration::from_secs(5), || {
        let gone = handle.is_gone();
        async move { gone }
    })
    .await;
    eventually_async(Duration::from_secs(2), || {
        let open = collab.registry().open_documents();
        async move { open == 0 }
    })
    .await;
    let mut again = Client::new(note, who(3));
    again.join(collab.registry(), true, false).await;
    assert_eq!(again.text(), "kept");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unflushed_actor_does_not_unload() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut config = fast();
    config.idle_unload = Duration::from_millis(100);
    config.flush_interval = Duration::from_millis(700);
    let collab = Collab::leader(&fx.deps, config).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "pending").await;
    let handle = client.handle.clone().unwrap();
    handle.leave(client.id()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!handle.is_gone(), "pending changes keep the actor");
    eventually_async(Duration::from_secs(5), || async {
        !update_rows_empty(&fx, note).await
    })
    .await;
}

async fn update_rows_empty(fx: &Fx, note: Uuid) -> bool {
    update_rows(fx, note).await.is_empty()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_the_hard_limit_the_document_is_read_only() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut config = fast();
    config.soft_doc_bytes = 2_000;
    config.hard_doc_bytes = 6_000;
    let collab = Collab::leader(&fx.deps, config).await;
    let mut a = Client::new(note, who(2));
    let mut b = Client::new(note, who(3));
    a.join(collab.registry(), true, false).await;
    b.join(collab.registry(), true, false).await;
    a.insert(0, &"s".repeat(3_000)).await;
    a.pump_for(Duration::from_millis(150)).await;
    assert_eq!(a.warnings, 1, "the soft limit warns once");
    assert!(!a.read_only);
    a.insert(3_000, &"h".repeat(4_000)).await;
    a.pump_for(Duration::from_millis(150)).await;
    assert!(
        a.read_only && b.read_only || {
            b.pump();
            b.read_only
        },
        "the hard limit makes sessions read-only"
    );
    // Later updates are dropped.
    a.await_persisted(2, Duration::from_secs(3)).await;
    let before = stored_text(&fx, note).await;
    a.insert(7_000, "dropped").await;
    a.pump_for(Duration::from_millis(300)).await;
    assert_eq!(stored_text(&fx, note).await, before);
    // A new join is told too.
    let mut c = Client::new(note, who(4));
    c.join(collab.registry(), true, false).await;
    assert_eq!(
        c.info.as_ref().unwrap().read_only,
        Some(ReadOnlyReason::TooLarge)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_viewer_receives_updates_but_its_frames_are_dropped() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let collab = Collab::leader(&fx.deps, fast()).await;
    let mut editor = Client::new(note, who(2));
    let mut viewer = Client::new(note, who(3));
    editor.join(collab.registry(), true, false).await;
    viewer.join(collab.registry(), false, false).await;
    assert_eq!(
        viewer.info.as_ref().unwrap().read_only,
        Some(ReadOnlyReason::Role)
    );
    editor.insert(0, "visible").await;
    viewer.pump_for(Duration::from_millis(200)).await;
    assert_eq!(viewer.text(), "visible");
    viewer.insert(0, "ignored ").await;
    editor.pump_for(Duration::from_millis(300)).await;
    assert_eq!(editor.text(), "visible");
    assert_eq!(stored_text(&fx, note).await, "visible");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_graceful_shutdown_flushes_every_actor_and_closes_sockets_with_1012() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut config = fast();
    config.flush_interval = Duration::from_secs(3600);
    let mut collab = Collab::leader(&fx.deps, config).await;
    let mut client = Client::new(note, who(2));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "saved on exit").await;
    assert!(update_rows(&fx, note).await.is_empty());
    collab.stop().await;
    assert_eq!(stored_text(&fx, note).await, "saved on exit");
    client.pump();
    assert_eq!(client.socket_closes, vec![1012]);
    assert_eq!(
        client.persisted, 1,
        "the final flush acknowledged the frame"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_leader_loads_what_the_old_one_saved() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut old = Collab::leader(&fx.deps, fast()).await;
    let mut client = Client::new(note, who(2));
    client.join(old.registry(), true, false).await;
    client.insert(0, "survives").await;
    client.await_persisted(1, Duration::from_secs(3)).await;
    old.stop().await;
    let new = Collab::leader(&fx.deps, fast()).await;
    let mut reader = Client::new(note, who(3));
    reader.join(new.registry(), true, false).await;
    assert_eq!(reader.text(), "survives");
    // The first client resyncs its state with the new leader.
    client.session = {
        let (session, rx) = wrapt_notes::collab::SessionHandle::channel(who(2));
        client.rx = rx;
        session
    };
    client.join(new.registry(), true, true).await;
    client.insert(8, "!").await;
    client.await_persisted(2, Duration::from_secs(3)).await;
    assert_eq!(stored_text(&fx, note).await, "survives!");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_memory_budget_refuses_new_documents_until_idle_ones_unload() {
    let fx = Fx::new().await;
    let (first, second) = (fx.page().await, fx.page().await);
    let mut config = fast();
    config.memory_budget = 1;
    let collab = Collab::leader(&fx.deps, config).await;
    // An empty document still counts for something once it holds content.
    let mut a = Client::new(first, who(2));
    a.join(collab.registry(), true, false).await;
    a.insert(0, "occupies memory").await;
    a.await_persisted(1, Duration::from_secs(3)).await;
    let err = collab.registry().open(second).await.unwrap_err();
    assert!(matches!(err, OpenError::Capacity), "{err}");
    // Once the first has no session, it is unloaded to make room.
    a.handle.clone().unwrap().leave(a.id()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    collab.registry().open(second).await.expect("room was made");
}

#[test]
fn state_vectors_encode_for_the_join() {
    let (doc, _) = source(&["x"]);
    assert!(!doc.transact().state_vector().encode_v1().is_empty());
}
