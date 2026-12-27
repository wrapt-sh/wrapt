//! Handover (plan D16, THR-FR-62): request, accept and decline, the seat check, and the
//! scrubbing barrier before the new owner takes over.

use serde_json::json;
use wrapt_core::principal::DataClass;
use wrapt_threads_api::{
    AddMember, HandoverPhase, MemberRole, RequestHandover, ThreadStatus, ThreadsError,
};

use crate::support::*;

fn to(n: u128) -> RequestHandover {
    RequestHandover { to: user(n) }
}

async fn suspended(fx: &Fx) -> String {
    let t = fx.start("work").await;
    let cx = fx.cx(member(1));
    fx.service.suspend(&cx, &t.summary.key, None).await.unwrap();
    fx.report_sandbox(&t.summary.key, "suspended_hot").await;
    t.summary.key
}

#[tokio::test]
async fn the_owner_requests_and_the_new_owner_accepts_a_suspended_thread() {
    let fx = Fx::new().await;
    let key = suspended(&fx).await;
    let acquired_before = fx.leases.acquired.lock().unwrap().len();
    let requested = fx
        .service
        .request_handover(&fx.cx(member(1)), &key, to(2))
        .await
        .unwrap();
    let pending = requested.handover.expect("a pending handover");
    assert_eq!((pending.from_user, pending.to_user), (user(1), user(2)));
    assert_eq!(pending.phase, HandoverPhase::Requested);
    assert_eq!(
        requested.summary.owner_id,
        user(1),
        "nothing changes until acceptance"
    );
    assert_eq!(
        fx.events("threads.thread.handover_requested").await.len(),
        1
    );

    let done = fx
        .service
        .accept_handover(&fx.cx(member(2)), &key)
        .await
        .unwrap();
    assert_eq!(done.summary.owner_id, user(2));
    assert!(done.handover.is_none());
    let roles: Vec<_> = done.members.iter().map(|m| (m.user_id, m.role)).collect();
    assert!(roles.contains(&(user(2), MemberRole::Owner)));
    assert!(
        roles.contains(&(user(1), MemberRole::Collaborator)),
        "the old owner stays as collaborator"
    );
    // A suspended thread holds no seat: the new owner's is leased when it resumes.
    assert_eq!(fx.leases.acquired.lock().unwrap().len(), acquired_before);
    assert_eq!(fx.events("threads.thread.handed_over").await.len(), 1);
    // The old owner may still read the thread and has lost the owner's powers.
    assert_eq!(
        fx.service
            .stop(&fx.cx(member(1)), &key, None)
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    let phase: String = sqlx::query_scalar(
        "SELECT phase FROM threads.thread_handover ORDER BY requested_at DESC LIMIT 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(phase, "completed");
}

#[tokio::test]
async fn a_running_thread_waits_for_the_scrub_before_the_new_owner_takes_over() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let key = t.summary.key.clone();
    fx.service
        .request_handover(&fx.cx(member(1)), &key, to(2))
        .await
        .unwrap();
    let scrubbing = fx
        .service
        .accept_handover(&fx.cx(member(2)), &key)
        .await
        .unwrap();
    // The old owner stays until the credential is confirmed gone.
    assert_eq!(scrubbing.summary.owner_id, user(1));
    assert_eq!(
        scrubbing.handover.as_ref().unwrap().phase,
        HandoverPhase::Scrubbing
    );
    assert_eq!(
        fx.leases.released.lock().unwrap().len(),
        1,
        "the old lease is releasing"
    );
    let commands: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM threads.driver_command WHERE thread_id = (SELECT id FROM threads.thread WHERE number = 1)",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(commands, ["scrub_credentials"]);
    // A delayed acknowledgement: nothing has changed, the new owner has no seat yet.
    assert_eq!(fx.leases.acquired.lock().unwrap().len(), 1);
    let reread = fx.service.get(&fx.cx(member(2)), &key).await.unwrap();
    assert_eq!(reread.summary.owner_id, user(1));
    // The acknowledgement arrives (the internal API of G6 calls this).
    wrapt_threads::handover::complete_scrubbing(&fx.deps, &key)
        .await
        .unwrap();
    let done = fx.service.get(&fx.cx(member(2)), &key).await.unwrap();
    assert_eq!(done.summary.owner_id, user(2));
    assert_eq!(
        fx.leases.acquired.lock().unwrap().len(),
        2,
        "the new seat comes after the barrier"
    );
    // The second call (a replayed acknowledgement) changes nothing.
    wrapt_threads::handover::complete_scrubbing(&fx.deps, &key)
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .get(&fx.cx(member(2)), &key)
            .await
            .unwrap()
            .summary
            .version,
        done.summary.version
    );
}

