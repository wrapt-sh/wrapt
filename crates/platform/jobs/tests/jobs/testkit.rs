//! `wrapt_testkit::jobs` (plan D16, T13): `drain_until_idle`, the actor-hook doubles and
//! `jobs_of_kind`, used the way other crates' tests use them.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::json;
use support::fixtures::handler;
use support::{db, system_cx};
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, ManualClock};
use wrapt_db::{Db, Tx};
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::{Generation, JobCtx, JobDraft, JobError, JobSpec, JobState, Jobs, QueueSpec};
use wrapt_testkit::TestKitError;
use wrapt_testkit::jobs::{
    DrainOptions, RevokedGrants, TrustedActors, drain_until_idle, jobs_of_kind,
};

const MAX_ATTEMPTS: u32 = 3;

fn spec(kind: &'static str, max_attempts: u32) -> JobSpec {
    JobSpec {
        kind,
        queue: "default",
        max_attempts,
        timeout: Duration::from_secs(30),
        critical: false,
    }
}

/// Counters the handlers of this file share.
#[derive(Default)]
struct Counts {
    snoozes: AtomicU32,
    loops: AtomicU32,
    seen_principal: std::sync::Mutex<Vec<PrincipalKind>>,
}

struct Env {
    /// Held so the database lives (and is dropped) with the test.
    _test: wrapt_testkit::TestDb,
    db: Db,
    clock: Arc<ManualClock>,
    cx: Ctx,
    jobs: Jobs,
    counts: Arc<Counts>,
}

/// Enqueues `draft` from a handler (or the test) in a widgets transaction under `cx`.
async fn enqueue_in(jobs: &Jobs, db: &Db, cx: &Ctx, draft: JobDraft) {
    let mut tx = Tx::begin(db, WIDGETS, cx).await.unwrap();
    jobs.enqueue(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

async fn env() -> Env {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let clock = wrapt_testkit::manual_clock();
    let cx = wrapt_testkit::user_ctx(clock.clone());
    let counts = Arc::new(Counts::default());
    let slot: Arc<OnceLock<Jobs>> = Arc::new(OnceLock::new());

    let flaky = handler(|cx: &JobCtx| {
        let attempt = cx.attempt();
        Box::pin(async move {
            if attempt < 3 {
                Err(JobError::retryable("not yet"))
            } else {
                Ok(())
            }
        })
    });
    let always_fail = handler(|_| Box::pin(async { Err(JobError::retryable("boom")) }));
    let ok = handler(|_| Box::pin(async { Ok(()) }));
    let snoozer = {
        let counts = Arc::clone(&counts);
        handler(move |_| {
            let counts = Arc::clone(&counts);
            Box::pin(async move {
                if counts.snoozes.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(JobError::snooze(Duration::from_secs(90)))
                } else {
                    Ok(())
                }
            })
        })
    };
    let parent = {
        let slot = Arc::clone(&slot);
        handler(move |cx: &JobCtx| {
            let slot = Arc::clone(&slot);
            Box::pin(async move {
                let jobs = slot.get().unwrap();
                let mut tx = Tx::begin(cx.db(), WIDGETS, cx.cx())
                    .await
                    .map_err(|e| JobError::retryable(e.to_string()))?;
                jobs.enqueue(&mut tx, JobDraft::new("tk.child", &json!({})))
                    .await
                    .map_err(|e| JobError::retryable(e.to_string()))?;
                tx.commit()
                    .await
                    .map_err(|e| JobError::retryable(e.to_string()))?;
                Ok(())
            })
        })
    };
    let looper = {
        let slot = Arc::clone(&slot);
        let counts = Arc::clone(&counts);
        handler(move |cx: &JobCtx| {
            let slot = Arc::clone(&slot);
            let counts = Arc::clone(&counts);
            Box::pin(async move {
                counts.loops.fetch_add(1, Ordering::SeqCst);
                let jobs = slot.get().unwrap();
                let mut tx = Tx::begin(cx.db(), WIDGETS, cx.cx())
                    .await
                    .map_err(|e| JobError::retryable(e.to_string()))?;
                jobs.enqueue(&mut tx, JobDraft::new("tk.loop", &json!({})))
                    .await
                    .map_err(|e| JobError::retryable(e.to_string()))?;
                tx.commit()
                    .await
                    .map_err(|e| JobError::retryable(e.to_string()))?;
                Ok(())
            })
        })
    };
    let principal = {
        let counts = Arc::clone(&counts);
        handler(move |cx: &JobCtx| {
            let counts = Arc::clone(&counts);
            let kind = cx.cx().principal().kind;
            Box::pin(async move {
                counts.seen_principal.lock().unwrap().push(kind);
                Ok(())
            })
        })
    };

    let jobs = Jobs::builder(clock.clone())
        .queue(QueueSpec::new("default", 4))
        .job_kind(spec("tk.flaky", 5), flaky)
        .job_kind(spec("tk.fail", MAX_ATTEMPTS), always_fail)
        .job_kind(spec("tk.ok", MAX_ATTEMPTS), ok)
        .job_kind(spec("tk.snooze", MAX_ATTEMPTS), snoozer)
        .job_kind(spec("tk.parent", MAX_ATTEMPTS), parent)
        .job_kind(
            spec("tk.child", MAX_ATTEMPTS),
            handler(|_| Box::pin(async { Ok(()) })),
        )
        .job_kind(spec("tk.loop", MAX_ATTEMPTS), looper)
        .job_kind(spec("tk.principal", MAX_ATTEMPTS), principal)
        .build()
        .unwrap();
    slot.set(jobs.clone()).ok();
    let db = db(&test);
    jobs.sync(&db, &system_cx(clock.clone()), Generation(1))
        .await
        .unwrap();
    Env {
        _test: test,
        db,
        clock,
        cx,
        jobs,
        counts,
    }
}

impl Env {
    async fn enqueue(&self, kind: &str) {
        enqueue_in(
            &self.jobs,
            &self.db,
            &self.cx,
            JobDraft::new(kind, &json!({})),
        )
        .await;
    }

    fn with_clock(&self) -> DrainOptions {
        DrainOptions::new().with_clock(self.clock.clone())
    }
}

#[tokio::test]
async fn a_job_that_fails_twice_then_succeeds_is_drained_through_its_backoffs() {
    let e = env().await;
    e.enqueue("tk.flaky").await;
    let start = e.clock.now();

    let report = drain_until_idle(&e.jobs, &e.db, e.with_clock())
        .await
        .unwrap();

    assert_eq!(
        (report.completed, report.retried, report.discarded),
        (1, 2, 0)
    );
    assert!(report.pending.is_empty(), "{:?}", report.pending);
    assert_eq!(report.by_kind.get("tk.flaky"), Some(&1));
    assert!(
        e.clock.now() > start,
        "the clock moved through the backoffs"
    );
    let rows = jobs_of_kind(&e.jobs, &e.db, "tk.flaky").await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, JobState::Completed);
    assert_eq!(rows[0].attempt, 3);
}

