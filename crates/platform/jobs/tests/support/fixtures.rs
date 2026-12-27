//! The `fx.*` job kinds, the actor-hook doubles and small helpers for the worker tests.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::CorrelationId;
use wrapt_core::principal::{Principal, PrincipalKind, Role, SYSTEM_USER_ID};
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::{
    ActorGuard, ActorRejection, CancelReason, Enqueued, JobActor, JobCtx, JobDraft, JobError,
    JobHandler, JobId, JobSpec, Jobs, JobsBuilder, QueueSpec, Worker, WorkerConfig,
};

use super::{Env, system_cx};

type HandlerFn =
    dyn for<'a> Fn(&'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> + Send + Sync + 'static;

struct FnHandler(Box<HandlerFn>);

impl JobHandler for FnHandler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        (self.0)(cx)
    }
}

pub fn handler<F>(f: F) -> Arc<dyn JobHandler>
where
    F: for<'a> Fn(&'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> + Send + Sync + 'static,
{
    Arc::new(FnHandler(Box::new(f)))
}

/// What one handler call saw.
#[derive(Debug, Clone)]
pub struct Run {
    pub job_id: JobId,
    pub kind: String,
    pub queue: String,
    pub attempt: u32,
    pub max_attempts: u32,
    pub actor: Actor,
    pub correlation_id: CorrelationId,
    pub deadline: Option<Timestamp>,
    pub started: Instant,
    pub finished: Option<Instant>,
}

/// Shared state the fixture handlers write to.
#[derive(Default)]
pub struct Probe {
    pub runs: Mutex<Vec<Run>>,
    pub in_flight: AtomicI64,
    pub max_in_flight: AtomicI64,
    /// How many handler calls per job id.
    pub calls: Mutex<BTreeMap<JobId, usize>>,
    /// The reason the token fired, as the handler saw it, per job.
    pub reasons: Mutex<BTreeMap<JobId, Option<CancelReason>>>,
    /// Handlers that were dropped before returning (the future was cancelled).
    pub dropped: AtomicUsize,
    /// Handlers that started.
    pub started: AtomicUsize,
    /// Per ordering key: number of jobs of that key running right now and the maximum seen.
    pub key_in_flight: Mutex<BTreeMap<String, (i64, i64)>>,
    /// Order in which jobs of each key finished.
    pub key_order: Mutex<BTreeMap<String, Vec<i64>>>,
    pub release: tokio::sync::Notify,
}

impl Probe {
    pub fn runs(&self) -> Vec<Run> {
        self.runs.lock().unwrap().clone()
    }

    pub fn calls_of(&self, id: JobId) -> usize {
        self.calls.lock().unwrap().get(&id).copied().unwrap_or(0)
    }
}

