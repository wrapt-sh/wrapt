//! The Ask world (HL2, ADR-0129): the shell's deps, a scripted model (`ScriptedAi`), a fake gateway
//! (`ToolInvoker`) that lists what the real one would list for an Ask grant and records every call
//! with the context it ran under, a recording realtime publisher and the Ask routes behind the
//! real layer stack with a fixed set of callers.
//!
//! The REAL gateway tests (`wrapt-mcp`'s invoker, the audit row, the real `agent_loop`) live in
//! `wrapt-app`: `arch-check` forbids this crate from depending on `wrapt-mcp` and `wrapt-ai`.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Notify;
use uuid::Uuid;
use wrapt_ai_api::testing::{Gate, ScriptEnd, ScriptStep, ScriptedAi, ScriptedLoop};
use wrapt_core::actor::{Actor, ActorKind, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, Principal, PrincipalKind, ProjectSet, Role, ScopeSet,
};
use wrapt_core::time::{Clock, Timestamp};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_db::Db;
use wrapt_http::testing::StaticAuthenticator;
use wrapt_mcp_api::{Access, Outcome, ToolError, ToolInfo, ToolInvoker, ToolOutput, Toolset};
use wrapt_realtime::broadcast::BroadcastMessage;
use wrapt_shell::{AskDeps, AskLimits, AskRuntime, PublishFailed, Publisher};

use super::http::{Api, Reply, who};
use super::{Fx, user};

// -------------------------------------------------------------------------- the tools

/// A held tool call: the test waits for it to start, then lets it finish.
#[derive(Default)]
pub struct ToolGate {
    entered: Notify,
    release: Notify,
}

impl ToolGate {
    /// Resolves once a call is held.
    pub async fn entered(&self) {
        self.entered.notified().await;
    }

    /// Lets the held call finish (also when it is not held yet).
    pub fn release(&self) {
        self.release.notify_one();
    }
}

/// One call that reached the fake gateway.
#[derive(Debug, Clone)]
pub struct ToolCallRecord {
    pub wire: String,
    pub args: Value,
    pub actor: ActorKind,
    pub agent_kind: Option<AgentKind>,
    pub principal: PrincipalKind,
    pub user: UserId,
    pub deadline: Option<Timestamp>,
    pub at: Timestamp,
}

pub const TASKS_READ: &str = "tasks_search";
pub const TASKS_WRITE: &str = "tasks_create";
pub const INTERNET_FETCH: &str = "internet_fetch";
pub const PLUGIN_READ: &str = "acme_reports_list";
pub const REVENUE_READ: &str = "revenue_mrr";
pub const UNTRUSTED_READ: &str = "meetings_get_transcript";
pub const CRM_READ: &str = "crm_list_deals";

/// The plugin toolset the fake gateway's plugin tool belongs to.
const PLUGIN_TOOLSET: &str = "acme.reports";

type Answer = Result<Value, ToolError>;