#[tokio::test]
async fn a_snoozed_job_runs_after_its_snooze() {
    let e = env().await;
    e.enqueue("tk.snooze").await;
    let start = e.clock.now();

    let report = drain_until_idle(&e.jobs, &e.db, e.with_clock())
        .await
        .unwrap();

    assert_eq!((report.snoozed, report.completed), (1, 1));
    assert_eq!(e.counts.snoozes.load(Ordering::SeqCst), 2);
    assert!(e.clock.now().as_microsecond() - start.as_microsecond() >= 90_000_000);
    assert!(report.pending.is_empty());
}

#[tokio::test]
async fn a_follow_up_job_enqueued_by_a_handler_is_drained_in_the_same_call() {
    let e = env().await;
    e.enqueue("tk.parent").await;

    let report = drain_until_idle(&e.jobs, &e.db, e.with_clock())
        .await
        .unwrap();

    assert_eq!(report.completed, 2);
    assert_eq!(report.by_kind.get("tk.parent"), Some(&1));
    assert_eq!(report.by_kind.get("tk.child"), Some(&1));
    let child = jobs_of_kind(&e.jobs, &e.db, "tk.child").await.unwrap();
    assert_eq!(child.len(), 1);
    assert_eq!(child[0].state, JobState::Completed);
}

#[tokio::test]
async fn without_a_clock_the_drain_stops_with_the_retryable_job_pending() {
    let e = env().await;
    e.enqueue("tk.flaky").await;

    let report = drain_until_idle(&e.jobs, &e.db, DrainOptions::new())
        .await
        .unwrap();

    assert_eq!((report.completed, report.retried), (0, 1));
    assert_eq!(report.pending.len(), 1);
    assert_eq!(report.pending[0].state, JobState::Retryable);
    assert_eq!(report.pending[0].kind, "tk.flaky");
}

#[tokio::test]
async fn a_job_that_always_fails_ends_discarded() {
    let e = env().await;
    e.enqueue("tk.fail").await;

    let report = drain_until_idle(&e.jobs, &e.db, e.with_clock())
        .await
        .unwrap();

    assert_eq!(
        (report.retried, report.discarded, report.completed),
        (2, 1, 0)
    );
    assert!(report.pending.is_empty());
    let rows = jobs_of_kind(&e.jobs, &e.db, "tk.fail").await.unwrap();
    assert_eq!(rows[0].state, JobState::Discarded);
}