/// Counts a drop of the handler's future.
struct DropFlag(Arc<Probe>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

fn begin(probe: &Probe, cx: &JobCtx) {
    probe.started.fetch_add(1, Ordering::SeqCst);
    *probe.calls.lock().unwrap().entry(cx.job_id()).or_insert(0) += 1;
    probe.runs.lock().unwrap().push(Run {
        job_id: cx.job_id(),
        kind: cx.kind().to_owned(),
        queue: cx.queue().to_owned(),
        attempt: cx.attempt(),
        max_attempts: cx.max_attempts(),
        actor: cx.cx().actor().clone(),
        correlation_id: cx.cx().correlation_id(),
        deadline: cx.cx().deadline(),
        started: Instant::now(),
        finished: None,
    });
}

fn end(probe: &Probe, cx: &JobCtx) {
    let mut runs = probe.runs.lock().unwrap();
    if let Some(r) = runs
        .iter_mut()
        .rev()
        .find(|r| r.job_id == cx.job_id() && r.attempt == cx.attempt())
    {
        r.finished = Some(Instant::now());
    }
}

fn spec(kind: &'static str, queue: &'static str, max_attempts: u32, secs: u64) -> JobSpec {
    JobSpec {
        kind,
        queue,
        max_attempts,
        timeout: Duration::from_secs(secs),
        critical: false,
    }
}

/// The queues the worker tests use.
pub const Q1: &str = "q1";
pub const Q2: &str = "q2";

/// Registers every `fx.*` kind of the worker tests on `builder`, writing to `probe`.
///
/// | kind | does |
/// |---|---|
/// | `fx.ok` | returns `Ok` |
/// | `fx.fail` | `Retryable("boom")` |
/// | `fx.permanent` | `Permanent` |
/// | `fx.critical` | `Permanent` on a `critical` kind |
/// | `fx.snooze` | `Snooze(90 s)` |
/// | `fx.sleep` | waits for its token; returns `Cancelled` when it fires (30 s timeout) |
/// | `fx.slow` | like `fx.sleep` with a 1 s timeout |
/// | `fx.ignore` | sleeps an hour ignoring its token |
/// | `fx.panic` | panics |
/// | `fx.progress` | stores progress |
/// | `fx.args` | decodes `{"n": u32}` |
/// | `fx.record` | tracks in-flight jobs, sleeps 5 to 20 ms |
/// | `fx.hold` | waits for `probe.release` or its token |
/// | `fx.gate` | waits for one `probe.release.notify_one()`, then returns what `{"then"}` says (`retry`, `snooze`, else `Ok`), ignoring its token |
/// | `fx.order` | tracks the running jobs per ordering key (`{"key", "seq"}`), sleeps 5 to 15 ms |
pub fn fixtures(builder: JobsBuilder, probe: &Arc<Probe>) -> JobsBuilder {
    let p = |probe: &Arc<Probe>| Arc::clone(probe);
    let sleeper = |probe: Arc<Probe>| {
        handler(move |cx| {
            let probe = Arc::clone(&probe);
            Box::pin(async move {
                begin(&probe, cx);
                let _flag = DropFlag(Arc::clone(&probe));
                cx.cancelled().cancelled().await;
                probe
                    .reasons
                    .lock()
                    .unwrap()
                    .insert(cx.job_id(), cx.cancel_reason());
                end(&probe, cx);
                Err(JobError::Cancelled)
            })
        })
    };
    let ok_probe = p(probe);
    let ok = handler(move |cx| {
        let probe = Arc::clone(&ok_probe);
        Box::pin(async move {
            begin(&probe, cx);
            end(&probe, cx);
            Ok(())
        })
    });
    let fail_probe = p(probe);
    let fail = handler(move |cx| {
        let probe = Arc::clone(&fail_probe);
        Box::pin(async move {
            begin(&probe, cx);
            end(&probe, cx);
            Err(JobError::retryable("boom"))
        })
    });
    let perm_probe = p(probe);
    let permanent = handler(move |cx| {
        let probe = Arc::clone(&perm_probe);
        Box::pin(async move {
            begin(&probe, cx);
            Err(JobError::permanent("permanent", "nope"))
        })
    });
    let snooze = handler(|_| Box::pin(async { Err(JobError::snooze(Duration::from_secs(90))) }));
    let ignore_probe = p(probe);
    let ignore = handler(move |cx| {
        let probe = Arc::clone(&ignore_probe);
        Box::pin(async move {
            begin(&probe, cx);
            let _flag = DropFlag(Arc::clone(&probe));
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Ok(())
        })
    });
    let gate_probe = p(probe);
    let gate = handler(move |cx| {
        let probe = Arc::clone(&gate_probe);
        Box::pin(async move {
            begin(&probe, cx);
            probe.release.notified().await;
            end(&probe, cx);
            match cx.args::<serde_json::Value>()?["then"].as_str() {
                Some("retry") => Err(JobError::retryable("gate")),
                Some("snooze") => Err(JobError::snooze(Duration::from_secs(90))),
                _ => Ok(()),
            }
        })
    });
    let panic = handler(|_| Box::pin(async { panic!("fixture panic") }));
    let progress = handler(|cx| {
        Box::pin(async move {
            cx.set_progress(json!({"pct": 40, "note": "half"})).await?;
            Ok(())
        })
    });
    let args = handler(|cx| {
        Box::pin(async move {
            #[derive(serde::Deserialize)]
            struct A {
                n: u32,
            }
            let a: A = cx.args()?;
            let _ = a.n;
            Ok(())
        })
    });
    let record_probe = p(probe);
    let record = handler(move |cx| {
        let probe = Arc::clone(&record_probe);
        Box::pin(async move {
            begin(&probe, cx);
            let now = probe.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            probe.max_in_flight.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(5 + fastrand::u64(0..15))).await;
            probe.in_flight.fetch_sub(1, Ordering::SeqCst);
            end(&probe, cx);
            Ok(())
        })
    });
    let hold_probe = p(probe);
    let hold = handler(move |cx| {
        let probe = Arc::clone(&hold_probe);
        Box::pin(async move {
            begin(&probe, cx);
            let _flag = DropFlag(Arc::clone(&probe));
            tokio::select! {
                () = probe.release.notified() => {}
                () = cx.cancelled().cancelled() => {
                    probe.reasons.lock().unwrap().insert(cx.job_id(), cx.cancel_reason());
                    return Err(JobError::Cancelled);
                }
            }
            end(&probe, cx);
            Ok(())
        })
    });
    let order_probe = p(probe);
    let order = handler(move |cx| {
        let probe = Arc::clone(&order_probe);
        Box::pin(async move {
            begin(&probe, cx);
            #[derive(serde::Deserialize)]
            struct A {
                key: String,
                seq: i64,
            }
            let a: A = cx.args()?;
            {
                let mut m = probe.key_in_flight.lock().unwrap();
                let e = m.entry(a.key.clone()).or_insert((0, 0));
                e.0 += 1;
                e.1 = e.1.max(e.0);
            }
            let now = probe.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            probe.max_in_flight.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(5 + fastrand::u64(0..10))).await;
            probe.in_flight.fetch_sub(1, Ordering::SeqCst);
            probe
                .key_in_flight
                .lock()
                .unwrap()
                .entry(a.key.clone())
                .or_insert((0, 0))
                .0 -= 1;
            probe
                .key_order
                .lock()
                .unwrap()
                .entry(a.key)
                .or_default()
                .push(a.seq);
            end(&probe, cx);
            Ok(())
        })
    });
    let mut critical = spec("fx.critical", "default", 3, 30);
    critical.critical = true;
    builder
        .queue(QueueSpec::new(Q1, 3))
        .queue(QueueSpec::new(Q2, 3))
        .job_kind(spec("fx.ok", "default", 3, 30), ok)
        .job_kind(spec("fx.fail", "default", 3, 30), fail)
        .job_kind(
            spec("fx.permanent", "default", 3, 30),
            Arc::clone(&permanent),
        )
        .job_kind(critical, permanent)
        .job_kind(spec("fx.snooze", "default", 3, 30), snooze)
        .job_kind(spec("fx.sleep", "default", 3, 30), sleeper(p(probe)))
        .job_kind(spec("fx.slow", "default", 3, 1), sleeper(p(probe)))
        .job_kind(spec("fx.ignore", "default", 3, 30), ignore)
        .job_kind(spec("fx.panic", "default", 3, 30), panic)
        .job_kind(spec("fx.progress", "default", 3, 30), progress)
        .job_kind(spec("fx.args", "default", 3, 30), args)
        .job_kind(spec("fx.record", "default", 3, 30), record)
        .job_kind(spec("fx.hold", "default", 3, 30), hold)
        .job_kind(spec("fx.gate", "default", 3, 30), gate)
        .job_kind(spec("fx.order", "default", 3, 30), order)
}

