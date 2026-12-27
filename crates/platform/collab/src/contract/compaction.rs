//! Compaction (Notes `collab_compaction`, plan D7): old rows fold into the snapshot only when
//! older than 60 s and already consumed by the module; overlapping compactors serialize; a load
//! during a compaction reads one consistent view.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::semicolon_if_nothing_returned,
    missing_docs
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use sqlx::AssertSqlSafe;
use tokio::sync::{Notify, watch};
use uuid::Uuid;
use yrs::{GetString, Transact};

use super::Wrapt;
use super::support::{insert_row, schema, snapshot_upto, source, stored_text, update_rows};
use crate::authority::DocId;
use crate::compact::{
    CompactOutcome, MIN_ROW_AGE, candidates, compact_doc, compact_job, compact_kind,
    compact_schedule,
};
use crate::error::CollabError;
use crate::hooks::{CollabHooks, CommitFault, CommitSite};
use crate::loader::{LoadOptions, load_document};

fn updates(words: &[&str]) -> Vec<Vec<u8>> {
    source(5, words).1
}

async fn project(h: &dyn Wrapt, doc: DocId, seq: i64) {
    if h.has_projection() {
        assert!(h.project(doc, seq).await, "the wrapt has a projection");
    }
}

async fn compact(h: &dyn Wrapt, doc: DocId) -> CompactOutcome {
    let store = h.store();
    compact_doc(h.db(), &*store, &h.clock(), None, doc, MIN_ROW_AGE)
        .await
        .unwrap()
}

pub async fn old_projected_rows_fold_into_a_snapshot_and_the_document_is_unchanged(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let mut last = 0;
    for bytes in updates(&["one", " two", " three", " four"]) {
        last = insert_row(h, note, &bytes, 300).await;
    }
    project(h, note, last).await;
    let before = stored_text(h, note).await;
    assert_eq!(before, "one two three four");
    let outcome = compact(h, note).await;
    assert_eq!((outcome.folded, outcome.upto_seq), (4, last));
    assert!(update_rows(h, note).await.is_empty());
    assert_eq!(snapshot_upto(h, note).await, Some(last));
    assert_eq!(stored_text(h, note).await, before);
    // New rows after the snapshot load on top of it.
    let more = updates(&["one", " two", " three", " four", " five"]);
    insert_row(h, note, &more[4], 5).await;
    assert_eq!(stored_text(h, note).await, "one two three four five");
}

pub async fn only_rows_older_than_60_seconds_and_not_newer_than_the_projection_fold(h: &dyn Wrapt) {
    let words = ["a", "b", "c", "d"];
    // Young rows stay.
    let note = h.create_doc().await;
    let mut seqs = Vec::new();
    for (bytes, age) in updates(&words).iter().zip([300, 200, 30, 20]) {
        seqs.push(insert_row(h, note, bytes, age).await);
    }
    project(h, note, seqs[3]).await;
    assert_eq!(compact(h, note).await.folded, 2);
    assert_eq!(update_rows(h, note).await.len(), 2);

    // A young row stops the fold even when later rows are old (seq order is commit order).
    let note = h.create_doc().await;
    let mut seqs = Vec::new();
    for (bytes, age) in updates(&words).iter().zip([300, 30, 300, 300]) {
        seqs.push(insert_row(h, note, bytes, age).await);
    }
    project(h, note, seqs[3]).await;
    assert_eq!(compact(h, note).await.folded, 1);
    assert_eq!(stored_text(h, note).await, "abcd");

    if h.has_projection() {
        // Rows newer than the projection stay.
        let note = h.create_doc().await;
        let mut seqs = Vec::new();
        for bytes in updates(&words) {
            seqs.push(insert_row(h, note, &bytes, 600).await);
        }
        project(h, note, seqs[1]).await;
        let outcome = compact(h, note).await;
        assert_eq!((outcome.folded, outcome.upto_seq), (2, seqs[1]));
        assert_eq!(stored_text(h, note).await, "abcd");

        // Without a projection nothing folds: the module has not consumed the rows.
        let note = h.create_doc().await;
        for bytes in updates(&words) {
            insert_row(h, note, &bytes, 600).await;
        }
        assert_eq!(compact(h, note).await.folded, 0);
        assert_eq!(update_rows(h, note).await.len(), 4);
    }
}

pub async fn a_repeated_compaction_never_lowers_the_snapshot(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let mut last = 0;
    for bytes in updates(&["x", "y"]) {
        last = insert_row(h, note, &bytes, 300).await;
    }
    project(h, note, last).await;
    assert_eq!(compact(h, note).await.upto_seq, last);
    let again = compact(h, note).await;
    assert_eq!((again.folded, again.upto_seq), (0, last));
    assert_eq!(snapshot_upto(h, note).await, Some(last));
    // A snapshot that is already further than the rows leaves them alone (never lowered).
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE {}.doc_snapshot SET upto_seq = upto_seq + 10 WHERE doc_id = $1",
        schema(h)
    )))
    .bind(note)
    .execute(h.admin())
    .await
    .unwrap();
    assert_eq!(compact(h, note).await.upto_seq, last + 10);
}

struct Gate {
    open: watch::Sender<bool>,
    entered: Notify,
    locked: AtomicUsize,
    hold_commit: bool,
}

#[async_trait]
impl CollabHooks for Gate {
    async fn after_compact_lock(&self, _doc: DocId) {
        if self.hold_commit {
            return;
        }
        self.locked.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_waiters();
        let mut open = self.open.subscribe();
        let _ = open.wait_for(|o| *o).await;
    }

