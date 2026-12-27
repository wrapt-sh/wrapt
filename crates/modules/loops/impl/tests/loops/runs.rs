//! The run engine: `loops.fire`, manual and test runs, admission and concurrency, `prepare`,
//! retries, the ways a run ends, the reconciler and the host cleanup (AG7 D1 to D5).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::AgentKind;
use wrapt_core::id::GrantId;
use wrapt_core::time::Clock;
use wrapt_jobs::JobDraft;
use wrapt_loops_api::{
    ConcurrencyDecl, ConcurrencyMode, ErrorClass, FreezeLoops, LoopDefinition, LoopsError,
    PauseLoop, RunLoop, RunMode, RunVersion, SaveDraft,
};
use wrapt_testkit::jobs::jobs_of_kind;

use super::support::fixture_body::Act;
use super::support::{Fx, admin, all_caps, cron, digest_def, guest, member, sandbox_def};
use wrapt_loops::Capabilities;

const MONDAY: &str = "2026-10-26T08:00:00Z";
/// A sleep inside the default ten-minute wall clock.
const SHORT: Duration = Duration::from_secs(300);
const NEXT_MONDAY: &str = "2026-11-02T08:00:00Z";

fn number(key: &str) -> i64 {
    key.trim_start_matches("L-").parse().unwrap()
}

/// A published weekly digest loop (the fixture body runs it), its schedule synced.
async fn digest(f: &Fx) -> String {
    digest_with(f, digest_def()).await
}

async fn digest_with(f: &Fx, def: LoopDefinition) -> String {
    let key = f.create("Fictional digest", def).await.loop_.key;
    f.publish(&key).await;
    f.drain().await;
    key
}

fn queue_def(mode: ConcurrencyMode, parallel: Option<u32>) -> LoopDefinition {
    LoopDefinition {
        concurrency: Some(ConcurrencyDecl { mode, parallel }),
        ..digest_def()
    }
}

/// Enqueues one `loops.fire` for the occurrence `at` of the loop's only trigger.
async fn fire_at(f: &Fx, key: &str, at: &str) {
    let (trigger, loop_id): (Uuid, Uuid) = sqlx::query_as(
        "SELECT t.id, l.id FROM loops.loop l
         JOIN loops.trigger t ON t.loop_version_id = l.current_version_id
         WHERE l.number = $1",
    )
    .bind(number(key))
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    fire_args(
        f,
        json!({"trigger_id": trigger, "loop_id": loop_id, "fire_at": at}),
    )
    .await;
}

async fn fire_args(f: &Fx, args: Value) {
    let mut tx = f.tx().await;
    f.jobs
        .enqueue(&mut tx, JobDraft::new("loops.fire", &args))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn reconcile(f: &Fx) {
    let mut tx = f.tx().await;
    f.jobs
        .enqueue(&mut tx, JobDraft::new("loops.reconcile_runs", &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

fn run_input(mode: RunMode, version: RunVersion) -> RunLoop {
    RunLoop { mode, version }
}

/// A normal manual run by the owner.
async fn run_now(f: &Fx, key: &str) -> wrapt_loops_api::Run {
    f.service
        .run(
            &f.cx(member(1)),
            key,
            run_input(RunMode::Normal, RunVersion::Current),
        )
        .await
        .unwrap()
}

async fn col(f: &Fx, key: &str, n: i64, column: &str) -> Value {
    let sql = format!(
        "SELECT to_jsonb(r.{column}) FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id
         WHERE l.number = $1 AND r.number = $2"
    );
    sqlx::query_scalar::<_, Option<Value>>(sqlx::AssertSqlSafe(sql))
        .bind(number(key))
        .bind(n)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
        .unwrap_or(Value::Null)
}

async fn status(f: &Fx, key: &str, n: i64) -> String {
    col(f, key, n, "status").await.as_str().unwrap().to_owned()
}

async fn run_count(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM loops.run")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn system(f: &Fx) -> Ctx {
    Ctx::system("loops.tests", f.clock.clone())
}

async fn grant_of(f: &Fx, key: &str, n: i64) -> wrapt_identity::AgentGrant {
    let id: Uuid = serde_json::from_value(col(f, key, n, "grant_id").await).unwrap();
    f.deps
        .identity
        .agent_grants()
        .get(&system(f), GrantId::from_uuid(id))
        .await
        .unwrap()
}

fn after(f: &Fx, secs: i64) {
    f.clock.advance(jiff::SignedDuration::from_secs(secs));
}

// ----- loops.fire -----------------------------------------------------------------------------

#[tokio::test]
async fn a_fire_makes_one_run_per_occurrence_and_a_duplicate_makes_none() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(run_count(&f).await, 1);
    fire_at(&f, &key, NEXT_MONDAY).await;
    f.drain().await;
    assert_eq!(run_count(&f).await, 2);
    for n in [1, 2] {
        assert_eq!(status(&f, &key, n).await, "succeeded");
        assert_eq!(col(&f, &key, n, "trigger_kind").await, "cron");
        assert_eq!(col(&f, &key, n, "mode").await, "normal");
    }
    assert_eq!(col(&f, &key, 1, "trigger_key").await, MONDAY);
    assert_eq!(col(&f, &key, 2, "trigger_key").await, NEXT_MONDAY);
    assert_eq!(f.loop_col(&key, "last_run_status").await, "succeeded");
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 0);
    assert_eq!(f.script.call_count(), 2);
}

#[tokio::test]
async fn a_paused_or_archived_loop_a_stale_trigger_and_the_switch_fire_nothing() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    let me = f.cx(member(1));
    f.service
        .pause(
            &me,
            &key,
            PauseLoop {
                reason: "Hold".into(),
                cancel_running: false,
            },
            None,
        )
        .await
        .unwrap();
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(run_count(&f).await, 0, "paused");
    f.service.resume(&me, &key, None).await.unwrap();
    // A trigger that is not on the published version.
    fire_args(
        &f,
        json!({"trigger_id": Uuid::now_v7(), "loop_id": f.loop_col(&key, "id").await, "fire_at": MONDAY}),
    )
    .await;
    f.drain().await;
    assert_eq!(run_count(&f).await, 0, "stale trigger");
    f.gate(false).await;
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(run_count(&f).await, 0, "switched off");
    f.gate(true).await;
    f.service.archive(&me, &key, None).await.unwrap();
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(run_count(&f).await, 0, "archived");
    assert_eq!(f.script.call_count(), 0);
}

#[tokio::test]
async fn run_events_are_emitted_with_the_run_ref_as_subject() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    for kind in [
        "loops.run.queued",
        "loops.run.started",
        "loops.run.succeeded",
    ] {
        let rows = f.events_of(kind).await;
        assert_eq!(rows.len(), 1, "{kind}");
        assert_eq!(rows[0].get::<String, _>("subject_ref"), "L-1/run-1");
        let payload: Value = rows[0].get("payload");
        assert_eq!(payload["run_ref"], "L-1/run-1");
        assert_eq!(payload["loop_key"], "L-1");
        assert_eq!(payload["mode"], "normal");
        let facets: Value = rows[0].get("facets");
        assert_eq!(facets["loop"], "L-1");
    }
    let done: Value = f.events_of("loops.run.succeeded").await[0].get("payload");
    assert_eq!(done["status"], "succeeded");
    assert!(done["finished_at"].is_string());
    // The run is also a child of the loop in the graph, with the chip showing its status.
    let chip: Option<String> = sqlx::query_scalar(
        "SELECT chip_state FROM graph.entity WHERE child_kind = 'run' AND child_number = 1",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(chip.as_deref(), Some("succeeded"));
}

// ----- manual and test runs --------------------------------------------------------------------

#[tokio::test]
async fn a_manual_run_while_paused_is_for_the_owner_and_an_admin_only() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    let me = f.cx(member(1));
    f.service
        .pause(
            &me,
            &key,
            PauseLoop {
                reason: "Hold".into(),
                cancel_running: false,
            },
            None,
        )
        .await
        .unwrap();
    let normal = run_input(RunMode::Normal, RunVersion::Current);
    assert_eq!(
        f.service
            .run(&f.cx(member(2)), &key, normal.clone())
            .await
            .unwrap_err(),
        LoopsError::NotOwner
    );
    let run = f.service.run(&me, &key, normal.clone()).await.unwrap();
    assert_eq!(run.trigger_kind, wrapt_loops_api::TriggerKind::Manual);
    assert!(run.trigger_key.starts_with("manual:"));
    assert_eq!(run.number, 1);
    f.drain().await;
    f.service
        .run(&f.admin_cx(), &key, normal.clone())
        .await
        .unwrap();
    f.drain().await;
    // The pause does not stop a manual run (LOOP-FR-11); a cron run of the same loop would.
    assert_eq!(status(&f, &key, 1).await, "succeeded");
    assert_eq!(status(&f, &key, 2).await, "succeeded");
    assert_eq!(f.loop_col(&key, "status").await, "paused");
}

