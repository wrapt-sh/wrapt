//! Compaction (WK2a E3/E6, plan D7): old rows fold into the snapshot only when older than 60 s
//! and already projected; overlapping compactors serialize; a load during a compaction reads one
//! consistent view.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::semicolon_if_nothing_returned
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{Notify, watch};
use uuid::Uuid;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_notes::collab::{
    COMPACT_KIND, CollabHooks, CommitFault, CommitSite, LoadOptions, MIN_ROW_AGE, candidates,
    compact_job, compact_note, compact_schedule, load_document,
};
use yrs::{GetString, Text, Transact};

use crate::support::Fx;
use crate::support::collab::{stored_text, update_rows};
use crate::support::user;

/// Updates that build "one two three four ..." one word at a time.
#[allow(clippy::let_and_return)]
fn updates(words: &[&str]) -> Vec<Vec<u8>> {
    let doc = wrapt_doc_format::yjs::new_doc(Some(5));
    let out = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&out);
    doc.observe_update_v1("c", move |_, e| sink.lock().unwrap().push(e.update.clone()))
        .unwrap();
    let text = doc.get_or_insert_text("t");
    for word in words {
        let len = text.get_string(&doc.transact()).chars().count() as u32;
        text.insert(&mut doc.transact_mut(), len, word);
    }
    let all = out.lock().unwrap().clone();
    all
}

fn at(fx: &Fx, age: u64) -> Timestamp {
    let now = fx.clock.now().as_jiff();
    Timestamp::from_jiff(
        now.checked_sub(jiff::SignedDuration::from_secs(age as i64))
            .unwrap(),
    )
}

async fn row(fx: &Fx, note: Uuid, bytes: &[u8], age_secs: u64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO notes.doc_update (note_id, update, actor_ids, created_at)
         VALUES ($1, $2, ARRAY[$3]::uuid[], $4) RETURNING seq",
    )
    .bind(note)
    .bind(bytes)
    .bind(user(2).as_uuid())
    .bind(at(fx, age_secs))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn project(fx: &Fx, note: Uuid, doc_seq: i64) {
    sqlx::query(
        "INSERT INTO notes.projection (note_id, doc_seq, markdown, doc_json, plain_text, outline,
            block_index, refs, sections, size_bytes, projected_at)
         VALUES ($1, $2, '', '{}'::jsonb, '', '[]', '[]', '[]', '[]', 0, now())
         ON CONFLICT (note_id) DO UPDATE SET doc_seq = EXCLUDED.doc_seq",
    )
    .bind(note)
    .bind(doc_seq)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn snapshot_upto(fx: &Fx, note: Uuid) -> Option<i64> {
    sqlx::query_scalar("SELECT upto_seq FROM notes.doc_snapshot WHERE note_id = $1")
        .bind(note)
        .fetch_optional(fx.test.admin())
        .await
        .unwrap()
}

async fn compact(fx: &Fx, note: Uuid) -> wrapt_notes::collab::CompactOutcome {
    compact_note(fx.test.db(), &fx.deps.clock, None, note, MIN_ROW_AGE)
        .await
        .unwrap()
}

#[tokio::test]
async fn old_projected_rows_fold_into_a_snapshot_and_the_document_is_unchanged() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut last = 0;
    for bytes in updates(&["one", " two", " three", " four"]) {
        last = row(&fx, note, &bytes, 300).await;
    }
    project(&fx, note, last).await;
    let before = stored_text(&fx, note).await;
    assert_eq!(before, "one two three four");
    let outcome = compact(&fx, note).await;
    assert_eq!((outcome.folded, outcome.upto_seq), (4, last));
    assert!(update_rows(&fx, note).await.is_empty());
    assert_eq!(snapshot_upto(&fx, note).await, Some(last));
    assert_eq!(stored_text(&fx, note).await, before);
    // New rows after the snapshot load on top of it.
    let more = updates(&["one", " two", " three", " four", " five"]);
    row(&fx, note, &more[4], 5).await;
    assert_eq!(stored_text(&fx, note).await, "one two three four five");
}

