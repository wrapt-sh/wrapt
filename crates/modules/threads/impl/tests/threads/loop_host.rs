//! The Loops host on Threads (AG6d plan D1, D8, D9, D10, D11, D15; G3): `LoopRunHost` over
//! loop-run threads, the report of every ending to Loops and the job that carries it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_events::Event;
use wrapt_loops_api::{
    CreateLoop, EffectiveAccess, FreezeLoops, FreezeResult, HostError, ListLoops, ListRuns, Loop,
    LoopAgent, LoopDetail, LoopPage, LoopRunHost, LoopRunRequest, LoopVersion, LoopsError,
    LoopsService, PauseLoop, PreviewSchedule, PublishLoop, ReportRun, ReviewItem, Run, RunDetail,
    RunLogEntry, RunLoop, RunMode, RunPage, SandboxOutcome, SaveDraft, TemplateInfo, TriggerKind,
    UpdateLoop, VersionSummary,
};
use wrapt_threads::grants;
use wrapt_threads::kill;
use wrapt_threads::sandbox;
use wrapt_threads::{LateThreads, LoopsLink};
use wrapt_threads_api::internal::{
    MachineInfo, ReportError, ReportErrorClass, StateReport, StepItem, StepReport, Transition,
};
use wrapt_threads_api::{FinishThread, SandboxState, StepState};

use super::stream::{batch, ev};
use super::support::*;

const RUN: &str = "L-6/run-42";
const REPORT_KIND: &str = "threads.loop_run.report";

// ---- a recording Loops --------------------------------------------------------------------

/// A `LoopsService` that records `sandbox_finished` and answers from a script (then `Ok`).
#[derive(Default)]
struct RecordingLoops {
    calls: Mutex<Vec<(String, SandboxOutcome)>>,
    script: Mutex<VecDeque<Result<(), LoopsError>>>,
}

impl RecordingLoops {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    fn answer(&self, results: Vec<Result<(), LoopsError>>) {
        *self.script.lock().unwrap() = results.into();
    }
    fn calls(&self) -> Vec<(String, SandboxOutcome)> {
        self.calls.lock().unwrap().clone()
    }
}

macro_rules! unused {
    () => {
        unimplemented!("not used by the Threads host")
    };
}

