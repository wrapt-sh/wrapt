//! A ready-only scripted [`AiService`] and [`WebSearch`] for consumer unit tests (plan D17).
//!
//! Each method has its own FIFO queue. An unscripted call returns [`AiError::Internal`] and
//! is still recorded, so unexpected calls can be asserted without starting an async runtime.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use async_trait::async_trait;
use futures_core::Stream;
use serde_json::{Value, json};
use wrapt_core::{Ctx, principal::DataClass};

use crate::{
    AgentInput, AgentOutcome, AgentStop, AiCallId, AiError, AiResult, AiService, AiStream, BatchId,
    BatchItem, BatchItemResult, BatchOriginals, BatchStatus, CallInput, LoopLimits, Provenance,
    RouteSpec, RouteStatus, StreamEvent, ToolDef, ToolOutcome, Toolbelt, Usage, WebResult,
    WebSearch,
};

#[derive(Debug, Default)]
struct GateState {
    open: bool,
    reached: bool,
    wait_wakers: Vec<Waker>,
    reached_wakers: Vec<Waker>,
}

/// A cloneable one-shot gate a test opens to release a held [`ScriptStep::Wait`].
/// It uses no async runtime: only `std` locks and wakers.
#[derive(Debug, Clone, Default)]
pub struct Gate(Arc<Mutex<GateState>>);

impl Gate {
    /// Creates a closed gate.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, GateState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens the gate for good and releases every waiter.
    pub fn open(&self) {
        let wakers = {
            let mut state = self.state();
            state.open = true;
            std::mem::take(&mut state.wait_wakers)
        };
        wakers.into_iter().for_each(Waker::wake);
    }

    /// Resolves once the gate is open. The first poll marks the gate as reached.
    pub async fn wait(&self) {
        std::future::poll_fn(|cx| {
            let (poll, wakers) = {
                let mut state = self.state();
                let wakers = if state.reached {
                    Vec::new()
                } else {
                    state.reached = true;
                    std::mem::take(&mut state.reached_wakers)
                };
                if state.open {
                    (Poll::Ready(()), wakers)
                } else {
                    state.wait_wakers.push(cx.waker().clone());
                    (Poll::Pending, wakers)
                }
            };
            wakers.into_iter().for_each(Waker::wake);
            poll
        })
        .await;
    }

    /// Resolves once some [`Gate::wait`] has started, so a test can act while the double is held.
    pub async fn reached(&self) {
        std::future::poll_fn(|cx| {
            let mut state = self.state();
            if state.reached {
                Poll::Ready(())
            } else {
                state.reached_wakers.push(cx.waker().clone());
                Poll::Pending
            }
        })
        .await;
    }
}

/// One step of a [`ScriptedLoop`].
#[derive(Debug, Clone)]
pub enum ScriptStep {
    /// The model asks for a tool; the call goes through the toolbelt given to `agent_loop`.
    Call {
        /// The tool name.
        name: String,
        /// The tool input.
        input: Value,
    },
    /// Holds the current simulated request, after its admission, until the gate opens.
    Wait(Gate),
}

impl ScriptStep {
    /// A tool call step.
    #[must_use]
    pub fn call(name: impl Into<String>, input: Value) -> Self {
        Self::Call {
            name: name.into(),
            input,
        }
    }
}

/// How a [`ScriptedLoop`] ends.
#[derive(Debug, Clone)]
pub enum ScriptEnd {
    /// A final text answer; the run completes.
    Text(String),
    /// The run stops with this reason and no final value.
    Stop(AgentStop),
}

/// A scripted agent run whose tool calls go through the real toolbelt.
#[derive(Debug, Clone)]
pub struct ScriptedLoop {
    /// Steps in order.
    pub steps: Vec<ScriptStep>,
    /// How the run ends when the steps are done.
    pub end: ScriptEnd,
}

impl ScriptedLoop {
    /// A loop that runs `steps` and completes with `text`.
    #[must_use]
    pub fn answer(steps: Vec<ScriptStep>, text: impl Into<String>) -> Self {
        Self {
            steps,
            end: ScriptEnd::Text(text.into()),
        }
    }
}

enum AgentEntry {
    Outcome(Box<AgentOutcome>),
    Loop(ScriptedLoop),
}

/// The invoked service or search method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// [`AiService::call`].
    Call,
    /// [`AiService::stream`].
    Stream,
    /// [`AiService::agent_loop`].
    AgentLoop,
    /// [`AiService::batch_submit`].
    BatchSubmit,
    /// [`AiService::batch_status`].
    BatchStatus,
    /// [`AiService::batch_results`].
    BatchResults,
    /// [`AiService::batch_cancel`].
    BatchCancel,
    /// [`WebSearch::search`].
    Search,
}