#[tokio::test]
async fn the_loop_is_checked_before_anything_else_and_archived_or_unpublished_loops_do_not_run() {
    let f = Fx::new().await;
    let normal = run_input(RunMode::Normal, RunVersion::Current);
    // 404 for a loop that does not exist and for one the caller cannot read.
    assert_eq!(
        f.service
            .run(&f.cx(member(1)), "L-99", normal.clone())
            .await
            .unwrap_err(),
        LoopsError::NotFound
    );
    let draft_only = f.create("Fictional", digest_def()).await.loop_.key;
    assert_eq!(
        f.service
            .run(&f.cx(guest(3)), &draft_only, normal.clone())
            .await
            .unwrap_err(),
        LoopsError::NotFound
    );
    assert!(matches!(
        f.service
            .run(&f.cx(member(1)), &draft_only, normal.clone())
            .await
            .unwrap_err(),
        LoopsError::LoopNotActive(_)
    ));
    // A test run of the published version of a loop that was never published has nothing to run.
    assert!(matches!(
        f.service
            .run(
                &f.cx(member(1)),
                &draft_only,
                run_input(RunMode::Test, RunVersion::Current)
            )
            .await
            .unwrap_err(),
        LoopsError::Conflict(_)
    ));
    // The draft is for test runs.
    assert!(matches!(
        f.service
            .run(
                &f.cx(member(1)),
                &draft_only,
                run_input(RunMode::Normal, RunVersion::Draft)
            )
            .await
            .unwrap_err(),
        LoopsError::LoopNotActive(_) | LoopsError::Invalid(_)
    ));
    let key = digest(&f).await;
    f.service
        .archive(&f.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert!(matches!(
        f.service
            .run(&f.cx(member(1)), &key, normal)
            .await
            .unwrap_err(),
        LoopsError::LoopNotActive(_)
    ));
    assert_eq!(run_count(&f).await, 0);
}

#[tokio::test]
async fn a_test_run_of_the_draft_ends_test_and_leaves_the_loops_figures_alone() {
    let f = Fx::new().await;
    // Never published: the draft is all there is, and any caller who may write the loop tests it.
    let key = f.create("Fictional", digest_def()).await.loop_.key;
    let run = f
        .service
        .run(
            &f.cx(member(2)),
            &key,
            run_input(RunMode::Test, RunVersion::Draft),
        )
        .await
        .unwrap();
    assert_eq!(run.mode, RunMode::Test);
    assert_eq!(run.version, 1);
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "test");
    assert_eq!(f.events_of("loops.run.succeeded").await.len(), 1);
    let payload: Value = f.events_of("loops.run.succeeded").await[0].get("payload");
    assert_eq!(payload["mode"], "test");
    assert_eq!(payload["status"], "test");
    assert_eq!(f.loop_col(&key, "last_run_status").await, Value::Null);
    assert_eq!(f.loop_col(&key, "status").await, "draft");

    // Saving the draft again keeps the tested version as history instead of failing the pin.
    f.service
        .save_draft(
            &f.cx(member(1)),
            &key,
            SaveDraft {
                definition: digest_def(),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    let versions = f
        .service
        .list_versions(&f.cx(member(1)), &key)
        .await
        .unwrap();
    assert_eq!(versions.len(), 2);
    let states: Vec<_> = versions.iter().map(|v| (v.version, v.state)).collect();
    assert_eq!(
        states,
        [
            (2, wrapt_loops_api::VersionState::Draft),
            (1, wrapt_loops_api::VersionState::Superseded)
        ]
    );
    let tested = f.service.get_run(&f.cx(member(1)), &key, 1).await.unwrap();
    assert_eq!(tested.run.version, 1);
}

#[tokio::test]
async fn a_class_that_cannot_run_here_is_refused_for_a_test_run() {
    let f = Fx::with_caps(Capabilities {
        sandbox_host: false,
        ..all_caps()
    })
    .await;
    let key = f.create("Fictional", sandbox_def("Work.")).await.loop_.key;
    let error = f
        .service
        .run(
            &f.cx(member(1)),
            &key,
            run_input(RunMode::Test, RunVersion::Draft),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, LoopsError::ClassUnavailable(_)),
        "{error:?}"
    );
    assert_eq!(run_count(&f).await, 0);
}

#[tokio::test]
async fn the_agents_of_a_loop_run_cannot_start_runs_and_a_thread_agent_may_test() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    let by_run = f.agent_cx(1, AgentKind::LoopRun);
    for mode in [RunMode::Normal, RunMode::Test] {
        assert_eq!(
            f.service
                .run(&by_run, &key, run_input(mode, RunVersion::Current))
                .await
                .unwrap_err(),
            LoopsError::Forbidden
        );
    }
    let by_thread = f.agent_cx(2, AgentKind::Thread);
    let run = f
        .service
        .run(
            &by_thread,
            &key,
            run_input(RunMode::Test, RunVersion::Current),
        )
        .await
        .unwrap();
    assert_eq!(run.mode, RunMode::Test);
    let requested: Option<Uuid> = sqlx::query_scalar("SELECT requested_by FROM loops.run")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(requested, Some(super::support::user(2).as_uuid()));
}

