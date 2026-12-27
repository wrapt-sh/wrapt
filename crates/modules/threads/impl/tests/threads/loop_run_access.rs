//! Loop-run threads, second half (AG6d plan G2b; D5, D6, D9 and D15): the run's grant, the one
//! subject-to-thread mapping, what people may do, the sweeps that skip loop runs and the
//! `threads.loop_run.expire` backstop.

use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::alarm::{AgentAlarm, AgentAlarmKind};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, Role, WritePolicies};
use wrapt_core::{Actor, Ctx};
use wrapt_egress_api::EgressDirectory;
use wrapt_events::Event;
use wrapt_identity::AgentGrant;
use wrapt_threads::egress::ThreadsEgress;
use wrapt_threads::grants;
use wrapt_threads::{LateThreads, create_loop_run};
use wrapt_threads_api::{
    AddContext, BucketSharing, DriverMode, FinishThread, PostMessage, RequestHandover,
    SwitchDriver, ThreadPatch, ThreadsError,
};

use super::loop_runs::{RUN, spec, start, status_of};
use super::support::http::Api;
use super::support::pooling;
use super::support::*;

async fn run_grant(fx: &Fx) -> AgentGrant {
    fx.deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), "th-1")
        .await
        .unwrap()
}

async fn stored(fx: &Fx, grant: &AgentGrant) -> AgentGrant {
    fx.deps
        .identity
        .agent_grants()
        .get(&fx.system_cx(), grant.id)
        .await
        .unwrap()
}

/// A loop-run thread that is admitted, with its grant issued.
async fn admitted(fx: &Fx) -> AgentGrant {
    start(fx, spec(RUN)).await;
    grants::settle(&fx.deps).await.unwrap();
    run_grant(fx).await
}