/// The fake gateway: lists a fixed catalogue, answers configured JSON per wire name, records calls.
pub struct FakeTools {
    infos: Mutex<Vec<ToolInfo>>,
    answers: Mutex<HashMap<String, Answer>>,
    calls: Mutex<Vec<ToolCallRecord>>,
    gates: Mutex<HashMap<String, Arc<ToolGate>>>,
    delays: Mutex<HashMap<String, Duration>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn info(
    name: &str,
    access: Access,
    toolset: Toolset,
    classes: &[DataClass],
    configure: impl FnOnce(&mut ToolInfo),
) -> ToolInfo {
    let mut tool = ToolInfo {
        name: name.to_owned(),
        wire_name: name.replace(['.', '-'], "_"),
        title: format!("Tool {name}"),
        description: format!("The fictional tool {name}."),
        input_schema: json!({"type": "object", "additionalProperties": true}),
        access,
        toolset,
        data_classes: classes.to_vec(),
        untrusted_output: false,
        external_channel: false,
        proxied: false,
    };
    configure(&mut tool);
    tool
}

impl FakeTools {
    pub fn new() -> Arc<Self> {
        let plugin = wrapt_core::agent::register_plugin_toolset(PLUGIN_TOOLSET).unwrap();
        let plugin = Toolset::parse(plugin).unwrap();
        let infos = vec![
            info("tasks.search", Access::Read, Toolset::Tasks, &[], |_| {}),
            info(
                "tasks.create",
                Access::Write,
                Toolset::TasksWrite,
                &[],
                |_| {},
            ),
            info(
                "internet.fetch",
                Access::Read,
                Toolset::Internet,
                &[],
                |t| {
                    t.external_channel = true;
                },
            ),
            info("acme.reports_list", Access::Read, plugin, &[], |t| {
                t.proxied = true;
            }),
            info(
                "revenue.mrr",
                Access::Read,
                Toolset::Revenue,
                &[DataClass::Revenue],
                |_| {},
            ),
            info(
                "meetings.get_transcript",
                Access::Read,
                Toolset::Meetings,
                &[],
                |t| t.untrusted_output = true,
            ),
            info("crm.list_deals", Access::Read, Toolset::Crm, &[], |_| {}),
        ];
        Arc::new(Self {
            infos: Mutex::new(infos),
            answers: Mutex::default(),
            calls: Mutex::default(),
            gates: Mutex::default(),
            delays: Mutex::default(),
        })
    }

    /// Gives the tool `wire` another title (the label of its steps).
    pub fn retitle(&self, wire: &str, title: &str) {
        for tool in lock(&self.infos).iter_mut().filter(|t| t.wire_name == wire) {
            tool.title = title.to_owned();
        }
    }

    /// The plugin of the tool `wire` is somebody else's from now on.
    pub fn now_foreign(&self, wire: &str) {
        for tool in lock(&self.infos).iter_mut().filter(|t| t.wire_name == wire) {
            tool.proxied = true;
        }
    }

    /// Answers `wire` with `value` from now on.
    pub fn answer(&self, wire: &str, value: Value) {
        lock(&self.answers).insert(wire.to_owned(), Ok(value));
    }

    /// Answers `wire` with an error from now on.
    pub fn fail(&self, wire: &str, error: ToolError) {
        lock(&self.answers).insert(wire.to_owned(), Err(error));
    }

    /// Makes every call of `wire` take `delay` (really).
    pub fn slow(&self, wire: &str, delay: Duration) {
        lock(&self.delays).insert(wire.to_owned(), delay);
    }

    /// Holds every call of `wire` until the returned gate is released.
    pub fn hold(&self, wire: &str) -> Arc<ToolGate> {
        let gate = Arc::new(ToolGate::default());
        lock(&self.gates).insert(wire.to_owned(), gate.clone());
        gate
    }

    pub fn calls(&self) -> Vec<ToolCallRecord> {
        lock(&self.calls).clone()
    }

    pub fn calls_of(&self, wire: &str) -> Vec<ToolCallRecord> {
        self.calls()
            .into_iter()
            .filter(|c| c.wire == wire)
            .collect()
    }
}

#[async_trait]
impl ToolInvoker for FakeTools {
    async fn tools(&self, _cx: &Ctx) -> Vec<ToolInfo> {
        lock(&self.infos).clone()
    }