// ----- admission and concurrency ----------------------------------------------------------------

#[tokio::test]
async fn skip_if_running_records_a_skipped_run() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Sleep(SHORT)]);
    fire_at(&f, &key, MONDAY).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
    fire_at(&f, &key, NEXT_MONDAY).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, 2).await, "skipped");
    assert_eq!(col(&f, &key, 2, "skip_reason").await, "skip_if_running");
    assert_eq!(col(&f, &key, 2, "workflow_run_id").await, Value::Null);
    assert_eq!(f.events_of("loops.run.skipped").await.len(), 1);
    // A skipped run is not a result of the loop.
    assert_eq!(f.loop_col(&key, "last_run_status").await, Value::Null);
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "succeeded");
    assert_eq!(f.loop_col(&key, "last_run_status").await, "succeeded");
    assert_eq!(f.script.call_count(), 2, "the skipped run never executed");
}

#[tokio::test]
async fn queue_starts_the_waiting_runs_one_at_a_time_in_order() {
    let f = Fx::new().await;
    let key = digest_with(&f, queue_def(ConcurrencyMode::Queue, None)).await;
    f.script.then([Act::Sleep(SHORT)]);
    for _ in 0..3 {
        run_now(&f, &key).await;
    }
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
    for n in [2, 3] {
        assert_eq!(status(&f, &key, n).await, "queued");
        assert_eq!(col(&f, &key, n, "workflow_run_id").await, Value::Null);
    }
    f.drain().await;
    for n in [1, 2, 3] {
        assert_eq!(status(&f, &key, n).await, "succeeded");
    }
    let starts: Vec<Value> = {
        let mut out = Vec::new();
        for n in [1, 2, 3] {
            out.push(col(&f, &key, n, "started_at").await);
        }
        out
    };
    let finished_first = col(&f, &key, 1, "finished_at").await;
    assert!(starts[1].as_str() >= finished_first.as_str());
    assert!(starts[2].as_str() >= starts[1].as_str());
    assert_eq!(f.script.call_count(), 4, "run 1 slept once");
}

#[tokio::test]
async fn a_full_queue_skips_the_next_run() {
    let f = Fx::new().await;
    let key = digest_with(&f, queue_def(ConcurrencyMode::Queue, None)).await;
    f.script.always(Act::Sleep(SHORT));
    // One holds the slot, fifty wait, the next one is skipped.
    for _ in 0..51 {
        let run = run_now(&f, &key).await;
        assert_eq!(run.status, wrapt_loops_api::RunStatus::Queued);
    }
    let over = run_now(&f, &key).await;
    assert_eq!(over.status, wrapt_loops_api::RunStatus::Skipped);
    assert_eq!(over.skip_reason.as_deref(), Some("queue_full"));
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM loops.run WHERE status = 'queued' AND workflow_run_id IS NULL",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(waiting, 50);
}

#[tokio::test]
async fn parallel_runs_up_to_the_limit_and_queues_the_rest() {
    let f = Fx::new().await;
    let key = digest_with(&f, queue_def(ConcurrencyMode::Parallel, Some(2))).await;
    f.script.then([Act::Sleep(SHORT), Act::Sleep(SHORT)]);
    for _ in 0..3 {
        run_now(&f, &key).await;
    }
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
    assert_eq!(status(&f, &key, 2).await, "running");
    assert_eq!(status(&f, &key, 3).await, "queued");
    f.drain().await;
    for n in [1, 2, 3] {
        assert_eq!(status(&f, &key, n).await, "succeeded");
    }
}

