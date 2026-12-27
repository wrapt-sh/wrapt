//! Shared widgets workflow definitions (SV9).

use std::marker::PhantomData;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::Value;
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::{Next, StepCx, StepError, Workflow};

/// Definition knobs for registry validation fixtures.
pub trait Definition: Send + Sync + 'static {
    const KIND: &'static str = "widgets.workflow";
    const VERSION: u32 = 3;
    const MIN_VERSION: u32 = 2;
    const START: &'static str = "prepare";
    const STEPS: &'static [&'static str] = &["prepare", "finish", "undo"];
    const COMPENSATE: Option<&'static str> = Some("undo");
    const TIMEOUT: Duration = Duration::from_secs(45);
    const MAX_ATTEMPTS: u32 = 7;
    const CRITICAL: bool = true;

    fn queue(step: &str) -> &'static str {
        if step == "prepare" {
            "media"
        } else {
            "default"
        }
    }

    fn max_attempts(step: &str) -> u32 {
        if step == "prepare" {
            4
        } else {
            Self::MAX_ATTEMPTS
        }
    }
}

/// A typed workflow with definition `D` and a harmless step body.
pub struct Fixture<D>(PhantomData<D>);

impl<D> Fixture<D> {
    pub fn new() -> Self {
        Self(PhantomData)
    }
}

impl<D: Definition> Workflow for Fixture<D> {
    const KIND: &'static str = D::KIND;
    const VERSION: u32 = D::VERSION;
    const MIN_VERSION: u32 = D::MIN_VERSION;
    const SCHEMA: wrapt_db::Schema = WIDGETS;
    const START: &'static str = D::START;
    const STEPS: &'static [&'static str] = D::STEPS;
    const COMPENSATE: Option<&'static str> = D::COMPENSATE;
    const TIMEOUT: Duration = D::TIMEOUT;
    const MAX_ATTEMPTS: u32 = D::MAX_ATTEMPTS;
    const CRITICAL: bool = D::CRITICAL;
    type Data = Value;

    fn queue(&self, step: &str) -> &'static str {
        D::queue(step)
    }

    fn max_attempts(&self, step: &str) -> u32 {
        D::max_attempts(step)
    }

    fn step<'a>(
        &'a self,
        _step: &'a str,
        _cx: &'a mut StepCx<Self::Data>,
    ) -> BoxFuture<'a, Result<Next, StepError>> {
        Box::pin(std::future::ready(Ok(Next::Complete)))
    }
}

/// A workflow with distinct per-step queue and attempt overrides.
pub struct Widgets;
impl Definition for Widgets {}
pub type WidgetFlow = Fixture<Widgets>;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use tokio::sync::Notify;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::{Generation, JobId, Jobs, ReaperConfig, RunId, Worker, WorkerConfig};
use wrapt_testkit::jobs::{DrainOptions, DrainReport, TrustedActors, drain_until_idle};

use super::{Env, db, system_cx};

/// Ordinary engine fixture, with optional compensation and version overrides in other definitions.
pub struct Engine;
impl Definition for Engine {
    const VERSION: u32 = 1;
    const MIN_VERSION: u32 = 1;
    const STEPS: &'static [&'static str] = &["prepare", "finish", "third", "undo"];
    const COMPENSATE: Option<&'static str> = None;
    const MAX_ATTEMPTS: u32 = 3;
    const TIMEOUT: Duration = Duration::from_secs(120);
    fn queue(_: &str) -> &'static str {
        "default"
    }
    fn max_attempts(_: &str) -> u32 {
        Self::MAX_ATTEMPTS
    }
}

pub struct Compensated;
impl Definition for Compensated {
    const VERSION: u32 = 1;
    const MIN_VERSION: u32 = 1;
    const STEPS: &'static [&'static str] = Engine::STEPS;
    const COMPENSATE: Option<&'static str> = Some("undo");
    const MAX_ATTEMPTS: u32 = 2;
    const TIMEOUT: Duration = Engine::TIMEOUT;
    fn queue(_: &str) -> &'static str {
        "default"
    }
    fn max_attempts(_: &str) -> u32 {
        Self::MAX_ATTEMPTS
    }
}

