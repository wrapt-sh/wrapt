//! A thread from start to finish through the composed app, against a simulated sandbox side (plan
//! AG6a G11): a control plane that only knows `wrapt_threads_api::internal` types (the AG6c/AG4
//! seam) and a threadd that posts v1 event batches and answers driver commands. The people use the
//! public REST API and a real WebSocket; the agent uses its own token on the sandbox listener.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine as _;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use support::build::{in_this_build, of_this_build};
use support::realtime::{Ws, app, free_addr, login_as, serving};
use support::{APP_ORIGIN, MAYA, Raw, TOM, TestApp, mcp, raw, raw_with_host};
use wrapt_core::Ctx;
use wrapt_core::Timestamp;
use wrapt_core::principal::Scope;
use wrapt_identity::CreateServiceAccount;
use wrapt_jobs::JobDraft;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
use wrapt_threads_api::events::v1::EventKind;
use wrapt_threads_api::internal::{
    CommandsResponse, DriverCommand, DriverCommandAck, DriverCommandBody, DriverCommandsResponse,
    EventBatch, EventBatchAck, MachineInfo, NewEvent, RepoConfig, RepoConfigAck, RepoConfigEntry,
    SandboxCommand, SandboxCredentials, SeatDelivery, StateAck, StateReport, StepAck, StepItem,
    StepReport, Transition, paths,
};
use wrapt_threads_api::{
    ApprovalDecision, CommandOutcome, EventOrigin, SandboxDesiredState, SandboxState, StepState,
};

const TOKEN: &str = "sk-ant-oat01-fictional-secret-E2E00001";
const REPO: &str = "acme/widgets";

// ---------------------------------------------------------------- plumbing

async fn enable(t: &TestApp) {
    for key in ["threads.enabled", "tasks.enabled"]
        .into_iter()
        .filter(|key| in_this_build(key))
    {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
            .bind(key)
            .bind(json!({"all": true, "groups": [], "users": [], "percentage": 0}))
            .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
            .execute(t.test.admin())
            .await
            .unwrap();
    }
    t.app.platform.settings.load().await.unwrap();
    // The control plane's announce (OS4b): threads need an enabled runner profile.
    sqlx::query(
        "WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
}

async fn control_plane_token(t: &TestApp) -> String {
    t.app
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
        .token
}

/// A caller of one listener with one bearer token.
struct Client {
    addr: SocketAddr,
    token: String,
    /// A browser session `(cookie, csrf)` instead of the bearer token (administrators act with a
    /// session; a personal token never carries the administrator role).
    session: Option<(String, String)>,
}

impl Client {
    async fn call(&self, method: &str, path: &str, body: Option<String>) -> Raw {
        // The internal paths of the API crate are relative to `/api/internal`.
        let path = if path.starts_with("/sandbox/") {
            paths::full(path)
        } else {
            path.to_owned()
        };
        let path = path.as_str();
        let bearer = format!("Bearer {}", self.token);
        let key = uuid::Uuid::now_v7().to_string();
        let mut headers = vec![];
        match &self.session {
            Some((cookie, csrf)) => {
                headers.push(("Cookie", cookie.as_str()));
                if method != "GET" {
                    headers.push(("Origin", APP_ORIGIN));
                    headers.push(("x-csrf-token", csrf.as_str()));
                }
            }
            None => headers.push(("Authorization", bearer.as_str())),
        }
        if method != "GET" {
            headers.push(("Idempotency-Key", key.as_str()));
        }
        if body.is_some() {
            headers.push(("Content-Type", "application/json"));
        }
        raw(
            self.addr,
            method,
            path,
            &headers,
            body.as_deref().unwrap_or(""),
        )
        .await
    }

    async fn get(&self, path: &str) -> Raw {
        self.call("GET", path, None).await
    }

    async fn post(&self, path: &str, body: &impl Serialize) -> Raw {
        self.call("POST", path, Some(serde_json::to_string(body).unwrap()))
            .await
    }

    async fn ok<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<String>) -> T {
        let res = self.call(method, path, body).await;
        assert!(
            (200..300).contains(&res.status),
            "{method} {path}: {} {}",
            res.status,
            res.body
        );
        serde_json::from_str(&res.body).unwrap_or_else(|e| {
            panic!("{method} {path}: not the expected type ({e}): {}", res.body)
        })
    }

    async fn post_ok<T: DeserializeOwned>(&self, path: &str, body: &impl Serialize) -> T {
        self.ok("POST", path, Some(serde_json::to_string(body).unwrap()))
            .await
    }
}

fn problem_code(res: &Raw) -> String {
    res.json()["code"].as_str().unwrap_or_default().to_owned()
}

fn now(t: &TestApp) -> Timestamp {
    wrapt_core::time::Clock::now(t.clock.as_ref())
}

async fn drain_events(t: &TestApp) {
    let report = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    assert!(report.blocked.is_empty(), "{report:?}");
}

