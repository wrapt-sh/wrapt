//! A run body that exists only in tests, and a fake sandbox host. The body is registered under
//! the id `test_fixture`, so a loop made from the test template of that name runs it, and its single step
//! `work` does what the test scripted.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_loops::{BodyNext, RunBody, RunCx, RunError, loop_steps};
use wrapt_loops_api::{ErrorClass, HostError, HostRun, LoopRunHost, LoopRunRequest};

/// A hook that runs between two calls of the body; it gets the run's reference.
pub type Hook = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

/// One write the scripted step makes through the run's writer.
#[derive(Clone, Debug)]
pub enum Op {
    /// `suggest_task(identity, {title})`.
    Task { identity: String, title: String },
    /// `propose(draft of kind notes.edit, field)`, against `target` (a creation when absent).
    Propose {
        field: String,
        target: Option<String>,
    },
    /// `report(summary)`.
    Report(String),
    /// `charge_tool_call()`.
    ToolCall,
}

impl Op {
    pub fn task(identity: &str) -> Self {
        Self::Task {
            identity: identity.to_owned(),
            title: format!("Fictional task {identity}"),
        }
    }

    pub fn propose(field: &str) -> Self {
        Self::Propose {
            field: field.to_owned(),
            target: Some("N-1".to_owned()),
        }
    }
}

/// What the `work` step does on one call.
#[derive(Clone)]
pub enum Act {
    /// Done.
    Succeed,
    /// A transient failure (class `executor_error`).
    Transient,
    /// A transient failure whose dependency asked to wait this long.
    TransientAfter(Duration),
    /// A permanent failure with this class.
    Fail(ErrorClass),
    /// Sleep this long, then call the step again.
    Sleep(Duration),
    /// Record the host thread, then done.
    Thread(String),
    /// Record the host thread, then sleep this long and call the step again.
    ThreadSleep(String, Duration),
    /// Record the host thread, then fail permanently with `executor_error`.
    ThreadFail(String),
    /// Ask for the agent context, run the hook, ask again, then done.
    AgentCxTwice,
    /// Write an output row through the step transaction, then done.
    Pending,
    /// Set the run's summary and result, then done.
    Report(String),
    /// Make these writes through the run's writer, then done.
    Writes(Vec<Op>),
    /// Make these writes, then fail transiently (the step is retried and finds them recorded).
    WritesThenTransient(Vec<Op>),
}

/// What the tests script, and what the body reports back.
pub struct Script {
    acts: Mutex<VecDeque<Act>>,
    default: Mutex<Act>,
    precondition: AtomicBool,
    precondition_fails: AtomicBool,
    pub calls: AtomicUsize,
    pub aborts: AtomicUsize,
    hook: Mutex<Option<Hook>>,
    /// `agent_cx` outcomes in order: `ok` or the error text.
    pub contexts: Mutex<Vec<String>>,
    /// The step names of every call, in order.
    pub steps: Mutex<Vec<String>>,
    /// What every writer call answered, in order.
    pub written: Mutex<Vec<wrapt_loops::Written>>,
}

impl Script {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            acts: Mutex::new(VecDeque::new()),
            default: Mutex::new(Act::Succeed),
            precondition: AtomicBool::new(true),
            precondition_fails: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
            aborts: AtomicUsize::new(0),
            hook: Mutex::new(None),
            contexts: Mutex::new(Vec::new()),
            steps: Mutex::new(Vec::new()),
            written: Mutex::new(Vec::new()),
        })
    }

    /// The acts for the next calls, in order; after them the default applies.
    pub fn then(&self, acts: impl IntoIterator<Item = Act>) {
        self.acts.lock().unwrap().extend(acts);
    }

    /// What every call does once the queued acts are used up.
    pub fn always(&self, act: Act) {
        *self.default.lock().unwrap() = act;
    }

    pub fn set_precondition(&self, answer: bool) {
        self.precondition.store(answer, Ordering::SeqCst);
    }

    pub fn fail_precondition(&self) {
        self.precondition_fails.store(true, Ordering::SeqCst);
    }

    pub fn set_hook(&self, hook: Hook) {
        *self.hook.lock().unwrap() = Some(hook);
    }

    fn next(&self) -> Act {
        self.acts
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| self.default.lock().unwrap().clone())
    }

    pub fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

pub struct FixtureBody {
    script: Arc<Script>,
}

impl FixtureBody {
    pub fn new(script: Arc<Script>) -> Self {
        Self { script }
    }
}

fn plus(at: Timestamp, d: Duration) -> Timestamp {
    Timestamp::from_jiff(
        at.as_jiff()
            .checked_add(jiff::SignedDuration::try_from(d).unwrap())
            .unwrap(),
    )
}