#[tokio::test]
async fn only_rows_older_than_60_seconds_and_not_newer_than_the_projection_fold() {
    let fx = Fx::new().await;
    let words = ["a", "b", "c", "d"];
    // Young rows stay.
    let note = fx.page().await;
    let mut seqs = Vec::new();
    for (bytes, age) in updates(&words).iter().zip([300, 200, 30, 20]) {
        seqs.push(row(&fx, note, bytes, age).await);
    }
    project(&fx, note, seqs[3]).await;
    assert_eq!(compact(&fx, note).await.folded, 2);
    assert_eq!(update_rows(&fx, note).await.len(), 2);

    // Rows newer than the projection stay.
    let note = fx.page().await;
    let mut seqs = Vec::new();
    for bytes in updates(&words) {
        seqs.push(row(&fx, note, &bytes, 600).await);
    }
    project(&fx, note, seqs[1]).await;
    let outcome = compact(&fx, note).await;
    assert_eq!((outcome.folded, outcome.upto_seq), (2, seqs[1]));
    assert_eq!(stored_text(&fx, note).await, "abcd");

    // Without a projection nothing folds: attribution has not reached it.
    let note = fx.page().await;
    for bytes in updates(&words) {
        row(&fx, note, &bytes, 600).await;
    }
    assert_eq!(compact(&fx, note).await.folded, 0);
    assert_eq!(update_rows(&fx, note).await.len(), 4);

    // A young row stops the fold even when later rows are old (seq order is commit order).
    let note = fx.page().await;
    let mut seqs = Vec::new();
    for (bytes, age) in updates(&words).iter().zip([300, 30, 300, 300]) {
        seqs.push(row(&fx, note, bytes, age).await);
    }
    project(&fx, note, seqs[3]).await;
    assert_eq!(compact(&fx, note).await.folded, 1);
    assert_eq!(stored_text(&fx, note).await, "abcd");
}

#[tokio::test]
async fn a_repeated_compaction_never_lowers_the_snapshot() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut last = 0;
    for bytes in updates(&["x", "y"]) {
        last = row(&fx, note, &bytes, 300).await;
    }
    project(&fx, note, last).await;
    assert_eq!(compact(&fx, note).await.upto_seq, last);
    let again = compact(&fx, note).await;
    assert_eq!((again.folded, again.upto_seq), (0, last));
    assert_eq!(snapshot_upto(&fx, note).await, Some(last));
    // A snapshot that is already further than the rows leaves them alone (never lowered).
    sqlx::query("UPDATE notes.doc_snapshot SET upto_seq = upto_seq + 10 WHERE note_id = $1")
        .bind(note)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(compact(&fx, note).await.upto_seq, last + 10);
}

struct Gate {
    open: watch::Sender<bool>,
    entered: Notify,
    locked: AtomicUsize,
    hold_commit: bool,
}

#[async_trait]
impl CollabHooks for Gate {
    async fn after_compact_lock(&self, _note: Uuid) {
        if self.hold_commit {
            return;
        }
        self.locked.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_waiters();
        let mut open = self.open.subscribe();
        let _ = open.wait_for(|o| *o).await;
    }

    async fn before_commit(&self, site: CommitSite, _note: Uuid) {
        if self.hold_commit && site == CommitSite::Compaction {
            self.locked.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_waiters();
            let mut open = self.open.subscribe();
            let _ = open.wait_for(|o| *o).await;
        }
    }

    fn commit_fault(&self, _site: CommitSite, _note: Uuid) -> CommitFault {
        CommitFault::None
    }
}

fn gate(hold_commit: bool) -> Arc<Gate> {
    Arc::new(Gate {
        open: watch::channel(false).0,
        entered: Notify::new(),
        locked: AtomicUsize::new(0),
        hold_commit,
    })
}

#[tokio::test]
async fn two_compactions_started_together_serialize_and_end_with_the_newest_snapshot() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut last = 0;
    for bytes in updates(&["p", "q", "r"]) {
        last = row(&fx, note, &bytes, 300).await;
    }
    project(&fx, note, last).await;
    let hooks = gate(false);
    let dyn_hooks: Arc<dyn CollabHooks> = hooks.clone();
    let entered = hooks.entered.notified();
    tokio::pin!(entered);
    entered.as_mut().enable();
    let first = {
        let (db, clock, hooks) = (
            fx.test.db().clone(),
            fx.deps.clock.clone(),
            dyn_hooks.clone(),
        );
        tokio::spawn(
            async move { compact_note(&db, &clock, Some(&hooks), note, MIN_ROW_AGE).await },
        )
    };
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("the first holds the lock");
    let second = {
        let (db, clock, hooks) = (fx.test.db().clone(), fx.deps.clock.clone(), dyn_hooks);
        tokio::spawn(
            async move { compact_note(&db, &clock, Some(&hooks), note, MIN_ROW_AGE).await },
        )
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second waits for the compaction lock"
    );
    assert_eq!(hooks.locked.load(Ordering::SeqCst), 1);
    hooks.open.send_replace(true);
    let first = first.await.unwrap().unwrap();
    let second = second.await.unwrap().unwrap();
    assert_eq!(
        first.folded + second.folded,
        3,
        "no row folded twice or lost"
    );
    assert_eq!(snapshot_upto(&fx, note).await, Some(last));
    assert!(update_rows(&fx, note).await.is_empty());
    assert_eq!(stored_text(&fx, note).await, "pqr");
}