#[tokio::test]
async fn test_runs_do_not_wait_for_normal_runs() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Sleep(SHORT)]);
    run_now(&f, &key).await;
    f.drain_now().await;
    let test = f
        .service
        .run(
            &f.cx(member(1)),
            &key,
            run_input(RunMode::Test, RunVersion::Current),
        )
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(status(&f, &key, test.number).await, "test");
    assert_eq!(status(&f, &key, 1).await, "running");
}

// ----- prepare -----------------------------------------------------------------------------------

/// Makes the owner a guest, who holds nothing of what the digest declares.
async fn demote_owner(f: &Fx) {
    sqlx::query(r#"UPDATE identity."user" SET role = 'guest' WHERE id = $1"#)
        .bind(super::support::user(1).as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn an_owner_who_lost_access_pauses_the_loop_and_fails_the_run() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    demote_owner(&f).await;
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "failed");
    assert_eq!(col(&f, &key, 1, "error_class").await, "permission_revoked");
    let message = col(&f, &key, 1, "error_message").await;
    assert!(
        message
            .as_str()
            .unwrap()
            .starts_with("The owner lost access to"),
        "{message}"
    );
    assert_eq!(
        col(&f, &key, 1, "grant_id").await,
        Value::Null,
        "no grant was issued"
    );
    assert_eq!(f.script.call_count(), 0);
    assert_eq!(f.loop_col(&key, "status").await, "paused");
    assert_eq!(f.loop_col(&key, "paused_cause").await, "permission_revoked");
    let reason = f.loop_col(&key, "paused_reason").await;
    assert!(
        reason
            .as_str()
            .unwrap()
            .starts_with("The owner lost access to")
    );
    let paused = f.events_of("loops.loop.paused").await;
    assert_eq!(paused.len(), 1);
    assert_eq!(
        paused[0].get::<Value, _>("payload")["cause"],
        "permission_revoked"
    );
    let failed: Value = f.events_of("loops.run.failed").await[0].get("payload");
    assert_eq!(failed["error_class"], "permission_revoked");
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 1);
    // The pause removed the schedule.
    f.drain().await;
    assert!(f.schedules(&key).await.is_empty());
}

#[tokio::test]
async fn the_grant_carries_the_declared_access_and_is_revoked_when_the_run_ends() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Sleep(SHORT)]);
    run_now(&f, &key).await;
    f.drain_now().await;
    let grant = grant_of(&f, &key, 1).await;
    assert_eq!(grant.binding, wrapt_identity::Binding::Worker);
    assert_eq!(grant.sandbox_id, None);
    assert_eq!(grant.subject.to_string(), "L-1/run-1");
    assert_eq!(grant.on_behalf_of, super::support::user(1));
    let scopes: Vec<String> = grant.scopes.iter().map(ToString::to_string).collect();
    assert_eq!(
        scopes,
        [
            "ab:read",
            "campaigns:read",
            "crm:read",
            "meetings:read",
            "notes:write",
            "product:read",
            "revenue:read",
            "review:write",
            "tasks:read",
            "threads:read",
            "web:read"
        ]
    );
    assert_eq!(
        grant.toolsets,
        [
            "ab",
            "campaigns",
            "core",
            "crm",
            "loops-write",
            "meetings",
            "notes",
            "notes-write",
            "product",
            "revenue",
            "tasks",
            "threads",
            "web"
        ]
    );
    assert_eq!(
        grant.policies,
        json!({"notes:write": {"mode": "direct"}, "*": {"mode": "deny"}})
    );
    assert!(grant.revoked_at.is_none());
    let deadline: Value = col(&f, &key, 1, "deadline_at").await;
    let deadline: wrapt_core::time::Timestamp = serde_json::from_value(deadline).unwrap();
    assert_eq!(
        grant.expires_at.as_jiff(),
        deadline.as_jiff() + jiff::SignedDuration::from_secs(600)
    );
    assert_eq!(
        col(&f, &key, 1, "content_acl").await,
        json!([super::support::user(1).as_uuid()])
    );
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "succeeded");
    let grant = grant_of(&f, &key, 1).await;
    assert!(grant.revoked_at.is_some());
}

#[tokio::test]
async fn a_test_runs_grant_only_records() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Sleep(SHORT)]);
    f.service
        .run(
            &f.cx(member(1)),
            &key,
            run_input(RunMode::Test, RunVersion::Current),
        )
        .await
        .unwrap();
    f.drain_now().await;
    let grant = grant_of(&f, &key, 1).await;
    assert_eq!(grant.policies, json!({"*": {"mode": "record_only"}}));
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "test");
    assert!(grant_of(&f, &key, 1).await.revoked_at.is_some());
}

#[tokio::test]
async fn a_precondition_that_is_false_skips_the_run_and_revokes_the_grant() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.set_precondition(false);
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "skipped");
    assert_eq!(col(&f, &key, 1, "skip_reason").await, "precondition");
    assert_eq!(f.script.call_count(), 0);
    assert!(grant_of(&f, &key, 1).await.revoked_at.is_some());
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 0);
}

#[tokio::test]
async fn a_precondition_that_cannot_be_checked_fails_the_run() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.fail_precondition();
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "failed");
    assert_eq!(col(&f, &key, 1, "error_class").await, "precondition_error");
}

// ----- retries and failures ----------------------------------------------------------------------

