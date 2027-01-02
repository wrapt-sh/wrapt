//! A sandbox loop run without a sandbox: the world of `loops_sandbox` and `loops_tasks`. The app is
//! composed as in a server, the tests play the control plane, the machine and the agent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use base64::Engine as _;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use support::realtime::{app_on, login_as};
use support::{APP_ORIGIN, MAYA, TestApp, body_text, http_app, mcp, send};
use wrapt_core::Ctx;
use wrapt_core::Timestamp;
use wrapt_core::principal::Scope;
use wrapt_http::HttpApp;
use wrapt_identity::CreateServiceAccount;
use wrapt_jobs::JobDraft;
use wrapt_testkit::TestDb;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
use wrapt_threads_api::events::v1::EventKind;
use wrapt_threads_api::internal::{
    CommandsResponse, DriverCommandAck, DriverCommandsResponse, EventBatch, MachineInfo, NewEvent,
    RepoConfig, RepoConfigAck, RepoConfigEntry, SandboxCommand, SandboxCredentials, StateAck,
    StateReport, StepItem, StepReport, Transition, paths,
};
use wrapt_threads_api::{
    CommandOutcome, EventOrigin, SandboxDesiredState, SandboxState, StepState,
};

pub(crate) const SANDBOX_LISTEN: &str = "127.0.0.1:18097";
pub(crate) const REPO: &str = "acme/widgets";
pub(crate) const SEAT_TOKEN: &str = "sk-ant-oat01-fictional-secret-LOOP0001";
pub(crate) const RUN: &str = "L-1/run-1";

// ---------------------------------------------------------------- the world

pub(crate) struct Options<'a> {
    pub(crate) settings: &'a [(&'a str, &'a str)],
    /// The slots of the owner's Claude seat bucket; none: no bucket exists.
    pub(crate) seat: Option<i64>,
    /// `[loops] sandbox_runs_enabled`: `None` leaves it unset (the default: the real Threads
    /// host serves the sandbox class); `Some(false)` switches it off explicitly.
    pub(crate) sandbox_runs: Option<bool>,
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

pub(crate) struct World {
    pub(crate) t: TestApp,
    pub(crate) public: HttpApp,
    pub(crate) sandbox: HttpApp,
    pub(crate) cookie: String,
    pub(crate) csrf: String,
    pub(crate) cp: String,
    /// The id of the project (repository `REPO`) that new definitions name.
    pub(crate) project: String,
}

/// A response's JSON, `null` for an empty body.
pub(crate) async fn value_of(res: axum::response::Response) -> (u16, Value) {
    let status = res.status().as_u16();
    let text = body_text(res).await;
    let value = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
    };
    (status, value)
}