fn strings(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

// ---- the run's grant (D5) --------------------------------------------------------------------

#[tokio::test]
async fn the_run_grant_is_exactly_the_requests_and_ends_ten_minutes_after_the_deadline() {
    let fx = Fx::new().await;
    let s = spec(RUN);
    let g = admitted(&fx).await;
    assert_eq!(g.subject.to_string(), RUN);
    assert_eq!(g.on_behalf_of, user(1));
    assert_eq!(g.sandbox_id.as_deref(), Some("th-1"));
    assert_eq!(
        stored(&fx, &g).await.id,
        g.id,
        "one live grant for the sandbox"
    );
    let scopes: Vec<String> = g.scopes.iter().map(ToString::to_string).collect();
    assert_eq!(strings(&scopes), ["tasks:read", "tasks:write"]);
    assert_eq!(strings(&g.toolsets), ["core", "tasks"]);
    assert!(g.data_classes.is_empty());
    assert_eq!(g.policies, s.policies);
    assert_eq!(g.tools.as_deref(), Some(s.tools.as_slice()));
    assert!(g.resource_limit.is_none(), "a run has no resource limit");
    assert_eq!(g.expires_at, plus(s.deadline_at, 600));
    assert!(g.revoked_at.is_none());
    // The thread records it like any other grant.
    let (state, id): (String, Option<uuid::Uuid>) = sqlx::query_as(
        "SELECT grant_state, grant_id FROM threads.sandbox WHERE thread_id = (SELECT id FROM threads.thread WHERE number = 1)",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(state, "live");
    assert_eq!(id, Some(g.id.as_uuid()));
}

#[tokio::test]
async fn the_run_grant_carries_the_requests_data_classes() {
    let fx = Fx::new().await;
    let mut s = spec(RUN);
    s.data_classes = vec!["revenue".to_owned()];
    start(&fx, s).await;
    grants::settle(&fx.deps).await.unwrap();
    let g = run_grant(&fx).await;
    let classes: Vec<&str> = g.data_classes.iter().map(|c| c.as_str()).collect();
    assert_eq!(classes, ["revenue"]);
}

#[tokio::test]
async fn renew_reconcile_and_a_context_or_sources_change_leave_the_run_grant_alone() {
    let fx = Fx::new().await;
    let before = admitted(&fx).await;
    // Less than six hours before the grant ends: an ordinary grant would be extended.
    fx.clock.set(plus(before.expires_at, -3600));
    let renewed = grants::renew(&fx.deps).await.unwrap();
    assert_eq!(renewed.renewed + renewed.rotated, 0);
    assert_eq!(stored(&fx, &before).await.expires_at, before.expires_at);

    // Reconcile finds the right subject and keeps it; a second thread's grant is unaffected.
    fx.advance(60);
    let summary = grants::reconcile(&fx.deps).await.unwrap();
    assert_eq!(summary.revoked, 0, "{summary:?}");
    assert!(stored(&fx, &before).await.revoked_at.is_none());

    // A context change and an autonomy change (refused, D6) never amend the run's access.
    fx.entity("N", 9, "Auth notes", "org", &[], None).await;
    let owner = fx.cx(member(1));
    fx.service
        .add_context(
            &owner,
            "TH-1",
            AddContext {
                reference: "N-9".into(),
                note: None,
            },
        )
        .await
        .unwrap();
    let patch = ThreadPatch {
        autonomy: Some(wrapt_threads_api::Autonomy::Ask),
        ..Default::default()
    };
    assert!(matches!(
        fx.service.update(&owner, "TH-1", patch, None).await,
        Err(ThreadsError::Conflict(_))
    ));
    let after = stored(&fx, &before).await;
    assert_eq!(after.id, run_grant(&fx).await.id);
    assert_eq!(after.scopes, before.scopes);
    assert_eq!(after.toolsets, before.toolsets);
    assert_eq!(after.policies, before.policies);
    assert_eq!(after.expires_at, before.expires_at);
    assert!(after.revoked_at.is_none());
}

#[tokio::test]
async fn the_run_grant_is_revoked_when_the_thread_is_suspended_stopped_or_finished() {
    for how in ["suspend", "stop", "finish"] {
        let fx = Fx::new().await;
        let g = admitted(&fx).await;
        let owner = fx.cx(member(1));
        match how {
            "suspend" => drop(fx.service.suspend(&owner, "TH-1", None).await.unwrap()),
            "stop" => drop(fx.service.stop(&owner, "TH-1", None).await.unwrap()),
            _ => drop(
                fx.service
                    .finish(
                        &owner,
                        "TH-1",
                        FinishThread {
                            result: None,
                            force: false,
                        },
                        None,
                    )
                    .await
                    .unwrap(),
            ),
        }
        let g = stored(&fx, &g).await;
        assert!(g.revoked_at.is_some(), "{how}");
        assert_eq!(
            g.revoked_reason.as_deref(),
            Some(
                format!(
                    "thread_{}{}",
                    how,
                    if how == "suspend" {
                        "ed"
                    } else if how == "stop" {
                        "ped"
                    } else {
                        "ed"
                    }
                )
                .as_str()
            ),
            "{how}"
        );
    }
}

// ---- one mapping from a subject to its thread (D5) -------------------------------------------

#[tokio::test]
async fn policy_for_subject_answers_for_a_run_subject_with_its_threads_policy() {
    let fx = Fx::new().await;
    admitted(&fx).await;
    let d = ThreadsEgress::new(fx.deps.clone());
    let cx = fx.system_cx();
    let by_run = d.policy_for_subject(&cx, RUN).await.unwrap().unwrap();
    let by_thread = d.policy_for_subject(&cx, "TH-1").await.unwrap().unwrap();
    assert_eq!(by_run, by_thread);
    assert!(by_run.connect("github.com", 443).is_allow());
    // Another run, a malformed run key and nonsense are not ours.
    for other in ["L-6/run-99", "L-6/run-", "L-6/run-x", "L-6/42", "LR-1", ""] {
        assert!(
            d.policy_for_subject(&cx, other).await.unwrap().is_none(),
            "{other}"
        );
    }
}

#[tokio::test]
async fn the_egress_directory_names_the_run_as_the_subject_of_its_machine() {
    let fx = Fx::new().await;
    admitted(&fx).await;
    fx.exec(
        "UPDATE threads.sandbox SET state = 'ready', address = '10.1.2.3'::inet WHERE thread_id = $1",
        "TH-1",
    )
    .await;
    // An interactive thread next to it keeps its own key.
    fx.start("interactive").await;
    fx.exec(
        "UPDATE threads.sandbox SET state = 'ready', address = '10.1.2.4'::inet WHERE thread_id = $1",
        "TH-2",
    )
    .await;
    let all = ThreadsEgress::new(fx.deps.clone())
        .sandboxes(&fx.system_cx())
        .await
        .unwrap();
    let subjects: Vec<(&str, &str)> = all
        .iter()
        .map(|s| (s.sandbox.as_str(), s.subject.as_str()))
        .collect();
    assert_eq!(subjects, [("th-1", RUN), ("th-2", "TH-2")]);
}

fn alarm(fx: &Fx) -> Arc<dyn AgentAlarm> {
    let late = LateThreads::new();
    assert!(late.set(fx.deps.clone()));
    late.agent_alarm()
}

async fn wait_for_contain_job(fx: &Fx) {
    for _ in 0..100 {
        let jobs = wrapt_testkit::jobs::jobs_of_kind(&fx.jobs, fx.test.db(), "threads.contain")
            .await
            .unwrap();
        if !jobs.is_empty() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the alarm did not enqueue threads.contain");
}

#[tokio::test]
async fn a_containment_alarm_for_the_run_grant_contains_the_loop_run_thread() {
    let fx = Fx::new().await;
    fx.make_admin(4).await;
    let g = admitted(&fx).await;
    alarm(&fx).raise(
        &fx.system_cx(),
        AgentAlarmKind::WriteRateLimited { grant_id: g.id },
    );
    wait_for_contain_job(&fx).await;
    fx.drain_jobs().await;
    assert_eq!(status_of(&fx, "TH-1").await, "suspended");
    assert!(stored(&fx, &g).await.revoked_at.is_some());
    let contained = fx.events("threads.thread.contained").await;
    assert_eq!(contained.len(), 1);
}

fn grant_changed(grant_id: GrantId) -> Event {
    serde_json::from_value(json!({
        "id": uuid::Uuid::now_v7(), "type": "identity.grant.changed", "schema_version": 1,
        "occurred_at": "2026-10-25T12:00:00Z",
        "actor": {"type":"system","user_id":"00000000-0000-7000-8000-000000000001","component":"identity"},
        "subject": {"ref":"USR-1","id":"019a0000-0000-7000-8000-000000000007","version":1},
        "payload": {"kind":"agent","change":"revoked","grant_id":grant_id.to_string(),"user_id":user(1)},
        "facets": null, "causation_id": null,
        "correlation_id": "019a0000-0000-7000-8000-000000000003", "client_key": null,
        "traceparent": null,
        "acl": {"visibility":"org","principals":[],"data_class":null}, "feed_seq": 0
    }))
    .unwrap()
}

#[tokio::test]
async fn a_foreign_revocation_of_the_run_grant_suspends_the_loop_run_thread() {
    let fx = Fx::new().await;
    let g = admitted(&fx).await;
    fx.deps
        .identity
        .agent_grants()
        .revoke(&fx.system_cx(), g.id, "admin_revoked")
        .await
        .unwrap();
    wrapt_threads::kill::handle(
        &fx.deps,
        wrapt_threads::kill::GRANT_CHANGED_CONSUMER,
        &grant_changed(g.id),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&fx, "TH-1").await, "suspended");
}

fn run_agent_cx(fx: &Fx) -> Ctx {
    let info = AgentInfo {
        kind: AgentKind::LoopRun,
        reference: RUN.parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "claude".to_owned(),
    };
    let principal = Principal::new(user(1), Role::Member, PrincipalKind::Agent).with_agent(
        AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_policies(WritePolicies::new()),
    );
    Ctx::builder(
        Actor::Agent {
            user_id: user(1),
            agent: info,
        },
        principal,
        fx.clock.clone(),
    )
    .build()
    .unwrap()
}

async fn tool(
    fx: &Fx,
    name: &str,
    cx: &Ctx,
    args: Value,
) -> Result<Value, wrapt_mcp_api::ToolError> {
    let tools = wrapt_threads::mcp_tools(fx.deps.clone());
    let tool = tools.iter().find(|t| t.name == name).expect(name);
    (tool.handler)(wrapt_mcp_api::ToolCall {
        cx: cx.clone(),
        args,
    })
    .await
    .map(|o| o.value)
}

#[tokio::test]
async fn a_run_agents_threads_tools_mean_its_own_thread() {
    let fx = Fx::new().await;
    fx.start("interactive first").await;
    start(&fx, spec(RUN)).await;
    let cx = run_agent_cx(&fx);
    let own = tool(&fx, "threads.get", &cx, json!({})).await.unwrap();
    assert_eq!(own["key"], "TH-2");
    assert_eq!(own["title"], RUN);
    let named = tool(&fx, "threads.get", &cx, json!({"key": "TH-2"}))
        .await
        .unwrap();
    assert_eq!(named["key"], "TH-2");
    let other = tool(&fx, "threads.get", &cx, json!({"key": "TH-1"}))
        .await
        .unwrap_err();
    assert_eq!(other.code, wrapt_core::ErrorCode::NotFound);
    let found = tool(&fx, "threads.search", &cx, json!({})).await.unwrap();
    let keys: Vec<&str> = found["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["TH-2"]);
}

// ---- people (D6) -----------------------------------------------------------------------------

fn is_conflict<T: std::fmt::Debug>(r: &Result<T, ThreadsError>) -> bool {
    matches!(r, Err(ThreadsError::Conflict(_)))
}

#[tokio::test]
async fn people_cannot_drive_a_loop_run_thread_but_can_stop_interrupt_and_finish_it() {
    let fx = Fx::new().await;
    admitted(&fx).await;
    let owner = fx.cx(member(1));
    let svc = &fx.service;

    assert!(is_conflict(
        &svc.post_message(
            &owner,
            "TH-1",
            PostMessage {
                text: "hello".into(),
                refs: vec![],
                interrupt: false,
                attachments: vec![],
                plan: false,
            }
        )
        .await
    ));
    assert!(is_conflict(
        &svc.switch_driver(
            &owner,
            "TH-1",
            SwitchDriver {
                to: DriverMode::Console,
                interrupt: false,
            }
        )
        .await
    ));
    for patch in [
        ThreadPatch {
            autonomy: Some(wrapt_threads_api::Autonomy::Ask),
            ..Default::default()
        },
        ThreadPatch {
            private: Some(false),
            ..Default::default()
        },
    ] {
        assert!(is_conflict(&svc.update(&owner, "TH-1", patch, None).await));
    }
    assert!(is_conflict(
        &svc.request_handover(&owner, "TH-1", RequestHandover { to: user(2) })
            .await
    ));
    // Resume and retry on a loop run that is not suspended or failed are refused as loop runs.
    assert!(is_conflict(&svc.resume(&owner, "TH-1", None).await));
    assert!(is_conflict(&svc.retry(&owner, "TH-1", None).await));
    // The title still changes; nothing the run depends on.
    let renamed = svc
        .update(
            &owner,
            "TH-1",
            ThreadPatch {
                title: Some("Run 42 of the triage loop".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(renamed.summary.title, "Run 42 of the triage loop");

    // Interrupt works while it runs.
    svc.interrupt(&owner, "TH-1").await.unwrap();
    // Stop ends the run; resume and retry stay refused after it.
    let stopped = svc.stop(&owner, "TH-1", None).await.unwrap();
    assert_eq!(stopped.summary.status.as_str(), "suspended");
    assert!(is_conflict(&svc.resume(&owner, "TH-1", None).await));
    // Finish works on a suspended run.
    let done = svc
        .finish(
            &owner,
            "TH-1",
            FinishThread {
                result: None,
                force: false,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(done.summary.status.as_str(), "done");
}

#[tokio::test]
async fn a_failed_loop_run_thread_cannot_be_retried() {
    let fx = Fx::new().await;
    admitted(&fx).await;
    fx.exec(
        "UPDATE threads.thread SET status = 'failed', failure_class = 'boot' WHERE id = $1",
        "TH-1",
    )
    .await;
    assert!(is_conflict(
        &fx.service.retry(&fx.cx(member(1)), "TH-1", None).await
    ));
}

#[tokio::test]
async fn over_rest_the_refused_commands_answer_409_conflict() {
    let api = Api::new().await;
    start(&api.fx, spec(RUN)).await;
    let r = api
        .call(
            "tok-ann",
            "POST",
            "/api/v1/threads/{key}/messages",
            "/api/v1/threads/TH-1/messages",
            &[],
            Some(json!({"text": "take over"})),
        )
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.code(), "conflict");
    let r = api
        .patch("tok-ann", "TH-1", &[], json!({"autonomy": "ask"}))
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.code(), "conflict");
    let r = api
        .patch("tok-ann", "TH-1", &[], json!({"private": false}))
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    // Stop-side commands still work.
    let r = api.act("tok-ann", "TH-1", "interrupt", &[], None).await;
    assert_eq!(r.status, 204, "{}", r.body);
}

// ---- sweeps skip loop runs (D9, D12) ---------------------------------------------------------

#[tokio::test]
async fn idle_suspend_and_waiting_skip_loop_run_threads() {
    let fx = Fx::new().await;
    admitted(&fx).await;
    fx.start("an interactive twin").await;
    for n in ["TH-1", "TH-2"] {
        fx.exec(
            "UPDATE threads.thread SET status = 'idle', waiting_reason = 'reply',
                idle_since = '2026-10-20T00:00:00Z', last_activity_at = '2026-10-20T00:00:00Z'
             WHERE id = $1",
            n,
        )
        .await;
    }
    fx.advance(3 * 3600);
    // Only the interactive thread is noticed ...
    assert_eq!(wrapt_threads::sweeps::waiting(&fx.deps).await.unwrap(), 1);
    let noticed = fx.events("threads.thread.waiting_for_reply").await;
    assert_eq!(noticed.len(), 1);
    // ... and only the interactive thread is suspended.
    assert_eq!(
        wrapt_threads::sweeps::idle_suspend(&fx.deps).await.unwrap(),
        1
    );
    assert_eq!(status_of(&fx, "TH-1").await, "idle");
    assert_eq!(status_of(&fx, "TH-2").await, "suspended");
}

// ---- threads.loop_run.expire (D15) -----------------------------------------------------------

/// The run's grant no longer works: revoked, or already past its expiry (the job runs at the
/// grant's expiry, so the revocation is then a no-op) and the thread no longer records it.
async fn grant_over(fx: &Fx) -> bool {
    let g = run_grant(fx).await;
    let state: String = sqlx::query_scalar(
        "SELECT grant_state FROM threads.sandbox WHERE thread_id = (SELECT id FROM threads.thread WHERE number = 1)",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    (g.revoked_at.is_some() || g.expires_at <= fx.now()) && state == "none"
}

fn short_spec(fx: &Fx, run: &str) -> wrapt_threads::LoopRunSpec {
    let mut s = spec(run);
    s.deadline_at = plus(fx.now(), 3600);
    s
}

/// The error class of the report job enqueued for the thread (the unique key names the thread).
async fn pending_report(fx: &Fx, key: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT j.args -> 'outcome' ->> 'error_class' FROM jobs.job j
         JOIN threads.thread t ON j.unique_key = 'threads.loop_run.report:' || t.id::text
         WHERE j.kind = 'threads.loop_run.report' AND t.number = $1",
    )
    .bind(number_of(key))
    .fetch_optional(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn expire_ends_a_queued_and_suspends_an_active_loop_run_once_past_the_grace() {
    let fx = Fx::new().await;
    // TH-1 is active, TH-2 queued (no seat for it).
    create_loop_run(&fx.deps, &fx.system_cx(), short_spec(&fx, "L-6/run-1"))
        .await
        .unwrap();
    grants::settle(&fx.deps).await.unwrap();
    fx.leases.set_seat(false);
    create_loop_run(&fx.deps, &fx.system_cx(), short_spec(&fx, "L-6/run-2"))
        .await
        .unwrap();
    assert_eq!(status_of(&fx, "TH-1").await, "provisioning");
    assert_eq!(status_of(&fx, "TH-2").await, "queued");

    // Before the deadline and inside the ten minutes of grace: untouched.
    assert_eq!(wrapt_threads::loop_run_expire(&fx.deps).await.unwrap(), 0);
    fx.advance(3600 + 599);
    assert_eq!(wrapt_threads::loop_run_expire(&fx.deps).await.unwrap(), 0);
    assert_eq!(status_of(&fx, "TH-1").await, "provisioning");
    assert_eq!(status_of(&fx, "TH-2").await, "queued");
    assert_eq!(pending_report(&fx, "TH-1").await, None);

    fx.advance(2);
    assert_eq!(wrapt_threads::loop_run_expire(&fx.deps).await.unwrap(), 2);
    // The active thread is suspended: lease releasing, grant revoked.
    assert_eq!(status_of(&fx, "TH-1").await, "suspended");
    assert!(
        fx.leases
            .released
            .lock()
            .unwrap()
            .iter()
            .any(|(_, why)| why == "loop_run_ended"),
        "the seat is released for loop_run_ended"
    );
    let events = fx.events("threads.thread.suspended").await;
    let reasons: Vec<String> = events
        .iter()
        .map(|e| {
            sqlx::Row::get::<Value, _>(e, "payload")["reason"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(reasons, ["loop_run_ended"]);
    assert!(grant_over(&fx).await);
    // The queued thread left the queue without ever holding a lease.
    assert_eq!(status_of(&fx, "TH-2").await, "done");
    let queued_result: Option<String> =
        sqlx::query_scalar("SELECT result FROM threads.thread WHERE number = 2")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        queued_result.as_deref(),
        Some("The run ended before a machine was free")
    );
    // Each must be reported as a timeout, once.
    assert_eq!(
        pending_report(&fx, "TH-1").await.as_deref(),
        Some("timeout")
    );
    assert_eq!(
        pending_report(&fx, "TH-2").await.as_deref(),
        Some("timeout")
    );

    // A second run does nothing.
    assert_eq!(wrapt_threads::loop_run_expire(&fx.deps).await.unwrap(), 0);
    assert_eq!(fx.events("threads.thread.suspended").await.len(), 1);
    assert_eq!(fx.events("threads.thread.finished").await.len(), 1);
}

#[tokio::test]
async fn expire_releases_the_lease_of_an_active_run_and_a_queued_one_never_held_one() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "seat-of-user-1",
        BucketSharing::Personal,
        Some(1),
        1,
        pooling::TOKEN_A,
    )
    .await;
    create_loop_run(&fx.deps, &fx.system_cx(), short_spec(&fx, "L-6/run-1"))
        .await
        .unwrap();
    grants::settle(&fx.deps).await.unwrap();
    // The only slot is taken, so the second run queues.
    create_loop_run(&fx.deps, &fx.system_cx(), short_spec(&fx, "L-6/run-2"))
        .await
        .unwrap();
    assert_eq!(status_of(&fx, "TH-1").await, "provisioning");
    assert_eq!(status_of(&fx, "TH-2").await, "queued");
    assert_eq!(fx.leases_of("TH-1").await.len(), 1);
    assert!(fx.leases_of("TH-2").await.is_empty());

    fx.advance(3600 + 601);
    assert_eq!(wrapt_threads::loop_run_expire(&fx.deps).await.unwrap(), 2);
    let leases = fx.leases_of("TH-1").await;
    assert_eq!(leases.len(), 1);
    assert_eq!(leases[0].0, "releasing");
    assert!(grant_over(&fx).await);
    assert_eq!(status_of(&fx, "TH-2").await, "done");
    assert!(
        fx.leases_of("TH-2").await.is_empty(),
        "the queued thread never held a lease"
    );
}

#[tokio::test]
async fn expire_leaves_interactive_threads_and_ended_loop_runs_alone() {
    let fx = Fx::new().await;
    let interactive = fx.start("long running").await;
    start(&fx, short_spec(&fx, RUN)).await;
    grants::settle(&fx.deps).await.unwrap();
    // The run is stopped before its deadline: the host's own stop is not reported by expire.
    fx.service
        .stop(&fx.cx(member(1)), "TH-2", None)
        .await
        .unwrap();
    fx.advance(10 * 3600);
    assert_eq!(wrapt_threads::loop_run_expire(&fx.deps).await.unwrap(), 0);
    assert_eq!(
        status_of(&fx, &interactive.summary.key).await,
        "provisioning"
    );
    // The person's stop was reported once (as a stop); expire adds nothing.
    assert_eq!(
        pending_report(&fx, "TH-2").await.as_deref(),
        Some("executor_error")
    );
}

#[test]
fn the_job_has_its_kind_and_a_minute_schedule() {
    assert_eq!(
        wrapt_threads::LOOP_RUN_EXPIRE_KIND,
        "threads.loop_run.expire"
    );
    let schedule = wrapt_threads::loop_run_expire_schedule();
    assert_eq!(schedule.kind, "threads.loop_run.expire");
    assert_eq!(schedule.cron, "* * * * *");
}

#[tokio::test]
async fn the_scheduled_expire_job_runs_with_threads_switched_off() {
    use wrapt_jobs::{JobDraft, Jobs, QueueSpec};
    use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

    let fx = Fx::new().await;
    create_loop_run(&fx.deps, &fx.system_cx(), short_spec(&fx, "L-6/run-1"))
        .await
        .unwrap();
    grants::settle(&fx.deps).await.unwrap();
    assert_eq!(status_of(&fx, "TH-1").await, "provisioning");

    // Threads are switched off and the orphan is past deadline + ten minutes.
    fx.gate(false).await;
    fx.advance(3600 + 601);
    let (spec, handler) = wrapt_threads::loop_run_expire_job(fx.deps.clone());
    let jobs = Jobs::builder(fx.clock.clone())
        .queue(QueueSpec::new("maintenance", 1))
        .job_kind(spec, handler)
        .build()
        .unwrap();
    let mut tx = fx.tx().await;
    jobs.enqueue(
        &mut tx,
        JobDraft::new("threads.loop_run.expire", &json!({})),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let report = drain_until_idle(&jobs, fx.test.db(), DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(report.completed, 1, "{report:?}");
    assert_eq!(status_of(&fx, "TH-1").await, "suspended");
}