async fn retry_events(f: &Fx, key: &str, n: i64) -> Vec<(i64, Value)> {
    let rows = sqlx::query(
        "SELECT e.seq, e.at, e.payload FROM loops.run_event e
         JOIN loops.run r ON r.id = e.run_id JOIN loops.loop l ON l.id = r.loop_id
         WHERE l.number = $1 AND r.number = $2 AND e.kind = 'retry' ORDER BY e.seq",
    )
    .bind(number(key))
    .bind(n)
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    rows.iter()
        .map(|r| {
            let at: wrapt_core::time::Timestamp = r.get("at");
            let payload: Value = r.get("payload");
            let resume: wrapt_core::time::Timestamp =
                payload["resume_at"].as_str().unwrap().parse().unwrap();
            (
                resume.as_jiff().as_second() - at.as_jiff().as_second(),
                payload,
            )
        })
        .collect()
}

#[tokio::test]
async fn transient_failures_retry_after_one_four_and_fifteen_minutes_then_fail() {
    let f = Fx::new().await;
    // An hour of wall clock leaves room for all three waits.
    let key = digest_with(
        &f,
        LoopDefinition {
            limits: wrapt_loops_api::LimitsDecl {
                wall_clock_minutes: Some(60),
                ..Default::default()
            },
            ..digest_def()
        },
    )
    .await;
    f.script.always(Act::Transient);
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "failed");
    assert_eq!(col(&f, &key, 1, "error_class").await, "executor_error");
    assert_eq!(f.script.call_count(), 4);
    let delays: Vec<i64> = retry_events(&f, &key, 1)
        .await
        .into_iter()
        .map(|(d, _)| d)
        .collect();
    assert_eq!(delays, [60, 240, 900]);
    assert_eq!(col(&f, &key, 1, "attempt").await, 4);
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 1);
}

#[tokio::test]
async fn a_retry_never_passes_the_wall_clock() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.always(Act::Transient);
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    // Ten minutes: the 1 and 4 minute waits fit, the 15 minute one would not.
    assert_eq!(status(&f, &key, 1).await, "failed");
    assert_eq!(col(&f, &key, 1, "error_class").await, "executor_error");
    assert_eq!(f.script.call_count(), 3);
}

#[tokio::test]
async fn a_dependency_that_says_when_to_retry_is_obeyed() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script
        .then([Act::TransientAfter(Duration::from_secs(120)), Act::Succeed]);
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "succeeded");
    let delays: Vec<i64> = retry_events(&f, &key, 1)
        .await
        .into_iter()
        .map(|(d, _)| d)
        .collect();
    assert_eq!(delays, [120]);
}

#[tokio::test]
async fn a_retry_never_passes_the_next_scheduled_fire() {
    let f = Fx::new().await;
    // Every three minutes: the first retry (one minute) fits, the second (four) would not.
    let key = digest_with(
        &f,
        LoopDefinition {
            triggers: vec![cron("*/3 * * * *")],
            ..digest_def()
        },
    )
    .await;
    f.script.always(Act::Transient);
    run_now(&f, &key).await;
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "failed");
    assert_eq!(f.script.call_count(), 2);
    assert_eq!(retry_events(&f, &key, 1).await.len(), 1);
}

#[tokio::test]
async fn a_permanent_failure_ends_the_run_with_its_class_at_once() {
    for (class, expected_status) in [
        (ErrorClass::Refusal, "failed"),
        (ErrorClass::LimitExceeded, "failed"),
        (ErrorClass::InvalidDefinition, "failed"),
        (ErrorClass::Timeout, "timed_out"),
    ] {
        let f = Fx::new().await;
        let key = digest(&f).await;
        f.script.always(Act::Fail(class));
        fire_at(&f, &key, MONDAY).await;
        f.drain().await;
        assert_eq!(status(&f, &key, 1).await, expected_status, "{class}");
        assert_eq!(col(&f, &key, 1, "error_class").await, class.as_str());
        assert_eq!(f.script.call_count(), 1, "{class}: not retried");
        assert!(grant_of(&f, &key, 1).await.revoked_at.is_some());
        let events = f.events_of("loops.run.failed").await;
        assert_eq!(events.len(), 1);
        let payload: Value = events[0].get("payload");
        assert_eq!(payload["status"], expected_status);
        assert_eq!(payload["error_class"], class.as_str());
    }
}

#[tokio::test]
async fn failures_count_for_normal_runs_and_success_resets_them() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([
        Act::Fail(ErrorClass::ExecutorError),
        Act::Fail(ErrorClass::ExecutorError),
    ]);
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    fire_at(&f, &key, NEXT_MONDAY).await;
    f.drain().await;
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 2);
    // A failing test run is not the loop's failure.
    f.script.then([Act::Fail(ErrorClass::ExecutorError)]);
    f.service
        .run(
            &f.cx(member(1)),
            &key,
            run_input(RunMode::Test, RunVersion::Current),
        )
        .await
        .unwrap();
    f.drain().await;
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 2);
    run_now(&f, &key).await;
    f.drain().await;
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 0);
}

#[tokio::test]
async fn a_run_with_a_pending_output_ends_needs_review() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Pending]);
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "needs_review");
    assert_eq!(f.events_of("loops.run.needs_review").await.len(), 1);
    assert_eq!(f.loop_col(&key, "last_run_status").await, "needs_review");
}