#[async_trait]
impl LoopsService for RecordingLoops {
    async fn create(&self, _: &Ctx, _: CreateLoop) -> Result<LoopDetail, LoopsError> {
        unused!()
    }
    async fn create_with_key(
        &self,
        _: &Ctx,
        _: &str,
        _: CreateLoop,
    ) -> Result<LoopDetail, LoopsError> {
        unused!()
    }
    async fn get(&self, _: &Ctx, _: &str) -> Result<LoopDetail, LoopsError> {
        unused!()
    }
    async fn list(&self, _: &Ctx, _: ListLoops) -> Result<LoopPage, LoopsError> {
        unused!()
    }
    async fn update(
        &self,
        _: &Ctx,
        _: &str,
        _: UpdateLoop,
        _: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        unused!()
    }
    async fn save_draft(
        &self,
        _: &Ctx,
        _: &str,
        _: SaveDraft,
        _: Option<Version>,
    ) -> Result<LoopVersion, LoopsError> {
        unused!()
    }
    async fn list_versions(&self, _: &Ctx, _: &str) -> Result<Vec<VersionSummary>, LoopsError> {
        unused!()
    }
    async fn get_version(&self, _: &Ctx, _: &str, _: u32) -> Result<LoopVersion, LoopsError> {
        unused!()
    }
    async fn effective_access(&self, _: &Ctx, _: &str) -> Result<EffectiveAccess, LoopsError> {
        unused!()
    }
    async fn publish(
        &self,
        _: &Ctx,
        _: &str,
        _: PublishLoop,
        _: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        unused!()
    }
    async fn pause(
        &self,
        _: &Ctx,
        _: &str,
        _: PauseLoop,
        _: Option<Version>,
    ) -> Result<Loop, LoopsError> {
        unused!()
    }
    async fn resume(&self, _: &Ctx, _: &str, _: Option<Version>) -> Result<Loop, LoopsError> {
        unused!()
    }
    async fn archive(&self, _: &Ctx, _: &str, _: Option<Version>) -> Result<Loop, LoopsError> {
        unused!()
    }
    async fn freeze_all(&self, _: &Ctx, _: FreezeLoops) -> Result<FreezeResult, LoopsError> {
        unused!()
    }
    async fn unfreeze_all(&self, _: &Ctx) -> Result<FreezeResult, LoopsError> {
        unused!()
    }
    async fn freeze_for_move(&self, _: &Ctx) -> Result<FreezeResult, LoopsError> {
        unused!()
    }
    async fn unfreeze_after_move(&self, _: &Ctx) -> Result<FreezeResult, LoopsError> {
        unused!()
    }
    async fn templates(&self, _: &Ctx) -> Result<Vec<TemplateInfo>, LoopsError> {
        unused!()
    }
    async fn preview_schedule(
        &self,
        _: &Ctx,
        _: PreviewSchedule,
    ) -> Result<Vec<Timestamp>, LoopsError> {
        unused!()
    }
    async fn list_reviews(&self, _: &Ctx, _: &str) -> Result<Vec<ReviewItem>, LoopsError> {
        unused!()
    }
    async fn run(&self, _: &Ctx, _: &str, _: RunLoop) -> Result<Run, LoopsError> {
        unused!()
    }
    async fn run_with_key(&self, _: &Ctx, _: &str, _: &str, _: RunLoop) -> Result<Run, LoopsError> {
        unused!()
    }
    async fn cancel_run(&self, _: &Ctx, _: &str, _: i64) -> Result<Run, LoopsError> {
        unused!()
    }
    async fn list_runs(&self, _: &Ctx, _: &str, _: ListRuns) -> Result<RunPage, LoopsError> {
        unused!()
    }
    async fn get_run(&self, _: &Ctx, _: &str, _: i64) -> Result<RunDetail, LoopsError> {
        unused!()
    }
    async fn run_events(
        &self,
        _: &Ctx,
        _: &str,
        _: i64,
        _: Option<i64>,
        _: Option<u32>,
    ) -> Result<Vec<RunLogEntry>, LoopsError> {
        unused!()
    }
    async fn report_run(&self, _: &Ctx, _: &str, _: ReportRun) -> Result<(), LoopsError> {
        unused!()
    }
    async fn sandbox_finished(
        &self,
        _: &Ctx,
        run_ref: &str,
        outcome: SandboxOutcome,
    ) -> Result<(), LoopsError> {
        self.calls
            .lock()
            .unwrap()
            .push((run_ref.to_owned(), outcome));
        self.script.lock().unwrap().pop_front().unwrap_or(Ok(()))
    }
}

// ---- helpers ------------------------------------------------------------------------------

fn request(run_ref: &str) -> LoopRunRequest {
    LoopRunRequest {
        run_ref: run_ref.to_owned(),
        loop_key: "L-6".to_owned(),
        run_number: 42,
        version: 3,
        mode: RunMode::Normal,
        owner: user(1),
        project: None,
        agent: LoopAgent::Claude,
        model: None,
        effort: Some("high".to_owned()),
        instructions: "Triage the open bugs.".to_owned(),
        inputs: json!({"project": "shop"}),
        machine: json!({"size": "8x32", "repos": [{"repo": "acme/app", "base_branch": "main"}]}),
        skills: vec!["triage".to_owned()],
        scopes: vec!["tasks:read".to_owned(), "tasks:write".to_owned()],
        toolsets: vec!["core".to_owned(), "tasks".to_owned()],
        data_classes: Vec::new(),
        integrations: vec!["github".to_owned()],
        allowed_tools: vec![
            "toolset:core".to_owned(),
            "tool:loops.report_run".to_owned(),
        ],
        policies: json!({"tasks:write": {"mode": "direct"}}),
        trigger_kind: TriggerKind::Manual,
        trigger_key: "manual:1".to_owned(),
        last_successful_run_at: None,
        deadline_at: "2026-10-26T12:00:00Z".parse().unwrap(),
    }
}

fn host(fx: &Fx) -> Arc<dyn LoopRunHost> {
    wrapt_threads::loop_run_host(fx.deps.clone())
}