    async fn call(&self, cx: &Ctx, wire_name: &str, args: Value) -> Result<ToolOutput, ToolError> {
        let agent_kind = match cx.actor() {
            Actor::Agent { agent, .. } => Some(agent.kind),
            _ => None,
        };
        lock(&self.calls).push(ToolCallRecord {
            wire: wire_name.to_owned(),
            args,
            actor: cx.actor().kind(),
            agent_kind,
            principal: cx.principal().kind,
            user: cx.actor().user_id(),
            deadline: cx.deadline(),
            at: cx.now(),
        });
        let gate = lock(&self.gates).get(wire_name).cloned();
        if let Some(gate) = gate {
            gate.entered.notify_one();
            gate.release.notified().await;
        }
        let delay = lock(&self.delays).get(wire_name).copied();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        let answer = lock(&self.answers).get(wire_name).cloned();
        match answer {
            Some(Ok(value)) => Ok(ToolOutput {
                value,
                outcome: Outcome::Ok,
            }),
            Some(Err(error)) => Err(error),
            None => Ok(ToolOutput {
                value: json!({"items": []}),
                outcome: Outcome::Ok,
            }),
        }
    }
}

/// A tool error as the gateway would answer a call it refuses.
pub fn forbidden() -> ToolError {
    ToolError::new(ErrorCode::Forbidden, "not allowed")
}

// -------------------------------------------------------------------------- the publisher

/// One recorded message: when it was sent, what it was and how many asks were still `running` in
/// the database at that moment (so a test can tell a notice sent after the end of a turn).
#[derive(Debug, Clone)]
pub struct Sent {
    pub at: tokio::time::Instant,
    pub message: BroadcastMessage,
    pub running_asks: i64,
}

/// Records every realtime message.
pub struct RecordingPublisher {
    pool: sqlx::PgPool,
    sent: Mutex<Vec<Sent>>,
}

impl RecordingPublisher {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self {
            pool,
            sent: Mutex::default(),
        }
    }

    pub fn sent(&self) -> Vec<Sent> {
        lock(&self.sent).clone()
    }
}

#[async_trait]
impl Publisher for RecordingPublisher {
    async fn publish(&self, _db: &Db, messages: &[BroadcastMessage]) -> Result<(), PublishFailed> {
        let at = tokio::time::Instant::now();
        let running_asks =
            sqlx::query_scalar("SELECT count(*) FROM shell.ask WHERE state = 'running'")
                .fetch_one(&self.pool)
                .await
                .unwrap_or(-1);
        lock(&self.sent).extend(messages.iter().map(|m| Sent {
            at,
            message: m.clone(),
            running_asks,
        }));
        Ok(())
    }
}

// -------------------------------------------------------------------------- callers

/// Member 1's browser session.
pub const MEMBER: &str = "member";
/// Member 1's browser session, holding the revenue class.
pub const MEMBER_REVENUE: &str = "member-revenue";
/// Member 1's browser session, holding the revenue and the secrets classes.
pub const MEMBER_SECRETS: &str = "member-secrets";
/// Member 2's browser session.
pub const MEMBER_2: &str = "member2";
/// An admin's browser session (user 8).
pub const ADMIN: &str = "admin";
/// A guest's browser session (user 9).
pub const GUEST_SESSION: &str = "guest";
/// Member 1's personal access token, with every scope.
pub const PAT: &str = "pat";
/// An agent of member 1.
pub const AGENT: &str = "agent";
/// A plugin's token of member 1.
pub const PLUGIN: &str = "plugin";
/// Member 1's browser session after leaving the project.
pub const MEMBER_OUT: &str = "member-out";

fn session(n: u128, role: Role) -> Principal {
    Principal::new(user(n), role, PrincipalKind::Session)
}

/// The fixed callers of the Ask routes.
pub fn authenticator(project: Uuid) -> StaticAuthenticator {
    let agent = AgentScope::new(
        GrantId::new(),
        "TH-1".parse().unwrap(),
        "2027-01-01T00:00:00Z".parse().unwrap(),
    );
    let scopes: ScopeSet = ["tasks:read", "search:read"]
        .iter()
        .map(|s| s.parse().unwrap())
        .collect();
    StaticAuthenticator::new()
        .with_token(MEMBER, who(session(1, Role::Member)))
        .with_token(
            MEMBER_REVENUE,
            who(super::with_classes(
                session(1, Role::Member),
                &[DataClass::Revenue],
            )),
        )
        .with_token(
            MEMBER_SECRETS,
            who(super::with_classes(
                session(1, Role::Member),
                &[DataClass::Revenue, DataClass::Secrets],
            )),
        )
        .with_token(MEMBER_2, who(session(2, Role::Member)))
        .with_token(ADMIN, who(session(8, Role::Admin)))
        .with_token(GUEST_SESSION, who(session(9, Role::Guest)))
        .with_token(
            PAT,
            who(Principal::new(user(1), Role::Member, PrincipalKind::Pat)),
        )
        .with_token(
            AGENT,
            who(Principal::new(user(1), Role::Member, PrincipalKind::Agent)
                .with_scopes(scopes)
                .with_agent(agent)),
        )
        .with_token(
            PLUGIN,
            who(session(1, Role::Member).with_plugin("acme-sync")),
        )
        .with_token(
            MEMBER_OUT,
            who(session(1, Role::Member).with_projects(ProjectSet::list([Uuid::now_v7()]))),
        )
        .with_token(
            "member-in",
            who(session(1, Role::Member).with_projects(ProjectSet::list([project]))),
        )
}

