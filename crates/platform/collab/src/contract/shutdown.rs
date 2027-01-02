//! A cancelled runtime leaves nothing behind (Notes `collab_shutdown`): `run` returns only after
//! the leader loop, the heartbeat, the LISTEN loop, the request dispatcher and the actors are
//! gone, and every database connection they opened is closed. Without that, dropping the test
//! database waits.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use yrs::{Doc, GetString, Transact};

use super::Wrapt;
use super::hooks::Slow;
use super::ops::{config_with, writer};
use super::support::{
    Client, Collab, eventually, fast, lock_backend, person, stored_text, terminate, update_rows,
};
use crate::authority::DocId;
use crate::config::CollabConfig;
use crate::error::NotSaved;
use crate::hooks::{CollabHooks, CommitFault, CommitSite, DocumentHook};
use crate::ops::{DocOps, DocRequest};
use crate::registry::OpenError;

/// Backends in the database that the wrapt's own pool does not account for.
async fn strays(h: &dyn Wrapt) -> i64 {
    let backends: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
         WHERE datname = current_database() AND backend_type = 'client backend'",
    )
    .fetch_one(h.admin())
    .await
    .unwrap();
    backends - i64::from(h.admin().size())
}

pub async fn a_cancelled_runtime_leaves_no_backend_and_no_task_behind(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let mut leader = Collab::leader(h, fast()).await;
    let mut standby = Collab::start(h, config_with(None));
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Everything a runtime does: an actor with a session, a queued request through the
    // dispatcher, the LISTEN connection and the standby's lock connection.
    let mut client = Client::new(note, person(1));
    client.join(leader.registry(), true, true).await;
    client.insert(0, "text").await;
    let queued = DocOps::with_runtime(standby.rt.clone());
    // The leader here has no handler: the request is refused, which still goes through the queue.
    let _ = queued
        .call(note, DocRequest::new("peek", json!({})), &writer(h))
        .await;
    assert!(
        strays(h).await > 0,
        "the runtimes hold connections while they run"
    );

    let started = tokio::time::Instant::now();
    leader.stop().await;
    standby.stop().await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "run returns promptly"
    );

    // The pool the module shares is closed by its owner; what is left would be a leak.
    h.db().pool().close().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(strays(h).await, 0, "no connection of the runtimes is left");
}

/// Refuses as many flushes as it is told to, and writes something by itself for a while.
#[derive(Default)]
struct Trouble {
    refuse: AtomicUsize,
    own: Duration,
}

#[async_trait]
impl CollabHooks for Trouble {
    fn commit_fault(&self, site: CommitSite, _: DocId) -> CommitFault {
        let one_less = |left: usize| left.checked_sub(1);
        let order = Ordering::SeqCst;
        if site == CommitSite::Flush && self.refuse.try_update(order, order, one_less).is_ok() {
            return CommitFault::FailBeforeCommit;
        }
        CommitFault::None
    }

    async fn finish(&self) {
        tokio::time::sleep(self.own).await;
    }
}

fn troubled(refuse: usize, own: Duration) -> CollabConfig {
    CollabConfig {
        // Nothing is saved before the stop.
        flush_interval: Duration::from_secs(60),
        graceful_flush_timeout: Duration::from_secs(1),
        hooks: Some(Arc::new(Trouble {
            refuse: AtomicUsize::new(refuse),
            own,
        })),
        ..fast()
    }
}

pub async fn a_stop_saves_every_document_even_at_the_second_attempt(h: &dyn Wrapt) {
    let mut collab = Collab::leader(h, troubled(3, Duration::ZERO)).await;
    let mut clients = Vec::new();
    for n in 1..4 {
        let mut client = Client::new(h.create_doc().await, person(n));
        client.join(collab.registry(), true, false).await;
        client.insert(0, "kept").await;
        assert_eq!(client.persisted, 0);
        clients.push(client);
    }
    collab.stop().await;
    for mut client in clients {
        client.pump();
        // First the client hears that it is saved, then the socket closes.
        assert_eq!(
            (client.persisted, &client.socket_closes[..]),
            (1, &[1012][..])
        );
        assert_eq!(stored_text(h, client.target).await, "kept");
    }
}