    async fn before_commit(&self, site: CommitSite, _doc: DocId) {
        if self.hold_commit && site == CommitSite::Compaction {
            self.locked.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_waiters();
            let mut open = self.open.subscribe();
            let _ = open.wait_for(|o| *o).await;
        }
    }

    fn commit_fault(&self, _site: CommitSite, _doc: DocId) -> CommitFault {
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

pub async fn two_compactions_started_together_serialize_and_end_with_the_newest_snapshot(
    h: &dyn Wrapt,
) {
    let note = h.create_doc().await;
    let mut last = 0;
    for bytes in updates(&["p", "q", "r"]) {
        last = insert_row(h, note, &bytes, 300).await;
    }
    project(h, note, last).await;
    let hooks = gate(false);
    let dyn_hooks: Arc<dyn CollabHooks> = hooks.clone();
    let entered = hooks.entered.notified();
    tokio::pin!(entered);
    entered.as_mut().enable();
    let spawn = |hooks: Arc<dyn CollabHooks>| {
        let (db, store, clock) = (h.db().clone(), h.store(), h.clock());
        tokio::spawn(async move {
            compact_doc(&db, &*store, &clock, Some(&hooks), note, MIN_ROW_AGE).await
        })
    };
    let first = spawn(dyn_hooks.clone());
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("the first holds the lock");
    let second = spawn(dyn_hooks);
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
    assert_eq!(snapshot_upto(h, note).await, Some(last));
    assert!(update_rows(h, note).await.is_empty());
    assert_eq!(stored_text(h, note).await, "pqr");
}

pub async fn a_load_while_a_compaction_is_uncommitted_reads_the_same_document_before_and_after(
    h: &dyn Wrapt,
) {
    let note = h.create_doc().await;
    let mut last = 0;
    for bytes in updates(&["alpha ", "beta ", "gamma"]) {
        last = insert_row(h, note, &bytes, 300).await;
    }
    project(h, note, last).await;
    let hooks = gate(true);
    let dyn_hooks: Arc<dyn CollabHooks> = hooks.clone();
    let entered = hooks.entered.notified();
    tokio::pin!(entered);
    entered.as_mut().enable();
    let compaction = {
        let (db, store, clock) = (h.db().clone(), h.store(), h.clock());
        tokio::spawn(async move {
            compact_doc(&db, &*store, &clock, Some(&dyn_hooks), note, MIN_ROW_AGE).await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("the compaction is about to commit");
    let store = h.store();
    // Before the commit: the old snapshot and every row.
    let during = load_document(h.db(), &*store, note, &LoadOptions::default())
        .await
        .unwrap();
    assert_eq!(during.snapshot_upto, 0);
    assert_eq!(during.rows, 3);
    hooks.open.send_replace(true);
    compaction.await.unwrap().unwrap();
    let after = load_document(h.db(), &*store, note, &LoadOptions::default())
        .await
        .unwrap();
    assert_eq!(after.snapshot_upto, last);
    assert_eq!(after.rows, 0);
    for loaded in [&during, &after] {
        let text = loaded.doc.get_or_insert_text("t");
        assert_eq!(text.get_string(&loaded.doc.transact()), "alpha beta gamma");
    }
}

pub async fn loads_racing_a_compaction_never_see_a_mix(h: &dyn Wrapt) {
    for _ in 0..4 {
        let note = h.create_doc().await;
        let mut last = 0;
        for bytes in updates(&["one ", "two ", "three ", "four"]) {
            last = insert_row(h, note, &bytes, 300).await;
        }
        project(h, note, last).await;
        let compaction = {
            let (db, store, clock) = (h.db().clone(), h.store(), h.clock());
            tokio::spawn(
                async move { compact_doc(&db, &*store, &clock, None, note, MIN_ROW_AGE).await },
            )
        };
        for _ in 0..6 {
            assert_eq!(stored_text(h, note).await, "one two three four");
        }
        compaction.await.unwrap().unwrap();
        assert_eq!(stored_text(h, note).await, "one two three four");
    }
}

pub async fn candidates_are_documents_with_many_rows_many_bytes_or_an_idle_tail(h: &dyn Wrapt) {
    let many = h.create_doc().await;
    let (quiet, idle, big) = (
        h.create_doc().await,
        h.create_doc().await,
        h.create_doc().await,
    );
    let one = updates(&["x"]).remove(0);
    for _ in 0..201 {
        insert_row(h, many, &one, 5).await;
    }
    insert_row(h, quiet, &one, 5).await;
    insert_row(h, idle, &one, 11 * 60).await;
    let large = vec![0_u8; 1_100_000];
    // Not a valid update, but candidates only count bytes.
    insert_row(h, big, &large, 5).await;
    let store = h.store();
    let found = candidates(h.db(), &*store, &h.clock(), 50).await.unwrap();
    assert!(found.contains(&many));
    assert!(found.contains(&idle));
    assert!(found.contains(&big));
    assert!(!found.contains(&quiet));
}

pub async fn compacting_a_missing_document_is_doc_gone(h: &dyn Wrapt) {
    let store = h.store();
    let err = compact_doc(
        h.db(),
        &*store,
        &h.clock(),
        None,
        Uuid::now_v7(),
        MIN_ROW_AGE,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, CollabError::DocGone), "{err}");
}

pub async fn the_job_and_its_schedule_are_declared(h: &dyn Wrapt) {
    let store = h.store();
    let kind = compact_kind(&*store);
    assert_eq!(kind, format!("{}.compact", schema(h)));
    let (spec, _) = compact_job(store.clone(), h.clock());
    assert_eq!(spec.kind, kind);
    assert_eq!(spec.queue, "maintenance");
    let schedule = compact_schedule(&*store);
    assert_eq!(schedule.kind, kind);
    assert_eq!(schedule.cron, "*/5 * * * *");
}