/// An actor-hook double. Trusting by default.
pub struct Guard {
    mode: Mutex<Mode>,
    pub calls: AtomicUsize,
    /// Mode for the next calls, by call number (1-based); falls back to `mode`.
    script: Mutex<BTreeMap<usize, Mode>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Trust,
    Revoked,
    Inactive,
    Unavailable,
}

impl Guard {
    pub fn new(mode: Mode) -> Arc<Self> {
        Arc::new(Self {
            mode: Mutex::new(mode),
            calls: AtomicUsize::new(0),
            script: Mutex::new(BTreeMap::new()),
        })
    }

    pub fn trusting() -> Arc<Self> {
        Self::new(Mode::Trust)
    }

    pub fn set(&self, mode: Mode) {
        *self.mode.lock().unwrap() = mode;
    }

    pub fn on_call(&self, n: usize, mode: Mode) {
        self.script.lock().unwrap().insert(n, mode);
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

/// The principal a trusting guard gives an actor: the system principal for platform actors, a
/// member otherwise.
pub fn principal_for(actor: &Actor) -> Principal {
    match actor {
        Actor::System { .. } | Actor::Integration { .. } if actor.user_id() == SYSTEM_USER_ID => {
            Principal::system()
        }
        Actor::Agent { .. } => Principal::new(actor.user_id(), Role::Member, PrincipalKind::Agent),
        _ => Principal::new(actor.user_id(), Role::Member, PrincipalKind::Session),
    }
}

impl ActorGuard for Guard {
    fn context<'a>(&'a self, job: JobActor<'a>) -> BoxFuture<'a, Result<Ctx, ActorRejection>> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let mode = self
            .script
            .lock()
            .unwrap()
            .get(&n)
            .copied()
            .unwrap_or_else(|| *self.mode.lock().unwrap());
        Box::pin(async move {
            match mode {
                Mode::Trust => Ok(Ctx::builder(
                    job.actor.clone(),
                    principal_for(job.actor),
                    Arc::clone(job.clock),
                )
                .correlation_id(job.correlation_id)
                .deadline(job.deadline)
                .build()
                .expect("the principal is built from the actor's user")),
                Mode::Revoked => Err(ActorRejection::GrantRevoked),
                Mode::Inactive => Err(ActorRejection::Inactive),
                Mode::Unavailable => Err(ActorRejection::Unavailable("identity is down".into())),
            }
        })
    }
}

/// A test environment with the worker fixtures registered and reconciled.
pub struct WEnv {
    pub env: Env,
    pub probe: Arc<Probe>,
}

pub async fn wenv() -> WEnv {
    wenv_with(|b| b).await
}

pub async fn wenv_with(f: impl FnOnce(JobsBuilder) -> JobsBuilder) -> WEnv {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let clock = wrapt_testkit::manual_clock();
    let cx = wrapt_testkit::user_ctx(clock.clone());
    let probe = Arc::new(Probe::default());
    let jobs = f(fixtures(Jobs::builder(clock.clone()), &probe))
        .build()
        .unwrap();
    let db = super::db(&test);
    jobs.sync(&db, &system_cx(clock.clone()), wrapt_jobs::Generation(1))
        .await
        .unwrap();
    WEnv {
        env: Env {
            test,
            db,
            clock,
            cx,
            jobs,
        },
        probe,
    }
}

impl WEnv {
    pub fn clock(&self) -> &Arc<ManualClock> {
        &self.env.clock
    }

