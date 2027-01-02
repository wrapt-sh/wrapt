//! The module hooks over a real store: the [`DocumentHook`] normalizer's repairs are persisted
//! by the next flush like any other update, and [`CollabHooks::after_flush`] runs inside the
//! fenced flush transaction.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    missing_docs
)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use wrapt_db::Tx;
use yrs::{Doc, GetString, Text, Transact};

use super::Wrapt;
use super::support::{Client, Collab, fast, person, stored_text, update_rows};
use crate::error::CollabError;
use crate::hooks::{CollabHooks, DocumentHook, FlushEvent};

/// Gives an empty document a heading and rewrites `bad` to `good`.
struct Normalizer;

impl DocumentHook for Normalizer {
    fn on_load(&self, doc: &mut Doc) {
        let t = doc.get_or_insert_text("t");
        if t.get_string(&doc.transact()).is_empty() {
            t.insert(&mut doc.transact_mut(), 0, "# ");
        }
    }

    fn after_update(&self, doc: &mut Doc, _origin: Option<i64>) {
        let t = doc.get_or_insert_text("t");
        let text = t.get_string(&doc.transact());
        if let Some(at) = text.find("bad") {
            let at = text[..at].chars().count() as u32;
            let mut txn = doc.transact_mut();
            t.remove_range(&mut txn, at, 3);
            t.insert(&mut txn, at, "good");
        }
    }
}

pub async fn the_document_hook_repairs_on_load_and_after_updates_and_the_repair_is_flushed(
    h: &dyn Wrapt,
) {
    let note = h.create_doc().await;
    let mut config = fast();
    config.document_hook = Some(Arc::new(Normalizer));
    let collab = Collab::leader(h, config).await;
    let mut client = Client::new(note, person(2));
    client.join(collab.registry(), true, false).await;
    assert_eq!(
        client.text(),
        "# ",
        "the load repair reaches the joining client"
    );
    client.insert(2, "bad idea").await;
    client.pump_for(Duration::from_millis(300)).await;
    assert_eq!(
        client.text(),
        "# good idea",
        "the repair is broadcast to the sender too"
    );
    // The repair is persisted by the flush that persists the client's update.
    client.await_persisted(1, Duration::from_secs(3)).await;
    assert_eq!(stored_text(h, note).await, "# good idea");
    assert!(!update_rows(h, note).await.is_empty());
    // A second editor sees the repaired document.
    let mut other = Client::new(note, person(3));
    other.join(collab.registry(), true, false).await;
    assert_eq!(other.text(), "# good idea");
}

/// Takes its time for every change, so the next one is there before it is done.
pub(super) struct Slow;

impl DocumentHook for Slow {
    fn on_load(&self, _: &mut Doc) {}

    fn after_update(&self, _: &mut Doc, _: Option<i64>) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub async fn a_document_that_never_rests_is_saved_all_the_time(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let mut config = fast();
    config.document_hook = Some(Arc::new(Slow));
    let collab = Collab::leader(h, config).await;
    let mut client = Client::new(note, person(2));
    client.join(collab.registry(), true, false).await;
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_secs(1) {
        client.insert(0, "x").await;
    }
    client.pump();
    // It takes one change every five milliseconds and saves every sixty.
    let (sent, saved) = (client.sent, client.persisted);
    assert!(saved > 20, "{saved} of {sent} changes are saved");
}

struct AfterFlush {
    calls: AtomicUsize,
    fail_first: AtomicUsize,
    events: Mutex<Vec<FlushEvent>>,
}

#[async_trait]
impl CollabHooks for AfterFlush {
    async fn after_flush(&self, tx: &mut Tx, event: &FlushEvent) -> Result<(), CollabError> {
        // The transaction is usable: the hook can write in it.
        sqlx::query("SELECT 1")
            .execute(&mut **tx)
            .await
            .map_err(|e| CollabError::Hook(e.to_string()))?;
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self
            .fail_first
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(CollabError::Hook("refused by the test".to_owned()));
        }
        self.events.lock().unwrap().push(*event);
        Ok(())
    }
}

pub async fn after_flush_runs_in_the_flush_transaction_and_a_failure_rolls_it_back(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let hooks = Arc::new(AfterFlush {
        calls: AtomicUsize::new(0),
        fail_first: AtomicUsize::new(2),
        events: Mutex::new(Vec::new()),
    });
    let mut config = fast();
    let dyn_hooks: Arc<dyn CollabHooks> = hooks.clone();
    config.hooks = Some(dyn_hooks);
    let collab = Collab::leader(h, config).await;
    let mut client = Client::new(note, person(2));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "kept").await;
    client.await_persisted(1, Duration::from_secs(10)).await;
    // Two refused attempts rolled back; the third committed one row.
    assert_eq!(hooks.calls.load(Ordering::SeqCst), 3);
    assert_eq!(update_rows(h, note).await.len(), 1);
    let events = hooks.events.lock().unwrap().clone();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].doc, note);
    assert!(events[0].human);
    assert_eq!(events[0].doc_seq, update_rows(h, note).await[0].seq);
    assert_eq!(stored_text(h, note).await, "kept");
}
