//! The kill switch and the identity consumers (plan D13, THR-FR-63, THR-FR-143, ADR-0057
//! control 13): stop revokes at once and is audited; freezing a person stops their threads and
//! refuses starts; three identity events suspend threads, each deduplicated.

use serde_json::{Value, json};
use wrapt_events::Event;
use wrapt_threads::kill;
use wrapt_threads_api::{FreezeUser, ThreadsAdminService, ThreadsError, UnfreezeUser};

use crate::support::{Fx, admin, member, user};

fn admin_svc(fx: &Fx) -> std::sync::Arc<dyn ThreadsAdminService> {
    kill::admin_service(fx.deps.clone())
}

async fn status(fx: &Fx, n: i64) -> String {
    sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = $1")
        .bind(n)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn revoked(fx: &Fx, sandbox: &str) -> bool {
    fx.deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), sandbox)
        .await
        .map(|g| g.revoked_at.is_some())
        .unwrap_or(true)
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

#[tokio::test]
async fn stop_revokes_the_grant_at_once_and_is_audited() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    assert!(!revoked(&fx, "th-1").await);
    fx.service
        .stop(&fx.cx(member(1)), &t.summary.key, None)
        .await
        .unwrap();
    assert!(revoked(&fx, "th-1").await);
    assert_eq!(status(&fx, 1).await, "suspended");
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = 'threads.stopped'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn freezing_a_person_stops_their_threads_and_refuses_starts_until_unfrozen() {
    let fx = Fx::new().await;
    fx.start("one").await;
    fx.start("two").await;
    fx.service
        .create(&fx.cx(member(2)), crate::support::start_input("bobs"))
        .await
        .unwrap();
    let boss = fx.admin_cx();
    let view = admin_svc(&fx)
        .freeze_user(
            &boss,
            FreezeUser {
                user_id: user(1),
                reason: Some("laptop lost".into()),
            },
        )
        .await
        .unwrap();
    assert!(view.frozen);
    assert_eq!(view.stopped, 2);
    assert_eq!(
        (
            status(&fx, 1).await,
            status(&fx, 2).await,
            status(&fx, 3).await
        ),
        (
            "suspended".into(),
            "suspended".into(),
            "provisioning".into()
        )
    );
    assert!(
        revoked(&fx, "th-1").await && revoked(&fx, "th-2").await && !revoked(&fx, "th-3").await
    );
    // Starts, resumes and retries are refused with agents_frozen.
    let ann = fx.cx(member(1));
    let err = fx
        .service
        .create(&ann, crate::support::start_input("again"))
        .await
        .unwrap_err();
    assert_eq!(err, ThreadsError::AgentsFrozen);
    assert_eq!(
        fx.service.resume(&ann, "TH-1", None).await.unwrap_err(),
        ThreadsError::AgentsFrozen
    );
    // Repeating the freeze stops nothing more; one audit row per call.
    assert_eq!(
        admin_svc(&fx)
            .freeze_user(
                &boss,
                FreezeUser {
                    user_id: user(1),
                    reason: None
                }
            )
            .await
            .unwrap()
            .stopped,
        0
    );
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = 'threads.user_frozen'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(n, 2);
    let view = admin_svc(&fx)
        .unfreeze_user(&boss, UnfreezeUser { user_id: user(1) })
        .await
        .unwrap();
    assert!(!view.frozen);
    // Stopped threads stay suspended; the owner can resume and start again.
    assert_eq!(status(&fx, 1).await, "suspended");
    fx.service.resume(&ann, "TH-1", None).await.unwrap();
    fx.service
        .create(&ann, crate::support::start_input("again"))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_moves_freeze_suspends_every_live_thread_revokes_their_grants_and_needs_an_admin() {
    let fx = Fx::new().await;
    fx.start("one").await;
    fx.start("two").await;
    fx.service
        .create(&fx.cx(member(2)), crate::support::start_input("bobs"))
        .await
        .unwrap();
    // A member (or an agent) may not stop everything.
    assert_eq!(
        fx.service
            .stop_all_for_move(&fx.cx(member(2)))
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    // The system context of the freeze passes; so does an admin.
    let system = wrapt_core::Ctx::system("relocation.freeze", fx.clock.clone());
    assert_eq!(fx.service.stop_all_for_move(&system).await.unwrap(), 3);
    for n in 1..=3 {
        assert_eq!(status(&fx, n).await, "suspended");
    }
    assert!(revoked(&fx, "th-1").await && revoked(&fx, "th-2").await && revoked(&fx, "th-3").await);
    // Repeating it stops nothing more, and one audit row records each call.
    assert_eq!(fx.service.stop_all_for_move(&system).await.unwrap(), 0);
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'threads.stopped_for_move'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 2);
    // Stopped threads stay suspended: the owner resumes them.
    fx.service
        .resume(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
}

#[tokio::test]
async fn freezing_needs_an_administrator_with_a_recent_sign_in() {
    let fx = Fx::new().await;
    fx.start("one").await;
    let svc = admin_svc(&fx);
    let input = || FreezeUser {
        user_id: user(1),
        reason: None,
    };
    assert_eq!(
        svc.freeze_user(&fx.cx(member(2)), input())
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    assert_eq!(
        svc.freeze_user(&fx.stale_admin_cx(), input())
            .await
            .unwrap_err(),
        ThreadsError::StepUpRequired
    );
    let (actor, principal) = crate::support::agent(4);
    let agent_cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    assert_eq!(
        svc.freeze_user(&agent_cx, input()).await.unwrap_err(),
        ThreadsError::Forbidden
    );
    let _ = admin(4);
    // An unknown person is a validation error.
    assert!(matches!(
        svc.freeze_user(
            &fx.admin_cx(),
            FreezeUser {
                user_id: user(99),
                reason: None
            }
        )
        .await
        .unwrap_err(),
        ThreadsError::Invalid(_)
    ));
}

#[tokio::test]
async fn agents_frozen_suspends_every_live_thread_once() {
    let fx = Fx::new().await;
    fx.start("one").await;
    fx.service
        .create(&fx.cx(member(2)), crate::support::start_input("two"))
        .await
        .unwrap();
    let ev = fixture("identity.agents.frozen", &json!({"epoch": 2}));
    kill::handle(&fx.deps, kill::AGENTS_FROZEN_CONSUMER, &ev)
        .await
        .unwrap();
    assert_eq!(
        (status(&fx, 1).await, status(&fx, 2).await),
        ("suspended".into(), "suspended".into())
    );
    assert!(revoked(&fx, "th-1").await && revoked(&fx, "th-2").await);
    // A resumed thread is not suspended again by a redelivery of the same event.
    fx.service
        .resume(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    kill::handle(&fx.deps, kill::AGENTS_FROZEN_CONSUMER, &ev)
        .await
        .unwrap();
    assert_ne!(status(&fx, 1).await, "suspended");
}

#[tokio::test]
async fn a_deactivated_owner_loses_their_threads_only() {
    let fx = Fx::new().await;
    fx.start("ann").await;
    fx.service
        .create(&fx.cx(member(2)), crate::support::start_input("bob"))
        .await
        .unwrap();
    let ev = fixture(
        "identity.user.deactivated",
        &json!({
        "user_id": user(1), "from": "active", "status": "deactivated", "by": user(4)}),
    );
    kill::handle(&fx.deps, kill::USER_DEACTIVATED_CONSUMER, &ev)
        .await
        .unwrap();
    assert_eq!(
        (status(&fx, 1).await, status(&fx, 2).await),
        ("suspended".into(), "provisioning".into())
    );
    kill::handle(&fx.deps, kill::USER_DEACTIVATED_CONSUMER, &ev)
        .await
        .unwrap();
    // A redelivery does nothing: the consumer row records the event.
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM threads.processed_event WHERE consumer = $1")
            .bind(kill::USER_DEACTIVATED_CONSUMER)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn a_grant_revoked_by_someone_else_suspends_the_thread_but_our_own_revocations_do_not() {
    let fx = Fx::new().await;
    fx.start("work").await;
    let grants = fx.deps.identity.agent_grants();
    let grant = grants
        .latest_for_sandbox(&fx.system_cx(), "th-1")
        .await
        .unwrap();
    let payload = json!({"kind":"agent","change":"revoked","grant_id":grant.id.to_string(),"user_id":user(1)});
    // Amended or granted: nothing. A grant that is still live: nothing (the revocation is not
    // in effect yet or belongs to another grant).
    let amended = fixture(
        "identity.grant.changed",
        &json!({"kind":"agent","change":"amended","grant_id":grant.id.to_string()}),
    );
    kill::handle(&fx.deps, kill::GRANT_CHANGED_CONSUMER, &amended)
        .await
        .unwrap();
    assert_eq!(status(&fx, 1).await, "provisioning");
    // Revoked by an administrator with a foreign reason.
    grants
        .revoke(&fx.system_cx(), grant.id, "admin_revoked")
        .await
        .unwrap();
    let ev = fixture("identity.grant.changed", &payload);
    kill::handle(&fx.deps, kill::GRANT_CHANGED_CONSUMER, &ev)
        .await
        .unwrap();
    assert_eq!(status(&fx, 1).await, "suspended");
    // Revoked by Threads itself (a stop): the thread is already where it should be, and a
    // resumed thread is not touched by the old event.
    fx.service
        .resume(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let again = fixture("identity.grant.changed", &payload);
    kill::handle(&fx.deps, kill::GRANT_CHANGED_CONSUMER, &again)
        .await
        .unwrap();
    assert_ne!(
        status(&fx, 1).await,
        "suspended",
        "an old grant's revocation does not hit the new one"
    );
    fx.service
        .stop(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    let stopped_grant = grants
        .latest_for_sandbox(&fx.system_cx(), "th-1")
        .await
        .unwrap();
    assert!(
        stopped_grant
            .revoked_reason
            .as_deref()
            .unwrap()
            .starts_with("thread_")
    );
}

/// Puts thread `n`'s sandbox on `runner` in `state` with `desired`.
async fn put_sandbox(fx: &Fx, n: i64, runner: &str, state: &str, desired: &str) {
    sqlx::query(
        "UPDATE threads.sandbox SET runner = $2, state = $3, desired_state = $4 \
         WHERE thread_id = (SELECT id FROM threads.thread WHERE number = $1)",
    )
    .bind(n)
    .bind(runner)
    .bind(state)
    .bind(desired)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// A lease on `profile` that lapses in `expires_in` seconds (negative: already lapsed).
async fn lease(fx: &Fx, profile: &str, expires_in: i64) {
    sqlx::query(
        "INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) \
         VALUES ($1, 'cp-1', 1, true, $2, $3)",
    )
    .bind(profile)
    .bind(crate::support::plus(fx.now(), expires_in))
    .bind(fx.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn settling(fx: &Fx) -> u32 {
    fx.service
        .sandboxes_settling_for_move(&fx.system_cx())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_sandbox_with_work_in_flight_on_a_live_lease_is_still_settling() {
    let fx = Fx::new().await;
    fx.start("one").await;
    lease(&fx, "box-1", 60).await;
    assert_eq!(settling(&fx).await, 0, "no sandbox sits on the lease yet");
    for (state, desired) in [
        ("claiming", "running"),
        ("attaching", "running"),
        ("booting", "running"),
        ("suspending", "suspended"),
        ("suspending", "running"),
        ("resuming", "running"),
        ("ready", "suspended"),
        ("ready", "cold"),
    ] {
        put_sandbox(&fx, 1, "box-1", state, desired).await;
        assert_eq!(settling(&fx).await, 1, "{state} with desired {desired}");
    }
}

#[tokio::test]
async fn a_sandbox_that_is_running_or_settled_is_not_waited_for() {
    let fx = Fx::new().await;
    fx.start("one").await;
    lease(&fx, "box-1", 60).await;
    put_sandbox(&fx, 1, "box-1", "ready", "running").await;
    assert_eq!(settling(&fx).await, 0, "a ready sandbox that should run");
    for state in [
        "suspended_hot",
        "suspended_cold",
        "terminated",
        "failed",
        "pending",
    ] {
        put_sandbox(&fx, 1, "box-1", state, "suspended").await;
        assert_eq!(settling(&fx).await, 0, "{state}");
    }
}

#[tokio::test]
async fn a_sandbox_that_no_polling_runner_drives_is_not_waited_for() {
    let fx = Fx::new().await;
    fx.start("one").await;
    put_sandbox(&fx, 1, "box-1", "suspending", "suspended").await;
    assert_eq!(settling(&fx).await, 0, "no lease at all");
    lease(&fx, "box-1", 60).await;
    assert_eq!(settling(&fx).await, 1);
    // The runner stops polling: its lease lapses and the freeze stops waiting.
    fx.advance(61);
    assert_eq!(settling(&fx).await, 0, "a lapsed lease");
}

#[tokio::test]
async fn counting_the_settling_sandboxes_needs_an_administrator_and_refuses_agents() {
    let fx = Fx::new().await;
    fx.start("one").await;
    assert_eq!(
        fx.service
            .sandboxes_settling_for_move(&fx.cx(member(2)))
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    let (actor, principal) = crate::support::agent(1);
    let agent = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    assert_eq!(
        fx.service
            .sandboxes_settling_for_move(&agent)
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    fx.service
        .sandboxes_settling_for_move(&fx.cx(admin(1)))
        .await
        .unwrap();
}