    pub fn jobs(&self) -> &Jobs {
        &self.env.jobs
    }

    pub fn admin(&self) -> &PgPool {
        self.env.test.admin()
    }

    /// Enqueues `draft` in a widgets transaction as the environment's user.
    pub async fn enqueue(&self, draft: JobDraft) -> JobId {
        let mut tx = Tx::begin(&self.env.db, WIDGETS, &self.env.cx)
            .await
            .unwrap();
        let out = self.env.jobs.enqueue(&mut tx, draft).await.unwrap();
        tx.commit().await.unwrap();
        match out {
            Enqueued::New(id) | Enqueued::Existing(id) => id,
        }
    }

    pub async fn enqueue_kind(&self, kind: &str) -> JobId {
        self.enqueue(JobDraft::new(kind, &json!({}))).await
    }

    /// A worker on the shared pool with short waits.
    pub fn worker(&self, guard: &Arc<Guard>) -> Worker {
        self.worker_with(guard, fast())
    }

    pub fn worker_with(&self, guard: &Arc<Guard>, config: WorkerConfig) -> Worker {
        self.worker_on(self.env.db.clone(), guard, config)
    }

    pub fn worker_on(&self, db: Db, guard: &Arc<Guard>, config: WorkerConfig) -> Worker {
        self.env.jobs.worker(
            db,
            system_cx(self.env.clock.clone()),
            Arc::clone(guard) as Arc<dyn ActorGuard>,
            config,
        )
    }