/// Starts the run's thread through the host and issues its grant.
async fn started(fx: &Fx, run_ref: &str) -> String {
    let run = host(fx)
        .start(&fx.system_cx(), request(run_ref))
        .await
        .unwrap();
    grants::settle(&fx.deps).await.unwrap();
    run.thread_ref
}

async fn status_of(fx: &Fx, key: &str) -> String {
    fx.scalar(
        "SELECT status FROM threads.thread WHERE number = $1::bigint",
        &number_of(key).to_string(),
    )
    .await
}

/// The driver of `TH-1` is up (generation 1).
async fn driver_up(fx: &Fx) {
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
}

/// `(args)` of every report job, oldest first.
async fn reports(fx: &Fx) -> Vec<Value> {
    sqlx::query_scalar("SELECT args FROM jobs.job WHERE kind = $1 ORDER BY created_at, id")
        .bind(REPORT_KIND)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

/// The single outcome reported for the thread, with its run.
pub(super) async fn one_report(fx: &Fx) -> (String, Value) {
    let all = reports(fx).await;
    assert_eq!(all.len(), 1, "exactly one report job: {all:?}");
    (
        all[0]["run_ref"].as_str().unwrap().to_owned(),
        all[0]["outcome"].clone(),
    )
}

async fn thread_id(fx: &Fx, n: i64) -> uuid::Uuid {
    sqlx::query_scalar("SELECT id FROM threads.thread WHERE number = $1")
        .bind(n)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

fn fixture(event_type: &str, payload: &Value) -> Event {
    serde_json::from_value(json!({
        "id": uuid::Uuid::now_v7(), "type": event_type, "schema_version": 1,
        "occurred_at": "2026-10-25T12:00:00Z",
        "actor": {"type":"system","user_id":"00000000-0000-7000-8000-000000000001","component":"identity"},
        "subject": {"ref":"USR-1","id":"019a0000-0000-7000-8000-000000000007","version":1},
        "payload": payload, "facets": null, "causation_id": null,
        "correlation_id": "019a0000-0000-7000-8000-000000000003", "client_key": null,
        "traceparent": null,
        "acl": {"visibility":"org","principals":[],"data_class":null}, "feed_seq": 0
    }))
    .unwrap()
}

// ---- start (D1, D2, D11) ------------------------------------------------------------------

#[tokio::test]
async fn start_maps_the_request_onto_a_loop_run_thread() {
    let fx = Fx::new().await;
    let run = host(&fx)
        .start(&fx.system_cx(), request(RUN))
        .await
        .unwrap();
    assert_eq!(run.thread_ref, "TH-1");
    use sqlx::Row;
    let row = sqlx::query(
        "SELECT kind, agent, loop_run_ref, size, owner_id, loop_run FROM threads.thread WHERE number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("kind"), "loop_run");
    assert_eq!(row.get::<String, _>("agent"), "claude");
    assert_eq!(row.get::<String, _>("loop_run_ref"), RUN);
    assert_eq!(row.get::<String, _>("size"), "8x32");
    assert_eq!(row.get::<uuid::Uuid, _>("owner_id"), user(1).as_uuid());
    let access: Value = row.get("loop_run");
    assert_eq!(access["scopes"], json!(["tasks:read", "tasks:write"]));
    assert_eq!(access["toolsets"], json!(["core", "tasks"]));
    assert_eq!(access["data_classes"], json!([]));
    assert_eq!(access["integrations"], json!(["github"]));
    assert_eq!(
        access["tools"],
        json!(["toolset:core", "tool:loops.report_run"])
    );
    assert_eq!(access["skills"], json!(["triage"]));
    assert_eq!(
        access["policies"],
        json!({"tasks:write": {"mode": "direct"}})
    );
    assert_eq!(access["version"], 3);
    assert_eq!(access["mode"], "normal");
    assert!(
        access["deadline_at"]
            .as_str()
            .unwrap()
            .starts_with("2026-10-26T12:00:00")
    );
    let repo: String = sqlx::query_scalar("SELECT repo FROM threads.thread_repo")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(repo, "acme/app");

    // A test run says so.
    let mut test_run = request("L-6/run-43");
    test_run.mode = RunMode::Test;
    host(&fx).start(&fx.system_cx(), test_run).await.unwrap();
    let mode: String =
        sqlx::query_scalar("SELECT loop_run ->> 'mode' FROM threads.thread WHERE number = 2")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(mode, "test");
}

#[tokio::test]
async fn start_maps_codex_and_is_idempotent() {
    let fx = Fx::new().await;
    fx.set("threads.codex_enabled", json!(true)).await;
    let mut r = request(RUN);
    r.agent = LoopAgent::Codex;
    let first = host(&fx).start(&fx.system_cx(), r.clone()).await.unwrap();
    let again = host(&fx).start(&fx.system_cx(), r).await.unwrap();
    assert_eq!(first, again);
    assert_eq!(fx.thread_count().await, 1);
    let agent: String = sqlx::query_scalar("SELECT agent FROM threads.thread WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(agent, "codex");
}

#[tokio::test]
async fn start_refusals_map_to_host_errors() {
    let fx = Fx::new().await;
    let cx = fx.system_cx();
    // Rejected for good: an unknown repository, a caller that is not the system.
    let mut bad = request(RUN);
    bad.machine = json!({"repos": [{"repo": "acme/unknown"}]});
    assert_eq!(host(&fx).start(&cx, bad).await, Err(HostError::Rejected));
    assert_eq!(
        host(&fx).start(&fx.cx(member(1)), request(RUN)).await,
        Err(HostError::Rejected)
    );
    // Unavailable: Codex is off. It is on by default since AG6c's entry gate passed.
    fx.set("threads.codex_enabled", json!(false)).await;
    let mut codex = request(RUN);
    codex.agent = LoopAgent::Codex;
    assert_eq!(
        host(&fx).start(&cx, codex).await,
        Err(HostError::Unavailable)
    );
    // Unavailable: Threads is off for the owner.
    fx.gate(false).await;
    assert_eq!(
        host(&fx).start(&cx, request(RUN)).await,
        Err(HostError::Unavailable)
    );
    assert_eq!(fx.thread_count().await, 0);
    assert!(!HostError::Rejected.transient());
    assert!(!HostError::Unavailable.transient());
}

#[tokio::test]
async fn the_late_host_is_unavailable_until_threads_are_bound() {
    let fx = Fx::new().await;
    let late = LateThreads::new();
    let host = late.loop_run_host();
    assert!(!host.available());
    assert_eq!(
        host.start(&fx.system_cx(), request(RUN)).await,
        Err(HostError::Unavailable)
    );
    // Cleanup calls retry until Threads are wired.
    assert!(
        host.stop(&fx.system_cx(), "TH-1")
            .await
            .unwrap_err()
            .transient()
    );
    assert!(late.set(fx.deps.clone()));
    assert!(host.available());
    assert_eq!(
        host.start(&fx.system_cx(), request(RUN))
            .await
            .unwrap()
            .thread_ref,
        "TH-1"
    );
    // Off for everyone: not available.
    fx.gate(false).await;
    assert!(!host.available());
    fx.gate(true).await;
    assert!(host.available());
}

// ---- stop (D9, D15) -----------------------------------------------------------------------

#[tokio::test]
async fn stop_suspends_an_active_thread_releases_its_lease_and_reports_nothing() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "seat-of-user-1",
        wrapt_threads_api::BucketSharing::Personal,
        Some(1),
        1,
        pooling::TOKEN_A,
    )
    .await;
    let key = started(&fx, RUN).await;
    assert_eq!(status_of(&fx, &key).await, "provisioning");
    let grant = fx
        .deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), "th-1")
        .await
        .unwrap();
    assert!(grant.revoked_at.is_none());

    host(&fx).stop(&fx.system_cx(), &key).await.unwrap();
    assert_eq!(status_of(&fx, &key).await, "suspended");
    let leases = fx.leases_of(&key).await;
    assert_eq!(leases.len(), 1);
    assert_eq!(leases[0].0, "releasing");
    let grant = fx
        .deps
        .identity
        .agent_grants()
        .get(&fx.system_cx(), grant.id)
        .await
        .unwrap();
    assert!(grant.revoked_at.is_some(), "the run's grant is revoked");
    let reason: Value = sqlx::Row::get(&fx.events("threads.thread.suspended").await[0], "payload");
    assert_eq!(reason["reason"], "loop_run_ended");
    // Nothing is reported: Loops caused the ending.
    assert!(reports(&fx).await.is_empty());
    // Stopping again succeeds and changes nothing.
    host(&fx).stop(&fx.system_cx(), &key).await.unwrap();
    assert_eq!(fx.events("threads.thread.suspended").await.len(), 1);
}

