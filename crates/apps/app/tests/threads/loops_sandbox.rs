//! Sandbox loop runs on Threads through the composed app (AG6d G4): a published `sandbox` loop is
//! run, its `loop_run` thread is created by the Threads host, and a simulated sandbox side (the
//! control plane over the internal sandbox API with `wrapt_threads_api::internal` types, as in
//! `threads_e2e.rs`) brings the machine up, delivers the first input and the agent's token. The
//! agent uses its own token on the sandbox listener's MCP gateway; people use the public REST API.
//! Everything runs in process and jobs are drained, never polled. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use base64::Engine as _;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use support::realtime::{app_with_extra, login_as};
use support::{APP_ORIGIN, MAYA, TestApp, body_text, http_app, mcp, send, session_cx};
use wrapt_core::Ctx;
use wrapt_core::Timestamp;
use wrapt_core::principal::{DataClass, Role, Scope};
use wrapt_http::HttpApp;
use wrapt_identity::{CreateServiceAccount, GrantTarget};
use wrapt_jobs::JobDraft;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
use wrapt_threads_api::events::v1::EventKind;
use wrapt_threads_api::internal::{
    CommandsResponse, DriverCommandAck, DriverCommandBody, DriverCommandsResponse, EventBatch,
    MachineInfo, NewEvent, RepoConfig, RepoConfigAck, RepoConfigEntry, SandboxCommand,
    SandboxCredentials, StateAck, StateReport, StepItem, StepReport, Transition, paths,
};
use wrapt_threads_api::{
    Autonomy, CommandOutcome, EventOrigin, SandboxDesiredState, SandboxState, StepState, ThreadKind,
};

const SANDBOX_LISTEN: &str = "127.0.0.1:18097";
const REPO: &str = "acme/widgets";
const SEAT_TOKEN: &str = "sk-ant-oat01-fictional-secret-LOOP0001";
const RUN: &str = "L-1/run-1";

// ---------------------------------------------------------------- the world

struct Options<'a> {
    settings: &'a [(&'a str, &'a str)],
    /// The slots of the owner's Claude seat bucket; none: no bucket exists.
    seat: Option<i64>,
    /// `[loops] sandbox_runs_enabled`: `None` leaves it unset (the default: the real Threads
    /// host serves the sandbox class); `Some(false)` switches it off explicitly.
    sandbox_runs: Option<bool>,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            settings: &[],
            seat: Some(1),
            sandbox_runs: None,
        }
    }
}

struct World {
    t: TestApp,
    public: HttpApp,
    sandbox: HttpApp,
    cookie: String,
    csrf: String,
    cp: String,
    /// The id of the project (repository `REPO`) that new definitions name.
    project: String,
}

/// A response's JSON, `null` for an empty body.
async fn value_of(res: axum::response::Response) -> (u16, Value) {
    let status = res.status().as_u16();
    let text = body_text(res).await;
    let value = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
    };
    (status, value)
}

fn report(
    generation: u64,
    transition: Transition,
    attempt: u64,
    state: SandboxState,
) -> StateReport {
    StateReport {
        epoch: None,
        runner_user: None,
        generation,
        transition,
        attempt,
        state,
        machine: None,
        workspace_ref: None,
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: None,
    }
}

fn step(key: &str) -> StepItem {
    StepItem {
        key: key.to_owned(),
        state: StepState::Done,
        started_at: None,
        finished_at: None,
        detail: None,
    }
}

/// What the control plane holds once a machine is up.
struct Up {
    sandbox: String,
    generation: u64,
    agent_token: String,
}

fn seat_key() -> String {
    base64::engine::general_purpose::STANDARD.encode(b"fictional-e2e-seat-key-32-bytes!")
}