    /// A second pool on the same database, for workers that must not share connections.
    pub fn extra_db(&self) -> Db {
        Db::from_pool(
            Db::pool_options(4, Duration::from_secs(30))
                .connect_lazy_with(self.env.test.connect_options()),
            Duration::from_secs(60),
        )
    }

    pub async fn row(&self, id: JobId) -> JobRowView {
        let r = sqlx::query(
            "SELECT state, attempt, max_attempts, run_at, lease_until, worker_id, finished_at, \
               errors, progress, cancel_requested, ordering_seq FROM jobs.job WHERE id = $1",
        )
        .bind(id.as_uuid())
        .fetch_one(self.admin())
        .await
        .unwrap();
        JobRowView {
            state: r.get("state"),
            attempt: r.get("attempt"),
            max_attempts: r.get("max_attempts"),
            run_at: r.get::<Timestamp, _>("run_at"),
            lease_until: r.get::<Option<Timestamp>, _>("lease_until"),
            worker_id: r.get("worker_id"),
            finished_at: r.get::<Option<Timestamp>, _>("finished_at"),
            errors: r.get::<Value, _>("errors"),
            progress: r.get::<Option<Value>, _>("progress"),
            cancel_requested: r.get("cancel_requested"),
            ordering_seq: r.get("ordering_seq"),
        }
    }

    pub async fn count_state(&self, state: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM jobs.job WHERE state = $1")
            .bind(state)
            .fetch_one(self.admin())
            .await
            .unwrap()
    }

    /// Waits (real time) until `cond` holds; `secs` is only a failure guard (raised to
    /// [`CAP_SECS`] so a loaded machine cannot fail a test that would pass).
    pub async fn wait_for<F, Fut>(&self, secs: u64, cond: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        eventually(secs.max(CAP_SECS), cond).await;
    }

    /// Waits until at least `n` handlers have started.
    pub async fn started(&self, n: usize) {
        eventually(CAP_SECS, || async {
            self.probe.started.load(Ordering::SeqCst) >= n
        })
        .await;
    }

    /// Waits until at least `n` handler futures have been dropped.
    pub async fn dropped(&self, n: usize) {
        eventually(CAP_SECS, || async {
            self.probe.dropped.load(Ordering::SeqCst) >= n
        })
        .await;
    }
}

/// The failure guard of every real-time wait: never the expected duration.
pub const CAP_SECS: u64 = 30;

/// Polls `cond` every few milliseconds until it holds; panics after `secs` seconds.
pub async fn eventually<F, Fut>(secs: u64, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !cond().await {
        assert!(Instant::now() < deadline, "condition not reached in time");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[derive(Debug, Clone)]
pub struct JobRowView {
    pub state: String,
    pub attempt: i64,
    pub max_attempts: i64,
    pub run_at: Timestamp,
    pub lease_until: Option<Timestamp>,
    pub worker_id: Option<String>,
    pub finished_at: Option<Timestamp>,
    pub errors: Value,
    pub progress: Option<Value>,
    pub cancel_requested: bool,
    pub ordering_seq: Option<i64>,
}

impl JobRowView {
    /// The `code` of the last error entry.
    pub fn last_code(&self) -> Option<String> {
        self.errors
            .as_array()?
            .last()?
            .get("code")?
            .as_str()
            .map(str::to_owned)
    }
}

/// Short polls and a short lease, for tests that wait in real time.
pub fn fast() -> WorkerConfig {
    WorkerConfig {
        lease: Duration::from_millis(300),
        poll_interval: Duration::from_millis(5),
        cancel_grace: Duration::from_millis(200),
        shutdown_grace: Duration::from_millis(500),
        ..WorkerConfig::default()
    }
}

/// `at` as the manual clock's [`Timestamp`] plus `secs`.
pub fn plus(clock: &ManualClock, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap(),
    )
}

pub fn advance(clock: &ManualClock, secs: i64) {
    clock.advance(jiff::SignedDuration::from_secs(secs));
}

pub fn clock_dyn(clock: &Arc<ManualClock>) -> Arc<dyn Clock> {
    Arc::clone(clock) as Arc<dyn Clock>
}