#[tokio::test]
async fn a_job_that_enqueues_itself_is_not_settled_after_max_rounds() {
    let e = env().await;
    e.enqueue("tk.loop").await;

    let error = drain_until_idle(&e.jobs, &e.db, e.with_clock().with_max_rounds(5))
        .await
        .unwrap_err();

    assert!(
        matches!(error, TestKitError::NotSettled { rounds: 5 }),
        "{error:?}"
    );
    assert_eq!(e.counts.loops.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn an_idle_queue_drains_in_one_round() {
    let e = env().await;
    let report = drain_until_idle(&e.jobs, &e.db, e.with_clock())
        .await
        .unwrap();
    assert_eq!(report.rounds, 1);
    assert_eq!((report.completed, report.retried), (0, 0));
    assert!(report.pending.is_empty() && report.by_kind.is_empty());
}

fn agent(grant: wrapt_core::id::GrantId, user: wrapt_core::id::UserId) -> Actor {
    serde_json::from_value(json!({
        "type": "agent",
        "user_id": user,
        "agent": { "kind": "thread", "ref": "TH-1", "grant_id": grant, "provider": "claude_code" }
    }))
    .unwrap()
}

fn agent_cx(actor: Actor, clock: &Arc<ManualClock>) -> Ctx {
    let principal = Principal::new(actor.user_id(), Role::Member, PrincipalKind::Agent);
    let clock: Arc<dyn Clock> = clock.clone();
    Ctx::builder(actor, principal, clock).build().unwrap()
}

#[tokio::test]
async fn revoked_grants_discard_agent_jobs_with_a_revoked_grant_and_trust_the_rest() {
    let e = env().await;
    let user = wrapt_core::id::UserId::new();
    let (revoked, valid) = (
        wrapt_core::id::GrantId::new(),
        wrapt_core::id::GrantId::new(),
    );
    for grant in [revoked, valid] {
        let cx = agent_cx(agent(grant, user), &e.clock);
        enqueue_in(
            &e.jobs,
            &e.db,
            &cx,
            JobDraft::new("tk.principal", &json!({})),
        )
        .await;
    }
    e.enqueue("tk.principal").await; // a user job

    let guard = Arc::new(RevokedGrants::new([revoked]));
    let report = drain_until_idle(&e.jobs, &e.db, e.with_clock().with_guard(guard))
        .await
        .unwrap();

    assert_eq!((report.completed, report.discarded), (2, 1));
    let rows = jobs_of_kind(&e.jobs, &e.db, "tk.principal").await.unwrap();
    let discarded: Vec<_> = rows
        .iter()
        .filter(|r| r.state == JobState::Discarded)
        .collect();
    assert_eq!(discarded.len(), 1);
    assert_eq!(
        discarded[0].errors.as_array().unwrap().last().unwrap()["code"],
        "grant_revoked"
    );
    let mut kinds = e.counts.seen_principal.lock().unwrap().clone();
    kinds.sort_by_key(|k| format!("{k:?}"));
    assert_eq!(kinds.len(), 2);
    assert!(kinds.contains(&PrincipalKind::Agent) && kinds.contains(&PrincipalKind::Session));
}

#[tokio::test]
async fn trusted_actors_give_each_actor_its_own_principal() {
    let e = env().await;
    let cx = agent_cx(
        agent(
            wrapt_core::id::GrantId::new(),
            wrapt_core::id::UserId::new(),
        ),
        &e.clock,
    );
    enqueue_in(
        &e.jobs,
        &e.db,
        &cx,
        JobDraft::new("tk.principal", &json!({})),
    )
    .await;
    e.enqueue("tk.principal").await;

    let opts = e.with_clock().with_guard(Arc::new(TrustedActors));
    let report = drain_until_idle(&e.jobs, &e.db, opts).await.unwrap();

    assert_eq!((report.completed, report.discarded), (2, 0));
    let seen = e.counts.seen_principal.lock().unwrap().clone();
    assert!(seen.contains(&PrincipalKind::Agent) && seen.contains(&PrincipalKind::Session));
}

#[tokio::test]
async fn jobs_of_kind_lists_the_enqueued_jobs_of_that_kind_only() {
    let e = env().await;
    e.enqueue("tk.ok").await;
    e.enqueue("tk.ok").await;
    e.enqueue("tk.fail").await;

    let ok = jobs_of_kind(&e.jobs, &e.db, "tk.ok").await.unwrap();
    assert_eq!(ok.len(), 2);
    assert!(
        ok.iter()
            .all(|r| r.kind == "tk.ok" && r.state == JobState::Available)
    );
    assert!(
        jobs_of_kind(&e.jobs, &e.db, "tk.child")
            .await
            .unwrap()
            .is_empty()
    );
}