async fn run_job(t: &TestApp, kind: &str) {
    let mut tx = wrapt_db::Tx::begin(
        t.test.db(),
        wrapt_threads::SCHEMA,
        &Ctx::system("test", t.clock.clone()),
    )
    .await
    .unwrap();
    t.app
        .jobs
        .enqueue(&mut tx, JobDraft::new(kind, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = drain_until_idle(
        &t.app.jobs,
        t.test.db(),
        DrainOptions::new().with_clock(t.clock.clone()),
    )
    .await
    .unwrap();
    assert!(report.completed >= 1, "{kind}: {report:?}");
}

/// A scalar from the lane database.
async fn scalar<T>(t: &TestApp, sql: &'static str) -> T
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
{
    sqlx::query_scalar(sql)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

// ------------------------------------------------------- the simulated sandbox side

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

fn machine(t: &TestApp) -> MachineInfo {
    MachineInfo {
        id: "vm-th-1".to_owned(),
        address: Some("10.20.0.7".parse().unwrap()),
        image: Some("wrapt-thread:stable".to_owned()),
        limits: None,
        zone: Some("zone-a".to_owned()),
        started_at: Some(now(t)),
        wrapt: None,
        capabilities: Vec::new(),
    }
}

fn step(key: &str, state: StepState) -> StepItem {
    StepItem {
        key: key.to_owned(),
        state,
        started_at: None,
        finished_at: None,
        detail: None,
    }
}

fn event(t: &TestApp, turn: Option<&str>, kind: EventKind, data: Value) -> NewEvent {
    NewEvent {
        parent: None,
        event_id: uuid::Uuid::now_v7(),
        at: now(t),
        turn: turn.map(str::to_owned),
        origin: EventOrigin::Chat,
        kind,
        data,
    }
}

/// What a WebSocket client has seen of one thread, in arrival order.
struct Feed {
    ws: Ws,
    /// The `thread/output` chunks: `(offset, event)`.
    out: Vec<(u64, Value)>,
    /// The `thread/delta` chunks' event data.
    deltas: Vec<Value>,
    /// The `entity:TH-1` change frames.
    changes: Vec<Value>,
    /// The event types of the `collection:threads` change frames (TC2: the list updates live).
    collection: Vec<String>,
}

impl Feed {
    async fn open(listen: SocketAddr, cookie: &str, from: u64) -> Self {
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(cookie))
            .await
            .unwrap();
        ws.send(json!({"t": "hello", "client": "e2e/1", "subs": [
            {"id": "out", "topic": "channel:thread:TH-1/output", "from": from},
            {"id": "delta", "topic": "channel:thread:TH-1/delta"},
            {"id": "entity", "topic": "entity:TH-1"},
            {"id": "col", "topic": "collection:threads"},
        ]}))
        .await;
        let welcome = ws.next(Duration::from_secs(10)).await.expect("a welcome");
        assert_eq!(welcome["t"], "welcome", "{welcome}");
        Self {
            ws,
            out: Vec::new(),
            deltas: Vec::new(),
            changes: Vec::new(),
            collection: Vec::new(),
        }
    }

    fn take(&mut self, frame: &Value) {
        match (frame["t"].as_str(), frame["sub"].as_str()) {
            (Some("chunk"), Some("out")) => {
                self.out
                    .push((frame["offset"].as_u64().unwrap(), frame["data"].clone()));
            }
            (Some("chunk"), Some("delta")) => self.deltas.push(frame["data"].clone()),
            (Some("change"), _) => {
                let subs = frame["subs"].as_array().cloned().unwrap_or_default();
                if subs.iter().any(|s| s == "col") {
                    self.collection
                        .push(frame["event_type"].as_str().unwrap_or_default().to_owned());
                }
                if subs.iter().any(|s| s == "entity") {
                    self.changes.push(frame.clone());
                }
            }
            _ => {}
        }
    }

    /// Reads frames until `done` holds for what has been seen.
    async fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !done(self) {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(!left.is_zero(), "never arrived: {what}");
            let read =
                tokio::time::timeout(left, self.ws.next(left + Duration::from_secs(5))).await;
            match read {
                Ok(Ok(frame)) => self.take(&frame),
                Ok(Err(close)) => panic!("the socket closed ({close:?}) while waiting for: {what}"),
                Err(_) => panic!(
                    "never arrived: {what}\nout: {:?}\nchanges: {:?}\ndeltas: {:?}",
                    self.out
                        .iter()
                        .map(|(o, e)| (o, e["kind"].clone(), e["data"]["code"].clone()))
                        .collect::<Vec<_>>(),
                    self.changes
                        .iter()
                        .map(|c| c["event_type"].clone())
                        .collect::<Vec<_>>(),
                    self.deltas
                ),
            }
        }
    }

    fn has_out(&self, kind: &str) -> bool {
        self.out.iter().any(|(_, e)| e["kind"] == kind)
    }

    fn system_card(&self, code: &str) -> Option<&Value> {
        self.out
            .iter()
            .map(|(_, e)| e)
            .find(|e| e["kind"] == "system" && e["data"]["code"] == code)
    }

    fn deltas_text(&self) -> String {
        self.deltas
            .iter()
            .filter_map(|d| d["data"]["text"].as_str())
            .collect()
    }
}

/// What the daemon's loopback forwarder sets from its binding (`ThreadBinding.sandbox`) on every
/// request it relays to the core. This test talks to the sandbox listener directly, so it mirrors
/// that header; the forwarder side is proved by `forward_current_bearer_headers_query_body_rotation_and_scrub`
/// in `crates/sandbox/threadd/tests/g4b/forwarder.rs` (the `wrapt` CLI sends it from
/// `WRAPT_SANDBOX`, `crates/apps/cli/tests/cli/sandbox_header.rs`).
const FORWARDER_SANDBOX_HEADER: (&str, &str) = ("x-workplace-sandbox", "th-1");

/// A tool call of the agent on the sandbox listener (the gateway's JSON-RPC answer).
async fn agent_tool(sandbox: SocketAddr, token: &str, tool: &str, args: Value) -> Value {
    let params = json!({"name": tool, "arguments": args});
    let body = mcp::envelope_body(1, "tools/call", params);
    let mut headers: Vec<(String, String)> = mcp::envelope_headers("tools/call", Some(tool));
    headers.push(("Authorization".to_owned(), format!("Bearer {token}")));
    headers.push((
        FORWARDER_SANDBOX_HEADER.0.to_owned(),
        FORWARDER_SANDBOX_HEADER.1.to_owned(),
    ));
    let headers: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let res = raw_with_host(
        sandbox,
        &sandbox.to_string(),
        "POST",
        "/mcp",
        &headers,
        &body,
    )
    .await;
    assert_eq!(res.status, 200, "{}", res.body);
    res.json()
}

fn tool_failed(answer: &Value) -> bool {
    answer["result"]["isError"] == true || answer.get("error").is_some()
}

fn structured(answer: &Value) -> &Value {
    assert!(!tool_failed(answer), "{answer}");
    &answer["result"]["structuredContent"]
}

/// Asserts `wanted` is a subsequence of `all`.
fn assert_in_order(all: &[String], wanted: &[&str]) {
    let mut at = 0;
    for w in wanted {
        match all[at..].iter().position(|x| x == w) {
            Some(i) => at += i + 1,
            None => panic!("{w} is missing (or out of order) after position {at} in {all:?}"),
        }
    }
}

// ------------------------------------------------------------------- the test

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_thread_runs_from_start_to_finish_against_a_simulated_sandbox_side() {
    let sandbox_addr = free_addr();
    let listen = free_addr();
    let seat_key =
        base64::engine::general_purpose::STANDARD.encode(b"fictional-e2e-seat-key-32-bytes!");
    let master_key = support::integrations::master_key();
    let t = app(&[
        ("WRAPT__SERVER__LISTEN", &listen.to_string()),
        ("WRAPT__SERVER__SANDBOX_LISTEN", &sandbox_addr.to_string()),
        ("WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS", "control-plane"),
        ("WRAPT__THREADS__SEAT_KEY", &seat_key),
        ("WRAPT__THREADS__REPOS", REPO),
        ("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", &master_key),
    ])
    .await;
    enable(&t).await;
    let cp = Client {
        addr: sandbox_addr,
        token: control_plane_token(&t).await,
        session: None,
    };
    let maya = Client {
        addr: listen,
        token: String::new(),
        session: Some(login_as(&t, MAYA).await),
    };
    let tom = Client {
        addr: listen,
        token: mcp::pat(&t, TOM).await,
        session: None,
    };
    let (tom_cookie, _) = login_as(&t, TOM).await;
    Box::pin(serving(&t, listen, false, Duration::from_secs(2), |_| async {
        // ---------------------------------------------------------- 1. admission
        // A task for the thread to start from, or a goal on a server without Tasks.
        let tasks = in_this_build("tasks");
        if tasks {
            let res = maya
                .post("/api/v1/tasks", &json!({"title": "Pilot rollout plan"}))
                .await;
            assert_eq!(res.status, 201, "{}", res.body);
            drain_events(&t).await;
        }

        // An administrator adds a seat held by Tom (a fictional credential).
        let res = maya
            .post(
                "/api/v1/threads/pool/buckets",
                &json!({"label": "claude-seat-tom", "provider": "anthropic", "sharing": "personal",
                        "holder_id": TOM.to_string(), "plan": "Claude Max"}),
            )
            .await;
        assert_eq!(res.status, 201, "{}", res.body);
        let bucket = res.json()["id"].as_str().unwrap().to_owned();
        let res = maya
            .post(
                &format!("/api/v1/threads/pool/buckets/{bucket}/credential"),
                &json!({"credential_type": "claude_oauth_token", "secret": TOKEN}),
            )
            .await;
        assert_eq!(res.status, 200, "{}", res.body);
        assert!(!res.body.contains("fictional-secret"), "write-only secret");

        // An administrator binds the repo to the first project, where Tom starts (ADR-0112: a
        // thread checks out every repo its project binds).
        let res = maya
            .post(
                "/api/v1/projects/default/resources",
                &json!({"kind": "github_repo", "external_id": REPO,
                        "config": {"base_branch": "main"}}),
            )
            .await;
        assert_eq!(res.status, 201, "{}", res.body);
        let project = "default";

        // Tom starts a thread: admitted, a lease and a live grant.
        let res = tom
            .post(
                "/api/v1/threads",
                &if tasks {
                    json!({"task": "T-1", "project": project})
                } else {
                    json!({"goal": "Pilot rollout plan", "project": project})
                },
            )
            .await;
        assert_eq!(res.status, 201, "{}", res.body);
        let created = res.json();
        assert_eq!(created["key"], "TH-1");
        assert_eq!(created["status"], "provisioning", "{created}");
        assert_eq!(created["owner_id"], TOM.to_string());
        let leases: Vec<(String, i64)> =
            sqlx::query_as("SELECT state, fence FROM threads.pool_lease ORDER BY fence")
                .fetch_all(t.test.admin())
                .await
                .unwrap();
        assert_eq!(leases.len(), 1, "{leases:?}");
        assert_eq!(leases[0].1, 1);
        assert_ne!(leases[0].0, "released");
        let sys = Ctx::system("test", t.clock.clone());
        let grants = t.app.platform.identity.agent_grants();
        let grant = grants
            .latest_for_sandbox(&sys, "th-1")
            .await
            .expect("the grant was issued with the admission");
        assert!(grant.revoked_at.is_none());
        assert_eq!(
            grant.scopes.iter().any(|s| s.to_string() == "tasks:read"),
            tasks,
            "a scope of Tasks when it is installed: {:?}",
            grant.scopes
        );
        let grant_state: String =
            scalar(&t, "SELECT grant_state FROM threads.sandbox WHERE id = 'th-1'").await;
        assert_eq!(grant_state, "live");

        // Tom watches the thread.
        let mut feed = Feed::open(listen, &tom_cookie, 1).await;

        // ------------------------------------------- 2. the control plane starts the sandbox
        let polled: CommandsResponse = cp
            .ok("GET", &format!("{}?wait=5s", paths::COMMANDS), None)
            .await;
        assert_eq!(polled.commands.len(), 1);
        let command: &SandboxCommand = &polled.commands[0];
        assert_eq!((command.sandbox.as_str(), command.thread.as_str()), ("th-1", "TH-1"));
        assert_eq!(command.desired, SandboxDesiredState::Running);
        assert_eq!(command.generation, 1);
        let binding = command.binding.as_ref().expect("a start carries the binding");
        assert!(!binding.resume);
        assert_eq!(binding.owner.id, TOM.as_uuid());
        assert_eq!(binding.seat.as_ref().map(|s| s.fence), Some(1));
        // The legacy fields (plan D4): every installed module on, the open web always on.
        #[allow(deprecated)]
        {
            let on: Vec<_> = binding
                .data_sources
                .iter()
                .filter(|s| s.enabled)
                .map(|s| s.source.as_str())
                .collect();
            assert_eq!(
                on,
                of_this_build(&["notes", "boards", "campaigns", "outreach", "tasks"]),
                "{:?}",
                binding.data_sources
            );
            assert!(binding.open_web);
        }
        assert_eq!(command.repos.len(), 1);
        assert_eq!(command.repos[0].repo, REPO);
        let session_id = binding.session_id.clone();

        for r in [
            report(1, Transition::Claim, 1, SandboxState::Claiming),
            {
                let mut r = report(1, Transition::Attach, 1, SandboxState::Attaching);
                r.workspace_ref = Some("vol-th-1".to_owned());
                r
            },
            {
                let mut r = report(1, Transition::Attach, 1, SandboxState::Booting);
                r.machine = Some(machine(&t));
                r
            },
        ] {
            let ack: StateAck = cp.post_ok(&paths::state("th-1"), &r).await;
            assert!(!ack.duplicate);
            assert_eq!(ack.desired, SandboxDesiredState::Running);
        }
        // The same report again is answered as a duplicate.
        let again: StateAck = cp
            .post_ok(
                &paths::state("th-1"),
                &report(1, Transition::Claim, 1, SandboxState::Claiming),
            )
            .await;
        assert!(again.duplicate);

        // The agent token; no harness is installed, so no other credential.
        let creds_path = format!("{}?generation=1", paths::credentials("th-1"));
        let res = cp.get(&creds_path).await;
        assert_eq!(res.status, 200, "{}", res.body);
        assert_eq!(res.header("cache-control"), Some("no-store"));
        let first: SandboxCredentials = serde_json::from_str(&res.body).unwrap();
        assert!(first.credentials.is_empty());
        assert_eq!(first.agent.grant_id, grant.id.to_string());
        let agent_token = first.agent.token.expose().to_owned();
        assert!(!agent_token.is_empty());
        let _: RepoConfigAck = cp
            .post_ok(
                &paths::repo_config("th-1"),
                &RepoConfig {
                    generation: 1,
                    repos: vec![RepoConfigEntry {
                        repo: REPO.to_owned(),
                        egress: vec![],
                        harness_opt_in: Default::default(),
                    }],
                },
            )
            .await;
        let second: SandboxCredentials = cp.ok("GET", &creds_path, None).await;
        // A wrong generation is stale, not a leak.
        let stale = cp
            .get(&format!("{}?generation=9", paths::credentials("th-1")))
            .await;
        assert_eq!(stale.status, 409);
        assert_eq!(problem_code(&stale), "stale_generation");

        // The token works for the agent on the sandbox listener.
        let own = agent_tool(sandbox_addr, second.agent.token.expose(), "threads_get", json!({})).await;
        assert_eq!(structured(&own)["key"], "TH-1");

        // Steps, then ready; each step change refreshes the entity.
        for (keys, last) in [
            (vec![(step("start_vm", StepState::Done)), step("attach_workspace", StepState::Done)], false),
            (vec![step("fetch_repos", StepState::Done), step("run_repo_setup", StepState::Done)], false),
            (vec![step("start_agent", StepState::Done)], true),
        ] {
            let ack: StepAck = cp
                .post_ok(
                    &paths::steps("th-1"),
                    &StepReport { epoch: None,
                        generation: 1,
                        steps: keys,
                    },
                )
                .await;
            assert!(ack.recorded >= 1);
            if last {
                let mut r = report(1, Transition::Attach, 2, SandboxState::Ready);
                r.machine = Some(machine(&t));
                let _: StateAck = cp.post_ok(&paths::state("th-1"), &r).await;
            }
        }
        drain_events(&t).await;
        let status: String =
            scalar(&t, "SELECT status FROM threads.thread WHERE number = 1").await;
        assert_eq!(status, "idle", "start_agent done makes the thread idle");
        feed.until("the entity refresh for the steps", |f| {
            f.changes
                .iter()
                .any(|c| c["ref"] == "TH-1" && c["event_type"] == "threads.thread.updated")
        })
        .await;

        // ----------------------------------------------- 3. threadd talks
        let res = cp
            .get(&format!("{}?generation=1&fence=1", paths::seat("th-1")))
            .await;
        assert_eq!(res.status, 200, "{}", res.body);
        assert_eq!(res.header("cache-control"), Some("no-store"));
        let seat: SeatDelivery = serde_json::from_str(&res.body).unwrap();
        assert_eq!(seat.secret.expose(), TOKEN);
        assert_eq!(seat.fence, 1);
        // A stale fence is gone, not an old secret.
        let moved = cp
            .get(&format!("{}?generation=1&fence=7", paths::seat("th-1")))
            .await;
        assert!(moved.status == 410 || moved.status == 409, "{}", moved.body);

        let batch = EventBatch { epoch: None,
            generation: 1,
            events: vec![
                event(&t, Some("tu_1"), EventKind::TurnStarted, json!({})),
                event(&t, Some("tu_1"), EventKind::MessageAgentDelta, json!({"msg_id": "m1", "text": "Hel"})),
                event(&t, Some("tu_1"), EventKind::MessageAgentDelta, json!({"msg_id": "m1", "text": "lo"})),
                event(&t, Some("tu_1"), EventKind::MessageAgent, json!({"msg_id": "m1", "text": "Hello"})),
                event(&t, Some("tu_1"), EventKind::TurnCompleted, json!({"status": "done"})),
            ],
        };
        let ids: Vec<uuid::Uuid> = batch.events.iter().map(|e| e.event_id).collect();
        let ack: EventBatchAck = cp.post_ok(&paths::events("th-1"), &batch).await;
        assert!(!ack.stale);
        assert_eq!(ack.assigned.len(), 5);
        assert_eq!(ack.assigned.iter().map(|a| a.event_id).collect::<Vec<_>>(), ids);
        let seqs: Vec<u64> = ack.assigned.iter().filter_map(|a| a.seq).collect();
        assert_eq!(seqs.len(), 3, "the deltas get no seq: {ack:?}");
        assert!(seqs.windows(2).all(|w| w[0] < w[1]));
        // A retry of a batch (a lost response) assigns the same seqs and stores nothing twice.
        // (Deltas are not stored, so a retried delta is announced again: they are best effort and
        // the stored message replaces them; this batch carries none.)
        let note = EventBatch { epoch: None,
            generation: 1,
            events: vec![event(&t, Some("tu_1"), EventKind::Reasoning, json!({"text": "thinking"}))],
        };
        let first: EventBatchAck = cp.post_ok(&paths::events("th-1"), &note).await;
        let retry: EventBatchAck = cp.post_ok(&paths::events("th-1"), &note).await;
        assert_eq!(retry, first);
        assert!(first.assigned[0].seq.is_some());

        feed.until("the turn and the message on the output stream", |f| {
            f.has_out("turn.completed") && f.has_out("message.agent")
        })
        .await;
        // The stream's coalescing runs on the app's (manual) clock: let it pass.
        t.clock.advance(jiff::SignedDuration::from_secs(2));
        feed.until("the accumulated deltas", |f| f.deltas_text() == "Hello")
            .await;
        let offsets: Vec<u64> = feed.out.iter().map(|(o, _)| *o).collect();
        assert!(offsets.windows(2).all(|w| w[0] < w[1]), "in seq order: {offsets:?}");
        for (offset, e) in &feed.out {
            assert_eq!(e["seq"].as_u64(), Some(*offset), "offset = seq");
        }
        assert!(feed.out.iter().all(|(_, e)| !e["kind"].as_str().unwrap().contains("delta")));
        // A reconnect with `from` replays the same events.
        let mut again = Feed::open(listen, &tom_cookie, 1).await;
        again
            .until("the replay", |f| f.has_out("turn.completed"))
            .await;
        let replayed: Vec<u64> = again.out.iter().map(|(o, _)| *o).collect();
        assert_eq!(replayed[..], offsets[..replayed.len().min(offsets.len())]);
        drop(again);

        // ------------------------------------- 4. a person's message reaches the driver
        let res = tom
            .post(
                "/api/v1/threads/TH-1/messages",
                &json!({"text": "Please also add tests"}),
            )
            .await;
        assert_eq!(res.status, 201, "{}", res.body);
        let driver: DriverCommandsResponse = cp
            .ok(
                "GET",
                &format!("{}?generation=1&after=0&wait=5s", paths::driver_commands("th-1")),
                None,
            )
            .await;
        let send: &DriverCommand = driver
            .commands
            .iter()
            .find(|c| matches!(c.body, DriverCommandBody::Send { .. }))
            .expect("the message is queued for the driver");
        match &send.body {
            DriverCommandBody::Send { text, .. } => assert_eq!(text, "Please also add tests"),
            other => panic!("{other:?}"),
        }
        let res = cp
            .post(
                &paths::driver_command_ack("th-1", send.seq),
                &DriverCommandAck {
                    generation: 1,
                    outcome: CommandOutcome::Ok,
                    detail: None,
                },
            )
            .await;
        assert_eq!(res.status, 204, "{}", res.body);
        let mut cursor = send.seq;

        // ------------------------------------------ 5. an approval round trip
        let approval_id = uuid::Uuid::now_v7();
        let ack: EventBatchAck = cp
            .post_ok(
                &paths::events("th-1"),
                &EventBatch { epoch: None,
                    generation: 1,
                    events: vec![
                        event(&t, Some("tu_2"), EventKind::TurnStarted, json!({})),
                        event(
                            &t,
                            Some("tu_2"),
                            EventKind::ApprovalRequested,
                            json!({"approval_id": approval_id, "call_id": "c_1", "kind": "tool",
                                   "details": {"tool": "shell", "input": {"cmd": "cargo test"}}}),
                        ),
                    ],
                },
            )
            .await;
        assert!(!ack.stale);
        drain_events(&t).await;
        let inbox = |kind: &'static str| {
            let t = &t;
            async move {
                sqlx::query_as::<_, (String, Option<String>)>(
                    "SELECT state, resolved_reason FROM shell.inbox_item
                     WHERE recipient_id = $1 AND type_id = $2 ORDER BY created_at",
                )
                .bind(TOM.as_uuid())
                .bind(kind)
                .fetch_all(t.test.admin())
                .await
                .unwrap()
            }
        };
        let items = inbox("threads.approval_requested").await;
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].0, "open");

        let pending: Value = tom.ok("GET", "/api/v1/threads/TH-1/approvals", None).await;
        let pending = pending
            .as_array()
            .cloned()
            .or_else(|| pending["items"].as_array().cloned())
            .expect("a list of approvals");
        assert_eq!(pending.len(), 1, "{pending:?}");
        assert_eq!(pending[0]["id"], approval_id.to_string());
        assert_eq!(pending[0]["status"], "pending");
        let res = tom
            .post(
                &format!("/api/v1/threads/TH-1/approvals/{approval_id}:resolve"),
                &json!({"decision": "allow_once"}),
            )
            .await;
        assert_eq!(res.status, 200, "{}", res.body);
        let driver: DriverCommandsResponse = cp
            .ok(
                "GET",
                &format!(
                    "{}?generation=1&after={cursor}&wait=5s",
                    paths::driver_commands("th-1")
                ),
                None,
            )
            .await;
        let approve = driver
            .commands
            .iter()
            .find(|c| matches!(c.body, DriverCommandBody::Approve { .. }))
            .expect("the decision reaches the driver");
        match &approve.body {
            DriverCommandBody::Approve {
                approval_id: id,
                decision,
                ..
            } => {
                assert_eq!(id.as_uuid(), approval_id);
                assert_eq!(*decision, ApprovalDecision::AllowOnce);
            }
            other => panic!("{other:?}"),
        }
        cursor = approve.seq;
        let res = cp
            .post(
                &paths::driver_command_ack("th-1", approve.seq),
                &DriverCommandAck {
                    generation: 1,
                    outcome: CommandOutcome::Ok,
                    detail: None,
                },
            )
            .await;
        assert_eq!(res.status, 204, "{}", res.body);
        let _ = cursor;
        let status: String =
            scalar(&t, "SELECT status FROM threads.approval WHERE thread_id = (SELECT id FROM threads.thread WHERE number = 1)").await;
        assert_eq!(status, "resolved");
        drain_events(&t).await;
        let items = inbox("threads.approval_requested").await;
        assert_eq!(items[0].0, "resolved", "{items:?}");
        assert_eq!(items[0].1.as_deref(), Some("threads.approval.resolved"));

        // The agent itself asks a question through the tool; the owner answers over REST.
        let tool = tokio::spawn({
            let token = agent_token.clone();
            async move {
                agent_tool(
                    sandbox_addr,
                    &token,
                    "threads_request_approval",
                    json!({"question": "Ship it?", "wait_seconds": 30, "idempotency_key": "k-ask-1"}),
                )
                .await
            }
        });
        let asked = {
            let mut found = None;
            for _ in 0..200 {
                let list: Value = tom.ok("GET", "/api/v1/threads/TH-1/approvals", None).await;
                let list = list
                    .as_array()
                    .cloned()
                    .or_else(|| list["items"].as_array().cloned())
                    .unwrap();
                if let Some(a) = list
                    .iter()
                    .find(|a| a["status"] == "pending" && a["kind"] == "question")
                {
                    found = Some(a["id"].as_str().unwrap().to_owned());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            found.expect("the question is pending")
        };
        let res = tom
            .post(
                &format!("/api/v1/threads/TH-1/approvals/{asked}:resolve"),
                &json!({"decision": "allow_once", "message": "yes"}),
            )
            .await;
        assert_eq!(res.status, 200, "{}", res.body);
        let answer = tool.await.unwrap();
        assert_eq!(structured(&answer)["status"], "resolved", "{answer}");
        // threadd learns of it as a driver command for an id it never raised, and answers.
        let driver: DriverCommandsResponse = cp
            .ok(
                "GET",
                &format!(
                    "{}?generation=1&after={cursor}&wait=5s",
                    paths::driver_commands("th-1")
                ),
                None,
            )
            .await;
        for c in &driver.commands {
            let res = cp
                .post(
                    &paths::driver_command_ack("th-1", c.seq),
                    &DriverCommandAck {
                        generation: 1,
                        outcome: CommandOutcome::Skipped,
                        detail: Some("unknown approval".to_owned()),
                    },
                )
                .await;
            assert_eq!(res.status, 204, "{}", res.body);
        }

        // The agent posts a message with its own token.
        let posted = agent_tool(
            sandbox_addr,
            &agent_token,
            "threads_post_message",
            json!({"text": "Tests added", "idempotency_key": "k-msg-1"}),
        )
        .await;
        assert!(!tool_failed(&posted), "{posted}");

        // --------------------------------------------- 6. the agent links a pull request
        let pr = agent_tool(
            sandbox_addr,
            &agent_token,
            "threads_link_pr",
            json!({"repo": REPO, "number": 7,
                   "url": "https://github.example/acme/widgets/pull/7",
                   "head_branch": "t-1/pilot-rollout", "idempotency_key": "k-pr-1"}),
        )
        .await;
        assert_eq!(structured(&pr)["number"], 7, "{pr}");
        let prs: Value = tom.ok("GET", "/api/v1/threads/TH-1/prs", None).await;
        let prs = prs.as_array().cloned().or_else(|| prs["items"].as_array().cloned()).unwrap();
        assert_eq!(prs.len(), 1, "{prs:?}");
        assert_eq!(prs[0]["repo"], REPO);
        assert_eq!(prs[0]["number"], 7);
        feed.until("the PR card in the chat", |f| f.system_card("pr.linked").is_some())
            .await;
        let card = feed.system_card("pr.linked").unwrap();
        assert_eq!(card["data"]["repo"], REPO);
        assert_eq!(card["data"]["number"], 7);
        assert_eq!(card["data"]["url"], "https://github.example/acme/widgets/pull/7");
        assert_eq!(card["data"]["state"], "open");

        // The turn ends; the thread waits for Tom.
        let _: EventBatchAck = cp
            .post_ok(
                &paths::events("th-1"),
                &EventBatch { epoch: None,
                    generation: 1,
                    events: vec![event(
                        &t,
                        Some("tu_2"),
                        EventKind::TurnCompleted,
                        json!({"status": "done"}),
                    )],
                },
            )
            .await;
        let status: String =
            scalar(&t, "SELECT status FROM threads.thread WHERE number = 1").await;
        assert_eq!(status, "idle");
        drain_events(&t).await;

        // ------------------------------------------------------ 7. idle suspend
        t.clock.advance(jiff::SignedDuration::from_mins(6));
        run_job(&t, "threads.waiting").await;
        drain_events(&t).await;
        let waiting = inbox("threads.waiting_for_reply").await;
        assert_eq!(waiting.len(), 1, "{waiting:?}");
        assert_eq!(waiting[0].0, "open");
        t.clock.advance(jiff::SignedDuration::from_mins(26));
        run_job(&t, "threads.idle_suspend").await;
        drain_events(&t).await;
        let status: String =
            scalar(&t, "SELECT status FROM threads.thread WHERE number = 1").await;
        assert_eq!(status, "suspended");
        let waiting = inbox("threads.waiting_for_reply").await;
        assert_eq!(waiting[0].0, "resolved", "{waiting:?}");
        let (desired, generation): (String, i64) =
            sqlx::query_as("SELECT desired_state, generation FROM threads.sandbox WHERE id = 'th-1'")
                .fetch_one(t.test.admin())
                .await
                .unwrap();
        assert_eq!((desired.as_str(), generation), ("suspended", 2));
        let grant = grants.latest_for_sandbox(&sys, "th-1").await.unwrap();
        assert!(grant.revoked_at.is_some(), "the grant is revoked at once");
        let gone = cp
            .get(&format!("{}?generation=2", paths::credentials("th-1")))
            .await;
        assert_eq!(gone.status, 410, "{}", gone.body);
        assert_eq!(problem_code(&gone), "grant_revoked");

        let polled: CommandsResponse = cp.ok("GET", paths::COMMANDS, None).await;
        let command = polled
            .commands
            .iter()
            .find(|c| c.sandbox == "th-1")
            .expect("the suspend is to be performed");
        assert_eq!(command.desired, SandboxDesiredState::Suspended);
        assert_eq!(command.generation, 2);
        assert!(command.binding.is_none());
        let live_before: i64 =
            scalar(&t, "SELECT count(*) FROM threads.pool_lease WHERE state <> 'released'").await;
        assert_eq!(live_before, 1, "the seat is held until the machine is detached");
        for r in [
            report(2, Transition::Detach, 1, SandboxState::Suspending),
            {
                let mut r = report(2, Transition::Detach, 1, SandboxState::SuspendedHot);
                r.dirty = Some(false);
                r
            },
        ] {
            let _: StateAck = cp.post_ok(&paths::state("th-1"), &r).await;
        }
        let live_after: i64 =
            scalar(&t, "SELECT count(*) FROM threads.pool_lease WHERE state <> 'released'").await;
        assert_eq!(live_after, 0, "released once the control plane reports the detach");
        // The old generation is stale now.
        let stale = cp
            .post(
                &paths::state("th-1"),
                &report(1, Transition::Observe, 9, SandboxState::Ready),
            )
            .await;
        assert_eq!(stale.status, 409);

        // ------------------------------------------------------------ 8. resume
        let res = tom.post("/api/v1/threads/TH-1:resume", &json!({})).await;
        assert_eq!(res.status, 200, "{}", res.body);
        assert_eq!(res.json()["status"], "resuming", "{}", res.body);
        let polled: CommandsResponse = cp.ok("GET", paths::COMMANDS, None).await;
        let command = polled.commands.iter().find(|c| c.sandbox == "th-1").unwrap();
        assert_eq!(command.desired, SandboxDesiredState::Running);
        assert_eq!(command.generation, 3);
        let binding = command.binding.as_ref().unwrap();
        assert!(binding.resume);
        assert_eq!(binding.session_id, session_id, "the same agent session");
        assert_eq!(binding.seat.as_ref().map(|s| s.fence), Some(2), "a new lease");
        let grant = grants.latest_for_sandbox(&sys, "th-1").await.unwrap();
        assert!(grant.revoked_at.is_none(), "a new grant");
        let resumed_creds: SandboxCredentials = cp
            .ok(
                "GET",
                &format!("{}?generation=3", paths::credentials("th-1")),
                None,
            )
            .await;
        assert_ne!(resumed_creds.agent.token.expose(), agent_token, "a new token");
        t.clock.advance(jiff::SignedDuration::from_secs(8));
        for r in [
            report(3, Transition::Attach, 1, SandboxState::Resuming),
            {
                let mut r = report(3, Transition::Attach, 2, SandboxState::Ready);
                r.machine = Some(machine(&t));
                r
            },
        ] {
            let _: StateAck = cp.post_ok(&paths::state("th-1"), &r).await;
        }
        let _: StepAck = cp
            .post_ok(
                &paths::steps("th-1"),
                &StepReport { epoch: None,
                    generation: 3,
                    steps: vec![step("start_agent", StepState::Done)],
                },
            )
            .await;
        feed.until("the resumed card", |f| f.system_card("resumed").is_some())
            .await;
        let card = feed.system_card("resumed").unwrap();
        assert_eq!(card["data"]["seconds"], 8, "{card}");
        let status: String =
            scalar(&t, "SELECT status FROM threads.thread WHERE number = 1").await;
        assert_eq!(status, "idle");

        // ------------------------------------------------------------ 9. finish
        let res = tom.post("/api/v1/threads/TH-1:finish", &json!({})).await;
        assert_eq!(res.status, 200, "{}", res.body);
        assert_eq!(res.json()["status"], "done", "{}", res.body);
        let (desired, generation): (String, i64) =
            sqlx::query_as("SELECT desired_state, generation FROM threads.sandbox WHERE id = 'th-1'")
                .fetch_one(t.test.admin())
                .await
                .unwrap();
        assert_eq!((desired.as_str(), generation), ("finished", 4));
        let grant = grants.latest_for_sandbox(&sys, "th-1").await.unwrap();
        assert!(grant.revoked_at.is_some(), "no live grant after finish");
        let live: i64 =
            scalar(&t, "SELECT count(*) FROM threads.pool_lease WHERE state <> 'released'").await;
        assert_eq!(live, 1, "the seat is held until the control plane detaches");
        let polled: CommandsResponse = cp.ok("GET", paths::COMMANDS, None).await;
        let command = polled.commands.iter().find(|c| c.sandbox == "th-1").unwrap();
        assert_eq!(command.desired, SandboxDesiredState::Finished);
        for r in [
            report(4, Transition::Detach, 1, SandboxState::Suspending),
            {
                let mut r = report(4, Transition::Snapshot, 1, SandboxState::SuspendedCold);
                r.snapshot_ref = Some("snap-th-1".to_owned());
                r.dirty = Some(false);
                r
            },
        ] {
            let ack: StateAck = cp.post_ok(&paths::state("th-1"), &r).await;
            assert_eq!(ack.desired, SandboxDesiredState::Finished, "finish is kept");
        }
        let live: i64 =
            scalar(&t, "SELECT count(*) FROM threads.pool_lease WHERE state <> 'released'").await;
        assert_eq!(live, 0, "released after the control plane's report");
        let (state, snapshot): (String, Option<String>) =
            sqlx::query_as("SELECT state, snapshot_ref FROM threads.sandbox WHERE id = 'th-1'")
                .fetch_one(t.test.admin())
                .await
                .unwrap();
        assert_eq!(state, "suspended_cold");
        assert_eq!(snapshot.as_deref(), Some("snap-th-1"), "the snapshot is kept");
        let status: String =
            scalar(&t, "SELECT status FROM threads.thread WHERE number = 1").await;
        assert_eq!(status, "done");

        // ---------------------------------------------- the events and the Inbox
        drain_events(&t).await;
        let types: Vec<String> = sqlx::query_scalar(
            "SELECT type FROM events.outbox WHERE module = 'threads' ORDER BY id",
        )
        .fetch_all(t.test.admin())
        .await
        .unwrap();
        assert_in_order(
            &types,
            &[
                "threads.thread.created",
                "threads.lease.acquired",
                "threads.thread.provisioned",
                "threads.message.posted",
                "threads.approval.requested",
                "threads.approval.resolved",
                "threads.pr.linked",
                "threads.thread.suspended",
                "threads.lease.released",
                "threads.lease.acquired",
                "threads.thread.resumed",
                "threads.thread.finished",
                "threads.lease.released",
            ],
        );
        for kind in ["threads.thread.failed", "threads.thread.contained"] {
            assert!(!types.iter().any(|x| x == kind), "{kind} must not occur: {types:?}");
        }
        // TC2: the approval events reach `collection:threads` too, so the list updates live.
        feed.until("the approval events on the threads collection", |f| {
            ["threads.approval.requested", "threads.approval.resolved"]
                .iter()
                .all(|e| f.collection.iter().any(|c| c == e))
        })
        .await;
        let approvals = inbox("threads.approval_requested").await;
        assert!(approvals.iter().all(|(s, _)| s == "resolved"), "{approvals:?}");
        let open: i64 = scalar(
            &t,
            "SELECT count(*) FROM shell.inbox_item WHERE type_id LIKE 'threads.%' AND state = 'open'",
        )
        .await;
        assert_eq!(open, 0, "everything the thread raised is resolved");
    }))
    .await;
}