/// A small model seam, deliberately independent of the jobs engine.
pub trait Model: Send + Sync {
    fn call(&self) -> Result<(), RateLimit>;
}

/// The provider's rate-limit response, including its requested retry delay.
pub struct RateLimit {
    pub retry_after: Duration,
}

#[derive(Default)]
pub struct RateLimitedModel(pub AtomicUsize);
impl Model for RateLimitedModel {
    fn call(&self) -> Result<(), RateLimit> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            Err(RateLimit {
                retry_after: Duration::from_secs(30),
            })
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
pub struct Gate {
    pub entered: Notify,
    pub release: Notify,
}

#[derive(Default)]
pub struct Script {
    pub calls: AtomicUsize,
    pub gate: Option<Arc<Gate>>,
    pub gate_step: Option<&'static str>,
    pub model: Option<Arc<dyn Model>>,
}

/// A workflow value holding the fake model, barriers and body counter.
pub struct Flow<D> {
    pub script: Arc<Script>,
    definition: PhantomData<D>,
}
impl<D> Flow<D> {
    pub fn new(script: Arc<Script>) -> Self {
        Self {
            script,
            definition: PhantomData,
        }
    }
}
impl<D: Definition> Workflow for Flow<D> {
    const KIND: &'static str = D::KIND;
    const VERSION: u32 = D::VERSION;
    const MIN_VERSION: u32 = D::MIN_VERSION;
    const SCHEMA: wrapt_db::Schema = WIDGETS;
    const START: &'static str = D::START;
    const STEPS: &'static [&'static str] = D::STEPS;
    const COMPENSATE: Option<&'static str> = D::COMPENSATE;
    const TIMEOUT: Duration = D::TIMEOUT;
    const MAX_ATTEMPTS: u32 = D::MAX_ATTEMPTS;
    const CRITICAL: bool = false;
    type Data = Value;
    fn queue(&self, step: &str) -> &'static str {
        D::queue(step)
    }
    fn max_attempts(&self, step: &str) -> u32 {
        D::max_attempts(step)
    }
    fn step<'a>(
        &'a self,
        step: &'a str,
        cx: &'a mut StepCx<Value>,
    ) -> BoxFuture<'a, Result<Next, StepError>> {
        Box::pin(async move {
            self.script.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(model) = &self.script.model {
                model
                    .call()
                    .map_err(|error| StepError::Snooze(error.retry_after))?;
            }
            let mode = cx.data()["mode"].as_str().unwrap_or("complete").to_owned();
            let identity = json!({"key": cx.idempotency_key(), "actor": cx.ctx().actor(),
                "correlation_id": cx.ctx().correlation_id(), "version": cx.version(),
                "seq": cx.seq(), "attempt": cx.attempt(), "step": cx.step(),
                "kind": cx.kind(), "subject_ref": cx.subject_ref(), "deadline": cx.deadline()});
            let now = cx.ctx().now();
            let tx = cx.tx().await?;
            wrapt_fixture_widgets::insert(tx, step, None, now)
                .await
                .map_err(|_| StepError::retryable("fixture write failed"))?;
            if step == "prepare" && mode == "wait_cancel" {
                if let Some(gate) = &self.script.gate {
                    gate.entered.notify_one();
                }
                cx.cancelled().cancelled().await;
                return Err(StepError::Cancelled);
            }
            if step == self.script.gate_step.unwrap_or("prepare")
                && let Some(gate) = &self.script.gate
            {
                gate.entered.notify_one();
                gate.release.notified().await;
                assert!(
                    !cx.cancelled().is_cancelled(),
                    "test must release before a heartbeat"
                );
            }
            cx.data_mut()["identity"] = identity;
            let count = cx.data()["count"].as_u64().unwrap_or(0);
            cx.data_mut()["count"] = json!(count + 1);
            if let Some(signal) = cx.signal() {
                let payload = signal.payload.clone();
                cx.data_mut()["signal"] = payload;
            }
            if step == "undo" {
                if mode == "compensate_resource" {
                    let id = serde_json::from_value(cx.data()["widget_id"].clone())
                        .map_err(|_| StepError::permanent("fixture", "resource id is missing"))?;
                    let widget = wrapt_fixture_widgets::get(cx.tx().await?, id)
                        .await
                        .map_err(|_| StepError::permanent("fixture", "resource is missing"))?;
                    cx.data_mut()["undo_widget_id"] = json!(widget.id);
                }
                let tx = cx.tx().await?;
                let visible: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM fx_widgets.widget WHERE title='prepare'",
                )
                .fetch_one(&mut **tx)
                .await
                .map_err(|_| StepError::retryable("fixture read failed"))?;
                cx.data_mut()["undo_visible"] = json!(visible);
                return match mode.as_str() {
                    "compensate_goto" => Ok(Next::Goto("finish")),
                    "compensate_permanent" => {
                        Err(StepError::permanent("fixture", "cannot compensate"))
                    }
                    "compensate_exhaust" => Err(StepError::retryable("cannot compensate")),
                    "compensate_fail" => Ok(Next::Fail("undo failed".into())),
                    _ => Ok(Next::Complete),
                };
            }
            match mode.as_str() {
                "chain" => Ok(match step {
                    "prepare" => Next::Goto("finish"),
                    "finish" => Next::Goto("third"),
                    _ => Next::Complete,
                }),
                "fail" => Ok(Next::Fail("x".into())),
                "retry" if cx.attempt() < 3 => Err(StepError::retryable("try again")),
                "permanent" => Err(StepError::permanent("fixture", "cannot proceed")),
                "exhaust" => Err(StepError::retryable("try again")),
                "snooze" => Err(StepError::Snooze(Duration::from_secs(60))),
                "invalid" => Ok(Next::Goto("missing")),
                "large" => {
                    cx.data_mut()["large"] = json!("a".repeat(65536));
                    Ok(Next::Complete)
                }
                "await" if step == "prepare" => Ok(Next::Await {
                    signal: "review.decided",
                    timeout: Duration::from_secs(30),
                    then: "finish",
                    on_timeout: "third",
                }),
                "sleep" if step == "prepare" => Ok(Next::Sleep {
                    until: plus(now, 30),
                    then: "finish",
                }),
                _ => Ok(Next::Complete),
            }
        })
    }
}