// -------------------------------------------------------------------------- the world

/// The slug of the project every ask is made in.
pub const SLUG: &str = "home";

pub struct AskWorld {
    pub fx: Fx,
    pub ai: Arc<ScriptedAi>,
    pub tools: Arc<FakeTools>,
    pub publisher: Arc<RecordingPublisher>,
    pub deps: AskDeps,
    pub api: Api,
    pub project: Uuid,
}

/// A second instance of the same deployment: its own runtime, the same database.
pub struct Instance {
    pub deps: AskDeps,
    pub api: Api,
}

impl AskWorld {
    pub async fn new() -> Self {
        Self::with_limits(AskLimits::default()).await
    }

    pub async fn with_limits(limits: AskLimits) -> Self {
        let fx = Fx::new().await;
        // The graph's prefixes (`PQ`, `C`, `D`, `P`) must exist for entities to be created.
        fx.deps
            .graph
            .sync_registry(&fx.deps.db, &fx.system_ctx())
            .await
            .unwrap();
        let project = fx.projects.add(SLUG, "Home");
        let ai = Arc::new(ScriptedAi::new());
        let tools = FakeTools::new();
        let publisher = Arc::new(RecordingPublisher::new(fx.test.admin().clone()));
        let deps = AskDeps {
            shell: fx.deps.clone(),
            ai: ai.clone(),
            tools: tools.clone(),
            publisher: publisher.clone(),
            runtime: AskRuntime::new(),
            limits,
        };
        let api = Api::for_asks(deps.clone(), fx.deps.clock.clone(), authenticator(project));
        Self {
            fx,
            ai,
            tools,
            publisher,
            deps,
            api,
            project,
        }
    }

    /// Another instance on the same database, with its own runtime and publisher.
    pub fn instance(&self) -> Instance {
        let mut deps = self.deps.clone();
        deps.runtime = AskRuntime::new();
        let api = Api::for_asks(
            deps.clone(),
            self.fx.deps.clock.clone(),
            authenticator(self.project),
        );
        Instance { deps, api }
    }

    // ---- scripting

    /// The next turn calls `calls` (`(wire name, input)`) and then answers `text`.
    pub fn script(&self, calls: &[(&str, Value)], text: &str) {
        let steps = calls
            .iter()
            .map(|(name, input)| ScriptStep::call(*name, input.clone()))
            .collect();
        self.ai
            .push_scripted_loop(ScriptedLoop::answer(steps, text));
    }

    /// The next turn runs `steps` and then ends with `end`.
    pub fn script_steps(&self, steps: Vec<ScriptStep>, end: ScriptEnd) {
        self.ai.push_scripted_loop(ScriptedLoop { steps, end });
    }

    /// The next turn is held on the returned gate (after its first admission) and then answers
    /// `text`.
    pub fn script_gated(&self, text: &str) -> Gate {
        let gate = Gate::new();
        self.script_steps(
            vec![ScriptStep::Wait(gate.clone())],
            ScriptEnd::Text(text.to_owned()),
        );
        gate
    }

    // ---- requests

    pub async fn post(&self, token: &str, question: &str) -> Reply {
        post_to(&self.api, token, question).await
    }

    /// A question that is accepted; returns the ask id.
    pub async fn start(&self, token: &str, question: &str) -> Uuid {
        let reply = self.post(token, question).await;
        assert_eq!(reply.status, 202, "{:?}", reply.body);
        reply.body["id"].as_str().unwrap().parse().unwrap()
    }