/// The owned arguments captured by a scripted call.
#[derive(Debug, Clone, PartialEq)]
pub enum RecordedInput {
    /// A call or stream's variables, classes and attribution.
    Call(CallInput),
    /// An agent invocation, including resume history and offered tools.
    Agent {
        /// Call fields and optional resume transcript.
        input: AgentInput,
        /// The invocation's limits.
        limits: LoopLimits,
        /// Tools offered by the supplied toolbelt.
        tools: Vec<ToolDef>,
    },
    /// Items submitted to a batch.
    BatchSubmit(Vec<BatchItem>),
    /// A batch id passed to status or cancel.
    Batch(BatchId),
    /// A collection's batch id and recoverable originals for its scripted result ids.
    BatchResults {
        /// The collected batch.
        batch: BatchId,
        /// Original inputs found through `BatchOriginals` for queued result custom ids.
        originals: Vec<BatchItem>,
    },
    /// A web-search query and requested result limit.
    Search {
        /// The exact query supplied by the caller.
        query: String,
        /// The requested maximum number of hits.
        limit: usize,
    },
}

/// One invocation, retained even when its scripted response is an error or the queue is empty.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedCall {
    /// Which method was invoked.
    pub method: Method,
    /// The route id, or `None` for status and cancel, whose signatures take only a batch id.
    pub route_id: Option<&'static str>,
    /// The method's owned input arguments.
    pub input: RecordedInput,
}

type Queue<T> = VecDeque<Result<T, AiError>>;

#[derive(Default)]
struct State {
    recorded: Vec<RecordedCall>,
    call: Queue<AiResult<Value>>,
    stream: Queue<Vec<Result<StreamEvent, AiError>>>,
    agent_loop: Queue<AgentEntry>,
    route_status: BTreeMap<&'static str, RouteStatus>,
    batch_submit: Queue<BatchId>,
    batch_status: Queue<BatchStatus>,
    batch_results: Queue<Vec<BatchItemResult>>,
    batch_cancel: Queue<()>,
    search: Queue<Vec<WebResult>>,
}

/// Thread-safe fake with independent FIFO results per method and a shared invocation log.
/// No provider, clock advancement or async runtime is used.
#[derive(Default)]
pub struct ScriptedAi {
    state: Mutex<State>,
}

impl fmt::Debug for ScriptedAi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptedAi").finish_non_exhaustive()
    }
}

impl ScriptedAi {
    /// Creates an empty fake. Unscripted methods return [`AiError::Internal`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Appends a call result or error to the call queue.
    pub fn push_call(&self, result: Result<AiResult<Value>, AiError>) {
        self.state().call.push_back(result);
    }

    /// Appends an opening error or a stream's events. An event error or `Done` ends the stream.
    pub fn push_stream(&self, result: Result<Vec<Result<StreamEvent, AiError>>, AiError>) {
        self.state().stream.push_back(result);
    }

    /// Appends an agent outcome or pre-flight error to the agent-loop queue.
    pub fn push_agent_loop(&self, result: Result<AgentOutcome, AiError>) {
        self.state()
            .agent_loop
            .push_back(result.map(|outcome| AgentEntry::Outcome(Box::new(outcome))));
    }

    /// Appends a scripted loop to the agent-loop queue. Its tool calls run through the toolbelt
    /// passed to `agent_loop`, and its admission checks use the toolbelt's `admit`.
    pub fn push_scripted_loop(&self, script: ScriptedLoop) {
        self.state()
            .agent_loop
            .push_back(Ok(AgentEntry::Loop(script)));
    }

    /// Sets what [`AiService::route_status`] answers for a route. The default is `Ready`.
    pub fn set_route_status(&self, route_id: &'static str, status: RouteStatus) {
        self.state().route_status.insert(route_id, status);
    }

    /// Appends a provider batch id or submission error to the submit queue.
    pub fn push_batch_submit(&self, result: Result<BatchId, AiError>) {
        self.state().batch_submit.push_back(result);
    }

    /// Appends batch processing metadata or an error to the status queue.
    pub fn push_batch_status(&self, result: Result<BatchStatus, AiError>) {
        self.state().batch_status.push_back(result);
    }

    /// Appends collected items or a collection error to the results queue.
    pub fn push_batch_results(&self, result: Result<Vec<BatchItemResult>, AiError>) {
        self.state().batch_results.push_back(result);
    }