pub async fn a_stop_that_cannot_save_a_document_says_so(h: &dyn Wrapt) {
    let mut collab = Collab::leader(h, troubled(usize::MAX, Duration::ZERO)).await;
    let (lost, unchanged) = (h.create_doc().await, h.create_doc().await);
    let mut client = Client::new(lost, person(1));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "lost").await;
    let mut reader = Client::new(unchanged, person(2));
    reader.join(collab.registry(), true, false).await;
    let stopped = collab.stopped().await;
    assert_eq!(
        stopped,
        Err(NotSaved {
            documents: 1,
            late_writes: false
        })
    );
    client.pump();
    assert_eq!(
        (client.persisted, &client.socket_closes[..]),
        (0, &[1012][..])
    );
    assert_eq!(update_rows(h, lost).await.len(), 0);

    // The client still has it, and the next leader saves it.
    let next = Collab::leader(h, fast()).await;
    client.reconnect();
    client.join(next.registry(), true, true).await;
    client.await_persisted(1, Duration::from_secs(5)).await;
    assert_eq!(stored_text(h, lost).await, "lost");
}

/// A document can end badly before the stop: its actor breaks, or nobody knows what became of a
/// commit.
struct Broken;

impl DocumentHook for Broken {
    fn on_load(&self, _: &mut Doc) {}

    fn after_update(&self, doc: &mut Doc, _: Option<i64>) {
        let text = doc.get_or_insert_text("t").get_string(&doc.transact());
        assert!(!text.contains('!'), "the contract breaks this actor");
    }
}

/// The first flush commits and reports a failure.
#[derive(Default)]
struct Unclear(AtomicBool);

impl CollabHooks for Unclear {
    fn commit_fault(&self, site: CommitSite, _: DocId) -> CommitFault {
        if site == CommitSite::Flush && !self.0.swap(true, Ordering::SeqCst) {
            return CommitFault::FailAfterCommit;
        }
        CommitFault::None
    }
}

fn breaks() -> CollabConfig {
    CollabConfig {
        // Nothing is saved before the actor breaks.
        flush_interval: Duration::from_secs(60),
        document_hook: Some(Arc::new(Broken)),
        ..fast()
    }
}

fn unclear() -> CollabConfig {
    CollabConfig {
        hooks: Some(Arc::new(Unclear::default())),
        ..fast()
    }
}

/// Somebody writes in a document, and its actor ends without having saved it.
async fn ended_badly(h: &dyn Wrapt, collab: &Collab) -> Client {
    let mut client = Client::new(h.create_doc().await, person(1));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "a").await;
    client.insert(1, "!").await;
    let gone = || collab.registry().open_documents() == 0;
    eventually(Duration::from_secs(5), gone).await;
    client.pump();
    assert_eq!(client.persisted, 0);
    client
}

pub async fn a_stop_tells_once_of_a_document_that_ended_badly_before(h: &dyn Wrapt) {
    for config in [breaks(), unclear()] {
        let mut collab = Collab::leader(h, config).await;
        ended_badly(h, &collab).await;
        let unsaved = NotSaved {
            documents: 1,
            late_writes: false,
        };
        assert_eq!(collab.stopped().await, Err(unsaved));

        // One broken document does not refuse every stop from now on.
        let end = CancellationToken::new();
        let (again, ()) = tokio::join!(collab.rt.run(end.clone()), async {
            eventually(Duration::from_secs(10), || collab.rt.is_leader()).await;
            end.cancel();
        });
        assert_eq!(again, Ok(()));
    }
}