#[tokio::test]
async fn a_lost_acknowledgement_leaves_the_handover_scrubbing() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    fx.service
        .request_handover(&fx.cx(member(1)), &t.summary.key, to(2))
        .await
        .unwrap();
    fx.service
        .accept_handover(&fx.cx(member(2)), &t.summary.key)
        .await
        .unwrap();
    fx.advance(3600);
    let after = fx
        .service
        .get(&fx.cx(member(1)), &t.summary.key)
        .await
        .unwrap();
    assert_eq!(after.summary.owner_id, user(1));
    assert_eq!(after.handover.unwrap().phase, HandoverPhase::Scrubbing);
    // The sandbox reports the machine detached: that is a confirmation as well.
    fx.report_sandbox(&t.summary.key, "suspended_hot").await;
    wrapt_threads::handover::complete_scrubbing(&fx.deps, &t.summary.key)
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .get(&fx.cx(member(1)), &t.summary.key)
            .await
            .unwrap()
            .summary
            .owner_id,
        user(2)
    );
}

#[tokio::test]
async fn accepting_needs_an_eligible_seat() {
    let fx = Fx::new().await;
    let key = suspended(&fx).await;
    fx.service
        .request_handover(&fx.cx(member(1)), &key, to(2))
        .await
        .unwrap();
    fx.leases.set_eligible(false);
    assert_eq!(
        fx.service
            .accept_handover(&fx.cx(member(2)), &key)
            .await
            .unwrap_err(),
        ThreadsError::NoEligibleSeat
    );
    let still = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(still.summary.owner_id, user(1));
    assert_eq!(still.handover.unwrap().phase, HandoverPhase::Requested);
    fx.leases.set_eligible(true);
    assert!(
        fx.service
            .accept_handover(&fx.cx(member(2)), &key)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn the_new_owner_must_hold_every_class() {
    let fx = Fx::new().await;
    // Ann and Bob hold revenue and crm.pii; Eve holds revenue only. Bob is a collaborator.
    let key = crate::visibility::two_class_thread(&fx).await;
    let ann = crate::visibility::ann(&fx);
    // Eve cannot read the thread, so she cannot be asked.
    let e = fx
        .service
        .request_handover(&ann, &key, to(5))
        .await
        .unwrap_err();
    assert!(matches!(e, ThreadsError::Invalid(_)), "{e:?}");
    // Bob holds both: the request goes through.
    fx.service
        .request_handover(&ann, &key, to(2))
        .await
        .unwrap();
    // Identity takes crm.pii away before he accepts. His session still claims both (a cached
    // credential), but the new owner's classes are read from identity: 409.
    fx.lose(2, DataClass::CrmPii).await;
    let stale = fx.cx(with_classes(
        member(2),
        &[DataClass::Revenue, DataClass::CrmPii],
    ));
    let e = fx.service.accept_handover(&stale, &key).await.unwrap_err();
    assert!(matches!(e, ThreadsError::Conflict(_)), "{e:?}");
    // With the honest principal the thread is hidden from him altogether.
    let honest = fx.cx(with_classes(member(2), &[DataClass::Revenue]));
    assert_eq!(
        fx.service.accept_handover(&honest, &key).await.unwrap_err(),
        ThreadsError::NotFound
    );
    let owner: uuid::Uuid =
        sqlx::query_scalar("SELECT owner_id FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(owner, user(1).as_uuid(), "the thread did not move");
}

#[tokio::test]
async fn decline_and_withdraw_end_the_request() {
    let fx = Fx::new().await;
    let key = suspended(&fx).await;
    fx.service
        .request_handover(&fx.cx(member(1)), &key, to(2))
        .await
        .unwrap();
    let declined = fx
        .service
        .decline_handover(&fx.cx(member(2)), &key)
        .await
        .unwrap();
    assert!(declined.handover.is_none());
    assert_eq!(declined.summary.owner_id, user(1));
    assert_eq!(fx.events("threads.thread.handover_declined").await.len(), 1);
    // The owner withdraws a request the same way.
    fx.service
        .request_handover(&fx.cx(member(1)), &key, to(2))
        .await
        .unwrap();
    fx.service
        .decline_handover(&fx.cx(member(1)), &key)
        .await
        .unwrap();
    // Nothing pending: both are conflicts now.
    assert!(matches!(
        fx.service
            .accept_handover(&fx.cx(member(2)), &key)
            .await
            .unwrap_err(),
        ThreadsError::Conflict(_) | ThreadsError::NotFound
    ));
}

#[tokio::test]
async fn who_may_request_and_who_may_accept() {
    let fx = Fx::new().await;
    let key = suspended(&fx).await;
    let owner = fx.cx(member(1));
    // Not a member of the thread's roles: forbidden for a plain member.
    assert_eq!(
        fx.service
            .request_handover(&fx.cx(member(5)), &key, to(2))
            .await
            .unwrap_err(),
        ThreadsError::Forbidden
    );
    // Not yourself, not a guest, not an unknown person.
    for target in [1, 3, 99] {
        let e = fx
            .service
            .request_handover(&owner, &key, to(target))
            .await
            .unwrap_err();
        assert!(matches!(e, ThreadsError::Invalid(_)), "{target}: {e:?}");
    }
    // An administrator may hand a thread over.
    fx.service
        .request_handover(&fx.cx(admin(4)), &key, to(2))
        .await
        .unwrap();
    // One open request at a time.
    assert!(matches!(
        fx.service
            .request_handover(&owner, &key, to(5))
            .await
            .unwrap_err(),
        ThreadsError::Conflict(_)
    ));
    // Only the proposed owner accepts.
    for who in [fx.cx(member(5)), owner.clone()] {
        assert!(matches!(
            fx.service.accept_handover(&who, &key).await.unwrap_err(),
            ThreadsError::Forbidden | ThreadsError::Conflict(_)
        ));
    }
    assert!(
        fx.service
            .accept_handover(&fx.cx(member(2)), &key)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_private_thread_can_only_go_to_someone_who_can_read_it() {
    let fx = Fx::new().await;
    let ann = fx.cx(member(1));
    let t = fx
        .service
        .create(&ann, input(json!({"goal": "x", "private": true})))
        .await
        .unwrap();
    fx.service
        .suspend(&ann, &t.summary.key, None)
        .await
        .unwrap();
    fx.report_sandbox(&t.summary.key, "suspended_hot").await;
    let e = fx
        .service
        .request_handover(&ann, &t.summary.key, to(2))
        .await
        .unwrap_err();
    assert!(matches!(e, ThreadsError::Invalid(_)), "{e:?}");
    fx.service
        .add_member(
            &ann,
            &t.summary.key,
            AddMember {
                user_id: user(2),
                role: MemberRole::Collaborator,
            },
        )
        .await
        .unwrap();
    fx.service
        .request_handover(&ann, &t.summary.key, to(2))
        .await
        .unwrap();
    let done = fx
        .service
        .accept_handover(&fx.cx(member(2)), &t.summary.key)
        .await
        .unwrap();
    assert_eq!(done.summary.owner_id, user(2));
    // The old owner is still a member, so the private thread stays readable to them.
    assert!(fx.service.get(&ann, &t.summary.key).await.is_ok());
    assert_ne!(done.summary.status, ThreadStatus::Failed);
}

async fn freeze(fx: &Fx, n: u128) {
    wrapt_threads::kill::admin_service(fx.deps.clone())
        .freeze_user(
            &fx.admin_cx(),
            wrapt_threads_api::FreezeUser {
                user_id: user(n),
                reason: Some("laptop lost".into()),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_frozen_recipient_cannot_be_asked_or_accept_a_handover() {
    let fx = Fx::new().await;
    let key = suspended(&fx).await;
    // Frozen before the request: refused.
    freeze(&fx, 2).await;
    assert_eq!(
        fx.service
            .request_handover(&fx.cx(member(1)), &key, to(2))
            .await
            .unwrap_err(),
        ThreadsError::AgentsFrozen
    );
    // Frozen after the request but before the acceptance: the accept is refused.
    wrapt_threads::kill::admin_service(fx.deps.clone())
        .unfreeze_user(
            &fx.admin_cx(),
            wrapt_threads_api::UnfreezeUser { user_id: user(2) },
        )
        .await
        .unwrap();
    fx.service
        .request_handover(&fx.cx(member(1)), &key, to(2))
        .await
        .unwrap();
    freeze(&fx, 2).await;
    assert_eq!(
        fx.service
            .accept_handover(&fx.cx(member(2)), &key)
            .await
            .unwrap_err(),
        ThreadsError::AgentsFrozen
    );
    let still = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(still.summary.owner_id, user(1));
    assert_eq!(still.handover.unwrap().phase, HandoverPhase::Requested);
}

#[tokio::test]
async fn a_freeze_that_lands_during_scrubbing_stops_the_completion_from_leasing() {
    let fx = Fx::new().await;
    let t = fx.start("work").await;
    let key = t.summary.key.clone();
    fx.service
        .request_handover(&fx.cx(member(1)), &key, to(2))
        .await
        .unwrap();
    fx.service
        .accept_handover(&fx.cx(member(2)), &key)
        .await
        .unwrap();
    let acquired = fx.leases.acquired.lock().unwrap().len();
    // The recipient is frozen while the old credential is being scrubbed.
    freeze(&fx, 2).await;
    wrapt_threads::handover::complete_scrubbing(&fx.deps, &key)
        .await
        .unwrap();
    // The hand-over ends, but the new owner gets no seat and no grant, and the thread is stopped
    // the way a freeze stops a person's threads.
    assert_eq!(fx.leases.acquired.lock().unwrap().len(), acquired);
    let after = fx.service.get(&fx.cx(member(2)), &key).await.unwrap();
    assert_eq!(after.summary.owner_id, user(2));
    assert_eq!(after.summary.status, ThreadStatus::Suspended);
    let live_grant = fx
        .deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), "th-1")
        .await
        .map(|g| g.revoked_at.is_none())
        .unwrap_or(false);
    assert!(!live_grant, "no live grant for a frozen owner");
}

// ---- OV4a group C: the pinned runner's allowed_for ----------------------------------------

async fn on_runner(fx: &Fx, users: &[u128]) -> String {
    let mut p = wrapt_threads::runner::NewProfile {
        name: "lima".to_owned(),
        kind: "k8s".to_owned(),
        config: json!({"namespace": "lima"}),
        secret_refs: json!({}),
        capabilities: json!({"docker_in_thread": "unprivileged"}),
        backend_identity: Some("k8s:test/lima".to_owned()),
        allowed_for: wrapt_threads_api::AllowedFor::default(),
        enabled: true,
        by: None,
    };
    p.allowed_for = wrapt_threads_api::AllowedFor {
        mode: wrapt_threads_api::AllowedMode::Listed,
        users: users.iter().map(|n| user(*n).as_uuid()).collect(),
    };
    wrapt_threads::runner::create_profile(&fx.deps, &p)
        .await
        .unwrap();
    fx.live("lima").await;
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "work", "runner": "lima"})),
        )
        .await
        .unwrap()
        .summary
        .key
}

async fn set_allowed(fx: &Fx, users: &[u128]) {
    let value = wrapt_threads_api::AllowedFor {
        mode: wrapt_threads_api::AllowedMode::Listed,
        users: users.iter().map(|n| user(*n).as_uuid()).collect(),
    };
    sqlx::query("UPDATE threads.runner_profile SET allowed_for = $1 WHERE name = 'lima'")
        .bind(serde_json::to_value(value).unwrap())
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn phase_of(fx: &Fx) -> String {
    sqlx::query_scalar(
        "SELECT phase FROM threads.thread_handover ORDER BY requested_at DESC LIMIT 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn accepting_refuses_a_recipient_the_pinned_runner_does_not_allow() {
    // Running thread.
    let fx = Fx::new().await;
    let key = on_runner(&fx, &[1]).await;
    fx.service
        .request_handover(&fx.cx(member(1)), &key, to(2))
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .accept_handover(&fx.cx(member(2)), &key)
            .await
            .unwrap_err(),
        ThreadsError::RunnerNotAllowed
    );
    let still = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(still.summary.owner_id, user(1));
    assert_eq!(still.handover.unwrap().phase, HandoverPhase::Requested);

    // Suspended thread.
    let fx = Fx::new().await;
    let key = on_runner(&fx, &[1]).await;
    fx.service
        .suspend(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    fx.report_sandbox(&key, "suspended_hot").await;
    fx.service
        .request_handover(&fx.cx(member(1)), &key, to(2))
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .accept_handover(&fx.cx(member(2)), &key)
            .await
            .unwrap_err(),
        ThreadsError::RunnerNotAllowed
    );
    set_allowed(&fx, &[1, 2]).await;
    assert!(
        fx.service
            .accept_handover(&fx.cx(member(2)), &key)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_recipient_who_lost_eligibility_gets_a_durable_refusal_at_completion() {
    let fx = Fx::new().await;
    let key = on_runner(&fx, &[1, 2]).await;
    fx.service
        .request_handover(&fx.cx(member(1)), &key, to(2))
        .await
        .unwrap();
    let scrubbing = fx
        .service
        .accept_handover(&fx.cx(member(2)), &key)
        .await
        .unwrap();
    assert_eq!(scrubbing.handover.unwrap().phase, HandoverPhase::Scrubbing);
    let acquired = fx.leases.acquired.lock().unwrap().len();
    // The recipient loses the runner while the old credential is scrubbed.
    set_allowed(&fx, &[1]).await;
    wrapt_threads::handover::complete_scrubbing(&fx.deps, &key)
        .await
        .unwrap();

    let after = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(after.summary.owner_id, user(1), "the owner is kept");
    assert_eq!(after.summary.status, ThreadStatus::Suspended);
    assert!(after.handover.is_none());
    assert_eq!(phase_of(&fx).await, "cancelled");
    assert_eq!(fx.leases.acquired.lock().unwrap().len(), acquired);
    assert_eq!(
        fx.leases.released.lock().unwrap().last().unwrap().1,
        "handover_runner_not_allowed"
    );
    assert_eq!(fx.events("threads.thread.handed_over").await.len(), 0);

    // Replaying the acknowledgement changes nothing.
    let released = fx.leases.released.lock().unwrap().len();
    wrapt_threads::handover::complete_scrubbing(&fx.deps, &key)
        .await
        .unwrap();
    let again = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(again.summary.owner_id, user(1));
    assert_eq!(again.summary.status, ThreadStatus::Suspended);
    assert_eq!(phase_of(&fx).await, "cancelled");
    assert_eq!(fx.leases.released.lock().unwrap().len(), released);

    // The owner resumes with their own seat.
    let resumed = fx
        .service
        .resume(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_ne!(resumed.summary.status, ThreadStatus::Suspended);
}