#[tokio::test]
async fn a_grant_revoked_between_two_calls_stops_the_second() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    let identity = f.deps.identity.clone();
    let admin_pool = f.test.admin().clone();
    let clock = f.clock.clone();
    f.script.set_hook(Arc::new(move |run_ref: String| {
        let (identity, pool, clock) = (identity.clone(), admin_pool.clone(), clock.clone());
        Box::pin(async move {
            let id: Uuid = sqlx::query_scalar(
                "SELECT r.grant_id FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id
                 WHERE 'L-' || l.number || '/run-' || r.number = $1",
            )
            .bind(&run_ref)
            .fetch_one(&pool)
            .await
            .unwrap();
            // Another transaction commits the revocation: the run's own is not involved.
            identity
                .agent_grants()
                .revoke(
                    &Ctx::system("loops.tests", clock),
                    GrantId::from_uuid(id),
                    "revoked in the test",
                )
                .await
                .unwrap();
        })
    }));
    f.script.then([Act::AgentCxTwice]);
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    let contexts = f.script.contexts.lock().unwrap().clone();
    assert_eq!(contexts.len(), 2);
    assert_eq!(contexts[0], "ok");
    assert!(
        contexts[1].starts_with("permission revoked"),
        "{contexts:?}"
    );
    assert_eq!(status(&f, &key, 1).await, "failed");
    assert_eq!(col(&f, &key, 1, "error_class").await, "permission_revoked");
    assert_eq!(f.loop_col(&key, "status").await, "paused");
    assert_eq!(f.loop_col(&key, "paused_cause").await, "permission_revoked");
}

#[tokio::test]
async fn the_agent_context_is_rebuilt_on_every_call() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::AgentCxTwice]);
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(*f.script.contexts.lock().unwrap(), ["ok", "ok"]);
    assert_eq!(status(&f, &key, 1).await, "succeeded");
}

// ----- the wall clock, cancellation and the reconciler -------------------------------------------

#[tokio::test]
async fn a_run_that_sleeps_past_its_deadline_times_out() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Sleep(Duration::from_secs(3_600))]);
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "timed_out");
    assert_eq!(col(&f, &key, 1, "error_class").await, "timeout");
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 1);
    assert_eq!(f.events_of("loops.run.failed").await.len(), 1);
}

#[tokio::test]
async fn the_reconciler_cancels_a_run_two_minutes_past_its_deadline() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Sleep(Duration::from_secs(36_000))]);
    run_now(&f, &key).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
    let deadline: wrapt_core::time::Timestamp =
        serde_json::from_value(col(&f, &key, 1, "deadline_at").await).unwrap();
    // One minute past the deadline is still within the grace.
    f.clock.set(wrapt_core::time::Timestamp::from_jiff(
        deadline.as_jiff() + jiff::SignedDuration::from_secs(60),
    ));
    reconcile(&f).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
    f.clock.set(wrapt_core::time::Timestamp::from_jiff(
        deadline.as_jiff() + jiff::SignedDuration::from_secs(180),
    ));
    reconcile(&f).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "timed_out");
    assert_eq!(col(&f, &key, 1, "error_class").await, "timeout");
    assert_eq!(
        f.script.aborts.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the compensation ran"
    );
    assert!(grant_of(&f, &key, 1).await.revoked_at.is_some());
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 1);
}

#[tokio::test]
async fn cancelling_a_running_run_ends_it_cancelled() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Sleep(SHORT)]);
    run_now(&f, &key).await;
    f.drain_now().await;
    // Only the owner or an admin cancels.
    assert_eq!(
        f.service
            .cancel_run(&f.cx(member(2)), &key, 1)
            .await
            .unwrap_err(),
        LoopsError::NotOwner
    );
    f.service
        .cancel_run(&f.cx(member(1)), &key, 1)
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "cancelled");
    assert_eq!(f.events_of("loops.run.cancelled").await.len(), 1);
    assert!(grant_of(&f, &key, 1).await.revoked_at.is_some());
    assert_eq!(f.script.aborts.load(std::sync::atomic::Ordering::SeqCst), 1);
    // A cancelled run is not a failure, and cannot be cancelled again.
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 0);
    assert!(matches!(
        f.service
            .cancel_run(&f.cx(member(1)), &key, 1)
            .await
            .unwrap_err(),
        LoopsError::Conflict(_)
    ));
    assert_eq!(
        f.service
            .cancel_run(&f.cx(member(1)), &key, 7)
            .await
            .unwrap_err(),
        LoopsError::NotFound
    );
}

#[tokio::test]
async fn a_queued_run_without_a_workflow_is_cancelled_directly() {
    let f = Fx::new().await;
    let key = digest_with(&f, queue_def(ConcurrencyMode::Queue, None)).await;
    f.script.always(Act::Sleep(SHORT));
    run_now(&f, &key).await;
    let waiting = run_now(&f, &key).await;
    let run = f
        .service
        .cancel_run(&f.cx(member(1)), &key, waiting.number)
        .await
        .unwrap();
    assert_eq!(run.status, wrapt_loops_api::RunStatus::Cancelled);
    assert_eq!(f.events_of("loops.run.cancelled").await.len(), 1);
}

#[tokio::test]
async fn pausing_with_cancel_running_cancels_the_running_and_queued_runs() {
    let f = Fx::new().await;
    let key = digest_with(&f, queue_def(ConcurrencyMode::Queue, None)).await;
    f.script.always(Act::Sleep(SHORT));
    run_now(&f, &key).await;
    run_now(&f, &key).await;
    f.drain_now().await;
    f.service
        .pause(
            &f.cx(member(1)),
            &key,
            PauseLoop {
                reason: "Stop".into(),
                cancel_running: true,
            },
            None,
        )
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "cancelled");
    assert_eq!(status(&f, &key, 2).await, "cancelled");
    assert_eq!(f.loop_col(&key, "status").await, "paused");
}

#[tokio::test]
async fn the_reconciler_finishes_a_pause_that_cancels_when_the_pause_could_not() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.always(Act::Sleep(SHORT));
    run_now(&f, &key).await;
    f.drain_now().await;
    // The pause committed but the process died before cancelling: the flag is on the loop.
    sqlx::query(
        "UPDATE loops.loop SET status = 'paused', paused_cause = 'manual', paused_reason = 'x',
         paused_at = $1, pause_cancel_running = true",
    )
    .bind(f.clock.now())
    .execute(f.test.admin())
    .await
    .unwrap();
    reconcile(&f).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "cancelled");
}