pub async fn a_stop_tells_of_what_a_lost_leadership_left_unsaved(h: &dyn Wrapt) {
    let mut collab = Collab::leader(h, troubled(0, Duration::ZERO)).await;
    let mut client = Client::new(h.create_doc().await, person(1));
    client.join(collab.registry(), true, false).await;
    client.insert(0, "a").await;
    let mut lost = collab.rt.subscribe_stepped_down();
    terminate(h, lock_backend(h).await.unwrap()).await;
    lost.recv().await.unwrap();
    assert_eq!(collab.stopped().await.unwrap_err().documents, 1);
}

pub async fn a_document_that_was_opened_again_is_saved_like_every_other(h: &dyn Wrapt) {
    let mut collab = Collab::leader(h, unclear()).await;
    let mut client = ended_badly(h, &collab).await;
    client.reconnect();
    client.join(collab.registry(), true, true).await;
    client.await_persisted(1, Duration::from_secs(5)).await;
    collab.stop().await;
    assert_eq!(stored_text(h, client.target).await, "a!");
}

pub async fn a_stop_waits_for_what_the_module_still_writes(h: &dyn Wrapt) {
    let mut short = Collab::leader(h, troubled(0, Duration::from_millis(500))).await;
    let started = tokio::time::Instant::now();
    short.stop().await;
    assert!(started.elapsed() >= Duration::from_millis(500));

    let mut long = Collab::leader(h, troubled(0, Duration::from_secs(60))).await;
    let stopped = long.stopped().await;
    assert!(stopped.unwrap_err().late_writes);
}

pub async fn a_stop_does_not_wait_for_what_people_still_send(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let mut config = fast();
    config.document_hook = Some(Arc::new(Slow));
    config.graceful_flush_timeout = Duration::from_secs(1);
    let mut collab = Collab::leader(h, config).await;
    let mut client = Client::new(note, person(1));
    client.join(collab.registry(), true, false).await;
    // More than the document takes in that second.
    for _ in 0..600 {
        client.insert(0, "x").await;
    }
    collab.stop().await;
    client.pump();
    assert!(client.persisted < client.sent);
    assert!(stored_text(h, note).await.len() as u64 >= client.persisted);
    assert_eq!(client.socket_closes, [1012]);
}

pub async fn a_document_that_is_being_opened_does_not_outlive_the_stop(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let mut collab = Collab::leader(h, troubled(0, Duration::ZERO)).await;
    // Somebody writes the document, so reading it takes until they are done.
    let store = h.store();
    let cx = wrapt_core::Ctx::system("contract.writer", h.clock());
    let mut writing = wrapt_db::Tx::begin(h.db(), store.schema(), &cx)
        .await
        .unwrap();
    store.lock_doc_write(&mut writing, note).await.unwrap();
    let registry = collab.registry().clone();
    let opening = tokio::spawn(async move { registry.open(note).await.map(drop) });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (stopped, ()) = tokio::join!(collab.stopped(), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        writing.rollback().await.unwrap();
    });
    assert_eq!(stopped, Ok(()));
    let opened = opening.await.unwrap();
    assert!(matches!(opened, Err(OpenError::NotLeader)), "{opened:?}");
    assert_eq!(collab.registry().open_documents(), 0);
}

pub async fn a_run_ends_what_a_broken_one_left_open(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let mut broken = Collab::leader(h, fast()).await;
    let mut client = Client::new(note, person(1));
    client.join(broken.registry(), true, false).await;
    broken.broken().await;
    // Its documents are still open and still write.
    client.insert(0, "a").await;
    client.await_persisted(1, Duration::from_secs(5)).await;

    // The same runtime runs again, and is told to stop at once: nothing of it writes any more.
    let end = CancellationToken::new();
    end.cancel();
    assert_eq!(broken.rt.run(end).await, Ok(()));
    client.pump();
    assert_eq!(client.socket_closes, [1012]);
    assert_eq!(broken.registry().open_documents(), 0);
    assert!(broken.rt.held_epoch().is_none());
}