impl FixtureBody {
    async fn write(&self, cx: &mut RunCx<'_>, ops: &[Op]) -> Result<(), RunError> {
        for op in ops {
            match op {
                Op::Task { identity, title } => {
                    let task = serde_json::from_value(serde_json::json!({"title": title}))
                        .expect("a task with a title");
                    let done = cx.writer().suggest_task(identity, task).await?;
                    self.script.written.lock().unwrap().push(done);
                }
                Op::Propose { field, target } => {
                    let draft = wrapt_shell_api::ProposalDraft {
                        kind: "notes.edit".to_owned(),
                        target_ref: target.as_deref().map(|t| t.parse().unwrap()),
                        payload: serde_json::json!({"fields": {"title": "Fictional"}}),
                        rationale_md: None,
                        sources: Vec::new(),
                        confidence: Some(0.8),
                        source_ref: None,
                        reviewers: Vec::new(),
                        idempotency_key: String::new(),
                        test: false,
                        acl: None,
                        review_required: false,
                        project: None,
                    };
                    let done = cx.writer().propose(draft, field).await?;
                    self.script.written.lock().unwrap().push(done);
                }
                Op::Report(summary) => {
                    let done = cx.writer().report(summary, None).await?;
                    self.script.written.lock().unwrap().push(done);
                }
                Op::ToolCall => cx.writer().charge_tool_call().await?,
            }
        }
        Ok(())
    }
}

#[async_trait]
impl RunBody for FixtureBody {
    const ID: &'static str = "test_fixture";
    const KIND: &'static str = "loops.execute.test_fixture";
    const STEPS: &'static [&'static str] = loop_steps!["work"];

    async fn step(&self, name: &str, cx: &mut RunCx<'_>) -> Result<BodyNext, RunError> {
        self.script.calls.fetch_add(1, Ordering::SeqCst);
        self.script.steps.lock().unwrap().push(name.to_owned());
        match self.script.next() {
            Act::Succeed => Ok(BodyNext::Done),
            Act::Transient => Err(RunError::transient(
                ErrorClass::ExecutorError,
                "the provider is overloaded",
            )),
            Act::TransientAfter(wait) => Err(RunError::Transient {
                class: ErrorClass::ExecutorError,
                message: "rate limited".to_owned(),
                retry_after: Some(wait),
            }),
            Act::Fail(class) => Err(match class {
                ErrorClass::PermissionRevoked => RunError::PermissionRevoked("gone".into()),
                ErrorClass::InvalidDefinition => RunError::InvalidDefinition("bad".into()),
                ErrorClass::LimitExceeded => RunError::LimitExceeded("too many".into()),
                ErrorClass::Timeout => RunError::Timeout("slow".into()),
                ErrorClass::Refusal => RunError::Refusal("no".into()),
                ErrorClass::PreconditionError => RunError::PreconditionError("odd".into()),
                ErrorClass::ExecutorError => RunError::ExecutorError("broke".into()),
            }),
            Act::Sleep(d) => Ok(BodyNext::Sleep {
                until: plus(cx.now(), d),
                then: "work",
            }),
            Act::Thread(thread) => {
                cx.set_thread_ref(&thread).await?;
                Ok(BodyNext::Done)
            }
            Act::ThreadFail(thread) => {
                cx.set_thread_ref(&thread).await?;
                Err(RunError::ExecutorError(
                    "broke after the host started".into(),
                ))
            }
            Act::ThreadSleep(thread, d) => {
                cx.set_thread_ref(&thread).await?;
                Ok(BodyNext::Sleep {
                    until: plus(cx.now(), d),
                    then: "work",
                })
            }
            Act::AgentCxTwice => {
                for round in 0..2 {
                    match cx.agent_cx().await {
                        Ok(_) => self.script.contexts.lock().unwrap().push("ok".to_owned()),
                        Err(error) => {
                            self.script.contexts.lock().unwrap().push(error.to_string());
                            return Err(error);
                        }
                    }
                    if round == 0 {
                        let hook = self.script.hook.lock().unwrap().clone();
                        if let Some(hook) = hook {
                            hook(cx.run_ref().to_owned()).await;
                        }
                    }
                }
                Ok(BodyNext::Done)
            }
            Act::Report(summary) => {
                cx.set_report(&summary, Some(&serde_json::json!({"items": 3})))
                    .await?;
                Ok(BodyNext::Done)
            }
            Act::Writes(ops) => {
                self.write(cx, &ops).await?;
                Ok(BodyNext::Done)
            }
            Act::WritesThenTransient(ops) => {
                self.write(cx, &ops).await?;
                Err(RunError::transient(
                    ErrorClass::ExecutorError,
                    "the provider is overloaded",
                ))
            }
            Act::Pending => {
                let run_ref = cx.run_ref().to_owned();
                let tx = cx.tx().await?;
                sqlx::query(
                    "INSERT INTO loops.output
                        (id, run_id, kind, idempotency_key, state, created_at, updated_at)
                     SELECT $1, r.id, 'entity_create', $2, 'pending', now(), now()
                     FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id
                     WHERE 'L-' || l.number || '/run-' || r.number = $3",
                )
                .bind(uuid::Uuid::now_v7())
                .bind(format!("fixture:{run_ref}"))
                .bind(&run_ref)
                .execute(&mut **tx)
                .await?;
                Ok(BodyNext::Done)
            }
        }
    }

    async fn precondition(&self, _cx: &RunCx<'_>) -> Result<bool, RunError> {
        if self.script.precondition_fails.load(Ordering::SeqCst) {
            return Err(RunError::PreconditionError("the check failed".to_owned()));
        }
        Ok(self.script.precondition.load(Ordering::SeqCst))
    }

    async fn on_abort(&self, _cx: &mut RunCx<'_>) {
        self.script.aborts.fetch_add(1, Ordering::SeqCst);
    }
}