#[tokio::test]
async fn stop_takes_a_queued_thread_out_of_the_queue_without_a_lease() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "seat-of-user-1",
        wrapt_threads_api::BucketSharing::Personal,
        Some(1),
        1,
        pooling::TOKEN_A,
    )
    .await;
    let first = started(&fx, "L-6/run-1").await;
    let queued = started(&fx, "L-6/run-2").await;
    assert_eq!(status_of(&fx, &first).await, "provisioning");
    assert_eq!(status_of(&fx, &queued).await, "queued");
    host(&fx).stop(&fx.system_cx(), &queued).await.unwrap();
    assert_eq!(status_of(&fx, &queued).await, "done");
    assert!(fx.leases_of(&queued).await.is_empty());
    assert!(reports(&fx).await.is_empty());
}

#[tokio::test]
async fn stop_of_an_unknown_or_ended_thread_succeeds() {
    let fx = Fx::new().await;
    let cx = fx.system_cx();
    host(&fx).stop(&cx, "TH-99").await.unwrap();
    host(&fx).stop(&cx, "not-a-key").await.unwrap();
    let key = started(&fx, RUN).await;
    fx.service
        .finish(
            &fx.cx(member(1)),
            &key,
            FinishThread {
                result: None,
                force: false,
            },
            None,
        )
        .await
        .unwrap();
    host(&fx).stop(&cx, &key).await.unwrap();
    assert_eq!(status_of(&fx, &key).await, "done");
}