    /// Starts a question and waits for its turn to end.
    pub async fn ask(&self, token: &str, question: &str) -> Uuid {
        let id = self.start(token, question).await;
        self.deps.runtime.settled(id).await;
        id
    }

    pub async fn follow_up(&self, token: &str, id: Uuid, question: &str) -> Reply {
        follow_up_to(&self.api, token, id, question).await
    }

    /// A follow-up that is accepted, awaited.
    pub async fn follow(&self, token: &str, id: Uuid, question: &str) {
        let reply = self.follow_up(token, id, question).await;
        assert_eq!(reply.status, 202, "{:?}", reply.body);
        self.deps.runtime.settled(id).await;
    }

    pub async fn get(&self, token: &str, id: Uuid) -> Reply {
        self.api
            .call(
                token,
                "GET",
                "/api/v1/asks/{id}",
                &format!("/api/v1/asks/{id}"),
                None,
            )
            .await
    }

    pub async fn list(&self, token: &str) -> Reply {
        self.api
            .call(token, "GET", "/api/v1/asks", "/api/v1/asks", None)
            .await
    }

    pub async fn cancel(&self, token: &str, id: Uuid) -> Reply {
        cancel_on(&self.api, token, id).await
    }

    // ---- rows

    pub async fn ask_state(&self, id: Uuid) -> String {
        sqlx::query_scalar("SELECT state FROM shell.ask WHERE id = $1")
            .bind(id)
            .fetch_one(self.fx.test.admin())
            .await
            .unwrap()
    }

    /// `(state, error_code)` of each turn, in order.
    pub async fn turn_states(&self, id: Uuid) -> Vec<(String, Option<String>)> {
        sqlx::query_as(
            "SELECT state, error_code FROM shell.ask_turn WHERE ask_id = $1 ORDER BY seq",
        )
        .bind(id)
        .fetch_all(self.fx.test.admin())
        .await
        .unwrap()
    }