pub async fn setup<D: Definition>(script: Arc<Script>) -> Env {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let clock = wrapt_testkit::manual_clock();
    let cx = wrapt_testkit::user_ctx(clock.clone());
    let db = db(&test);
    let jobs = Jobs::builder(clock.clone())
        .workflow(Arc::new(Flow::<D>::new(script)))
        .build()
        .unwrap();
    jobs.sync(&db, &system_cx(clock.clone()), Generation(1))
        .await
        .unwrap();
    Env {
        test,
        db,
        clock,
        cx,
        jobs,
    }
}

/// An agent context and its grant, so tests can revoke it after a run starts.
pub fn agent_context(clock: Arc<dyn Clock>) -> (wrapt_core::Ctx, wrapt_core::id::GrantId) {
    use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
    use wrapt_core::id::{GrantId, UserId};
    use wrapt_core::principal::{Principal, PrincipalKind, Role};

    let user_id = UserId::new();
    let grant_id = GrantId::new();
    let actor = Actor::Agent {
        user_id,
        agent: AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse().unwrap(),
            grant_id,
            provider: "codex".into(),
        },
    };
    let principal = Principal::new(user_id, Role::Member, PrincipalKind::Agent);
    let cx = wrapt_core::Ctx::builder(actor, principal, clock)
        .build()
        .unwrap();
    (cx, grant_id)
}

pub async fn start<D: Definition>(env: &Env, mode: &str) -> RunId {
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let run = env
        .jobs
        .workflows()
        .start::<Flow<D>>(&mut tx, "W-1", &json!({"mode":mode}))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    run
}
pub fn worker(env: &Env) -> Worker {
    env.jobs.worker(
        env.db.clone(),
        system_cx(env.clock.clone()),
        Arc::new(TrustedActors),
        WorkerConfig::default(),
    )
}
/// Runs only one queue, so tests can order workflow, timer and delivery jobs explicitly.
pub fn queue_worker(env: &Env, queue: &str) -> Worker {
    env.jobs.worker(
        env.db.clone(),
        system_cx(env.clock.clone()),
        Arc::new(TrustedActors),
        WorkerConfig {
            queues: vec![queue.into()],
            local_concurrency: 1,
            ..WorkerConfig::default()
        },
    )
}
pub async fn signal(env: &Env, run: RunId, name: &str, payload: &Value) -> wrapt_jobs::SignalId {
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let id = env
        .jobs
        .workflows()
        .signal(&mut tx, run, name, payload)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}