#[tokio::test]
async fn stop_refuses_an_interactive_thread_and_a_caller_that_is_not_the_system() {
    let fx = Fx::new().await;
    let interactive = fx.start("a person's work").await;
    let key = started(&fx, RUN).await;
    assert_eq!(
        host(&fx)
            .stop(&fx.system_cx(), &interactive.summary.key)
            .await,
        Err(HostError::Rejected)
    );
    assert_ne!(
        status_of(&fx, &interactive.summary.key).await,
        "suspended",
        "a person's thread is left alone"
    );
    assert_eq!(
        host(&fx).stop(&fx.cx(member(1)), &key).await,
        Err(HostError::Rejected)
    );
    assert_ne!(status_of(&fx, &key).await, "suspended");
}

#[tokio::test]
async fn stop_run_stops_the_thread_of_that_run_and_succeeds_for_an_unknown_run() {
    let fx = Fx::new().await;
    let cx = fx.system_cx();
    host(&fx).stop_run(&cx, "L-6/run-404").await.unwrap();
    let key = started(&fx, RUN).await;
    let other = started(&fx, "L-6/run-43").await;
    host(&fx).stop_run(&cx, RUN).await.unwrap();
    assert_eq!(status_of(&fx, &key).await, "suspended");
    assert_ne!(status_of(&fx, &other).await, "suspended");
    assert!(reports(&fx).await.is_empty());
    host(&fx).stop_run(&cx, RUN).await.unwrap();
    assert_eq!(
        host(&fx).stop_run(&fx.cx(member(1)), "L-6/run-43").await,
        Err(HostError::Rejected)
    );
}

// ---- usage (D10) --------------------------------------------------------------------------

#[tokio::test]
async fn usage_is_the_machine_seconds_of_the_thread() {
    let fx = Fx::new().await;
    let key = started(&fx, RUN).await;
    let cx = fx.system_cx();
    assert_eq!(
        host(&fx).usage(&cx, &key).await.unwrap(),
        Some(json!({"sandbox_seconds": 0}))
    );
    sqlx::query("UPDATE threads.sandbox SET running_seconds = 30, running_since = $1")
        .bind(fx.now())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.advance(60);
    assert_eq!(
        host(&fx).usage(&cx, &key).await.unwrap(),
        Some(json!({"sandbox_seconds": 90}))
    );
    assert_eq!(host(&fx).usage(&cx, "TH-99").await.unwrap(), None);
    assert_eq!(
        host(&fx).usage(&fx.cx(member(1)), &key).await,
        Err(HostError::Rejected)
    );
}

