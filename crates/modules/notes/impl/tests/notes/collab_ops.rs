//! Server-side operations from any process (WK2a E7, plan D10): the mailbox in the leader
//! process, the `doc_request` queue for everyone else, exactly-once fencing of abandoned and
//! repeated requests, the caller's re-authorization and the housekeeping of old requests.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::redundant_closure_for_method_calls,
    clippy::semicolon_if_nothing_returned,
    clippy::unwrap_used,
    clippy::expect_used
)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use tokio::sync::watch;
use uuid::Uuid;
use wrapt_notes::collab::{
    Caller, CollabConfig, CollabHooks, CommitFault, CommitSite, DocOps, DocRequest, Inbound,
    OpError, purge_requests,
};
use wrapt_notes_api::{CreateSpace, SpaceKind, SpaceRole};
use yrs::updates::encoder::Encode;
use yrs::{ReadTxn, Transact};

use crate::support::collab::{Client, Collab, eventually_async, fast};
use crate::support::{ADMIN, Fx, user};

const MEMBER: u128 = 2;

/// Counts operation commits; can hold operations at their request lock and fail their commit.
struct OpHooks {
    commits: AtomicUsize,
    /// Operations that reached their request lock.
    arrived: AtomicUsize,
    gate: watch::Sender<bool>,
    fault: Mutex<CommitFault>,
}