    pub async fn turn_count(&self, id: Uuid) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM shell.ask_turn WHERE ask_id = $1")
            .bind(id)
            .fetch_one(self.fx.test.admin())
            .await
            .unwrap()
    }

    pub async fn sources(&self, id: Uuid) -> Vec<String> {
        sqlx::query_scalar::<_, Vec<String>>("SELECT sources FROM shell.ask WHERE id = $1")
            .bind(id)
            .fetch_one(self.fx.test.admin())
            .await
            .unwrap()
    }

    pub async fn transcript(&self, id: Uuid) -> Option<Vec<Value>> {
        let value: Option<Value> =
            sqlx::query_scalar("SELECT transcript FROM shell.ask WHERE id = $1")
                .bind(id)
                .fetch_one(self.fx.test.admin())
                .await
                .unwrap();
        value.map(|v| v.as_array().cloned().unwrap_or_default())
    }

    /// The grants of an ask's turns, oldest first: `(id, binding, subject, project_id, policies,
    /// tools, toolsets, scopes, data_classes, created_at, expires_at, revoked_at, created_by)`.
    pub async fn grants(&self, id: Uuid) -> Vec<GrantRow> {
        sqlx::query_as(
            "SELECT id, binding, subject_ref, project_id, policies, tools, toolsets, scopes, \
             data_classes, created_at, expires_at, revoked_at, created_by, on_behalf_of \
             FROM identity.agent_grant WHERE subject_ref = $1 ORDER BY created_at, id",
        )
        .bind(format!("ask:{id}"))
        .fetch_all(self.fx.test.admin())
        .await
        .unwrap()
    }

    /// The text of every tool result in the stored transcript.
    pub async fn tool_results(&self, id: Uuid) -> Vec<Value> {
        let mut out = Vec::new();
        for message in self.transcript(id).await.unwrap_or_default() {
            for block in message["content"].as_array().cloned().unwrap_or_default() {
                if block["type"] == "tool_result" {
                    out.push(block);
                }
            }
        }
        out
    }

    /// The tools the nth (0-based) `agent_loop` call was offered, by wire name.
    pub fn offered(&self, nth: usize) -> Vec<String> {
        self.agent_calls()
            .into_iter()
            .nth(nth)
            .map(|(_, tools)| tools)
            .unwrap_or_default()
    }

    /// `(input, tools by name)` of every `agent_loop` call.
    pub fn agent_calls(&self) -> Vec<(wrapt_ai_api::AgentInput, Vec<String>)> {
        self.ai
            .calls()
            .into_iter()
            .filter_map(|c| match c.input {
                wrapt_ai_api::testing::RecordedInput::Agent { input, tools, .. } => {
                    Some((input, tools.into_iter().map(|t| t.name).collect()))
                }
                _ => None,
            })
            .collect()
    }

    /// A fresh session context of member `n` (for service calls and grants).
    pub fn member_ctx(&self, n: u128) -> Ctx {
        self.fx.ctx(n)
    }

    /// An admin session with a recent sign-in (for `freeze`).
    pub fn admin_step_up_ctx(&self) -> Ctx {
        let now = self.fx.clock.now();
        let at = Timestamp::from_jiff(
            now.as_jiff()
                .checked_sub(jiff::SignedDuration::from_secs(30))
                .unwrap(),
        );
        super::ctx_of(session(8, Role::Admin).with_auth_time(at), &self.fx.clock)
    }

    pub fn advance(&self, secs: i64) {
        self.fx.clock.advance(jiff::SignedDuration::from_secs(secs));
    }

    /// Waits (really) until `f` holds, polling every 10 ms for at most 10 s.
    pub async fn eventually<F, Fut>(&self, what: &str, mut f: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        for _ in 0..1000 {
            if f().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct GrantRow {
    pub id: Uuid,
    pub binding: String,
    pub subject_ref: String,
    pub project_id: Option<Uuid>,
    pub policies: Value,
    pub tools: Option<Vec<String>>,
    pub toolsets: Vec<String>,
    pub scopes: Vec<String>,
    pub data_classes: Vec<String>,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
    pub created_by: Value,
    pub on_behalf_of: Uuid,
}

pub async fn post_to(api: &Api, token: &str, question: &str) -> Reply {
    api.call(
        token,
        "POST",
        "/api/v1/asks",
        "/api/v1/asks",
        Some(json!({"question": question, "project": SLUG})),
    )
    .await
}

pub async fn follow_up_to(api: &Api, token: &str, id: Uuid, question: &str) -> Reply {
    api.call(
        token,
        "POST",
        "/api/v1/asks/{id}/turns",
        &format!("/api/v1/asks/{id}/turns"),
        Some(json!({"question": question})),
    )
    .await
}

pub async fn cancel_on(api: &Api, token: &str, id: Uuid) -> Reply {
    api.call(
        token,
        "POST",
        "/api/v1/asks/{id}:cancel",
        &format!("/api/v1/asks/{id}:cancel"),
        None,
    )
    .await
}

/// The `answer_md` of turn `seq` (1-based) of an `Ask` body.
pub fn answer_of(ask: &Value, seq: usize) -> Option<&str> {
    ask["turns"][seq - 1]["answer_md"].as_str()
}

/// The citations of turn `seq` of an `Ask` body.
pub fn citations_of(ask: &Value, seq: usize) -> Vec<String> {
    ask["turns"][seq - 1]["citations"]
        .as_array()
        .map(|a| a.iter().map(|c| c.as_str().unwrap().to_owned()).collect())
        .unwrap_or_default()
}

/// A scripted-model call to the CRM list tool, for use in `AskWorld::script`.
pub fn crm_call() -> (&'static str, Value) {
    (CRM_READ, json!({}))
}

/// The CRM-shaped result of the sources tests.
pub fn crm_result(deal: &str, company: &str, person: &str) -> Value {
    json!({"items": [{"key": deal, "company": company, "contact": person}]})
}

/// `ts` plus `secs` seconds.
pub fn after(ts: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        ts.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap(),
    )
}