pub(crate) fn report(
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

pub(crate) fn step(key: &str) -> StepItem {
    StepItem {
        key: key.to_owned(),
        state: StepState::Done,
        started_at: None,
        finished_at: None,
        detail: None,
    }
}

/// What the control plane holds once a machine is up.
pub(crate) struct Up {
    pub(crate) sandbox: String,
    pub(crate) generation: u64,
    pub(crate) agent_token: String,
}

pub(crate) fn seat_key() -> String {
    base64::engine::general_purpose::STANDARD.encode(b"fictional-e2e-seat-key-32-bytes!")
}

pub(crate) fn base_settings(seat_key: &str) -> Vec<(&str, &str)> {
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
    pub(crate) async fn restart(&mut self, sandbox_runs: bool) {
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

    pub(crate) async fn new() -> Self {
        Self::with(Options::default()).await
    }

    pub(crate) async fn with(options: Options<'_>) -> Self {
        Self::on(TestDb::new().await.unwrap(), options).await
    }

    pub(crate) async fn on(test: TestDb, options: Options<'_>) -> Self {
        let seat_key = seat_key();
        let mut settings = base_settings(&seat_key);
        if let Some(on) = options.sandbox_runs {
            settings.push((
                "WRAPT__LOOPS__SANDBOX_RUNS_ENABLED",
                if on { "true" } else { "false" },
            ));
        }
        settings.extend_from_slice(options.settings);
        let t = app_on(test, &settings).await;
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

    pub(crate) async fn set_gate(&self, key: &str, on: bool) {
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
    pub(crate) async fn jobs(&self) {
        drain_until_idle(&self.t.app.jobs, self.t.test.db(), DrainOptions::new())
            .await
            .unwrap();
    }

    pub(crate) async fn events(&self) {
        let report = wrapt_testkit::events::drain(&self.t.app.platform.events, self.t.test.db())
            .await
            .unwrap();
        assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
        assert!(report.blocked.is_empty(), "{report:?}");
    }

    /// Jobs and events until both are quiet.
    pub(crate) async fn settle(&self) {
        for _ in 0..3 {
            self.jobs().await;
            self.events().await;
        }
        self.jobs().await;
    }

    /// Enqueues one job of `kind` and runs what is due.
    pub(crate) async fn run_job(&self, kind: &str) {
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
    pub(crate) async fn relogin(&mut self) {
        (self.cookie, self.csrf) = login_as(&self.t, MAYA).await;
    }

    pub(crate) async fn loop_status(&self, key: &str) -> String {
        sqlx::query_scalar("SELECT status FROM loops.loop WHERE number = $1")
            .bind(key.trim_start_matches("L-").parse::<i64>().unwrap())
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    pub(crate) async fn stop_job_args(&self) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT args FROM jobs.job WHERE kind = 'loops.stop_host' ORDER BY created_at",
        )
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    pub(crate) fn advance_mins(&self, minutes: i64) {
        self.t
            .clock
            .advance(jiff::SignedDuration::from_mins(minutes));
    }

    pub(crate) fn now(&self) -> Timestamp {
        wrapt_core::time::Clock::now(self.t.clock.as_ref())
    }

    // ------------------------------------------------------------ HTTP

    /// A person's call on the public listener (Maya, an administrator, with a session).
    pub(crate) async fn web(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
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
    pub(crate) async fn cp(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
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

    pub(crate) async fn cp_ok<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> T {
        let (status, value) = self.cp(method, path, body).await;
        assert!(
            (200..300).contains(&status),
            "{method} {path}: {status} {value}"
        );
        serde_json::from_value(value.clone())
            .unwrap_or_else(|e| panic!("{method} {path}: not the expected type ({e}): {value}"))
    }

    pub(crate) async fn cp_post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl serde::Serialize,
    ) -> T {
        self.cp_ok("POST", path, Some(serde_json::to_value(body).unwrap()))
            .await
    }

    /// The agent's MCP request on the sandbox listener: the status and the answer.
    pub(crate) async fn mcp_raw(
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

    pub(crate) async fn mcp(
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
    pub(crate) async fn task_count(&self) -> i64 {
        let there = "SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'tasks')";
        let there: bool = sqlx::query_scalar(there)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap();
        if !there {
            return 0;
        }
        sqlx::query_scalar("SELECT count(*) FROM tasks.task")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    /// A Notes space the proposing write targets.
    pub(crate) async fn note_space(&self) -> String {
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

    pub(crate) async fn agent_tools(&self, up: &Up) -> Vec<String> {
        let listed = self
            .mcp(&up.agent_token, &up.sandbox, "tools/list", None, json!({}))
            .await;
        mcp::tool_names(&listed)
    }

    pub(crate) async fn agent_call(&self, up: &Up, tool: &str, args: Value) -> Value {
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

    pub(crate) async fn add_bucket(&self, slots: i64) {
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
    pub(crate) fn definition(&self, extra: &Value) -> Value {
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
    pub(crate) async fn try_publish(&self, name: &str, definition: Value) -> (String, u16, Value) {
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

    pub(crate) async fn publish(&self, name: &str, definition: Value) -> String {
        let (key, status, published) = self.try_publish(name, definition).await;
        assert_eq!(status, 200, "{published}");
        self.settle().await;
        key
    }

    pub(crate) async fn run_mode(&self, key: &str, mode: &str) -> (u16, Value) {
        self.web(
            "POST",
            &format!("/api/v1/loops/{key}:run"),
            Some(json!({"mode": mode, "version": "current"})),
        )
        .await
    }

    /// A normal run, started and drained to the point where it waits for the host.
    pub(crate) async fn start(&self, key: &str) {
        let (status, run) = self.run_mode(key, "normal").await;
        assert_eq!(status, 202, "{run}");
        self.settle().await;
    }

    pub(crate) async fn run_col(&self, key: &str, n: i64, column: &str) -> Value {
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

    pub(crate) async fn run_status(&self, key: &str, n: i64) -> String {
        self.run_col(key, n, "status")
            .await
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// `(kind, state, tool, proposal_ref)` of the run's outputs, oldest first, without the run
    /// report (its own output, written when the run ends).
    pub(crate) async fn outputs(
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

    pub(crate) async fn thread_status(&self, n: i64) -> String {
        sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = $1")
            .bind(n)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    pub(crate) async fn thread_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM threads.thread")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    pub(crate) async fn live_leases(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM threads.pool_lease WHERE state <> 'released'")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    pub(crate) async fn lease_states(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT state FROM threads.pool_lease ORDER BY fence")
            .fetch_all(self.t.test.admin())
            .await
            .unwrap()
    }

    pub(crate) async fn suspended_reasons(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT payload ->> 'reason' FROM events.outbox
             WHERE type = 'threads.thread.suspended' ORDER BY occurred_at, id",
        )
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    pub(crate) async fn grant_revoked(&self, sandbox: &str) -> bool {
        self.grant(sandbox).await.revoked_at.is_some()
    }

    pub(crate) async fn grant(&self, sandbox: &str) -> wrapt_identity::AgentGrant {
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
    pub(crate) async fn start_command(&self, n: u64) -> SandboxCommand {
        let sandbox = format!("th-{n}");
        let polled: CommandsResponse = self.cp_ok("GET", paths::COMMANDS, None).await;
        polled
            .commands
            .into_iter()
            .find(|c| c.sandbox == sandbox && c.desired == SandboxDesiredState::Running)
            .unwrap_or_else(|| panic!("no start command for {sandbox}"))
    }

    pub(crate) fn machine(&self, n: u64) -> MachineInfo {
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
    pub(crate) async fn up(&self, n: u64) -> Up {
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
    pub(crate) async fn driver_commands(&self, up: &Up) -> DriverCommandsResponse {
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

    pub(crate) async fn ack(&self, up: &Up, seq: u64) {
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

    pub(crate) fn event(&self, turn: &str, kind: EventKind, data: Value) -> NewEvent {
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

    pub(crate) async fn post_events(&self, up: &Up, events: Vec<NewEvent>) {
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
    pub(crate) async fn detach(&self, n: u64) {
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
    pub(crate) async fn running(&self, definition: Value) -> (String, Up) {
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

pub(crate) fn failed(answer: &Value) -> bool {
    answer["result"]["isError"] == true || answer.get("error").is_some()
}