#[tokio::test]
async fn usage_for_run_is_the_machine_seconds_of_the_runs_thread() {
    let fx = Fx::new().await;
    let _ = started(&fx, RUN).await;
    sqlx::query("UPDATE threads.sandbox SET running_seconds = 30, running_since = $1")
        .bind(fx.now())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.advance(60);
    let cx = fx.system_cx();
    assert_eq!(
        host(&fx).usage_for_run(&cx, RUN).await.unwrap(),
        Some(json!({"sandbox_seconds": 90}))
    );
    assert_eq!(
        host(&fx).usage_for_run(&cx, "L-9/run-99").await.unwrap(),
        None
    );
    assert_eq!(
        host(&fx).usage_for_run(&fx.cx(member(1)), RUN).await,
        Err(HostError::Rejected)
    );
}

// ---- endings (D8) -------------------------------------------------------------------------

/// A started run whose driver is up and whose machine has run for 90 seconds.
pub(super) async fn running(fx: &Fx) -> String {
    let key = started(fx, RUN).await;
    driver_up(fx).await;
    sqlx::query("UPDATE threads.sandbox SET running_seconds = 30, running_since = $1")
        .bind(fx.now())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.advance(60);
    key
}

#[tokio::test]
async fn a_turn_that_ends_done_reports_success_with_the_last_agent_message() {
    let fx = Fx::new().await;
    running(&fx).await;
    let long = "x".repeat(600);
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                ev("message.agent", json!({"text": "first"})),
                ev("message.agent", json!({"text": long})),
                ev("turn.completed", json!({"status": "done"})),
            ],
        ),
    )
    .await
    .unwrap();
    let (run, outcome) = one_report(&fx).await;
    assert_eq!(run, RUN);
    assert_eq!(outcome["succeeded"], true);
    assert_eq!(outcome["summary"].as_str().unwrap(), "x".repeat(500));
    assert_eq!(outcome["usage"], json!({"sandbox_seconds": 90}));
    assert!(outcome["error_class"].is_null());
}

/// A message stored after the `turn.completed` of the same batch is not the run's summary (plan F5:
/// the batched ingest runs reactions after all inserts, so the report bounds its read by `seq`).
#[tokio::test]
async fn a_turn_done_summary_is_the_last_agent_message_before_the_turn_ended() {
    let fx = Fx::new().await;
    running(&fx).await;
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                ev("message.agent", json!({"text": "first"})),
                ev("turn.completed", json!({"status": "done"})),
                ev("message.agent", json!({"text": "after"})),
            ],
        ),
    )
    .await
    .unwrap();
    let (_, outcome) = one_report(&fx).await;
    assert_eq!(outcome["succeeded"], true);
    assert_eq!(outcome["summary"], "first");
}

/// A subagent's message (it carries `parent`) is not the run's report (TC7).
#[tokio::test]
async fn a_subagents_message_after_the_main_agents_last_one_is_not_the_report() {
    let fx = Fx::new().await;
    running(&fx).await;
    let mut inner = ev("message.agent", json!({"text": "inner"}));
    inner.parent = Some("toolu_a".to_owned());
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(
            1,
            vec![
                ev("message.agent", json!({"text": "main"})),
                inner,
                ev("turn.completed", json!({"status": "done"})),
            ],
        ),
    )
    .await
    .unwrap();
    let (_, outcome) = one_report(&fx).await;
    assert_eq!(outcome["summary"], "main");
}

#[tokio::test]
async fn a_turn_that_ends_done_without_a_message_says_so() {
    let fx = Fx::new().await;
    running(&fx).await;
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![ev("turn.completed", json!({"status": "done"}))]),
    )
    .await
    .unwrap();
    let (_, outcome) = one_report(&fx).await;
    assert_eq!(outcome["succeeded"], true);
    assert_eq!(
        outcome["summary"],
        "The session finished its turn without a report."
    );
}