fn base_settings(seat_key: &str) -> Vec<(&str, &str)> {
    vec![
        ("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN),
        ("WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS", "control-plane"),
        ("WRAPT__THREADS__SEAT_KEY", seat_key),
        ("WRAPT__THREADS__REPOS", REPO),
    ]
}

impl World {
    /// A restart of the process on the same database with `[loops] sandbox_runs_enabled` set as
    /// given: a new composed app replaces the running one; the sessions live in the database.
    async fn restart(&mut self, sandbox_runs: bool) {
        let seat_key = seat_key();
        let mut settings = base_settings(&seat_key);
        settings.push((
            "WRAPT__LOOPS__SANDBOX_RUNS_ENABLED",
            if sandbox_runs { "true" } else { "false" },
        ));
        let clock: Arc<dyn wrapt_core::time::Clock> = self.t.clock.clone();
        let app = wrapt_app::build_with(
            support::config(&self.t.test, &settings),
            wrapt_app::ProcessRole::Server,
            wrapt_app::Overrides {
                db: Some(support::app_pool(&self.t.test).await),
                clock: Some(clock),
                ..wrapt_app::Overrides::default()
            },
        )
        .await
        .unwrap();
        app.jobs
            .sync(
                self.t.test.db(),
                &Ctx::system("test", self.t.clock.clone()),
                wrapt_jobs::Generation(1),
            )
            .await
            .unwrap();
        self.t.app = app;
        self.public = http_app(&self.t);
        self.sandbox = wrapt_app::http::sandbox_app(&self.t.app).unwrap();
    }

    async fn new() -> Self {
        Self::with(Options::default()).await
    }

    async fn with(options: Options<'_>) -> Self {
        let seat_key = seat_key();
        let mut settings = base_settings(&seat_key);
        if let Some(on) = options.sandbox_runs {
            settings.push((
                "WRAPT__LOOPS__SANDBOX_RUNS_ENABLED",
                if on { "true" } else { "false" },
            ));
        }
        settings.extend_from_slice(options.settings);
        let t = app_with_extra(&settings, Vec::new()).await;
        let cp = t
            .app
            .platform
            .identity
            .service_accounts()
            .create(
                &Ctx::system("test", t.clock.clone()),
                CreateServiceAccount {
                    name: "control-plane".to_owned(),
                    scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                    expires_in_days: None,
                },
            )
            .await
            .unwrap()
            .token;
        let public = http_app(&t);
        let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
        let (cookie, csrf) = login_as(&t, MAYA).await;
        let mut world = Self {
            t,
            public,
            sandbox,
            cookie,
            csrf,
            cp,
            project: String::new(),
        };
        world.set_gate("threads.enabled", true).await;
        // The control plane's announce (OS4b): threads need an enabled runner profile.
        sqlx::query(
            "WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING",
        )
        .execute(world.t.test.admin())
        .await
        .unwrap();
        world.set_gate("loops.enabled", true).await;
        // The first project binds the repo; a run starts in it and checks out what it binds.
        let (status, bound) = world
            .web(
                "POST",
                "/api/v1/projects/default/resources",
                Some(json!({"kind": "github_repo", "external_id": REPO,
                            "config": {"base_branch": "main"}})),
            )
            .await;
        assert_eq!(status, 201, "{bound}");
        world.project = wrapt_projects_api::DEFAULT_PROJECT_ID.to_string();
        if let Some(slots) = options.seat {
            world.add_bucket(slots).await;
        }
        world
    }

    // ------------------------------------------------------------ settings, jobs, events

    async fn set_gate(&self, key: &str, on: bool) {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(key)
            .bind(json!({"all": on, "groups": [], "users": [], "percentage": 0}))
            .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
            .execute(self.t.test.admin())
            .await
            .unwrap();
        self.t.app.platform.settings.load().await.unwrap();
    }

    /// Runs every job that is due now. The clock is not advanced.
    async fn jobs(&self) {
        drain_until_idle(&self.t.app.jobs, self.t.test.db(), DrainOptions::new())
            .await
            .unwrap();
    }

    async fn events(&self) {
        let report = wrapt_testkit::events::drain(&self.t.app.platform.events, self.t.test.db())
            .await
            .unwrap();
        assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
        assert!(report.blocked.is_empty(), "{report:?}");
    }

    /// Jobs and events until both are quiet.
    async fn settle(&self) {
        for _ in 0..3 {
            self.jobs().await;
            self.events().await;
        }
        self.jobs().await;
    }

    /// Enqueues one job of `kind` and runs what is due.
    async fn run_job(&self, kind: &str) {
        let mut tx = wrapt_db::Tx::begin(
            self.t.test.db(),
            wrapt_threads::SCHEMA,
            &Ctx::system("test", self.t.clock.clone()),
        )
        .await
        .unwrap();
        self.t
            .app
            .jobs
            .enqueue(&mut tx, JobDraft::new(kind, &json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        self.jobs().await;
    }

    /// Signs Maya in again, so that her session sees what changed in her access.
    async fn relogin(&mut self) {
        (self.cookie, self.csrf) = login_as(&self.t, MAYA).await;
    }

    async fn loop_status(&self, key: &str) -> String {
        sqlx::query_scalar("SELECT status FROM loops.loop WHERE number = $1")
            .bind(key.trim_start_matches("L-").parse::<i64>().unwrap())
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn stop_job_args(&self) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT args FROM jobs.job WHERE kind = 'loops.stop_host' ORDER BY created_at",
        )
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    fn advance_mins(&self, minutes: i64) {
        self.t
            .clock
            .advance(jiff::SignedDuration::from_mins(minutes));
    }

    fn now(&self) -> Timestamp {
        wrapt_core::time::Clock::now(self.t.clock.as_ref())
    }

    // ------------------------------------------------------------ HTTP

    /// A person's call on the public listener (Maya, an administrator, with a session).
    async fn web(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, &self.cookie);
        if method != "GET" {
            b = b
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &self.csrf)
                .header("idempotency-key", uuid::Uuid::now_v7().to_string());
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        value_of(send(&self.public, request, None).await).await
    }

    /// The control plane's call on the internal sandbox API.
    async fn cp(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let path = if path.starts_with("/sandbox/") {
            paths::full(path)
        } else {
            path.to_owned()
        };
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.cp));
        if method != "GET" {
            b = b.header("idempotency-key", uuid::Uuid::now_v7().to_string());
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        value_of(send(&self.sandbox, request, None).await).await
    }

    async fn cp_ok<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<Value>) -> T {
        let (status, value) = self.cp(method, path, body).await;
        assert!(
            (200..300).contains(&status),
            "{method} {path}: {status} {value}"
        );
        serde_json::from_value(value.clone())
            .unwrap_or_else(|e| panic!("{method} {path}: not the expected type ({e}): {value}"))
    }

    async fn cp_post<T: DeserializeOwned>(&self, path: &str, body: &impl serde::Serialize) -> T {
        self.cp_ok("POST", path, Some(serde_json::to_value(body).unwrap()))
            .await
    }

    /// The agent's MCP request on the sandbox listener: the status and the answer.
    async fn mcp_raw(
        &self,
        token: &str,
        sandbox: &str,
        method: &str,
        name: Option<&str>,
        params: Value,
    ) -> (u16, Value) {
        let request = mcp::request(
            SANDBOX_LISTEN,
            Some(token),
            Some(sandbox),
            method,
            name,
            params,
        );
        value_of(send(&self.sandbox, request, None).await).await
    }

    async fn mcp(
        &self,
        token: &str,
        sandbox: &str,
        method: &str,
        name: Option<&str>,
        params: Value,
    ) -> Value {
        let (status, value) = self.mcp_raw(token, sandbox, method, name, params).await;
        assert_eq!(status, 200, "{value}");
        value
    }

    /// The tasks in the Tasks module.
    async fn task_count(&self) -> i64 {
        if cfg!(not(feature = "bundled-plugins")) {
            return 0;
        }
        sqlx::query_scalar("SELECT count(*) FROM tasks.task")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    /// A Notes space the proposing write targets.
    async fn note_space(&self) -> String {
        let (status, space) = self
            .web(
                "POST",
                "/api/v1/notes/spaces",
                Some(json!({"name": "Fictional product", "kind": "workspace"})),
            )
            .await;
        assert_eq!(status, 201, "{space}");
        space["id"].as_str().unwrap().to_owned()
    }

    async fn agent_tools(&self, up: &Up) -> Vec<String> {
        let listed = self
            .mcp(&up.agent_token, &up.sandbox, "tools/list", None, json!({}))
            .await;
        mcp::tool_names(&listed)
    }

    async fn agent_call(&self, up: &Up, tool: &str, args: Value) -> Value {
        self.mcp(
            &up.agent_token,
            &up.sandbox,
            "tools/call",
            Some(tool),
            json!({"name": tool, "arguments": args}),
        )
        .await
    }

    // ------------------------------------------------------------ Loops

    async fn add_bucket(&self, slots: i64) {
        let (status, bucket) = self
            .web(
                "POST",
                "/api/v1/threads/pool/buckets",
                Some(json!({"label": "claude-seat-maya", "provider": "anthropic",
                    "sharing": "personal", "holder_id": MAYA.to_string(),
                    "plan": "Claude Max", "slots": slots})),
            )
            .await;
        assert_eq!(status, 201, "{bucket}");
        let id = bucket["id"].as_str().unwrap().to_owned();
        let (status, body) = self
            .web(
                "POST",
                &format!("/api/v1/threads/pool/buckets/{id}/credential"),
                Some(json!({"credential_type": "claude_oauth_token", "secret": SEAT_TOKEN})),
            )
            .await;
        assert_eq!(status, 200, "{body}");
    }

    /// The default `sandbox` definition: one project, one skill, reads Tasks, writes
    /// `tasks.create`. `extra` members replace the defaults.
    fn definition(&self, extra: &Value) -> Value {
        let mut def = json!({
            "instructions": "Triage the open errors and file one task.",
            "agent": "claude",
            "machine": {"project": self.project},
            "skills": ["triage-errors"],
            "writes": ["tasks.create"],
        });
        for (k, v) in extra.as_object().unwrap() {
            def[k] = v.clone();
        }
        def
    }

    /// Creates a loop and tries to publish it; returns the loop key and the publish answer.
    async fn try_publish(&self, name: &str, definition: Value) -> (String, u16, Value) {
        let (status, made) = self
            .web(
                "POST",
                "/api/v1/loops",
                Some(json!({"name": name, "definition": definition})),
            )
            .await;
        assert_eq!(status, 201, "{made}");
        let key = made["loop"]["key"].as_str().unwrap().to_owned();
        let (status, access) = self
            .web("GET", &format!("/api/v1/loops/{key}/access"), None)
            .await;
        assert_eq!(status, 200, "{access}");
        let (status, published) = self
            .web(
                "POST",
                &format!("/api/v1/loops/{key}:publish"),
                Some(json!({"access_digest": access["digest"]})),
            )
            .await;
        (key, status, published)
    }

    async fn publish(&self, name: &str, definition: Value) -> String {
        let (key, status, published) = self.try_publish(name, definition).await;
        assert_eq!(status, 200, "{published}");
        self.settle().await;
        key
    }

    async fn run_mode(&self, key: &str, mode: &str) -> (u16, Value) {
        self.web(
            "POST",
            &format!("/api/v1/loops/{key}:run"),
            Some(json!({"mode": mode, "version": "current"})),
        )
        .await
    }

    /// A normal run, started and drained to the point where it waits for the host.
    async fn start(&self, key: &str) {
        let (status, run) = self.run_mode(key, "normal").await;
        assert_eq!(status, 202, "{run}");
        self.settle().await;
    }

    async fn run_col(&self, key: &str, n: i64, column: &str) -> Value {
        let sql = format!(
            "SELECT to_jsonb(r.{column}) FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id
             WHERE l.number = $1 AND r.number = $2"
        );
        sqlx::query_scalar::<_, Option<Value>>(sqlx::AssertSqlSafe(sql))
            .bind(key.trim_start_matches("L-").parse::<i64>().unwrap())
            .bind(n)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
            .unwrap_or(Value::Null)
    }

    async fn run_status(&self, key: &str, n: i64) -> String {
        self.run_col(key, n, "status")
            .await
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// `(kind, state, tool, proposal_ref)` of the run's outputs, oldest first, without the run
    /// report (its own output, written when the run ends).
    async fn outputs(
        &self,
        key: &str,
        n: i64,
    ) -> Vec<(String, String, Option<String>, Option<String>)> {
        sqlx::query_as(
            "SELECT o.kind, o.state, o.tool, o.proposal_ref
             FROM loops.output o JOIN loops.run r ON r.id = o.run_id
             JOIN loops.loop l ON l.id = r.loop_id
             WHERE l.number = $1 AND r.number = $2 AND o.kind <> 'run_report'
             ORDER BY o.created_at, o.id",
        )
        .bind(key.trim_start_matches("L-").parse::<i64>().unwrap())
        .bind(n)
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    // ------------------------------------------------------------ Threads

    async fn thread_status(&self, n: i64) -> String {
        sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = $1")
            .bind(n)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn thread_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM threads.thread")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn live_leases(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM threads.pool_lease WHERE state <> 'released'")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn lease_states(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT state FROM threads.pool_lease ORDER BY fence")
            .fetch_all(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn suspended_reasons(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT payload ->> 'reason' FROM events.outbox
             WHERE type = 'threads.thread.suspended' ORDER BY occurred_at, id",
        )
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    async fn grant_revoked(&self, sandbox: &str) -> bool {
        self.grant(sandbox).await.revoked_at.is_some()
    }

    async fn grant(&self, sandbox: &str) -> wrapt_identity::AgentGrant {
        let sys = Ctx::system("test", self.t.clock.clone());
        self.t
            .app
            .platform
            .identity
            .agent_grants()
            .latest_for_sandbox(&sys, sandbox)
            .await
            .expect("a grant was issued")
    }

    // ------------------------------------------------------------ the simulated control plane

    /// The start command of the thread `n`, with its binding.
    async fn start_command(&self, n: u64) -> SandboxCommand {
        let sandbox = format!("th-{n}");
        let polled: CommandsResponse = self.cp_ok("GET", paths::COMMANDS, None).await;
        polled
            .commands
            .into_iter()
            .find(|c| c.sandbox == sandbox && c.desired == SandboxDesiredState::Running)
            .unwrap_or_else(|| panic!("no start command for {sandbox}"))
    }

    fn machine(&self, n: u64) -> MachineInfo {
        MachineInfo {
            id: format!("vm-th-{n}"),
            address: Some("10.20.0.7".parse().unwrap()),
            image: Some("wrapt-thread:stable".to_owned()),
            limits: None,
            zone: Some("zone-a".to_owned()),
            started_at: Some(self.now()),
            wrapt: None,
            capabilities: Vec::new(),
        }
    }

    /// Brings the machine of thread `n` up, then fetches its credentials (the order of ADR-0051).
    async fn up(&self, n: u64) -> Up {
        let sandbox = format!("th-{n}");
        let command = self.start_command(n).await;
        let g = command.generation;
        for r in [
            report(g, Transition::Claim, 1, SandboxState::Claiming),
            {
                let mut r = report(g, Transition::Attach, 1, SandboxState::Attaching);
                r.workspace_ref = Some(format!("vol-th-{n}"));
                r
            },
            {
                let mut r = report(g, Transition::Attach, 1, SandboxState::Booting);
                r.machine = Some(self.machine(n));
                r
            },
        ] {
            let _: StateAck = self.cp_post(&paths::state(&sandbox), &r).await;
        }
        let credentials: SandboxCredentials = self
            .cp_ok(
                "GET",
                &format!("{}?generation={g}", paths::credentials(&sandbox)),
                None,
            )
            .await;
        let _: RepoConfigAck = self
            .cp_post(
                &paths::repo_config(&sandbox),
                &RepoConfig {
                    generation: g,
                    repos: vec![RepoConfigEntry {
                        repo: REPO.to_owned(),
                        egress: vec![],
                        harness_opt_in: Default::default(),
                    }],
                },
            )
            .await;
        // Asked for again after the repo-config, as threadd does.
        let credentials_after: SandboxCredentials = self
            .cp_ok(
                "GET",
                &format!("{}?generation={g}", paths::credentials(&sandbox)),
                None,
            )
            .await;
        assert!(
            credentials.credentials.is_empty(),
            "no installed harness declares one"
        );
        for keys in [
            vec!["start_vm", "attach_workspace"],
            vec!["fetch_repos", "run_repo_setup"],
            vec!["start_agent"],
        ] {
            let _: Value = self
                .cp_post(
                    &paths::steps(&sandbox),
                    &StepReport {
                        epoch: None,
                        generation: g,
                        steps: keys.into_iter().map(step).collect(),
                    },
                )
                .await;
        }
        let mut ready = report(g, Transition::Attach, 2, SandboxState::Ready);
        ready.machine = Some(self.machine(n));
        let _: StateAck = self.cp_post(&paths::state(&sandbox), &ready).await;
        Up {
            sandbox,
            generation: g,
            agent_token: credentials_after.agent.token.expose().to_owned(),
        }
    }

    /// The driver commands the control plane would hand threadd, unacknowledged.
    async fn driver_commands(&self, up: &Up) -> DriverCommandsResponse {
        self.cp_ok(
            "GET",
            &format!(
                "{}?generation={}&after=0",
                paths::driver_commands(&up.sandbox),
                up.generation
            ),
            None,
        )
        .await
    }

    async fn ack(&self, up: &Up, seq: u64) {
        let (status, body) = self
            .cp(
                "POST",
                &paths::driver_command_ack(&up.sandbox, seq),
                Some(
                    serde_json::to_value(DriverCommandAck {
                        generation: up.generation,
                        outcome: CommandOutcome::Ok,
                        detail: None,
                    })
                    .unwrap(),
                ),
            )
            .await;
        assert_eq!(status, 204, "{body}");
    }

    fn event(&self, turn: &str, kind: EventKind, data: Value) -> NewEvent {
        NewEvent {
            parent: None,
            event_id: uuid::Uuid::now_v7(),
            at: self.now(),
            turn: Some(turn.to_owned()),
            origin: EventOrigin::Chat,
            kind,
            data,
        }
    }

    async fn post_events(&self, up: &Up, events: Vec<NewEvent>) {
        let _: Value = self
            .cp_post(
                &paths::events(&up.sandbox),
                &EventBatch {
                    epoch: None,
                    generation: up.generation,
                    events,
                },
            )
            .await;
    }

    /// The control plane performs the suspend the core asked for: detach, then suspended.
    async fn detach(&self, n: u64) {
        let sandbox = format!("th-{n}");
        let polled: CommandsResponse = self.cp_ok("GET", paths::COMMANDS, None).await;
        let command = polled
            .commands
            .iter()
            .find(|c| c.sandbox == sandbox && c.desired != SandboxDesiredState::Running)
            .unwrap_or_else(|| panic!("no stop command for {sandbox}: {:?}", polled.commands));
        let g = command.generation;
        for r in [
            report(g, Transition::Detach, 1, SandboxState::Suspending),
            {
                let mut r = report(g, Transition::Detach, 1, SandboxState::SuspendedHot);
                r.dirty = Some(false);
                r
            },
        ] {
            let _: StateAck = self.cp_post(&paths::state(&sandbox), &r).await;
        }
    }

    /// Runs `1`: published, started, machine up, first input read. The common beginning.
    async fn running(&self, definition: Value) -> (String, Up) {
        let key = self.publish("Fictional triage", definition).await;
        self.start(&key).await;
        assert_eq!(self.run_status(&key, 1).await, "running");
        let thread = self.run_col(&key, 1, "thread_ref").await;
        let n = thread
            .as_str()
            .unwrap()
            .trim_start_matches("TH-")
            .parse()
            .unwrap();
        let up = self.up(n).await;
        (key, up)
    }
}

// ---------------------------------------------------------------- the tests

fn failed(answer: &Value) -> bool {
    answer["result"]["isError"] == true || answer.get("error").is_some()
}

/// The tools the run's frozen list admits for a Tasks reader that writes `tasks.create`: the core
/// read tools of the `core` toolset, the declared write tool and the implicit `loops.report_run`.
/// (The Tasks read tools are the real MCP2 tools.)
/// Every installed module's read tools (threads-ux-v2 D9: a run reads everything its owner
/// can), the declared write and `report_run`.
fn admitted() -> Vec<String> {
    crate::support::build::of_this_build(&[
        "ab_get_experiment",
        "ab_get_flags",
        "ab_get_results",
        "ab_plan_sample",
        "ab_search_experiments",
        "campaigns_get",
        "campaigns_leads",
        "campaigns_list",
        "campaigns_partners",
        "campaigns_performance",
        "campaigns_spend",
        "crm_get_company",
        "crm_search",
        "crm_timeline",
        "loops_report_run",
        "meetings_get",
        "meetings_get_transcript",
        "meetings_list",
        "meetings_list_action_items",
        "meetings_list_decisions",
        "notes_get",
        "notes_list",
        "product_account_usage",
        "product_describe",
        "product_funnel",
        "product_impact",
        "product_query",
        "product_query_metric",
        "product_retention",
        "product_user_activity",
        "revenue_get_cashflow",
        "revenue_get_cohorts",
        "revenue_get_customer",
        "revenue_get_summary",
        "revenue_list_movements",
        "revenue_search_customers",
        "tasks_branch_name",
        "tasks_create",
        "tasks_get",
        "tasks_search",
        "threads_get",
        "threads_get_context",
        "threads_search",
        "web_attribution",
        "web_company_visits",
        "web_describe",
        "web_funnel",
        "web_query",
        "web_realtime",
        "web_visitor_journey",
        "wrapt_get",
        "wrapt_whoami",
    ])
    .into_iter()
    .map(str::to_owned)
    .collect()
}

#[tokio::test]
async fn a_sandbox_run_goes_from_the_run_to_the_released_slot() {
    let w = World::new().await;
    let key = w
        .publish("Fictional triage", w.definition(&json!({})))
        .await;
    // A second loop waits for the only seat.
    let waiting = w
        .publish("Fictional waiting", w.definition(&json!({})))
        .await;

    w.start(&key).await;
    w.start(&waiting).await;
    // The run's start_host created a loop_run thread and recorded it on the run.
    assert_eq!(w.run_status(&key, 1).await, "running");
    assert_eq!(w.run_col(&key, 1, "thread_ref").await, "TH-1");
    let (kind, owner, run_ref, autonomy): (String, uuid::Uuid, Option<String>, String) =
        sqlx::query_as(
            "SELECT kind, owner_id, loop_run_ref, autonomy FROM threads.thread WHERE number = 1",
        )
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!((kind.as_str(), owner), ("loop_run", MAYA.as_uuid()));
    assert_eq!(run_ref.as_deref(), Some(RUN));
    assert_eq!(autonomy, "autonomous");
    // The run started in the definition's project.
    let project: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT platform_project_id FROM threads.thread WHERE number = 1")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(
        project.map(|p| p.to_string()),
        Some(wrapt_projects_api::DEFAULT_PROJECT_ID.to_string())
    );
    // The other loop's run waits behind the only seat.
    assert_eq!(w.run_col(&waiting, 1, "thread_ref").await, "TH-2");
    assert_eq!(w.thread_status(2).await, "queued");

    // The control plane gets the binding: kind, skills, autonomy.
    let command = w.start_command(1).await;
    let binding = command
        .binding
        .as_ref()
        .expect("a start carries the binding");
    assert_eq!(binding.kind, ThreadKind::LoopRun);
    assert_eq!(binding.skills, ["triage-errors"]);
    assert_eq!(binding.autonomy, Autonomy::Autonomous);
    assert!(!binding.resume, "no session exists before the first start");
    assert_eq!(command.repos.len(), 1);
    assert_eq!(command.repos[0].repo, REPO);

    // Machine up, then the credentials.
    let up = w.up(1).await;

    // The first driver input is the run prompt.
    let commands = w.driver_commands(&up).await;
    let sends: Vec<&str> = commands
        .commands
        .iter()
        .filter_map(|c| match &c.body {
            DriverCommandBody::Send { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(sends.len(), 1, "{:?}", commands.commands);
    assert!(sends[0].contains(RUN), "{}", sends[0]);
    assert!(sends[0].contains("Triage the open errors and file one task."));
    assert!(sends[0].contains("loops.report_run"));
    w.ack(&up, commands.commands[0].seq).await;

    // The agent's token sees exactly the admitted tools; a write outside the list is refused.
    assert_eq!(w.agent_tools(&up).await, admitted());
    let refused = w
        .agent_call(
            &up,
            "tasks_update",
            json!({"key": "T-1", "patch": {"title": "Renamed"}, "expected_version": 1,
                "idempotency_key": "k-update"}),
        )
        .await;
    assert!(failed(&refused), "{refused}");
    assert_eq!(w.task_count().await, 0);
    // `loops.report_run` ends the run.
    w.t.clock.advance(jiff::SignedDuration::from_secs(90));
    let reported = w
        .agent_call(
            &up,
            "loops_report_run",
            json!({"summary": "Filed one task.", "idempotency_key": "k-report"}),
        )
        .await;
    assert!(!failed(&reported), "{reported}");
    w.settle().await;

    assert_eq!(w.run_status(&key, 1).await, "succeeded");
    assert_eq!(w.run_col(&key, 1, "summary").await, "Filed one task.");
    let usage = w.run_col(&key, 1, "usage").await;
    assert!(
        usage["sandbox_seconds"].as_i64().is_some_and(|s| s >= 90),
        "{usage}"
    );

    // `loops.stop_host` suspended the thread with the run's reason and revoked the grant; the
    // seat is held until the control plane reports the detach.
    assert_eq!(w.thread_status(1).await, "suspended");
    assert_eq!(w.suspended_reasons().await, ["loop_run_ended"]);
    assert!(w.grant_revoked("th-1").await);
    assert_eq!(w.lease_states().await, ["releasing"]);
    assert_eq!(
        w.thread_status(2).await,
        "queued",
        "the slot is not free yet"
    );

    // After the control plane's detach report the lease is released and the queued run's
    // thread is admitted.
    w.detach(1).await;
    assert_eq!(w.lease_states().await, ["released"]);
    w.run_job("threads.dispatch").await;
    assert_eq!(w.thread_status(2).await, "provisioning");
    assert_eq!(w.live_leases().await, 1);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn an_allowed_write_is_listed_in_the_outputs_and_the_run_succeeds() {
    let w = World::new().await;
    let (key, up) = w.running(w.definition(&json!({}))).await;
    let wrote = w
        .agent_call(
            &up,
            "tasks_create",
            json!({"title": "Fix the login error", "idempotency_key": "k-create"}),
        )
        .await;
    assert!(!failed(&wrote), "{wrote}");
    assert_eq!(w.task_count().await, 1);
    let report = w
        .agent_call(
            &up,
            "loops_report_run",
            json!({"summary": "Filed one task.", "idempotency_key": "k-report"}),
        )
        .await;
    assert!(!failed(&report), "{report}");
    w.settle().await;
    assert_eq!(
        w.outputs(&key, 1).await,
        [(
            "entity_create".to_owned(),
            "applied".to_owned(),
            Some("tasks.create".to_owned()),
            None
        )]
    );
    assert_eq!(w.run_status(&key, 1).await, "succeeded");
    assert_eq!(w.run_col(&key, 1, "writes").await, 1);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_write_that_produced_a_proposal_ends_the_run_needs_review() {
    let w = World::new().await;
    let space = w.note_space().await;
    let (key, up) = w
        .running(w.definition(&json!({
            "writes": ["notes.create"],
            "output": {"policy": "review"},
        })))
        .await;
    let wrote = w
        .agent_call(
            &up,
            "notes_create",
            json!({"space_id": space, "title": "Fictional triage note",
                "idempotency_key": "k-create"}),
        )
        .await;
    assert!(!failed(&wrote), "{wrote}");
    let report = w
        .agent_call(
            &up,
            "loops_report_run",
            json!({"summary": "Proposed one note.", "idempotency_key": "k-report"}),
        )
        .await;
    assert!(!failed(&report), "{report}");
    w.settle().await;
    assert_eq!(
        w.outputs(&key, 1).await,
        [(
            "entity_create".to_owned(),
            "pending".to_owned(),
            Some("notes.create".to_owned()),
            Some("PC-1".to_owned())
        )]
    );
    assert_eq!(w.run_status(&key, 1).await, "needs_review");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn in_a_test_run_the_same_write_is_recorded_and_changes_nothing() {
    let w = World::new().await;
    let key = w
        .publish("Fictional triage", w.definition(&json!({})))
        .await;
    let (status, run) = w.run_mode(&key, "test").await;
    assert_eq!(status, 202, "{run}");
    w.settle().await;
    let up = w.up(1).await;
    let wrote = w
        .agent_call(
            &up,
            "tasks_create",
            json!({"title": "Fix the login error", "idempotency_key": "k-create"}),
        )
        .await;
    assert!(!failed(&wrote), "{wrote}");
    assert_eq!(
        w.task_count().await,
        0,
        "a test run never reaches the module"
    );
    let report = w
        .agent_call(
            &up,
            "loops_report_run",
            json!({"summary": "Would file one task.", "idempotency_key": "k-report"}),
        )
        .await;
    assert!(!failed(&report), "{report}");
    w.settle().await;
    let outputs = w.outputs(&key, 1).await;
    assert_eq!(outputs.len(), 1, "{outputs:?}");
    assert_eq!(outputs[0].1, "test");
    assert_eq!(outputs[0].2.as_deref(), Some("tasks.create"));
    assert_eq!(w.run_status(&key, 1).await, "test");
}

#[tokio::test]
async fn the_201st_tool_call_ends_the_run_limit_exceeded_and_stops_its_thread() {
    let w = World::new().await;
    let (key, up) = w.running(w.definition(&json!({}))).await;
    let first = w.agent_call(&up, "wrapt_whoami", json!({})).await;
    assert!(!failed(&first), "{first}");
    // The run has used 199 of its 200 calls: the 200th passes, the 201st does not.
    sqlx::query("UPDATE loops.run SET tool_calls = 199")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let last = w.agent_call(&up, "wrapt_whoami", json!({})).await;
    assert!(!failed(&last), "{last}");
    let over = w.agent_call(&up, "wrapt_whoami", json!({})).await;
    assert!(failed(&over), "{over}");
    w.settle().await;
    assert_eq!(w.run_status(&key, 1).await, "failed");
    assert_eq!(w.run_col(&key, 1, "error_class").await, "limit_exceeded");
    assert_eq!(w.thread_status(1).await, "suspended");
    assert_eq!(w.suspended_reasons().await, ["loop_run_ended"]);
    assert!(w.grant_revoked("th-1").await);
}

#[tokio::test]
async fn a_run_cancelled_after_its_start_commit_was_lost_is_stopped_by_reference() {
    let w = World::new().await;
    let (key, _up) = w.running(w.definition(&json!({}))).await;
    // The thread committed, but the step's commit was lost: the run knows no thread.
    sqlx::query("UPDATE loops.run SET thread_ref = NULL")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let (status, run) = w
        .web("POST", &format!("/api/v1/loops/{key}/runs/1:cancel"), None)
        .await;
    assert_eq!(status, 200, "{run}");
    w.settle().await;
    assert_eq!(w.run_status(&key, 1).await, "cancelled");
    let args = w.stop_job_args().await;
    assert_eq!(args.len(), 1, "{args:?}");
    assert_eq!(args[0]["run_ref"], RUN);
    assert!(args[0]["thread_ref"].is_null(), "{args:?}");
    // The thread was found by the run reference and stopped.
    assert_eq!(w.thread_status(1).await, "suspended");
    assert_eq!(w.suspended_reasons().await, ["loop_run_ended"]);
    assert!(w.grant_revoked("th-1").await);
}

#[tokio::test]
async fn an_orphan_thread_is_ended_at_the_deadline_plus_ten_minutes() {
    let w = World::new().await;
    let (key, _up) = w.running(w.definition(&json!({}))).await;
    // The start's commit raced the run's end and nothing in Loops knows the thread: no
    // recorded thread and no marker for a stop by reference.
    sqlx::query("UPDATE loops.run SET thread_ref = NULL")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM loops.run_event WHERE kind = 'host.starting'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    // The run's wall clock (60 minutes) passes: Loops ends the run and cannot stop the thread.
    w.advance_mins(61);
    w.jobs().await;
    assert_eq!(w.run_status(&key, 1).await, "timed_out");
    assert!(w.stop_job_args().await.is_empty());
    assert_ne!(w.thread_status(1).await, "suspended");
    assert!(w.suspended_reasons().await.is_empty());
    // Before the grace passes, the backstop leaves the thread alone.
    w.run_job("threads.loop_run.expire").await;
    assert!(w.suspended_reasons().await.is_empty());
    // Ten minutes after the deadline it ends the thread, whatever Loops knows.
    w.advance_mins(10);
    w.run_job("threads.loop_run.expire").await;
    assert_eq!(w.thread_status(1).await, "suspended");
    assert_eq!(w.suspended_reasons().await, ["loop_run_ended"]);
    // The run's grant lives to the deadline plus ten minutes: it is dead either way.
    let grant = w.grant("th-1").await;
    assert!(
        grant.revoked_at.is_some() || grant.expires_at <= w.now(),
        "{grant:?}"
    );
    assert_eq!(
        w.run_status(&key, 1).await,
        "timed_out",
        "a late report changes nothing"
    );
}

#[tokio::test]
async fn an_owner_who_loses_a_class_narrows_the_run_and_ends_nothing() {
    let mut w = World::new().await;
    let admin = session_cx(&w.t, MAYA, Role::Admin, 60);
    let grant =
        w.t.app
            .platform
            .identity
            .grant_data_class(
                &admin,
                GrantTarget::User(MAYA),
                DataClass::Revenue,
                "fictional test grant",
                None,
            )
            .await
            .unwrap();
    w.relogin().await;
    let (key, up) = w.running(w.definition(&json!({}))).await;
    let ok = w.agent_call(&up, "wrapt_whoami", json!({})).await;
    assert!(!failed(&ok), "{ok}");
    // The owner loses the class while the run is active.
    w.t.app
        .platform
        .identity
        .revoke_grant(&admin, grant.id)
        .await
        .unwrap();
    // A run reads what its owner holds at each request: identity narrows the grant, and the
    // run goes on (threads-ux-v2 D9; only a lost write permission or deactivation ends it).
    let still = w.agent_call(&up, "wrapt_whoami", json!({})).await;
    assert!(!failed(&still), "{still}");
    w.settle().await;
    assert_eq!(w.run_status(&key, 1).await, "running");
    assert_ne!(w.loop_status(&key).await, "paused");
    assert!(!w.grant_revoked("th-1").await);
}

#[tokio::test]
async fn a_turn_that_ends_without_a_report_succeeds_with_the_last_message() {
    let w = World::new().await;
    let (key, up) = w.running(w.definition(&json!({}))).await;
    w.post_events(
        &up,
        vec![
            w.event("tu_1", EventKind::TurnStarted, json!({})),
            w.event(
                "tu_1",
                EventKind::MessageAgent,
                json!({"msg_id": "m1", "text": "I triaged two errors."}),
            ),
            w.event("tu_1", EventKind::TurnCompleted, json!({"status": "done"})),
        ],
    )
    .await;
    w.settle().await;
    assert_eq!(w.run_status(&key, 1).await, "succeeded");
    assert_eq!(w.run_col(&key, 1, "summary").await, "I triaged two errors.");
    assert_eq!(w.thread_status(1).await, "suspended");
}

#[tokio::test]
async fn a_run_past_its_wall_clock_times_out_and_its_thread_releases_capacity() {
    let w = World::new().await;
    let (key, up) = w.running(w.definition(&json!({}))).await;
    w.advance_mins(61);
    w.jobs().await;
    assert_eq!(w.run_status(&key, 1).await, "timed_out");
    assert_eq!(w.run_col(&key, 1, "error_class").await, "timeout");
    assert_eq!(w.thread_status(1).await, "suspended");
    assert_eq!(w.suspended_reasons().await, ["loop_run_ended"]);
    assert!(w.grant_revoked("th-1").await);
    assert_eq!(w.lease_states().await, ["releasing"]);
    w.detach(1).await;
    assert_eq!(w.lease_states().await, ["released"]);
    assert_eq!(w.live_leases().await, 0);
    // The agent's token is dead.
    let (status, late) = w
        .mcp_raw(
            &up.agent_token,
            &up.sandbox,
            "tools/call",
            Some("wrapt_whoami"),
            json!({"name": "wrapt_whoami", "arguments": {}}),
        )
        .await;
    assert_eq!(status, 401, "{late}");
}

#[tokio::test]
async fn a_run_whose_thread_is_still_queued_at_its_deadline_times_out_and_leaves_the_queue() {
    let w = World::new().await;
    let first = w.publish("Fictional first", w.definition(&json!({}))).await;
    let second = w
        .publish("Fictional second", w.definition(&json!({})))
        .await;
    w.start(&first).await;
    w.start(&second).await;
    assert_eq!(w.thread_status(1).await, "provisioning");
    assert_eq!(w.thread_status(2).await, "queued");
    w.advance_mins(61);
    w.jobs().await;
    w.events().await;
    assert_eq!(w.run_status(&second, 1).await, "timed_out");
    assert_ne!(w.thread_status(2).await, "queued", "it left the queue");
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM threads.thread WHERE status = 'queued' AND deleted_at IS NULL",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(waiting, 0);
    // It never held a seat: the only lease is the first run's.
    assert_eq!(w.lease_states().await.len(), 1);
}

#[tokio::test]
async fn skip_if_running_records_a_skip_and_creates_no_second_thread() {
    let w = World::new().await;
    let key = w
        .publish(
            "Fictional triage",
            w.definition(&json!({"concurrency": {"mode": "skip_if_running"}})),
        )
        .await;
    w.start(&key).await;
    assert_eq!(w.thread_count().await, 1);
    let (status, run) = w.run_mode(&key, "normal").await;
    assert_eq!(status, 202, "{run}");
    w.settle().await;
    assert_eq!(w.run_status(&key, 2).await, "skipped");
    assert!(w.run_col(&key, 2, "skip_reason").await.is_string());
    assert_eq!(w.thread_count().await, 1, "no second thread");
    assert_eq!(w.run_status(&key, 1).await, "running");
}

#[tokio::test]
async fn cancelling_the_run_stops_its_thread_and_releases_capacity() {
    let w = World::new().await;
    let (key, _up) = w.running(w.definition(&json!({}))).await;
    let (status, run) = w
        .web("POST", &format!("/api/v1/loops/{key}/runs/1:cancel"), None)
        .await;
    assert_eq!(status, 200, "{run}");
    w.settle().await;
    assert_eq!(w.run_status(&key, 1).await, "cancelled");
    assert_eq!(w.thread_status(1).await, "suspended");
    assert_eq!(w.suspended_reasons().await, ["loop_run_ended"]);
    assert!(w.grant_revoked("th-1").await);
    assert_eq!(w.lease_states().await, ["releasing"]);
    w.detach(1).await;
    assert_eq!(w.live_leases().await, 0);
}

#[tokio::test]
async fn the_fleet_freeze_suspends_the_loop_run_thread_and_fails_the_run() {
    let w = World::new().await;
    let (key, _up) = w.running(w.definition(&json!({}))).await;
    let (status, frozen) = w
        .web(
            "POST",
            "/api/v1/admin/agents:freeze",
            Some(json!({"reason": "incident_42"})),
        )
        .await;
    assert_eq!(status, 200, "{frozen}");
    w.settle().await;
    assert_eq!(w.thread_status(1).await, "suspended");
    assert_eq!(w.suspended_reasons().await, ["frozen"]);
    assert_eq!(w.run_status(&key, 1).await, "failed");
    assert_eq!(w.run_col(&key, 1, "error_class").await, "executor_error");
    let message = w.run_col(&key, 1, "error_message").await;
    assert!(message.as_str().unwrap().contains("frozen"), "{message}");
}

#[tokio::test]
async fn freezing_loops_keeps_new_sandbox_runs_from_creating_threads() {
    let w = World::new().await;
    let key = w
        .publish("Fictional triage", w.definition(&json!({})))
        .await;
    let (status, frozen) = w.web("POST", "/api/v1/loops:freeze", Some(json!({}))).await;
    assert_eq!(status, 200, "{frozen}");
    let (status, refused) = w.run_mode(&key, "normal").await;
    assert!(status >= 400, "{status} {refused}");
    w.settle().await;
    assert_eq!(w.thread_count().await, 0);
}

#[tokio::test]
async fn with_threads_off_a_sandbox_loop_can_be_neither_published_nor_run() {
    let w = World::new().await;
    let key = w
        .publish("Fictional triage", w.definition(&json!({})))
        .await;
    w.set_gate("threads.enabled", false).await;
    let (status, refused) = w.run_mode(&key, "normal").await;
    assert!(status >= 400, "{status} {refused}");
    assert_eq!(refused["reason"], "class_unavailable", "{refused}");
    let (_other, status, refused) = w
        .try_publish("Fictional another", w.definition(&json!({})))
        .await;
    assert!(status >= 400, "{status} {refused}");
    assert_eq!(refused["reason"], "class_unavailable", "{refused}");
    assert_eq!(w.thread_count().await, 0);
}

#[tokio::test]
async fn without_a_seat_for_the_owner_the_run_fails_and_no_thread_exists() {
    let w = World::with(Options {
        seat: None,
        ..Options::default()
    })
    .await;
    let key = w
        .publish("Fictional triage", w.definition(&json!({})))
        .await;
    w.start(&key).await;
    assert_eq!(w.run_status(&key, 1).await, "failed");
    assert_eq!(w.run_col(&key, 1, "error_class").await, "executor_error");
    assert_eq!(w.thread_count().await, 0);
}

#[tokio::test]
async fn switching_sandbox_runs_off_keeps_the_sandbox_class_unavailable() {
    let w = World::with(Options {
        sandbox_runs: Some(false),
        ..Options::default()
    })
    .await;
    let (key, status, refused) = w
        .try_publish("Fictional waiting", w.definition(&json!({})))
        .await;
    assert!(status >= 400, "{status} {refused}");
    assert_eq!(refused["reason"], "class_unavailable", "{refused}");
    assert!(
        refused["detail"]
            .as_str()
            .unwrap()
            .contains("Sandbox loop runs are switched off ([loops] sandbox_runs_enabled)"),
        "{refused}"
    );
    let (status, run) = w.run_mode(&key, "normal").await;
    assert!(status >= 400, "{status} {run}");
    w.settle().await;
    assert_eq!(w.thread_count().await, 0);
}

#[tokio::test]
async fn with_no_setting_at_all_the_sandbox_class_is_offered_and_a_sandbox_loop_publishes() {
    let w = World::with(Options {
        sandbox_runs: None,
        ..Options::default()
    })
    .await;
    let (_key, status, body) = w
        .try_publish("Fictional default", w.definition(&json!({})))
        .await;
    assert!(status < 300, "{status} {body}");
}

#[tokio::test]
async fn switching_sandbox_runs_off_still_cleans_up_an_existing_run() {
    let mut w = World::new().await;
    let (key, _up) = w.running(w.definition(&json!({}))).await;
    w.restart(false).await;
    let (status, run) = w
        .web("POST", &format!("/api/v1/loops/{key}/runs/1:cancel"), None)
        .await;
    assert_eq!(status, 200, "{run}");
    w.settle().await;
    assert_eq!(w.run_status(&key, 1).await, "cancelled");
    assert_eq!(w.thread_status(1).await, "suspended");
    assert_eq!(w.suspended_reasons().await, ["loop_run_ended"]);
    assert!(w.grant_revoked("th-1").await);
    assert_eq!(w.lease_states().await, ["releasing"]);
    // New runs stay refused and create no thread.
    let (status, refused) = w.run_mode(&key, "normal").await;
    assert!(status >= 400, "{status} {refused}");
    w.settle().await;
    assert_eq!(w.thread_count().await, 1);
}

/// A version stored before projects (`machine.repos`) still runs: its repo, branch and base
/// branch reach the thread exactly as AG6d started them (plan threads-ux-v2 D9, task D4).
#[tokio::test]
async fn a_stored_version_with_machine_repos_still_starts_its_run() {
    let w = World::new().await;
    let key = w
        .publish("Fictional legacy", w.definition(&json!({})))
        .await;
    sqlx::query("UPDATE loops.loop_version SET machine = $1")
        .bind(json!({"repos": [{"repo": REPO, "base_branch": "trunk"}]}))
        .execute(w.t.test.admin())
        .await
        .unwrap();
    w.start(&key).await;
    assert_eq!(w.run_status(&key, 1).await, "running");
    let rows: Vec<(String, String, String, bool)> =
        sqlx::query_as("SELECT repo, branch, base_branch, created_branch FROM threads.thread_repo")
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_str(), rows[0].2.as_str()), (REPO, "trunk"));
    assert!(rows[0].3, "the run's own branch is created");
    let project: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT platform_project_id FROM threads.thread WHERE number = 1")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    // a run with repos and no loop project belongs to the first project
    assert_eq!(project, Some(wrapt_projects_api::DEFAULT_PROJECT_ID));
}