impl OpHooks {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            commits: AtomicUsize::new(0),
            arrived: AtomicUsize::new(0),
            gate: watch::channel(true).0,
            fault: Mutex::new(CommitFault::None),
        })
    }

    fn commits(&self) -> usize {
        self.commits.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl CollabHooks for OpHooks {
    async fn before_commit(&self, site: CommitSite, _note: Uuid) {
        if site == CommitSite::Operation {
            self.commits.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn commit_fault(&self, site: CommitSite, _note: Uuid) -> CommitFault {
        if site == CommitSite::Operation {
            *self.fault.lock().unwrap()
        } else {
            CommitFault::None
        }
    }

    async fn before_request_lock(&self, _note: Uuid) {
        self.arrived.fetch_add(1, Ordering::SeqCst);
        let mut open = self.gate.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }
}

fn config(hooks: &Arc<OpHooks>) -> CollabConfig {
    let mut config = fast();
    config.request_poll_interval = Duration::from_millis(100);
    config.request_deadline = Duration::from_millis(1500);
    let hooks: Arc<dyn CollabHooks> = hooks.clone();
    config.hooks = Some(hooks);
    config
}

async fn caller(fx: &Fx, n: u128) -> Caller {
    let cx = fx.cx_of(n).await;
    Caller::new(cx.actor().clone(), cx.principal().clone())
}

fn noop(tag: &str) -> DocRequest {
    DocRequest::NoopWrite {
        tag: tag.to_owned(),
    }
}

async fn results(fx: &Fx, note: Uuid) -> Vec<serde_json::Value> {
    let rows: Vec<Option<serde_json::Value>> = sqlx::query_scalar(
        "SELECT result FROM notes.doc_request WHERE note_id = $1 ORDER BY created_at",
    )
    .bind(note)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    rows.into_iter().map(|r| r.unwrap_or(json!(null))).collect()
}

/// A page in a new space of `kind` with `default_role`.
async fn page_in(fx: &Fx, kind: SpaceKind, default_role: Option<SpaceRole>, n: i64) -> Uuid {
    let cx = fx.cx_of(ADMIN).await;
    let space = fx
        .service
        .create_space(
            &cx,
            CreateSpace {
                name: format!("Ops space {n}"),
                icon: None,
                kind,
                default_role,
                default_agent_policy: None,
                project: None,
            },
        )
        .await
        .unwrap();
    fx.raw_note(space.id.as_uuid(), n).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn render_live_in_the_leader_process_saves_projects_and_bumps_the_version_once() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = OpHooks::new();
    let mut cfg = config(&hooks);
    // Only the operation's own flush can save the client's change in time.
    cfg.flush_interval = Duration::from_secs(30);
    let collab = Collab::leader(&fx.deps, cfg).await;

    let mut client = Client::new(note, user(ADMIN).as_uuid());
    client.join(collab.registry(), true, true).await;
    let node = wrapt_doc_format::parse("# Plan\n\nA fictional paragraph.");
    let update = wrapt_doc_format::yjs::diff_update(&client.doc, None, |txn, fragment| {
        wrapt_doc_format::yjs::write(txn, fragment, &node);
    })
    .unwrap();
    client.send(Inbound::Update(update)).await;
    client.pump_for(Duration::from_millis(100)).await;

    let ops = DocOps::with_runtime(collab.rt.clone());
    let admin = caller(&fx, ADMIN).await;
    let (version, markdown) = ops.render_live(note, &admin).await.unwrap();
    assert!(markdown.contains("# Plan"), "{markdown}");
    assert!(markdown.contains("A fictional paragraph."), "{markdown}");
    assert!(version > 0, "the change was saved first");

    let (stored_seq, stored_md, note_version): (i64, String, i64) = sqlx::query_as(
        "SELECT p.doc_seq, p.markdown, n.version FROM notes.projection p
         JOIN notes.note n ON n.id = p.note_id WHERE p.note_id = $1",
    )
    .bind(note)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!((stored_seq, stored_md), (version, markdown.clone()));
    assert_eq!(note_version, 2, "the projection bumped the note's version");
    let history: i64 =
        sqlx::query_scalar("SELECT count(*) FROM notes.projection_history WHERE note_id = $1")
            .bind(note)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(history, 1);

    // Asking again for an unchanged document writes nothing.
    let again = ops.render_live(note, &admin).await.unwrap();
    assert_eq!(again, (version, markdown));
    let note_version: i64 = sqlx::query_scalar("SELECT version FROM notes.note WHERE id = $1")
        .bind(note)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(note_version, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_caller_is_authorized_again_inside_the_leaders_transaction() {
    let fx = Fx::new().await;
    let hooks = OpHooks::new();
    let collab = Collab::leader(&fx.deps, config(&hooks)).await;
    let ops = DocOps::with_runtime(collab.rt.clone());
    let viewer_page = page_in(&fx, SpaceKind::Workspace, Some(SpaceRole::Viewer), 3001).await;
    let hidden = page_in(&fx, SpaceKind::Restricted, None, 3002).await;

    let member = caller(&fx, MEMBER).await;
    // A viewer may read (render) but not write.
    ops.render_live(viewer_page, &member).await.unwrap();
    assert_eq!(
        ops.call(viewer_page, noop("x"), &member).await.unwrap_err(),
        OpError::Forbidden
    );
    // A restricted page of a space the caller is not in does not exist for them.
    assert_eq!(
        ops.render_live(hidden, &member).await.unwrap_err(),
        OpError::NotFound
    );
    // Only the viewer's render wrote (the projection); the refusals wrote nothing.
    assert_eq!(hooks.commits(), 1);
    // The same through the queue (a standby's or a worker's view).
    let queued = DocOps::queue_only(
        fx.test.db().clone(),
        fx.deps.clock.clone(),
        Duration::from_secs(5),
    );
    assert_eq!(
        queued
            .call(viewer_page, noop("x"), &member)
            .await
            .unwrap_err(),
        OpError::Forbidden
    );
    assert_eq!(
        queued.render_live(hidden, &member).await.unwrap_err(),
        OpError::NotFound
    );
    assert_eq!(hooks.commits(), 1);
    let admin = caller(&fx, ADMIN).await;
    assert_eq!(
        queued.call(viewer_page, noop("ok"), &admin).await.unwrap(),
        json!({"noop": "ok"})
    );
    assert_eq!(hooks.commits(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_leader_call_goes_through_the_queue_and_is_applied_exactly_once() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let leader_hooks = OpHooks::new();
    let mut leader = Collab::leader(&fx.deps, config(&leader_hooks)).await;
    let standby_hooks = OpHooks::new();
    let mut standby = Collab::start(&fx.deps, config(&standby_hooks));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(leader.rt.is_leader() && !standby.rt.is_leader());

    let ops = DocOps::with_runtime(standby.rt.clone());
    let admin = caller(&fx, ADMIN).await;
    let value = ops.call(note, noop("once"), &admin).await.unwrap();
    assert_eq!(value, json!({"noop": "once"}));
    assert_eq!(leader_hooks.commits(), 1, "applied once, by the leader");
    assert_eq!(standby_hooks.commits(), 0);
    assert_eq!(results(&fx, note).await, [json!({"ok": {"noop": "once"}})]);

    // A request that renders goes the same way.
    let (_, markdown) = ops.render_live(note, &admin).await.unwrap();
    assert_eq!(markdown, "");
    assert_eq!(leader_hooks.commits(), 2);
    // Waiting longer does not apply anything again.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(leader_hooks.commits(), 2);
    standby.stop().await;
    leader.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_leader_the_call_is_unavailable_after_the_deadline_and_is_never_applied_later() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let admin = caller(&fx, ADMIN).await;
    let queued = DocOps::queue_only(
        fx.test.db().clone(),
        fx.deps.clock.clone(),
        Duration::from_millis(400),
    );
    let started = tokio::time::Instant::now();
    assert_eq!(
        queued.call(note, noop("late"), &admin).await.unwrap_err(),
        OpError::Unavailable
    );
    // The deadline plus one second.
    assert!(started.elapsed() >= Duration::from_millis(1300));
    assert_eq!(results(&fx, note).await, [json!({"abandoned": true})]);

    // A leader that appears afterwards finds the request settled and applies nothing.
    let hooks = OpHooks::new();
    let _leader = Collab::leader(&fx.deps, config(&hooks)).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(hooks.commits(), 0);
    assert_eq!(results(&fx, note).await, [json!({"abandoned": true})]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_abandoned_while_the_leader_holds_it_is_never_applied() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = OpHooks::new();
    // The leader picks the request up but is held before it locks the row.
    hooks.gate.send_replace(false);
    let leader = Collab::leader(&fx.deps, config(&hooks)).await;
    let admin = caller(&fx, ADMIN).await;
    let queued = DocOps::queue_only(
        fx.test.db().clone(),
        fx.deps.clock.clone(),
        Duration::from_millis(300),
    );
    assert_eq!(
        queued.call(note, noop("slow"), &admin).await.unwrap_err(),
        OpError::Unavailable
    );
    assert_eq!(results(&fx, note).await, [json!({"abandoned": true})]);
    assert_eq!(
        hooks.arrived.load(Ordering::SeqCst),
        1,
        "the leader held the request at its lock when the caller gave up"
    );
    // Now the leader proceeds: the row is settled, so nothing is applied.
    hooks.gate.send_replace(true);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(hooks.commits(), 0);
    assert_eq!(results(&fx, note).await, [json!({"abandoned": true})]);
    // The document and the leader are fine afterwards.
    let ops = DocOps::with_runtime(leader.rt.clone());
    assert_eq!(
        ops.call(note, noop("fresh"), &admin).await.unwrap(),
        json!({"noop": "fresh"})
    );
    assert_eq!(hooks.commits(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_uncertain_commit_retires_the_actor_and_the_next_call_loads_the_truth() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let hooks = OpHooks::new();
    let collab = Collab::leader(&fx.deps, config(&hooks)).await;
    let ops = DocOps::with_runtime(collab.rt.clone());
    let admin = caller(&fx, ADMIN).await;

    let before = collab.registry().open(note).await.unwrap();
    *hooks.fault.lock().unwrap() = CommitFault::FailAfterCommit;
    assert_eq!(
        ops.call(note, noop("maybe"), &admin).await.unwrap_err(),
        OpError::Unavailable
    );
    eventually_async(Duration::from_secs(5), || async { before.is_gone() }).await;

    *hooks.fault.lock().unwrap() = CommitFault::None;
    assert_eq!(
        ops.call(note, noop("again"), &admin).await.unwrap(),
        json!({"noop": "again"})
    );
    let after = collab.registry().open(note).await.unwrap();
    assert!(!after.is_gone());
    // The editor's own state is intact in the new actor.
    let mut client = Client::new(note, user(ADMIN).as_uuid());
    client.join(collab.registry(), true, true).await;
    let sv = client.doc.transact().state_vector().encode_v1();
    assert!(!sv.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_request_rows_are_deleted_and_recent_ones_kept() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    for (age, tag) in [("25 hours", "old"), ("1 hour", "recent")] {
        sqlx::query(
            "INSERT INTO notes.doc_request (id, note_id, kind, body, caller, created_at, deadline)
             VALUES ($1, $2, 'render_live', $3, '{}', now() - $4::interval, now() - $4::interval)",
        )
        .bind(Uuid::now_v7())
        .bind(note)
        .bind(json!({"op": "render_live", "tag": tag}))
        .bind(age)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let removed = purge_requests(
        fx.test.db(),
        &fx.deps.clock,
        Duration::from_secs(24 * 60 * 60),
    )
    .await
    .unwrap();
    assert_eq!(removed, 1);
    let left: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT body FROM notes.doc_request WHERE note_id = $1")
            .bind(note)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["tag"], "recent");

    // The job and its schedule are what the adapter registers.
    let (spec, _) = wrapt_notes::housekeeping_job(fx.deps.clone());
    assert_eq!(spec.kind, "notes.housekeeping");
    let schedule = wrapt_notes::housekeeping_schedule();
    assert_eq!(
        (schedule.kind, schedule.cron),
        ("notes.housekeeping", "* * * * *")
    );
}