    /// Appends a cancellation success or error to the cancel queue.
    pub fn push_batch_cancel(&self, result: Result<(), AiError>) {
        self.state().batch_cancel.push_back(result);
    }

    /// Appends web-search hits or an error to the search queue.
    pub fn push_search(&self, result: Result<Vec<WebResult>, AiError>) {
        self.state().search.push_back(result);
    }

    /// A snapshot of all invocations in recording order, including failed calls.
    #[must_use]
    pub fn calls(&self) -> Vec<RecordedCall> {
        self.state().recorded.clone()
    }
}

fn next<T>(queue: &mut Queue<T>) -> Result<T, AiError> {
    queue.pop_front().unwrap_or(Err(AiError::Internal))
}

#[async_trait]
impl AiService for ScriptedAi {
    async fn call(
        &self,
        _cx: &Ctx,
        route: &'static RouteSpec,
        input: CallInput,
    ) -> Result<AiResult<Value>, AiError> {
        let mut state = self.state();
        state.recorded.push(RecordedCall {
            method: Method::Call,
            route_id: Some(route.id),
            input: RecordedInput::Call(input),
        });
        next(&mut state.call)
    }

    async fn stream(
        &self,
        _cx: &Ctx,
        route: &'static RouteSpec,
        input: CallInput,
    ) -> Result<AiStream, AiError> {
        let mut state = self.state();
        state.recorded.push(RecordedCall {
            method: Method::Stream,
            route_id: Some(route.id),
            input: RecordedInput::Call(input),
        });
        let events = next(&mut state.stream)?;
        Ok(Box::pin(ReadyStream {
            events: events.into(),
        }))
    }

    async fn agent_loop(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        toolbelt: &dyn Toolbelt,
        limits: LoopLimits,
        input: AgentInput,
    ) -> Result<AgentOutcome, AiError> {
        let tools = toolbelt.tools();
        let entry = {
            let mut state = self.state();
            state.recorded.push(RecordedCall {
                method: Method::AgentLoop,
                route_id: Some(route.id),
                input: RecordedInput::Agent {
                    input: input.clone(),
                    limits,
                    tools,
                },
            });
            next(&mut state.agent_loop)?
        };
        match entry {
            AgentEntry::Outcome(outcome) => Ok(*outcome),
            AgentEntry::Loop(script) => {
                Ok(run_script(cx, route, toolbelt, limits, &input, script).await)
            }
        }
    }

    fn route_status(&self, route_id: &str) -> RouteStatus {
        self.state()
            .route_status
            .get(route_id)
            .copied()
            .unwrap_or(RouteStatus::Ready)
    }

    async fn batch_submit(
        &self,
        _cx: &Ctx,
        route: &'static RouteSpec,
        items: Vec<BatchItem>,
    ) -> Result<BatchId, AiError> {
        let mut state = self.state();
        state.recorded.push(RecordedCall {
            method: Method::BatchSubmit,
            route_id: Some(route.id),
            input: RecordedInput::BatchSubmit(items),
        });
        next(&mut state.batch_submit)
    }

    async fn batch_status(&self, _cx: &Ctx, batch: &BatchId) -> Result<BatchStatus, AiError> {
        let mut state = self.state();
        state.recorded.push(RecordedCall {
            method: Method::BatchStatus,
            route_id: None,
            input: RecordedInput::Batch(batch.clone()),
        });
        next(&mut state.batch_status)
    }

