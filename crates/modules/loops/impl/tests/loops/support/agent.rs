//! Stand-ins for the agent class: an `AiService` that drives the run's toolbelt with scripted
//! tool calls and then answers with a queued `AgentOutcome` (`ScriptedAi` does the answering),
//! and a `ToolInvoker` with a small registry of fictional tools.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use wrapt_ai_api::testing::ScriptedAi;
use wrapt_ai_api::{
    AgentInput, AgentOutcome, AgentStop, AiError, AiResult, AiService, AiStream, BatchId,
    BatchItem, BatchItemResult, BatchOriginals, BatchStatus, CallInput, LoopLimits, RouteSpec,
    ToolOutcome, Toolbelt, Usage,
};
use wrapt_core::Ctx;
use wrapt_core::ErrorCode;
use wrapt_core::principal::DataClass;
use wrapt_loops_api::{LoopsService, ReportRun};
use wrapt_mcp_api::{
    Access, Outcome, ToolError, ToolInfo, ToolInvoker, ToolOutput, Toolset, wire_name,
};

/// A hook that runs between two scripted calls; it gets the run's reference.
pub type Hook = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

/// One scripted action of the agent loop.
#[derive(Clone)]
pub enum Act {
    /// The model calls this tool (by wire name) with these arguments.
    Call(&'static str, Value),
    /// Something happens between two calls (a revocation).
    Hook(Hook),
}

/// The tools of the fake gateway.
pub struct FakeTools {
    infos: Mutex<Vec<ToolInfo>>,
    /// Every dispatch: the wire name, the arguments and the actor kind that made it.
    pub dispatched: Mutex<Vec<(String, Value, String)>>,
    results: Mutex<BTreeMap<String, Result<ToolOutput, ToolError>>>,
    loops: OnceLock<Arc<dyn LoopsService>>,
}

fn info(name: &str, toolset: Toolset, access: Access) -> ToolInfo {
    ToolInfo {
        name: name.to_owned(),
        wire_name: wire_name(name),
        title: name.to_owned(),
        description: format!("The fictional tool {name}."),
        input_schema: json!({"type": "object"}),
        access,
        toolset,
        data_classes: Vec::new(),
        untrusted_output: false,
        external_channel: name.starts_with("internet."),
        proxied: false,
    }
}

impl FakeTools {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            infos: Mutex::new(vec![
                info("wrapt.whoami", Toolset::Core, Access::Read),
                info("tasks.search", Toolset::Tasks, Access::Read),
                info("tasks.create", Toolset::TasksWrite, Access::Write),
                info("tasks.update", Toolset::TasksWrite, Access::Write),
                info("notes.search", Toolset::Notes, Access::Read),
                info("internet.fetch", Toolset::Internet, Access::Read),
                info("loops.report_run", Toolset::LoopsWrite, Access::Write),
            ]),
            dispatched: Mutex::new(Vec::new()),
            results: Mutex::new(BTreeMap::new()),
            loops: OnceLock::new(),
        })
    }

    /// Lists a tool of a service plugin the way the real invoker does (PL8-3): a plugin toolset
    /// and an untrusted answer.
    pub fn offer_plugin_tool(&self, name: &str, access: Access) {
        let id = if access == Access::Read {
            "acme-sync.read"
        } else {
            "acme-sync.write"
        };
        wrapt_core::agent::register_plugin_toolset(id).unwrap();
        let toolset = Toolset::parse(id).unwrap();
        let mut tool = info(name, toolset, access);
        tool.untrusted_output = true;
        tool.proxied = true;
        self.infos.lock().unwrap().push(tool);
    }

    /// Binds the Loops service that `loops_report_run` calls.
    pub fn bind(&self, service: Arc<dyn LoopsService>) {
        let _ = self.loops.set(service);
    }

    /// Makes `wire` answer with `result` from now on.
    pub fn answer(&self, wire: &str, result: Result<ToolOutput, ToolError>) {
        self.results.lock().unwrap().insert(wire.to_owned(), result);
    }

    /// Makes the tool `wire` carry `classes`.
    pub fn classify(&self, wire: &str, classes: &[DataClass]) {
        for tool in self.infos.lock().unwrap().iter_mut() {
            if tool.wire_name == wire {
                tool.data_classes = classes.to_vec();
            }
        }
    }

    pub fn count(&self, wire: &str) -> usize {
        self.dispatched
            .lock()
            .unwrap()
            .iter()
            .filter(|(w, _, _)| w == wire)
            .count()
    }
}

#[async_trait]
impl ToolInvoker for FakeTools {
    async fn tools(&self, _cx: &Ctx) -> Vec<ToolInfo> {
        self.infos.lock().unwrap().clone()
    }

