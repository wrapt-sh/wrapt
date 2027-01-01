//! Sandbox loop runs on Threads through the composed app (AG6d G4): a published `sandbox` loop is
//! run, its `loop_run` thread is created by the Threads host, and a simulated sandbox side (the
//! control plane over the internal sandbox API with `wrapt_threads_api::internal` types, as in
//! `threads_e2e.rs`) brings the machine up, delivers the first input and the agent's token. The
//! agent uses its own token on the sandbox listener's MCP gateway; people use the public REST API.
//! Everything runs in process and jobs are drained, never polled. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use wrapt_core::principal::{DataClass, Role};
use wrapt_identity::GrantTarget;
use wrapt_threads_api::events::v1::EventKind;
use wrapt_threads_api::internal::DriverCommandBody;
use wrapt_threads_api::{Autonomy, ThreadKind};

use crate::loops_world::{Options, REPO, RUN, World, failed};
use crate::support::{MAYA, session_cx};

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