    async fn batch_results(
        &self,
        _cx: &Ctx,
        route: &'static RouteSpec,
        batch: &BatchId,
        originals: &dyn BatchOriginals,
    ) -> Result<Vec<BatchItemResult>, AiError> {
        let result = next(&mut self.state().batch_results);
        let inputs = result
            .as_ref()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        originals.input(&item.custom_id).map(|input| BatchItem {
                            custom_id: item.custom_id.clone(),
                            input,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.state().recorded.push(RecordedCall {
            method: Method::BatchResults,
            route_id: Some(route.id),
            input: RecordedInput::BatchResults {
                batch: batch.clone(),
                originals: inputs,
            },
        });
        result
    }

    async fn batch_cancel(&self, _cx: &Ctx, batch: &BatchId) -> Result<(), AiError> {
        let mut state = self.state();
        state.recorded.push(RecordedCall {
            method: Method::BatchCancel,
            route_id: None,
            input: RecordedInput::Batch(batch.clone()),
        });
        next(&mut state.batch_cancel)
    }
}

fn text_message(role: &str, text: &str) -> Value {
    json!({"role": role, "content": [{"type": "text", "text": text}]})
}

#[allow(clippy::too_many_lines)]
async fn run_script(
    cx: &Ctx,
    route: &'static RouteSpec,
    belt: &dyn Toolbelt,
    limits: LoopLimits,
    input: &AgentInput,
    script: ScriptedLoop,
) -> AgentOutcome {
    let mut classes: Vec<DataClass> = input.classes.clone();
    let mut transcript = input.resume.clone().unwrap_or_default();
    if let Some(follow_up) = &input.follow_up {
        let text = Value::Object(follow_up.variables.clone()).to_string();
        transcript.push(text_message("user", &text));
    } else if input.resume.is_none() {
        transcript.push(text_message(
            "user",
            &Value::Object(input.variables.clone()).to_string(),
        ));
    }
    let names: Vec<String> = belt.tools().into_iter().map(|tool| tool.name).collect();
    let mut out = AgentOutcome {
        stop: AgentStop::Completed,
        final_value: None,
        transcript: vec![],
        turns: 0,
        tool_calls: 0,
        usage: Usage::default(),
        call_ids: vec![],
        classes_seen: vec![],
        provenance: None,
    };
    // Each simulated provider request is admitted first; a refusal ends the run unsent.
    let mut halted = None;
    'run: {
        for step in std::iter::once(None).chain(script.steps.into_iter().map(Some)) {
            let Some(step) = step else {
                if let Err(halt) = belt.admit(&classes).await {
                    halted = Some(halt.reason);
                    break 'run;
                }
                out.turns += 1;
                out.call_ids.push(AiCallId::new());
                continue;
            };
            match step {
                ScriptStep::Wait(gate) => gate.wait().await,
                ScriptStep::Call { name, input } => {
                    if out.tool_calls >= limits.max_tool_calls {
                        out.stop = AgentStop::ToolCallLimit;
                        break 'run;
                    }
                    let outcome = if names.contains(&name) {
                        belt.call(cx, &name, input.clone()).await
                    } else {
                        ToolOutcome {
                            content: "Unknown tool".into(),
                            is_error: true,
                            data_classes: vec![],
                        }
                    };
                    out.tool_calls += 1;
                    for class in &outcome.data_classes {
                        if !classes.contains(class) {
                            classes.push(*class);
                        }
                    }
                    let id = format!("toolu_{}", out.tool_calls);
                    transcript.push(json!({"role": "assistant", "content": [
                        {"type": "tool_use", "id": id, "name": name, "input": input}
                    ]}));
                    transcript.push(json!({"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": id,
                         "content": outcome.content, "is_error": outcome.is_error}
                    ]}));
                    if let Err(halt) = belt.admit(&classes).await {
                        halted = Some(halt.reason);
                        break 'run;
                    }
                    out.turns += 1;
                    out.call_ids.push(AiCallId::new());
                }
            }
        }
        match script.end {
            ScriptEnd::Text(text) => {
                out.final_value = Some(Value::String(text.clone()));
                transcript.push(text_message("assistant", &text));
            }
            ScriptEnd::Stop(stop) => out.stop = stop,
        }
    }
    if let Some(reason) = halted {
        out.stop = AgentStop::Halted { reason };
    }
    out.transcript = transcript;
    out.classes_seen = classes;
    out.provenance = out.call_ids.last().map(|&ai_call_id| Provenance {
        ai_call_id,
        model: route.model.id().into(),
        prompt_id: route.prompt.id.into(),
        prompt_version: route.prompt.version,
        input_refs: input.input_refs.clone(),
        created_at: cx.now(),
    });
    out
}

#[async_trait]
impl WebSearch for ScriptedAi {
    async fn search(
        &self,
        _cx: &Ctx,
        query: &str,
        limit: usize,
    ) -> Result<Vec<WebResult>, AiError> {
        let mut state = self.state();
        state.recorded.push(RecordedCall {
            method: Method::Search,
            route_id: Some("ai.web_search"),
            input: RecordedInput::Search {
                query: query.to_owned(),
                limit,
            },
        });
        next(&mut state.search)
    }
}

struct ReadyStream {
    events: VecDeque<Result<StreamEvent, AiError>>,
}

impl Stream for ReadyStream {
    type Item = Result<StreamEvent, AiError>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let stream = self.get_mut();
        let event = stream.events.pop_front();
        if matches!(event, Some(Err(_) | Ok(StreamEvent::Done(_)))) {
            stream.events.clear();
        }
        Poll::Ready(event)
    }
}