/// A sandbox host that records the starts and stops it was asked for. Starting is idempotent by
/// run reference, as the port requires; the first few stops can be made to fail and the next
/// starts can be scripted to fail.
pub struct FakeHost {
    pub stops: Mutex<Vec<String>>,
    /// Every run reference `stop_run` was asked for.
    pub run_stops: Mutex<Vec<String>>,
    pub attempts: AtomicUsize,
    /// Every call of `start`, in order.
    pub starts: Mutex<Vec<LoopRunRequest>>,
    /// The run references that have a session, with their thread.
    pub sessions: Mutex<std::collections::BTreeMap<String, String>>,
    start_failures: Mutex<VecDeque<HostError>>,
    /// What `usage` answers (scripted); `Ok(None)` by default.
    usage: Mutex<Result<Option<serde_json::Value>, HostError>>,
    /// Every thread `usage` was asked for.
    pub usage_asks: Mutex<Vec<String>>,
    /// Every run reference `usage_for_run` was asked for.
    pub run_usage_asks: Mutex<Vec<String>>,
    available: AtomicBool,
    fail_first: AtomicUsize,
}

impl FakeHost {
    pub fn new(fail_first: usize) -> Arc<Self> {
        Arc::new(Self {
            stops: Mutex::new(Vec::new()),
            run_stops: Mutex::new(Vec::new()),
            attempts: AtomicUsize::new(0),
            starts: Mutex::new(Vec::new()),
            sessions: Mutex::new(std::collections::BTreeMap::new()),
            start_failures: Mutex::new(VecDeque::new()),
            usage: Mutex::new(Ok(None)),
            usage_asks: Mutex::new(Vec::new()),
            run_usage_asks: Mutex::new(Vec::new()),
            available: AtomicBool::new(true),
            fail_first: AtomicUsize::new(fail_first),
        })
    }

    pub fn failing(&self, n: usize) {
        self.fail_first.store(n, Ordering::SeqCst);
    }

    /// The next `start` calls fail with these errors, one each.
    pub fn fail_starts(&self, errors: impl IntoIterator<Item = HostError>) {
        self.start_failures.lock().unwrap().extend(errors);
    }

    /// What the next `usage` calls answer.
    pub fn script_usage(&self, answer: Result<Option<serde_json::Value>, HostError>) {
        *self.usage.lock().unwrap() = answer;
    }

    pub fn set_available(&self, on: bool) {
        self.available.store(on, Ordering::SeqCst);
    }

    pub fn start_calls(&self) -> usize {
        self.starts.lock().unwrap().len()
    }
}

#[async_trait]
impl LoopRunHost for FakeHost {
    async fn start(&self, _cx: &Ctx, request: LoopRunRequest) -> Result<HostRun, HostError> {
        self.starts.lock().unwrap().push(request.clone());
        if let Some(error) = self.start_failures.lock().unwrap().pop_front() {
            return Err(error);
        }
        let thread_ref = self
            .sessions
            .lock()
            .unwrap()
            .entry(request.run_ref.clone())
            .or_insert_with(|| format!("TH-{}", request.run_number))
            .clone();
        Ok(HostRun { thread_ref })
    }

    async fn stop(&self, _cx: &Ctx, thread_ref: &str) -> Result<(), HostError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let left = self.fail_first.load(Ordering::SeqCst);
        if left > 0 {
            self.fail_first.store(left - 1, Ordering::SeqCst);
            return Err(HostError::Timeout);
        }
        self.stops.lock().unwrap().push(thread_ref.to_owned());
        Ok(())
    }

    async fn stop_run(&self, _cx: &Ctx, run_ref: &str) -> Result<(), HostError> {
        self.run_stops.lock().unwrap().push(run_ref.to_owned());
        Ok(())
    }

    async fn usage(
        &self,
        _cx: &Ctx,
        thread_ref: &str,
    ) -> Result<Option<serde_json::Value>, HostError> {
        self.usage_asks.lock().unwrap().push(thread_ref.to_owned());
        self.usage.lock().unwrap().clone()
    }

    async fn usage_for_run(
        &self,
        _cx: &Ctx,
        run_ref: &str,
    ) -> Result<Option<serde_json::Value>, HostError> {
        self.run_usage_asks.lock().unwrap().push(run_ref.to_owned());
        self.usage.lock().unwrap().clone()
    }

    fn available(&self) -> bool {
        self.available.load(Ordering::SeqCst)
    }
}