#[tokio::test]
async fn a_failed_or_interrupted_turn_reports_an_executor_error() {
    for (status, text) in [
        ("failed", "The agent's turn failed"),
        ("interrupted", "The agent's turn was interrupted"),
    ] {
        let fx = Fx::new().await;
        running(&fx).await;
        sandbox::ingest(
            &fx.deps,
            "th-1",
            &batch(1, vec![ev("turn.completed", json!({"status": status}))]),
        )
        .await
        .unwrap();
        let (_, outcome) = one_report(&fx).await;
        assert_eq!(outcome["succeeded"], false, "{status}");
        assert_eq!(outcome["error_class"], "executor_error", "{status}");
        assert!(
            outcome["error_message"].as_str().unwrap().contains(text),
            "{status}: {outcome}"
        );
        assert_eq!(outcome["usage"], json!({"sandbox_seconds": 90}));
    }
}

#[tokio::test]
async fn a_thread_that_fails_reports_the_failure_class() {
    let fx = Fx::new().await;
    running(&fx).await;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &StateReport {
            epoch: None,
            runner_user: None,
            generation: 1,
            transition: Transition::Claim,
            attempt: 1,
            state: SandboxState::Failed,
            machine: None::<MachineInfo>,
            workspace_ref: None,
            snapshot_ref: None,
            dirty: None,
            error: Some(ReportError {
                class: ReportErrorClass::Boot,
                retryable: false,
                detail: "the machine did not boot".to_owned(),
            }),
            unsupported: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(status_of(&fx, "TH-1").await, "failed");
    let (_, outcome) = one_report(&fx).await;
    assert_eq!(outcome["succeeded"], false);
    assert_eq!(outcome["error_class"], "executor_error");
    assert!(outcome["error_message"].as_str().unwrap().contains("boot"));
    // The thread's failure detail travels with the class.
    assert_eq!(
        outcome["error_message"],
        "The thread failed: boot. the machine did not boot"
    );
}

#[tokio::test]
async fn a_person_stopping_the_thread_reports_it_stopped() {
    let fx = Fx::new().await;
    running(&fx).await;
    fx.service
        .stop(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let (_, outcome) = one_report(&fx).await;
    assert_eq!(outcome["succeeded"], false);
    assert_eq!(outcome["error_class"], "executor_error");
    assert_eq!(outcome["error_message"], "The thread was stopped: stopped");
    assert_eq!(outcome["usage"], json!({"sandbox_seconds": 90}));
}

#[tokio::test]
async fn the_fleet_freeze_reports_the_thread_stopped_as_frozen() {
    let fx = Fx::new().await;
    running(&fx).await;
    let ev = fixture("identity.agents.frozen", &json!({"epoch": 2}));
    kill::handle(&fx.deps, kill::AGENTS_FROZEN_CONSUMER, &ev)
        .await
        .unwrap();
    let (_, outcome) = one_report(&fx).await;
    assert_eq!(outcome["error_class"], "executor_error");
    assert_eq!(outcome["error_message"], "The thread was stopped: frozen");
}

#[tokio::test]
async fn a_deactivated_owner_reports_permission_revoked() {
    let fx = Fx::new().await;
    running(&fx).await;
    let ev = fixture(
        "identity.user.deactivated",
        &json!({"user_id": user(1), "from": "active", "status": "deactivated", "by": user(4)}),
    );
    kill::handle(&fx.deps, kill::USER_DEACTIVATED_CONSUMER, &ev)
        .await
        .unwrap();
    let (_, outcome) = one_report(&fx).await;
    assert_eq!(outcome["succeeded"], false);
    assert_eq!(outcome["error_class"], "permission_revoked");
}

#[tokio::test]
async fn finishing_the_thread_before_the_run_reported_is_a_failure() {
    let fx = Fx::new().await;
    running(&fx).await;
    fx.service
        .finish(
            &fx.cx(member(1)),
            "TH-1",
            FinishThread {
                result: None,
                force: true,
            },
            None,
        )
        .await
        .unwrap();
    let (_, outcome) = one_report(&fx).await;
    assert_eq!(outcome["succeeded"], false);
    assert_eq!(outcome["error_class"], "executor_error");
    assert_eq!(
        outcome["error_message"],
        "The thread was finished before the run reported."
    );
}

#[tokio::test]
async fn two_endings_report_once_and_the_hosts_own_stop_is_not_an_ending() {
    let fx = Fx::new().await;
    running(&fx).await;
    fx.service
        .stop(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    fx.service
        .finish(
            &fx.cx(member(1)),
            "TH-1",
            FinishThread {
                result: None,
                force: true,
            },
            None,
        )
        .await
        .unwrap();
    let (_, outcome) = one_report(&fx).await;
    assert_eq!(outcome["error_message"], "The thread was stopped: stopped");
    let unique: Option<String> =
        sqlx::query_scalar("SELECT unique_key FROM jobs.job WHERE kind = $1")
            .bind(REPORT_KIND)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        unique,
        Some(format!(
            "threads.loop_run.report:{}",
            thread_id(&fx, 1).await
        ))
    );

    // The host's stop of another run, then the thread's turn ending: nothing to report as the
    // stop was Loops' own (and the thread is no longer live).
    started(&fx, "L-6/run-43").await;
    host(&fx).stop(&fx.system_cx(), "TH-2").await.unwrap();
    assert_eq!(reports(&fx).await.len(), 1);
}

#[tokio::test]
async fn an_interactive_thread_never_reports() {
    let fx = Fx::new().await;
    let t = fx.start("a person's work").await;
    fx.service
        .stop(&fx.cx(member(1)), &t.summary.key, None)
        .await
        .unwrap();
    assert!(reports(&fx).await.is_empty());
}

// ---- the report job (D8) ------------------------------------------------------------------

async fn stopped_by_person(fx: &Fx) {
    running(fx).await;
    fx.service
        .stop(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_report_job_calls_sandbox_finished_and_completes() {
    let fx = Fx::new().await;
    let loops = RecordingLoops::new();
    assert!(fx.deps.loops.bind(loops.clone()));
    stopped_by_person(&fx).await;
    fx.drain_jobs().await;
    let calls = loops.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, RUN);
    assert!(!calls[0].1.succeeded);
    assert_eq!(calls[0].1.usage, Some(json!({"sandbox_seconds": 90})));
    let state: String = sqlx::query_scalar("SELECT state FROM jobs.job WHERE kind = $1")
        .bind(REPORT_KIND)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "completed");
}

#[tokio::test]
async fn the_report_job_retries_while_loops_is_unbound() {
    let fx = Fx::new().await;
    stopped_by_person(&fx).await;
    // No clock: the drain stops at the first backoff.
    let report = wrapt_testkit::jobs::drain_until_idle(
        &fx.jobs,
        fx.test.db(),
        wrapt_testkit::jobs::DrainOptions::new(),
    )
    .await
    .unwrap();
    assert!(report.retried >= 1, "{report:?}");
    assert_eq!(report.completed, 0);
    let state: String = sqlx::query_scalar("SELECT state FROM jobs.job WHERE kind = $1")
        .bind(REPORT_KIND)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "retryable");

    let loops = RecordingLoops::new();
    assert!(fx.deps.loops.bind(loops.clone()));
    fx.drain_jobs().await;
    assert_eq!(loops.calls().len(), 1);
}

#[tokio::test]
async fn the_report_job_retries_a_transient_error_and_completes_on_ok_not_found_and_conflict() {
    // Transient errors retry, then succeed.
    let fx = Fx::new().await;
    let loops = RecordingLoops::new();
    assert!(fx.deps.loops.bind(loops.clone()));
    loops.answer(vec![
        Err(LoopsError::Unavailable),
        Err(LoopsError::Disabled),
        Ok(()),
    ]);
    stopped_by_person(&fx).await;
    fx.drain_jobs().await;
    assert_eq!(loops.calls().len(), 3);

    // NotFound and Conflict complete the job at once.
    for answer in [
        LoopsError::NotFound,
        LoopsError::Conflict("already finished".into()),
    ] {
        let fx = Fx::new().await;
        let loops = RecordingLoops::new();
        assert!(fx.deps.loops.bind(loops.clone()));
        loops.answer(vec![Err(answer.clone())]);
        stopped_by_person(&fx).await;
        fx.drain_jobs().await;
        assert_eq!(loops.calls().len(), 1, "{answer:?}");
        let state: String = sqlx::query_scalar("SELECT state FROM jobs.job WHERE kind = $1")
            .bind(REPORT_KIND)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(state, "completed", "{answer:?}");
    }
}

#[test]
fn the_job_has_its_kind() {
    assert_eq!(wrapt_threads::LOOP_RUN_REPORT_KIND, REPORT_KIND);
    let _ = LoopsLink::new();
}