#[tokio::test]
async fn the_reconciler_finalises_runs_whose_workflow_ended_out_of_band() {
    let f = Fx::new().await;
    let key = digest_with(&f, queue_def(ConcurrencyMode::Parallel, Some(2))).await;
    f.script
        .always(Act::ThreadSleep("TH-4".into(), Duration::from_secs(3_600)));
    run_now(&f, &key).await;
    run_now(&f, &key).await;
    f.drain_now().await;
    sqlx::query(
        "UPDATE jobs.workflow_run SET state = 'failed', finished_at = now(), error = 'x'
         WHERE subject_ref = 'L-1/run-1'",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE jobs.workflow_run SET state = 'cancelled', finished_at = now(), error = 'x'
         WHERE subject_ref = 'L-1/run-2'",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    reconcile(&f).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "failed");
    assert_eq!(col(&f, &key, 1, "error_class").await, "executor_error");
    assert_eq!(status(&f, &key, 2).await, "cancelled");
    // Both had a host session: each gets its one cleanup job.
    assert_eq!(
        jobs_of_kind(&f.jobs, f.test.db(), "loops.stop_host")
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn the_reconciler_revokes_the_grant_of_a_finished_run_that_is_still_live() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    let grant = grant_of(&f, &key, 1).await;
    assert!(grant.revoked_at.is_some());
    // Undo the revoke as a lost one would leave it.
    sqlx::query(
        "UPDATE identity.agent_grant SET revoked_at = NULL, revoked_reason = NULL WHERE id = $1",
    )
    .bind(grant.id.as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    after(&f, 120);
    reconcile(&f).await;
    f.drain_now().await;
    assert!(grant_of(&f, &key, 1).await.revoked_at.is_some());
}

#[tokio::test]
async fn the_reconciler_enqueues_a_schedule_sync_that_lags() {
    let f = Fx::new().await;
    let key = f.create("Fictional", digest_def()).await.loop_.key;
    f.publish(&key).await;
    // The sync job is lost before it runs.
    sqlx::query("DELETE FROM jobs.job WHERE kind = 'loops.sync_schedules'")
        .execute(f.test.admin())
        .await
        .unwrap();
    reconcile(&f).await;
    f.drain_now().await;
    assert!(
        f.schedules(&key).await.is_empty(),
        "within the grace nothing happens"
    );
    after(&f, 6 * 60);
    reconcile(&f).await;
    f.drain_now().await;
    assert_eq!(f.schedules(&key).await.len(), 1);
    assert_eq!(
        f.loop_col(&key, "schedule_synced_generation").await,
        f.loop_col(&key, "schedule_generation").await
    );
}

// ----- the host cleanup --------------------------------------------------------------------------

async fn stop_jobs(f: &Fx) -> usize {
    jobs_of_kind(&f.jobs, f.test.db(), "loops.stop_host")
        .await
        .unwrap()
        .len()
}

#[tokio::test]
async fn every_way_a_run_with_a_thread_ends_enqueues_one_stop_that_retries_until_the_host_confirms()
{
    // success, failure, cancel and the reconciler's timeout
    for path in ["success", "failure", "cancel", "timeout"] {
        let f = Fx::new().await;
        f.host.failing(2);
        let key = digest(&f).await;
        match path {
            "success" => {
                f.script.then([Act::Thread("TH-7".into())]);
                run_now(&f, &key).await;
                f.drain().await;
                assert_eq!(status(&f, &key, 1).await, "succeeded");
            }
            "failure" => {
                f.script.then([Act::ThreadFail("TH-7".into())]);
                run_now(&f, &key).await;
                f.drain().await;
                assert_eq!(status(&f, &key, 1).await, "failed");
            }
            "cancel" => {
                f.script
                    .then([Act::ThreadSleep("TH-7".into(), Duration::from_secs(3_600))]);
                run_now(&f, &key).await;
                f.drain_now().await;
                f.service
                    .cancel_run(&f.cx(member(1)), &key, 1)
                    .await
                    .unwrap();
                f.drain().await;
                assert_eq!(status(&f, &key, 1).await, "cancelled");
            }
            _ => {
                f.script
                    .then([Act::ThreadSleep("TH-7".into(), Duration::from_secs(36_000))]);
                run_now(&f, &key).await;
                f.drain_now().await;
                after(&f, 10 * 60 + 180);
                reconcile(&f).await;
                f.drain().await;
                assert_eq!(status(&f, &key, 1).await, "timed_out");
            }
        }
        assert_eq!(stop_jobs(&f).await, 1, "{path}: exactly one stop job");
        assert_eq!(
            *f.host.stops.lock().unwrap(),
            ["TH-7"],
            "{path}: the host confirmed once"
        );
        assert_eq!(
            f.host.attempts.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "{path}: two failures were retried"
        );
    }
}

#[tokio::test]
async fn a_run_without_a_thread_enqueues_no_stop() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    assert_eq!(stop_jobs(&f).await, 0);
}

// ----- reads and run content (D15) ---------------------------------------------------------------

#[tokio::test]
async fn the_owner_reads_the_content_of_a_run_and_other_members_see_metadata_only() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Report("Three changes".into())]);
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    f.script.then([Act::Fail(ErrorClass::Refusal)]);
    fire_at(&f, &key, NEXT_MONDAY).await;
    f.drain().await;

    let me = f.cx(member(1));
    let mine = f.service.get_run(&me, &key, 1).await.unwrap();
    assert!(!mine.run.content_restricted);
    assert_eq!(mine.run.summary.as_deref(), Some("Three changes"));
    assert_eq!(mine.run.result, Some(json!({"items": 3})));
    let events = f
        .service
        .run_events(&me, &key, 1, None, None)
        .await
        .unwrap();
    assert!(events.iter().any(|e| e.kind == "status"));
    assert_eq!(events[0].seq, 1);
    let failed = f.service.get_run(&me, &key, 2).await.unwrap();
    assert!(failed.run.error_message.is_some());

    // Another member can read the loop, so sees the run's counts and status, not its content.
    let other = f.cx(member(2));
    let theirs = f.service.get_run(&other, &key, 1).await.unwrap();
    assert!(theirs.run.content_restricted);
    assert_eq!(theirs.run.summary, None);
    assert_eq!(theirs.run.result, None);
    assert_eq!(theirs.run.status, wrapt_loops_api::RunStatus::Succeeded);
    let failed = f.service.get_run(&other, &key, 2).await.unwrap();
    assert!(failed.run.content_restricted);
    assert_eq!(failed.run.error_message, None);
    assert_eq!(failed.run.error_class, Some(ErrorClass::Refusal));
    assert_eq!(
        f.service
            .run_events(&other, &key, 1, None, None)
            .await
            .unwrap_err(),
        LoopsError::NotFound
    );
    let page = f
        .service
        .list_runs(&other, &key, wrapt_loops_api::ListRuns::default())
        .await
        .unwrap();
    assert!(
        page.items
            .iter()
            .all(|r| r.content_restricted && r.summary.is_none())
    );
    let page = f
        .service
        .list_runs(&me, &key, wrapt_loops_api::ListRuns::default())
        .await
        .unwrap();
    assert_eq!(
        page.items.iter().map(|r| r.number).collect::<Vec<_>>(),
        [2, 1],
        "newest first"
    );
    assert!(page.items[1].summary.is_some());
}