pub async fn signals(env: &Env, run: RunId) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT to_jsonb(s) FROM jobs.workflow_signal s WHERE run_id=$1 ORDER BY received_at,id",
    )
    .bind(run.as_uuid())
    .fetch_all(env.test.admin())
    .await
    .unwrap()
}
pub async fn drain(env: &Env) -> DrainReport {
    drain_until_idle(
        &env.jobs,
        &env.db,
        DrainOptions::new()
            .with_clock(env.clock.clone())
            .with_max_rounds(12),
    )
    .await
    .unwrap()
}
pub async fn run_row(env: &Env, run: RunId) -> Value {
    sqlx::query_scalar("SELECT to_jsonb(r) FROM jobs.workflow_run r WHERE id = $1")
        .bind(run.as_uuid())
        .fetch_one(env.test.admin())
        .await
        .unwrap()
}
pub async fn records(env: &Env, run: RunId) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT to_jsonb(s) FROM jobs.workflow_step s WHERE run_id = $1 ORDER BY seq",
    )
    .bind(run.as_uuid())
    .fetch_all(env.test.admin())
    .await
    .unwrap()
}
pub async fn run_jobs(env: &Env, run: RunId) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT to_jsonb(j) FROM jobs.job j WHERE workflow_run_id = $1 ORDER BY created_at, id",
    )
    .bind(run.as_uuid())
    .fetch_all(env.test.admin())
    .await
    .unwrap()
}
pub async fn current(env: &Env, run: RunId) -> JobId {
    serde_json::from_value(run_row(env, run).await["current_job_id"].clone()).unwrap()
}
pub async fn widget_count(env: &Env) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM fx_widgets.widget")
        .fetch_one(env.test.admin())
        .await
        .unwrap()
}
pub fn plus(now: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(now.as_jiff() + jiff::SignedDuration::from_secs(secs))
}
/// Simulates a dead worker without changing the workflow state.
pub async fn expire(env: &Env, job: JobId, max_attempts: i64) {
    sqlx::query("UPDATE jobs.job SET state='running', attempt=1, max_attempts=$2, worker_id='dead-worker', lease_until=$3 WHERE id=$1")
        .bind(job.as_uuid()).bind(max_attempts).bind(plus(env.clock.now(), -1)).execute(env.test.admin()).await.unwrap();
}
pub async fn reap(env: &Env) -> wrapt_jobs::ReapReport {
    env.jobs
        .reaper(
            env.db.clone(),
            system_cx(env.clock.clone()),
            ReaperConfig::default(),
        )
        .run_once()
        .await
        .unwrap()
}
/// A crash after the module transaction committed, before its transition was applied.
pub async fn committed(env: &Env, run: RunId, next: Value, jobs: Value) {
    let row = run_row(env, run).await;
    let job: JobId = serde_json::from_value(row["current_job_id"].clone()).unwrap();
    sqlx::query("INSERT INTO jobs.workflow_step (run_id,seq,step,attempt,state,outcome,job_id,started_at,finished_at) VALUES ($1,$2,$3,1,'committed',$4,$5,$6,$6)")
        .bind(run.as_uuid()).bind(row["seq"].as_i64().unwrap()).bind(row["step"].as_str().unwrap())
        .bind(json!({"next": next, "data":{"mode":"complete","recovered":true},"jobs":jobs}))
        .bind(job.as_uuid()).bind(env.clock.now()).execute(env.test.admin()).await.unwrap();
}
pub fn finish_job(queue: &str, attempts: u32) -> Value {
    json!([{"step":"finish","queue":queue,"max_attempts":attempts}])
}
pub async fn entered(gate: &Gate) {
    tokio::time::timeout(Duration::from_secs(30), gate.entered.notified())
        .await
        .expect("step did not reach barrier");
}