#[tokio::test]
async fn a_load_while_a_compaction_is_uncommitted_reads_the_state_before_and_after_it_the_same_document()
 {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut last = 0;
    for bytes in updates(&["alpha ", "beta ", "gamma"]) {
        last = row(&fx, note, &bytes, 300).await;
    }
    project(&fx, note, last).await;
    let hooks = gate(true);
    let dyn_hooks: Arc<dyn CollabHooks> = hooks.clone();
    let entered = hooks.entered.notified();
    tokio::pin!(entered);
    entered.as_mut().enable();
    let compaction = {
        let (db, clock) = (fx.test.db().clone(), fx.deps.clock.clone());
        tokio::spawn(
            async move { compact_note(&db, &clock, Some(&dyn_hooks), note, MIN_ROW_AGE).await },
        )
    };
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("the compaction is about to commit");
    // Before the commit: the old snapshot and every row.
    let during = load_document(fx.test.db(), note, &LoadOptions::default())
        .await
        .unwrap();
    assert_eq!(during.snapshot_upto, 0);
    assert_eq!(during.rows, 3);
    hooks.open.send_replace(true);
    compaction.await.unwrap().unwrap();
    let after = load_document(fx.test.db(), note, &LoadOptions::default())
        .await
        .unwrap();
    assert_eq!(after.snapshot_upto, last);
    assert_eq!(after.rows, 0);
    for loaded in [&during, &after] {
        let text = loaded.doc.get_or_insert_text("t");
        assert_eq!(text.get_string(&loaded.doc.transact()), "alpha beta gamma");
    }
}

#[tokio::test]
async fn loads_racing_a_compaction_never_see_a_mix() {
    let fx = Fx::new().await;
    for _ in 0..4 {
        let note = fx.page().await;
        let mut last = 0;
        for bytes in updates(&["one ", "two ", "three ", "four"]) {
            last = row(&fx, note, &bytes, 300).await;
        }
        project(&fx, note, last).await;
        let compaction = {
            let (db, clock) = (fx.test.db().clone(), fx.deps.clock.clone());
            tokio::spawn(async move { compact_note(&db, &clock, None, note, MIN_ROW_AGE).await })
        };
        for _ in 0..6 {
            assert_eq!(stored_text(&fx, note).await, "one two three four");
        }
        compaction.await.unwrap().unwrap();
        assert_eq!(stored_text(&fx, note).await, "one two three four");
    }
}

#[tokio::test]
async fn candidates_are_documents_with_many_rows_many_bytes_or_an_idle_tail() {
    let fx = Fx::new().await;
    let many = fx.page().await;
    let (quiet, idle, big) = (fx.page().await, fx.page().await, fx.page().await);
    let one = updates(&["x"]).remove(0);
    for _ in 0..201 {
        row(&fx, many, &one, 5).await;
    }
    row(&fx, quiet, &one, 5).await;
    row(&fx, idle, &one, 11 * 60).await;
    let large = vec![0_u8; 1_100_000];
    // Not a valid update, but candidates only count bytes.
    row(&fx, big, &large, 5).await;
    let found = candidates(fx.test.db(), &fx.deps.clock, 50).await.unwrap();
    assert!(found.contains(&many));
    assert!(found.contains(&idle));
    assert!(found.contains(&big));
    assert!(!found.contains(&quiet));
}

#[test]
fn the_job_and_its_schedule_are_declared() {
    let (spec, _) = compact_job(Arc::new(wrapt_core::time::SystemClock));
    assert_eq!(spec.kind, COMPACT_KIND);
    assert_eq!(spec.queue, "maintenance");
    let schedule = compact_schedule();
    assert_eq!(schedule.kind, COMPACT_KIND);
    assert_eq!(schedule.cron, "*/5 * * * *");
}