#[tokio::test]
async fn an_owner_change_does_not_open_older_runs_to_the_new_owner() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Report("Private".into())]);
    fire_at(&f, &key, MONDAY).await;
    f.drain().await;
    f.service
        .update(
            &f.admin_cx(),
            &key,
            wrapt_loops_api::UpdateLoop {
                owner_id: Some(super::support::user(2)),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let new_owner = f.cx(member(2));
    let run = f.service.get_run(&new_owner, &key, 1).await.unwrap();
    assert!(run.run.content_restricted);
    assert_eq!(run.run.summary, None);
    assert_eq!(
        f.service
            .run_events(&new_owner, &key, 1, None, None)
            .await
            .unwrap_err(),
        LoopsError::NotFound
    );
    // The first owner still reads it; a new run is the new owner's.
    let old = f.service.get_run(&f.cx(member(1)), &key, 1).await.unwrap();
    assert_eq!(old.run.summary.as_deref(), Some("Private"));
    f.script.then([Act::Report("Fresh".into())]);
    fire_at(&f, &key, NEXT_MONDAY).await;
    f.drain().await;
    let fresh = f.service.get_run(&new_owner, &key, 2).await.unwrap();
    assert_eq!(fresh.run.summary.as_deref(), Some("Fresh"));
}

#[tokio::test]
async fn the_run_reads_check_the_loop_first_and_page_through_the_history() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    for _ in 0..3 {
        run_now(&f, &key).await;
        f.drain().await;
    }
    let me = f.cx(member(1));
    assert_eq!(
        f.service
            .list_runs(&f.cx(guest(3)), &key, Default::default())
            .await
            .unwrap_err(),
        LoopsError::NotFound
    );
    assert_eq!(
        f.service.get_run(&me, &key, 9).await.unwrap_err(),
        LoopsError::NotFound
    );
    let first = f
        .service
        .list_runs(
            &me,
            &key,
            wrapt_loops_api::ListRuns {
                limit: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        first.items.iter().map(|r| r.number).collect::<Vec<_>>(),
        [3, 2]
    );
    let second = f
        .service
        .list_runs(
            &me,
            &key,
            wrapt_loops_api::ListRuns {
                limit: Some(2),
                cursor: first.next_cursor,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        second.items.iter().map(|r| r.number).collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(second.next_cursor, None);
    let only_failed = f
        .service
        .list_runs(
            &me,
            &key,
            wrapt_loops_api::ListRuns {
                status: Some(wrapt_loops_api::RunStatus::Failed),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(only_failed.items.is_empty());
    let _ = admin(9);
}

async fn freeze(f: &Fx) {
    f.service
        .freeze_all(&f.admin_cx(), FreezeLoops::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_manual_run_admitted_before_a_freeze_does_not_start() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    let run = run_now(&f, &key).await;
    assert_eq!(run.status, wrapt_loops_api::RunStatus::Queued);
    // Freeze after the admission, before `prepare` runs.
    freeze(&f).await;
    f.drain().await;
    assert_eq!(status(&f, &key, run.number).await, "skipped");
    assert_eq!(col(&f, &key, run.number, "skip_reason").await, "frozen");
    assert_eq!(col(&f, &key, run.number, "grant_id").await, Value::Null);
    assert_eq!(col(&f, &key, run.number, "started_at").await, Value::Null);
    assert_eq!(f.script.call_count(), 0, "the body never ran");
}

#[tokio::test]
async fn a_freeze_while_a_run_runs_does_not_start_the_run_queued_behind_it() {
    let f = Fx::new().await;
    let key = digest_with(&f, queue_def(ConcurrencyMode::Queue, None)).await;
    f.script.then([Act::Sleep(SHORT)]);
    run_now(&f, &key).await;
    run_now(&f, &key).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
    assert_eq!(status(&f, &key, 2).await, "queued");
    freeze(&f).await;
    f.drain().await;
    assert_eq!(status(&f, &key, 1).await, "succeeded");
    assert_eq!(status(&f, &key, 2).await, "skipped");
    assert_eq!(col(&f, &key, 2, "skip_reason").await, "frozen");
    assert_eq!(col(&f, &key, 2, "started_at").await, Value::Null);
    assert_eq!(
        f.script.call_count(),
        2,
        "only run 1 executed (two attempts)"
    );
}