    async fn call(&self, cx: &Ctx, wire: &str, args: Value) -> Result<ToolOutput, ToolError> {
        let actor = match cx.actor() {
            wrapt_core::Actor::Agent { .. } => "Agent",
            wrapt_core::Actor::User { .. } => "User",
            wrapt_core::Actor::System { .. } => "System",
            wrapt_core::Actor::Integration { .. } => "Integration",
        };
        self.dispatched
            .lock()
            .unwrap()
            .push((wire.to_owned(), args.clone(), actor.to_owned()));
        if let Some(result) = self.results.lock().unwrap().get(wire) {
            return result.clone();
        }
        match wire {
            "loops_report_run" => {
                let service = self.loops.get().expect("the Loops service is bound");
                let own = cx.principal().agent.as_ref().unwrap().subject.to_string();
                service
                    .report_run(
                        cx,
                        &own,
                        ReportRun {
                            summary: args["summary"].as_str().unwrap_or_default().to_owned(),
                            result: args.get("result").cloned(),
                        },
                    )
                    .await
                    .map_err(|e| ToolError::new(ErrorCode::Forbidden, e.to_string()))?;
                Ok(ToolOutput::with_outcome(
                    json!({"reported": true}),
                    Outcome::Applied,
                ))
            }
            "tasks_create" => Ok(ToolOutput::with_outcome(
                json!({"key": "T-501"}),
                Outcome::Applied,
            )),
            _ => Ok(ToolOutput::ok(json!({"results": []}))),
        }
    }
}

/// The AI service of the tests.
pub struct DrivenAi {
    pub inner: ScriptedAi,
    plans: Mutex<VecDeque<Vec<Act>>>,
    /// What each scripted call answered: the content and whether it was an error.
    pub answers: Mutex<Vec<(String, bool)>>,
}

impl DrivenAi {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: ScriptedAi::new(),
            plans: Mutex::new(VecDeque::new()),
            answers: Mutex::new(Vec::new()),
        })
    }

    /// Queues one invocation of the loop: the tool calls it makes, then the `outcome` it returns.
    pub fn push(&self, acts: Vec<Act>, outcome: Result<AgentOutcome, AiError>) {
        self.plans.lock().unwrap().push_back(acts);
        self.inner.push_agent_loop(outcome);
    }

    pub fn loop_calls(&self) -> usize {
        self.inner.calls().len()
    }
}

/// An outcome that stopped for `stop` after `turns` turns, with the assistant saying `text`.
pub fn outcome(stop: AgentStop, text: &str) -> AgentOutcome {
    AgentOutcome {
        stop,
        final_value: (!text.is_empty()).then(|| json!(text)),
        transcript: vec![
            json!({"role": "user", "content": "go"}),
            json!({"role": "assistant", "content": [{"type": "text", "text": text}]}),
        ],
        turns: 1,
        tool_calls: 0,
        usage: Usage {
            input_tokens: 100,
            output_tokens: 20,
            cache_read_tokens: 5,
            cache_creation_tokens: 7,
            web_search_requests: 0,
        },
        call_ids: Vec::new(),
        classes_seen: Vec::new(),
        provenance: None,
    }
}

#[async_trait]
impl AiService for DrivenAi {
    fn route_status(&self, route_id: &str) -> wrapt_ai_api::RouteStatus {
        self.inner.route_status(route_id)
    }

    async fn call(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        input: CallInput,
    ) -> Result<AiResult<Value>, AiError> {
        self.inner.call(cx, route, input).await
    }

    async fn stream(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        input: CallInput,
    ) -> Result<AiStream, AiError> {
        self.inner.stream(cx, route, input).await
    }

    async fn agent_loop(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        toolbelt: &dyn Toolbelt,
        limits: LoopLimits,
        input: AgentInput,
    ) -> Result<AgentOutcome, AiError> {
        let acts = self.plans.lock().unwrap().pop_front().unwrap_or_default();
        for act in acts {
            match act {
                Act::Call(name, args) => {
                    let ToolOutcome {
                        content, is_error, ..
                    } = toolbelt.call(cx, name, args).await;
                    self.answers.lock().unwrap().push((content, is_error));
                }
                Act::Hook(hook) => {
                    let subject = cx
                        .principal()
                        .agent
                        .as_ref()
                        .map(|a| a.subject.to_string())
                        .unwrap_or_default();
                    hook(subject).await;
                }
            }
        }
        self.inner
            .agent_loop(cx, route, toolbelt, limits, input)
            .await
    }

    async fn batch_submit(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        items: Vec<BatchItem>,
    ) -> Result<BatchId, AiError> {
        self.inner.batch_submit(cx, route, items).await
    }

    async fn batch_status(&self, cx: &Ctx, batch: &BatchId) -> Result<BatchStatus, AiError> {
        self.inner.batch_status(cx, batch).await
    }

    async fn batch_results(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        batch: &BatchId,
        originals: &dyn BatchOriginals,
    ) -> Result<Vec<BatchItemResult>, AiError> {
        self.inner.batch_results(cx, route, batch, originals).await
    }

    async fn batch_cancel(&self, cx: &Ctx, batch: &BatchId) -> Result<(), AiError> {
        self.inner.batch_cancel(cx, batch).await
    }
}
