//! The seat pool (plan D6, G5): eligibility, choice, races, the release barrier, rotation.

use serde_json::json;
use wrapt_threads::pool::{confirm_released, deliver_seat, lease_fence_is_current, report_limit};
use wrapt_threads_api::internal::{LimitReport, LimitSignal};
use wrapt_threads_api::{
    BucketProvider, BucketSharing, ListThreads, ThreadAgent, ThreadGroup, ThreadStatus,
    ThreadsError, WaitingReason,
};

use crate::support::*;

async fn start_as(fx: &Fx, n: u128, goal: &str) -> wrapt_threads_api::Thread {
    fx.service
        .create(&fx.cx(member(n)), start_input(goal))
        .await
        .unwrap()
}

/// A Claude Code thread of member `n` that is refused because they have no usable Claude
/// account (OS5b-1 D5).
async fn refused_as(fx: &Fx, n: u128, goal: &str) {
    let e = fx
        .service
        .create(
            &fx.cx(member(n)),
            input(json!({"goal": goal, "agent": "claude"})),
        )
        .await
        .unwrap_err();
    match e {
        ThreadsError::Invalid(errors) => {
            assert_eq!(
                (errors[0].pointer.as_str(), errors[0].code.as_str()),
                ("/agent", "not_connected"),
                "{goal}"
            );
        }
        other => panic!("{goal}: expected not_connected, got {other:?}"),
    }
}

/// A pooled account of `provider` that is cooling for an hour: the person is connected and a
/// thread queues.
async fn cooling_account(fx: &Fx, label: &str, provider: BucketProvider, holder: Option<u128>) {
    let (credential_type, secret) = match provider {
        BucketProvider::Openai => (
            wrapt_threads_api::CredentialType::CodexAuthJson,
            pooling::CODEX_JSON,
        ),
        _ => (
            wrapt_threads_api::CredentialType::ClaudeOauthToken,
            pooling::TOKEN_C,
        ),
    };
    let sharing = if holder.is_some() {
        BucketSharing::Personal
    } else {
        BucketSharing::Pooled
    };
    let b = fx.bucket(label, provider, sharing, holder, 1).await;
    fx.pool_service()
        .set_credential(
            &fx.admin_cx(),
            b.id,
            wrapt_threads_api::SetCredential {
                credential_type,
                secret: secret.to_owned(),
            },
        )
        .await
        .unwrap();
    sqlx::query(
        "UPDATE threads.capacity_bucket SET status = 'cooling', cooling_until = $2 WHERE id = $1",
    )
    .bind(b.id.as_uuid())
    .bind(plus(fx.now(), 3600))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

fn hit(fence: i64, resets_at: Option<wrapt_core::Timestamp>) -> LimitReport {
    LimitReport {
        generation: 1,
        lease_fence: u64::try_from(fence).unwrap(),
        signal: LimitSignal::LimitHit,
        resets_at,
        five_hour_pct: None,
        weekly_pct: None,
    }
}

/// OS5b-1 D5 (THR-FR-06 as amended): a thread for a provider the person has no account of is
/// refused with the reason, instead of queueing for a seat that never comes. Busy and cooling
/// accounts still queue (below).
#[tokio::test]
async fn no_bucket_refuses_the_thread() {
    let fx = Fx::with_pool().await;
    let e = fx
        .service
        .create(&fx.cx(member(1)), start_input("work"))
        .await
        .unwrap_err();
    let ThreadsError::Invalid(errors) = e else {
        panic!("expected a 422, got {e:?}");
    };
    assert_eq!(
        (errors[0].pointer.as_str(), errors[0].code.as_str()),
        ("/agent", "not_connected")
    );
    assert_eq!(fx.thread_count().await, 0);
    assert_eq!(fx.lease_count("active").await, 0);
}

#[tokio::test]
async fn a_free_pooled_seat_with_acceptance_leases_and_the_detail_names_the_bucket() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    fx.accept_pooled().await;
    let t = start_as(&fx, 1, "work").await;
    assert_eq!(t.summary.status, ThreadStatus::Provisioning);
    // The seat is not shown to a member (D8); an administrator's view names it with its plan.
    assert!(t.bucket.is_none());
    assert_eq!(fx.seat_label(&t.summary.key).await, "claude-pool-01");
    let seat = fx.pool_service().buckets(&fx.admin_cx()).await.unwrap();
    assert_eq!(seat[0].plan, "Claude Max");
    assert_eq!(seat[0].in_use, 1);
    assert_eq!(
        fx.leases_of(&t.summary.key).await,
        vec![("active".into(), 1)]
    );
    let acquired = fx.events("threads.lease.acquired").await;
    assert_eq!(acquired.len(), 1);
}

#[tokio::test]
async fn pooled_seats_need_a_recorded_acceptance() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    assert_eq!(
        start_as(&fx, 1, "no acceptance yet").await.summary.status,
        ThreadStatus::Queued
    );
    fx.accept_pooled().await;
    assert_eq!(
        start_as(&fx, 2, "after the acceptance")
            .await
            .summary
            .status,
        ThreadStatus::Provisioning
    );
}

#[tokio::test]
async fn personal_and_org_seats_serve_only_their_holder() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "ann-personal",
        BucketSharing::Personal,
        Some(1),
        1,
        pooling::TOKEN_A,
    )
    .await;
    fx.seat(
        "bob-org",
        BucketSharing::OrgSeat,
        Some(2),
        1,
        pooling::TOKEN_B,
    )
    .await;
    // Bob may not use Ann's own seat, nor Ann Bob's seat; each uses theirs.
    let ann = start_as(&fx, 1, "ann").await;
    let bob = start_as(&fx, 2, "bob").await;
    assert_eq!(fx.seat_label(&ann.summary.key).await, "ann-personal");
    assert_eq!(fx.seat_label(&bob.summary.key).await, "bob-org");
    // Everyone else has no seat at all (no pooled bucket): refused (OS5b-1).
    refused_as(&fx, 5, "carl").await;
    // The second thread of the holder finds the single slot busy.
    assert_eq!(
        start_as(&fx, 1, "ann again").await.summary.status,
        ThreadStatus::Queued
    );
}

#[tokio::test]
async fn provider_status_and_slots_decide_eligibility() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    // An OpenAI bucket cannot serve Claude.
    let codex = fx
        .bucket(
            "codex-1",
            BucketProvider::Openai,
            BucketSharing::Pooled,
            None,
            1,
        )
        .await;
    fx.pool_service()
        .set_credential(
            &fx.admin_cx(),
            codex.id,
            wrapt_threads_api::SetCredential {
                credential_type: wrapt_threads_api::CredentialType::CodexAuthJson,
                secret: pooling::CODEX_JSON.to_owned(),
            },
        )
        .await
        .unwrap();
    refused_as(&fx, 1, "claude").await;
    // A bucket without a credential cannot serve anyone.
    let bare = fx
        .bucket(
            "bare",
            BucketProvider::Anthropic,
            BucketSharing::Pooled,
            None,
            1,
        )
        .await;
    refused_as(&fx, 1, "bare").await;
    // With a credential it can, until its slot is taken.
    fx.pool_service()
        .set_credential(
            &fx.admin_cx(),
            bare.id,
            wrapt_threads_api::SetCredential {
                credential_type: wrapt_threads_api::CredentialType::ClaudeOauthToken,
                secret: pooling::TOKEN_A.to_owned(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        start_as(&fx, 1, "first").await.summary.status,
        ThreadStatus::Provisioning
    );
    assert_eq!(
        start_as(&fx, 2, "second").await.summary.status,
        ThreadStatus::Queued
    );
    // Cooling, unhealthy, draining and disabled buckets lease nothing new.
    for (action, status) in [
        (wrapt_threads_api::BucketAction::Drain, "draining"),
        (wrapt_threads_api::BucketAction::Disable, "disabled"),
    ] {
        fx.pool_service()
            .bucket_action(&fx.admin_cx(), bare.id, action)
            .await
            .unwrap();
        assert_eq!(fx.bucket_status(bare.id).await, status);
        // The only account no longer counts: a new thread is refused (OS5b-1).
        refused_as(&fx, 2, "no new lease").await;
    }
}

#[tokio::test]
async fn the_holders_own_seat_comes_first_then_the_lowest_weekly_use_then_the_label() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    let a = fx
        .seat("a-pool", BucketSharing::Pooled, None, 5, pooling::TOKEN_A)
        .await;
    let b = fx
        .seat("b-pool", BucketSharing::Pooled, None, 5, pooling::TOKEN_B)
        .await;
    fx.seat(
        "z-own",
        BucketSharing::Personal,
        Some(1),
        5,
        "sk-ant-oat01-fictional-own-ZZZZ",
    )
    .await;
    for (bucket, pct) in [(a.id, 50.0), (b.id, 10.0)] {
        sqlx::query(
            "INSERT INTO threads.pool_usage (bucket_id, window_kind, used_pct, resets_at, source)
             VALUES ($1, 'weekly', $2, NULL, 'driver')",
        )
        .bind(bucket.as_uuid())
        .bind(pct)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let ann = start_as(&fx, 1, "ann").await;
    assert_eq!(
        fx.seat_label(&ann.summary.key).await,
        "z-own",
        "the holder's own seat first"
    );
    let bob = start_as(&fx, 2, "bob").await;
    assert_eq!(
        fx.seat_label(&bob.summary.key).await,
        "b-pool",
        "lowest weekly use, not the label"
    );
    // A report that has already reset counts as zero use.
    sqlx::query("UPDATE threads.pool_usage SET resets_at = $2 WHERE bucket_id = $1")
        .bind(a.id.as_uuid())
        .bind(plus(fx.now(), -60))
        .execute(fx.test.admin())
        .await
        .unwrap();
    let carl = start_as(&fx, 5, "carl").await;
    assert_eq!(fx.seat_label(&carl.summary.key).await, "a-pool");
}

#[tokio::test]
async fn twenty_concurrent_admissions_on_three_slots_lease_exactly_three() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        3,
        pooling::TOKEN_A,
    )
    .await;
    let mut tasks = Vec::new();
    for n in 0..20_u128 {
        let service = fx.service.clone();
        let cx = fx.cx(member([1, 2, 5, 6, 7][usize::try_from(n % 5).unwrap()]));
        tasks.push(tokio::spawn(async move {
            service
                .create(&cx, start_input(&format!("job {n}")))
                .await
                .unwrap()
        }));
    }
    let mut admitted = 0;
    for task in tasks {
        match task.await.unwrap().summary.status {
            ThreadStatus::Provisioning => admitted += 1,
            ThreadStatus::Queued => {}
            other => panic!("unexpected {other}"),
        }
    }
    assert_eq!(admitted, 3);
    assert_eq!(fx.lease_count("active").await, 3);
    let queued = fx
        .service
        .list(
            &fx.cx(admin(4)),
            ListThreads {
                group: Some(ThreadGroup::Open),
                limit: Some(100),
                ..ListThreads::default()
            },
        )
        .await
        .unwrap();
    // Admins cannot see private threads but these are org-visible: all 20 are listed.
    let mut positions: Vec<u32> = queued
        .items
        .iter()
        .filter_map(|t| t.queue_position)
        .collect();
    positions.sort_unstable();
    assert_eq!(positions, (1..=17).collect::<Vec<u32>>());
    // Fences are unique and monotonic.
    let fences: Vec<i64> =
        sqlx::query_scalar("SELECT fence FROM threads.pool_lease ORDER BY fence")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(fences, vec![1, 2, 3]);
}

#[tokio::test]
async fn six_seat_slots_but_max_running_two_admit_exactly_two() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        6,
        pooling::TOKEN_A,
    )
    .await;
    fx.set("threads.max_running", json!(2)).await;
    let mut tasks = Vec::new();
    for n in 0..10_u128 {
        let service = fx.service.clone();
        let cx = fx.cx(member([1, 2][usize::try_from(n % 2).unwrap()]));
        tasks.push(tokio::spawn(async move {
            service
                .create(&cx, start_input(&format!("job {n}")))
                .await
                .unwrap()
        }));
    }
    let mut admitted = 0;
    for task in tasks {
        if task.await.unwrap().summary.status == ThreadStatus::Provisioning {
            admitted += 1;
        }
    }
    assert_eq!(admitted, 2, "the VM cap, not the seat slots, decides");
    assert_eq!(
        fx.lease_count("active").await,
        2,
        "queued threads hold no seat"
    );
}

#[tokio::test]
async fn an_idle_thread_keeps_its_vm_slot() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        6,
        pooling::TOKEN_A,
    )
    .await;
    fx.set("threads.max_running", json!(1)).await;
    let first = start_as(&fx, 1, "first").await;
    fx.mark_idle(&first.summary.key).await;
    assert_eq!(
        start_as(&fx, 2, "second").await.summary.status,
        ThreadStatus::Queued
    );
}

#[tokio::test]
async fn reserved_slots_never_exceed_the_cap() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        6,
        pooling::TOKEN_A,
    )
    .await;
    // Settings are validated one at a time: loop_reserved may exceed max_running.
    fx.set("threads.max_running", json!(2)).await;
    fx.set("threads.loop_reserved", json!(50)).await;
    let options = fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(
        options.capacity_note.as_deref(),
        Some("Capacity is reserved for loop runs")
    );
    assert!(options.capacity[&ThreadAgent::Claude].would_queue);
    assert_eq!(
        start_as(&fx, 1, "x").await.summary.status,
        ThreadStatus::Queued
    );
}

#[tokio::test]
async fn the_lease_is_sticky_while_the_thread_is_active() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat("a-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_A)
        .await;
    fx.seat("b-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_B)
        .await;
    let t = start_as(&fx, 1, "work").await;
    let key = t.summary.key.clone();
    let label = fx.seat_label(&key).await;
    let patched = fx
        .service
        .update(
            &fx.cx(member(1)),
            &key,
            serde_json::from_value(json!({"title": "A new title"})).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert!(patched.bucket.is_none());
    assert_eq!(fx.seat_label(&key).await, label);
    assert_eq!(fx.leases_of(&key).await, vec![("active".into(), 1)]);
}

#[tokio::test]
async fn suspend_goes_through_releasing_and_the_slot_stays_until_the_scrub_is_confirmed() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        1,
        pooling::TOKEN_A,
    )
    .await;
    let first = start_as(&fx, 1, "first").await;
    let key = first.summary.key.clone();
    let waiting = start_as(&fx, 2, "waiting").await;
    assert_eq!(waiting.summary.status, ThreadStatus::Queued);

    fx.service
        .suspend(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(fx.leases_of(&key).await, vec![("releasing".into(), 1)]);
    // The seat is not delivered and the slot is not reused while the scrub is unconfirmed.
    assert_eq!(
        deliver_seat(&fx.deps, &key, 1).await.unwrap_err(),
        ThreadsError::ScrubPending
    );
    assert!(!lease_fence_is_current(&fx.deps, &key, 1).await.unwrap());
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        0
    );
    // A delayed acknowledgement frees the slot late.
    fx.advance(300);
    assert_eq!(confirm_released(&fx.deps, &key).await.unwrap(), 1);
    assert_eq!(fx.leases_of(&key).await, vec![("released".into(), 1)]);
    assert_eq!(fx.events("threads.lease.released").await.len(), 1);
    assert_eq!(
        deliver_seat(&fx.deps, &key, 1).await.unwrap_err(),
        ThreadsError::LeaseMoved
    );
    // A replayed confirmation changes nothing.
    assert_eq!(confirm_released(&fx.deps, &key).await.unwrap(), 0);
    // The queued thread now gets the seat.
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
    let got = fx
        .service
        .get(&fx.cx(member(2)), &waiting.summary.key)
        .await
        .unwrap();
    assert_eq!(got.summary.status, ThreadStatus::Provisioning);
    assert_eq!(fx.seat_label(&waiting.summary.key).await, "claude-pool-01");
}

#[tokio::test]
async fn finish_and_stop_release_through_the_same_barrier() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    let a = start_as(&fx, 1, "a").await;
    let b = start_as(&fx, 2, "b").await;
    fx.service
        .finish(
            &fx.cx(member(1)),
            &a.summary.key,
            serde_json::from_value(json!({"force": true})).unwrap(),
            None,
        )
        .await
        .unwrap();
    fx.service
        .stop(&fx.cx(member(2)), &b.summary.key, None)
        .await
        .unwrap();
    assert_eq!(fx.lease_count("releasing").await, 2);
    assert_eq!(fx.lease_count("released").await, 0);
    assert_eq!(confirm_released(&fx.deps, &a.summary.key).await.unwrap(), 1);
    assert_eq!(confirm_released(&fx.deps, &b.summary.key).await.unwrap(), 1);
    assert_eq!(
        fx.lease_count("active").await + fx.lease_count("releasing").await,
        0
    );
}

#[tokio::test]
async fn a_lost_acknowledgement_is_caught_by_the_watchdog_and_the_terminate_report_releases() {
    let fx = Fx::with_pool().await;
    fx.make_admin(4).await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        1,
        pooling::TOKEN_A,
    )
    .await;
    let t = start_as(&fx, 1, "work").await;
    let key = t.summary.key.clone();
    // Handover with a live machine: the old lease releases and the sandbox keeps running.
    fx.service
        .request_handover(&fx.cx(member(1)), &key, RequestHandover { to: user(2) })
        .await
        .unwrap();
    fx.service
        .accept_handover(&fx.cx(member(2)), &key)
        .await
        .unwrap();
    assert_eq!(fx.leases_of(&key).await, vec![("releasing".into(), 1)]);
    // Nine minutes: nothing happens.
    fx.advance(9 * 60);
    assert_eq!(
        wrapt_threads::pool::jobs::release_watchdog(&fx.deps)
            .await
            .unwrap(),
        0
    );
    let desired = fx.desired_state(&key).await;
    assert_eq!(desired, "running");
    // Eleven minutes with no acknowledgement: the sandbox is suspended (detach removes tmpfs).
    fx.advance(2 * 60);
    assert_eq!(wrapt_threads_pool_watchdog(&fx).await, 1);
    let desired = fx.desired_state(&key).await;
    assert_eq!(desired, "suspended");
    // Administrators are told (D6): an event the Inbox turns into an item for each of them.
    let alerts: Vec<serde_json::Value> = fx
        .events("threads.thread.suspended")
        .await
        .iter()
        .map(|e| sqlx::Row::get::<serde_json::Value, _>(e, "payload"))
        .filter(|p| p["reason"] == "release_unconfirmed")
        .collect();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(
        alerts[0]["admins"],
        serde_json::json!([user(4).to_string()])
    );
    assert!(alerts[0]["by"].is_null());
    // The lease stays releasing (never shared) and a second run does nothing.
    assert_eq!(fx.leases_of(&key).await, vec![("releasing".into(), 1)]);
    assert_eq!(wrapt_threads_pool_watchdog(&fx).await, 0);
    assert_eq!(
        deliver_seat(&fx.deps, &key, 1).await.unwrap_err(),
        ThreadsError::ScrubPending
    );
    // The control plane reports the machine detached: that confirms the release and the
    // handover completes. The machine is gone, so the new owner's seat is leased on resume.
    fx.report_sandbox(&key, "suspended_hot").await;
    wrapt_threads::handover::complete_scrubbing(&fx.deps, &key)
        .await
        .unwrap();
    assert_eq!(fx.leases_of(&key).await, vec![("released".into(), 1)]);
    let owner = fx
        .service
        .get(&fx.cx(member(2)), &key)
        .await
        .unwrap()
        .summary
        .owner_id;
    assert_eq!(owner, user(2));
    // The control plane's detach also moves the thread to suspended.
    fx.exec(
        "UPDATE threads.thread SET status = 'suspended' WHERE id = $1",
        &key,
    )
    .await;
    let resumed = fx
        .service
        .resume(&fx.cx(member(2)), &key, None)
        .await
        .unwrap();
    assert_eq!(resumed.summary.status, ThreadStatus::Resuming);
    assert_eq!(
        fx.leases_of(&key).await,
        vec![("released".into(), 1), ("active".into(), 2)]
    );
}

async fn wrapt_threads_pool_watchdog(fx: &Fx) -> usize {
    wrapt_threads::pool::jobs::release_watchdog(&fx.deps)
        .await
        .unwrap()
}

use wrapt_threads_api::RequestHandover;

#[tokio::test]
async fn limit_hit_cools_the_bucket_and_rotates_to_another_seat() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat("a-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_A)
        .await;
    let b = fx
        .seat("b-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_B)
        .await;
    let t = start_as(&fx, 1, "work").await;
    let key = t.summary.key.clone();
    assert_eq!(fx.seat_label(&key).await, "a-pool");
    let resets = plus(fx.now(), 2 * 3600);
    let ack = report_limit(&fx.deps, &key, &hit(1, Some(resets)))
        .await
        .unwrap();
    assert!(ack.cooling && ack.rotated);
    assert_eq!(ack.waiting_until, None);
    // a-pool cools until the reset time; the thread moved to b-pool with a new fence.
    let cooling: (String, Option<wrapt_core::Timestamp>) = sqlx::query_as(
        "SELECT status, cooling_until FROM threads.capacity_bucket WHERE label = 'a-pool'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(cooling.0, "cooling");
    assert_eq!(cooling.1.unwrap().as_microsecond(), resets.as_microsecond());
    assert_eq!(
        fx.leases_of(&key).await,
        vec![("releasing".into(), 1), ("active".into(), 2)]
    );
    assert_eq!(fx.events("threads.bucket.status_changed").await.len(), 1);
    assert_eq!(fx.events("threads.lease.rotated").await.len(), 1);
    let queued: Vec<String> = sqlx::query_scalar(
        "SELECT c.kind FROM threads.driver_command c JOIN threads.thread t ON t.id = c.thread_id WHERE t.number = 1 ORDER BY seq",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(queued, vec!["restart_driver"]);
    assert_eq!(fx.seat_label(&key).await, "b-pool");
    assert_eq!(fx.bucket_status(b.id).await, "ok");
    // A late report with the old fence is refused and never cools the replacement bucket.
    let stale = report_limit(&fx.deps, &key, &hit(1, None))
        .await
        .unwrap_err();
    assert_eq!(stale, ThreadsError::LeaseMoved);
    assert_eq!(fx.bucket_status(b.id).await, "ok");
    assert!(lease_fence_is_current(&fx.deps, &key, 2).await.unwrap());
    // Without a reset time the bucket cools for one hour.
    let ack = report_limit(&fx.deps, &key, &hit(2, None)).await.unwrap();
    assert!(ack.cooling && !ack.rotated, "no seat left");
    let until: wrapt_core::Timestamp = sqlx::query_scalar(
        "SELECT cooling_until FROM threads.capacity_bucket WHERE label = 'b-pool'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        until.as_microsecond(),
        plus(fx.now(), 3600).as_microsecond()
    );
}

#[tokio::test]
async fn with_no_other_seat_the_thread_waits_for_capacity_and_resumes_when_cooling_ends() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    let a = fx
        .seat(
            "only-pool",
            BucketSharing::Pooled,
            None,
            2,
            pooling::TOKEN_A,
        )
        .await;
    let t = start_as(&fx, 1, "work").await;
    let key = t.summary.key.clone();
    fx.mark_idle(&key).await;
    let resets = plus(fx.now(), 1800);
    let ack = report_limit(&fx.deps, &key, &hit(1, Some(resets)))
        .await
        .unwrap();
    assert!(ack.cooling && !ack.rotated);
    assert_eq!(
        ack.waiting_until.unwrap().as_microsecond(),
        resets.as_microsecond()
    );
    // The thread keeps its lease and shows the capacity wait.
    assert_eq!(fx.leases_of(&key).await, vec![("active".into(), 1)]);
    let got = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(got.summary.waiting_reason, Some(WaitingReason::Capacity));
    // New threads queue, and say when capacity may be back.
    let queued = start_as(&fx, 2, "later").await;
    assert_eq!(queued.summary.status, ThreadStatus::Queued);
    assert_eq!(
        queued.summary.queue_estimate.unwrap().as_microsecond(),
        resets.as_microsecond()
    );
    // Before the reset the uncool job leaves everything as it is.
    fx.advance(1000);
    assert_eq!(
        wrapt_threads::pool::jobs::uncool(&fx.deps).await.unwrap(),
        0
    );
    assert_eq!(fx.bucket_status(a.id).await, "cooling");
    // At the reset the bucket is ok again, the driver restarts on the same seat and the wait ends.
    fx.advance(900);
    assert_eq!(
        wrapt_threads::pool::jobs::uncool(&fx.deps).await.unwrap(),
        1
    );
    assert_eq!(fx.bucket_status(a.id).await, "ok");
    let got = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(got.summary.waiting_reason, None);
    let cmds: Vec<String> = sqlx::query_scalar(
        "SELECT c.kind FROM threads.driver_command c JOIN threads.thread t ON t.id = c.thread_id WHERE t.number = 1 ORDER BY seq",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(cmds, vec!["restart_driver"]);
    assert_eq!(fx.events("threads.bucket.status_changed").await.len(), 2);
    // The dispatcher admits the thread that queued meanwhile.
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
}

#[tokio::test]
async fn window_reports_update_the_meters_and_a_stale_fence_is_refused() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    let t = start_as(&fx, 1, "work").await;
    let key = t.summary.key.clone();
    let report = LimitReport {
        generation: 1,
        lease_fence: 1,
        signal: LimitSignal::WindowReport,
        resets_at: None,
        five_hour_pct: Some(42.5),
        weekly_pct: Some(12.0),
    };
    let ack = report_limit(&fx.deps, &key, &report).await.unwrap();
    assert!(!ack.cooling && !ack.rotated);
    let bucket = fx
        .pool_service()
        .buckets(&fx.admin_cx())
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(
        (bucket.five_hour_pct, bucket.weekly_pct),
        (Some(42.5), Some(12.0))
    );
    let mut stale = report.clone();
    stale.lease_fence = 9;
    assert_eq!(
        report_limit(&fx.deps, &key, &stale).await.unwrap_err(),
        ThreadsError::LeaseMoved
    );
    let mut bad = report;
    bad.weekly_pct = Some(120.0);
    assert!(matches!(
        report_limit(&fx.deps, &key, &bad).await.unwrap_err(),
        ThreadsError::Invalid(_)
    ));
}

#[tokio::test]
async fn drain_and_disable_stop_new_leases_only() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    let b = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            3,
            pooling::TOKEN_A,
        )
        .await;
    let running = start_as(&fx, 1, "running").await;
    // A second account, cooling, keeps the person connected, so a new thread queues (OS5b-1).
    cooling_account(&fx, "claude-pool-02", BucketProvider::Anthropic, None).await;
    fx.pool_service()
        .bucket_action(&fx.admin_cx(), b.id, wrapt_threads_api::BucketAction::Drain)
        .await
        .unwrap();
    assert_eq!(
        start_as(&fx, 2, "new").await.summary.status,
        ThreadStatus::Queued
    );
    // The running thread keeps its lease and is unaffected.
    assert_eq!(
        fx.leases_of(&running.summary.key).await,
        vec![("active".into(), 1)]
    );
    fx.pool_service()
        .bucket_action(
            &fx.admin_cx(),
            b.id,
            wrapt_threads_api::BucketAction::Enable,
        )
        .await
        .unwrap();
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
    assert_eq!(fx.events("threads.bucket.status_changed").await.len(), 2);
}

#[tokio::test]
async fn the_capacity_preview_says_the_thread_starts_now_or_will_queue() {
    let fx = Fx::with_pool().await;
    let none = fx
        .service
        .options(&fx.cx(member(1)))
        .await
        .unwrap()
        .capacity[&ThreadAgent::Claude]
        .clone();
    // No account: Claude Code cannot start at all (OS5b-1; the picker says why).
    assert!(none.would_queue);
    assert_eq!(none.message, "Claude is not available.");
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    let free = fx
        .service
        .options(&fx.cx(member(1)))
        .await
        .unwrap()
        .capacity[&ThreadAgent::Claude]
        .clone();
    assert!(!free.would_queue);
    assert_eq!(free.message, "Starts now.");
    start_as(&fx, 1, "a").await;
    start_as(&fx, 2, "b").await;
    let full = fx
        .service
        .options(&fx.cx(member(1)))
        .await
        .unwrap()
        .capacity[&ThreadAgent::Claude]
        .clone();
    assert!(full.would_queue);
}

#[tokio::test]
async fn a_members_capacity_preview_carries_no_pool_detail() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    let wire = serde_json::to_value(&o).unwrap();
    let claude = wire["capacity"]["claude"].as_object().unwrap();
    let mut keys: Vec<&str> = claude.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["message", "reason", "would_queue"]);
    assert!(!wire.to_string().contains("claude-pool-01"));
}

#[tokio::test]
async fn the_summary_counts_accounts_or_slots() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    for (label, token) in [("a", pooling::TOKEN_A), ("b", pooling::TOKEN_B)] {
        fx.seat(label, BucketSharing::Pooled, None, 1, token).await;
    }
    // Members and guests may not read the pool (ADR-0054, 2026-10-26).
    for who in [member(1), guest(3)] {
        assert!(matches!(
            fx.pool_service().summary(&fx.cx(who.clone())).await,
            Err(ThreadsError::Forbidden)
        ));
        assert!(matches!(
            fx.pool_service().buckets(&fx.cx(who)).await,
            Err(ThreadsError::Forbidden)
        ));
    }
    let s = fx.pool_service().summary(&fx.admin_cx()).await.unwrap();
    assert_eq!(
        (s.busy, s.total, s.free, s.cooling, s.unit),
        (0, 2, 2, 0, wrapt_threads_api::PoolUnit::Accounts)
    );
    let t = start_as(&fx, 1, "work").await;
    report_limit(&fx.deps, &t.summary.key, &hit(1, None))
        .await
        .unwrap();
    let s = fx.pool_service().summary(&fx.admin_cx()).await.unwrap();
    // Rotation moved the thread: b is busy, a cools, the releasing lease still holds a's slot.
    assert_eq!((s.busy, s.total, s.cooling), (2, 2, 1));
    fx.seat(
        "c",
        BucketSharing::Pooled,
        None,
        3,
        "sk-ant-oat01-fictional-CCCC",
    )
    .await;
    let s = fx.pool_service().summary(&fx.admin_cx()).await.unwrap();
    assert_eq!(s.unit, wrapt_threads_api::PoolUnit::Slots);
    assert_eq!((s.total, s.busy), (5, 2));
}

#[tokio::test]
async fn pool_events_publish_to_the_feed_and_carry_the_right_acl() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat("a-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_A)
        .await;
    fx.seat("b-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_B)
        .await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "private": true})),
        )
        .await
        .unwrap();
    report_limit(&fx.deps, &t.summary.key, &hit(1, None))
        .await
        .unwrap();
    confirm_released(&fx.deps, &t.summary.key).await.unwrap();
    let report = wrapt_testkit::events::drain(&fx.events, fx.test.db())
        .await
        .unwrap();
    assert!(report.published >= 4, "{report:?}");
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    // Lease events carry the thread's ACL (a private thread), bucket events are organisation-wide.
    let lease: String = sqlx::query_scalar(
        "SELECT acl->>'visibility' FROM events.outbox WHERE type = 'threads.lease.acquired'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(lease, "restricted");
    let bucket: String = sqlx::query_scalar(
        "SELECT acl->>'visibility' FROM events.outbox WHERE type = 'threads.bucket.status_changed'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(bucket, "org");
}

#[tokio::test]
async fn bucket_events_use_an_external_subject_reference() {
    let fx = Fx::with_pool().await;
    let b = fx
        .seat("a-pool", BucketSharing::Pooled, None, 2, pooling::TOKEN_A)
        .await;
    fx.pool_service()
        .bucket_action(
            &fx.admin_cx(),
            b.id,
            wrapt_threads_api::BucketAction::Disable,
        )
        .await
        .unwrap();
    let (subject_ref, subject_id): (String, uuid::Uuid) = sqlx::query_as(
        "SELECT subject_ref, subject_id FROM events.outbox WHERE type = 'threads.bucket.status_changed'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(subject_ref, format!("thread_bucket:{}", b.id.as_uuid()));
    assert_eq!(subject_id, b.id.as_uuid());
}

#[tokio::test]
async fn the_preview_has_an_entry_per_agent_and_names_the_free_one_when_the_other_is_busy() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    let bucket = fx
        .seat(
            "claude-pool-01",
            BucketSharing::Pooled,
            None,
            2,
            pooling::TOKEN_A,
        )
        .await;
    sqlx::query(
        "INSERT INTO threads.pool_usage (bucket_id, window_kind, used_pct, source)
         VALUES ($1, 'five_hour', 42.5, 'probe'), ($1, 'weekly', 17.0, 'probe')",
    )
    .bind(bucket.id.as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    // Codex is off: it still has an entry, saying so.
    fx.set("threads.codex_enabled", json!(false)).await;
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(o.capacity.len(), 3, "Claude Code, Codex and OpenCode");
    let claude = &o.capacity[&ThreadAgent::Claude];
    assert!(!claude.would_queue);
    assert_eq!(claude.message, "Starts now.");
    let codex = &o.capacity[&ThreadAgent::Codex];
    assert!(codex.would_queue);
    assert_eq!(codex.message, "Codex is not available.");
    // Codex on with a busy (cooling) account while Claude is free.
    fx.set("threads.codex_enabled", json!(true)).await;
    cooling_account(&fx, "codex-pool-01", BucketProvider::Openai, None).await;
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    let codex = &o.capacity[&ThreadAgent::Codex];
    assert!(codex.would_queue);
    assert_eq!(codex.message, "Codex capacity is busy (Claude is free)");
    assert_eq!(
        o.capacity[&ThreadAgent::Opencode].message,
        "OpenCode is not available.",
        "a Claude seat never serves OpenCode, which has no key here"
    );
    assert!(!o.capacity[&ThreadAgent::Claude].would_queue);
    // The JSON is an object keyed by agent.
    let wire = serde_json::to_value(&o).unwrap();
    assert!(wire["capacity"]["claude"].is_object());
    assert!(wire["capacity"]["codex"].is_object());
    // Both busy: the plain sentence for both.
    start_as(&fx, 1, "a").await;
    start_as(&fx, 2, "b").await;
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    for agent in [ThreadAgent::Claude, ThreadAgent::Codex] {
        assert_eq!(
            o.capacity[&agent].message,
            "All capacity is busy; the thread will queue."
        );
    }
    assert_eq!(
        o.capacity[&ThreadAgent::Opencode].message,
        "OpenCode is not available."
    );
}

#[tokio::test]
async fn waiting_for_capacity_shows_when_it_resumes_and_posts_one_card() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "only-pool",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    let t = start_as(&fx, 1, "work").await;
    let key = t.summary.key.clone();
    assert_eq!(t.summary.capacity_resumes_at, None);
    fx.mark_idle(&key).await;
    let resets = plus(fx.now(), 1800);
    report_limit(&fx.deps, &key, &hit(1, Some(resets)))
        .await
        .unwrap();
    let got = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(
        got.summary.capacity_resumes_at.unwrap().as_microsecond(),
        resets.as_microsecond()
    );
    let cards: Vec<serde_json::Value> = fx
        .sink
        .outputs()
        .into_iter()
        .map(|o| o.2)
        .filter(|e| e["kind"] == "system" && e["data"]["code"] == "capacity.waiting")
        .collect();
    assert_eq!(cards.len(), 1);
    let text = cards[0]["data"]["text"].as_str().unwrap();
    assert!(
        text.starts_with("Waiting for capacity; resumes at "),
        "{text}"
    );
    let hhmm = text.trim_start_matches("Waiting for capacity; resumes at ");
    assert_eq!(hhmm.len(), 5, "{text}");
    assert_eq!(&hhmm[2..3], ":");
    let minutes = resets.as_microsecond() / 60_000_000 % (24 * 60);
    assert_eq!(hhmm, format!("{:02}:{:02}", minutes / 60, minutes % 60));
    assert!(cards[0]["data"]["resumes_at"].is_string(), "{cards:?}");
    // A second limit hit while already waiting posts no second card.
    report_limit(&fx.deps, &key, &hit(1, Some(resets)))
        .await
        .unwrap();
    let again = fx
        .sink
        .outputs()
        .into_iter()
        .filter(|o| o.2["kind"] == "system" && o.2["data"]["code"] == "capacity.waiting")
        .count();
    assert_eq!(again, 1);
    // The wait ends: no resume time.
    fx.advance(1900);
    wrapt_threads::pool::jobs::uncool(&fx.deps).await.unwrap();
    let got = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(got.summary.capacity_resumes_at, None);
}

/// The preview of the start dialog and the reason of a queued thread come from one function:
/// start a thread right after reading the preview and compare (THR-FR-124, D16.2).
async fn assert_preview_matches_a_queued_thread(fx: &Fx, expected: wrapt_threads_api::QueueReason) {
    let preview = fx
        .service
        .options(&fx.cx(member(1)))
        .await
        .unwrap()
        .capacity[&ThreadAgent::Claude]
        .clone();
    assert!(preview.would_queue, "{preview:?}");
    assert_eq!(preview.reason, Some(expected));
    let queued = start_as(fx, 1, "queues").await;
    assert_eq!(queued.summary.status, ThreadStatus::Queued);
    assert_eq!(queued.queue_reason, preview.reason);
}

#[tokio::test]
async fn the_preview_reason_for_pooled_seats_without_an_acceptance() {
    use wrapt_threads_api::QueueReason;
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    assert_preview_matches_a_queued_thread(&fx, QueueReason::PooledAcceptanceRequired).await;
}

#[tokio::test]
async fn the_preview_reason_for_a_busy_bucket() {
    use wrapt_threads_api::QueueReason;
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        1,
        pooling::TOKEN_A,
    )
    .await;
    start_as(&fx, 1, "takes the only slot").await;
    assert_preview_matches_a_queued_thread(&fx, QueueReason::NoFreeSeat).await;
}

#[tokio::test]
async fn the_preview_reason_for_a_full_machine_cap() {
    use wrapt_threads_api::QueueReason;
    let fx = Fx::with_pool().await;
    fx.set("threads.max_running", json!(1)).await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        3,
        pooling::TOKEN_A,
    )
    .await;
    start_as(&fx, 1, "takes the cap").await;
    assert_preview_matches_a_queued_thread(&fx, QueueReason::Capacity).await;
}

#[tokio::test]
async fn the_preview_has_no_reason_when_the_thread_would_not_queue() {
    let fx = Fx::with_pool().await;
    fx.seat(
        "claude-seat-01",
        BucketSharing::Personal,
        Some(1),
        1,
        pooling::TOKEN_A,
    )
    .await;
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    let claude = &o.capacity[&ThreadAgent::Claude];
    assert!(!claude.would_queue);
    assert_eq!(claude.reason, None);
    let wire = serde_json::to_value(claude).unwrap();
    assert!(wire["reason"].is_null());
    // Codex is switched on and its only account is cooling: it queues, and says why.
    fx.set("threads.codex_enabled", json!(true)).await;
    cooling_account(&fx, "codex-seat-01", BucketProvider::Openai, Some(1)).await;
    let o = fx.service.options(&fx.cx(member(1))).await.unwrap();
    assert_eq!(
        o.capacity[&ThreadAgent::Codex].reason,
        Some(wrapt_threads_api::QueueReason::NoFreeSeat)
    );
}

#[tokio::test]
async fn the_seat_bucket_of_a_thread_is_shown_to_administrators_only() {
    let fx = Fx::with_pool().await;
    fx.accept_pooled().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        3,
        pooling::TOKEN_A,
    )
    .await;
    let mine = start_as(&fx, 1, "member work").await;
    assert_eq!(mine.summary.status, ThreadStatus::Provisioning);
    assert!(mine.bucket.is_none(), "a member never sees the seat");
    let got = fx
        .service
        .get(&fx.cx(member(1)), &mine.summary.key)
        .await
        .unwrap();
    assert!(got.bucket.is_none());
    let admins = fx
        .service
        .create(&fx.admin_cx(), start_input("admin work"))
        .await
        .unwrap();
    assert_eq!(
        admins.bucket.expect("the admin sees it").label,
        "claude-pool-01"
    );
    let got = fx
        .service
        .get(&fx.admin_cx(), &admins.summary.key)
        .await
        .unwrap();
    assert_eq!(
        got.bucket.expect("the admin sees it").label,
        "claude-pool-01"
    );
}

#[tokio::test]
async fn the_late_handle_gives_the_seat_pool_once_the_dependencies_are_set() {
    let fx = Fx::with_pool().await;
    let late = wrapt_threads::LateThreads::new();
    assert!(late.seat_pool().is_none(), "nothing before `set`");
    assert!(late.set(fx.deps.clone()));
    let pool = late.seat_pool().expect("the pool after `set`");
    assert!(pool.buckets(&fx.admin_cx()).await.unwrap().is_empty());
    fx.bucket(
        "claude-seat-01",
        BucketProvider::Anthropic,
        BucketSharing::Pooled,
        None,
        2,
    )
    .await;
    assert_eq!(pool.buckets(&fx.admin_cx()).await.unwrap().len(), 1);
}

// ---- One Codex login shared on a host runner (ADR-0054 "Amendment (2026-12-09)") ----

/// An enabled runner profile of `kind` with a live lease.
async fn runner(fx: &Fx, name: &str, kind: &str) {
    sqlx::query(
        "INSERT INTO threads.runner_profile (name, kind, enabled, cross_thread, capabilities)
         VALUES ($1, $2, true, 'shared', '{}')",
    )
    .bind(name)
    .bind(kind)
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.live(name).await;
}

/// A pooled Codex bucket with a credential and `slots` slots.
async fn codex_bucket(fx: &Fx, label: &str, slots: i64) -> wrapt_threads_api::PoolBucket {
    let b = fx
        .bucket(
            label,
            BucketProvider::Openai,
            BucketSharing::Pooled,
            None,
            1,
        )
        .await;
    // The stored slots, whatever create accepts.
    sqlx::query("UPDATE threads.capacity_bucket SET slots = $2 WHERE id = $1")
        .bind(b.id.as_uuid())
        .bind(slots)
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.pool_service()
        .set_credential(
            &fx.admin_cx(),
            b.id,
            wrapt_threads_api::SetCredential {
                credential_type: wrapt_threads_api::CredentialType::CodexAuthJson,
                secret: pooling::CODEX_JSON.to_owned(),
            },
        )
        .await
        .unwrap()
}

async fn codex_fx() -> Fx {
    let fx = Fx::with_pool().await;
    fx.set("threads.codex_enabled", json!(true)).await;
    fx.set("threads.max_running", json!(20)).await;
    fx.accept_pooled().await;
    runner(&fx, "hostp", "host").await;
    runner(&fx, "dock", "docker").await;
    fx
}

async fn codex_on(fx: &Fx, n: u128, goal: &str, runner: &str) -> wrapt_threads_api::Thread {
    fx.service
        .create(
            &fx.cx(member(n)),
            input(json!({"goal": goal, "agent": "codex", "runner": runner})),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn threads_on_one_host_runner_share_a_codex_login_up_to_its_slots() {
    let fx = codex_fx().await;
    codex_bucket(&fx, "codex-a", 4).await;
    for n in 1..=4 {
        let t = codex_on(&fx, n, "share", "hostp").await;
        assert_eq!(t.summary.status, ThreadStatus::Provisioning, "thread {n}");
    }
    assert_eq!(fx.lease_count("active").await, 4);
    let fifth = codex_on(&fx, 5, "full", "hostp").await;
    assert_eq!(fifth.summary.status, ThreadStatus::Queued);
}

#[tokio::test]
async fn a_codex_login_held_on_a_host_runner_is_not_shared_with_another_runner() {
    // A host thread first: a VM thread does not join it.
    let fx = codex_fx().await;
    codex_bucket(&fx, "codex-a", 4).await;
    assert_eq!(
        codex_on(&fx, 1, "host", "hostp").await.summary.status,
        ThreadStatus::Provisioning
    );
    assert_eq!(
        codex_on(&fx, 2, "vm", "dock").await.summary.status,
        ThreadStatus::Queued
    );
    // A VM thread first: a host thread does not join it, nor does a second VM thread.
    let fx = codex_fx().await;
    codex_bucket(&fx, "codex-a", 4).await;
    assert_eq!(
        codex_on(&fx, 1, "vm", "dock").await.summary.status,
        ThreadStatus::Provisioning
    );
    assert_eq!(
        codex_on(&fx, 2, "host", "hostp").await.summary.status,
        ThreadStatus::Queued
    );
    assert_eq!(
        codex_on(&fx, 3, "vm again", "dock").await.summary.status,
        ThreadStatus::Queued
    );
    assert_eq!(fx.lease_count("active").await, 1);
}

#[tokio::test]
async fn a_claude_bucket_keeps_its_slots_on_every_runner() {
    let fx = codex_fx().await;
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    for (n, runner) in [(1, "dock"), (2, "hostp")] {
        let t = fx
            .service
            .create(
                &fx.cx(member(n)),
                input(json!({"goal": "claude", "runner": runner})),
            )
            .await
            .unwrap();
        assert_eq!(t.summary.status, ThreadStatus::Provisioning, "{runner}");
    }
    let third = fx
        .service
        .create(
            &fx.cx(member(3)),
            input(json!({"goal": "claude", "runner": "hostp"})),
        )
        .await
        .unwrap();
    assert_eq!(third.summary.status, ThreadStatus::Queued);
}

#[tokio::test]
async fn rotation_takes_the_threads_pinned_runner_into_account() {
    let fx = codex_fx().await;
    codex_bucket(&fx, "codex-a", 2).await;
    codex_bucket(&fx, "codex-b", 2).await;
    let first = codex_on(&fx, 1, "one", "hostp").await;
    let second = codex_on(&fx, 2, "two", "hostp").await;
    let third = codex_on(&fx, 3, "three", "hostp").await;
    for t in [&first, &second, &third] {
        assert_eq!(t.summary.status, ThreadStatus::Provisioning);
    }
    assert_eq!(fx.seat_label(&first.summary.key).await, "codex-a");
    assert_eq!(fx.seat_label(&third.summary.key).await, "codex-b");
    // codex-a hits its limit: the first thread moves onto codex-b, which the third holds on the
    // same host runner.
    report_limit(&fx.deps, &first.summary.key, &hit(1, None))
        .await
        .unwrap();
    assert_eq!(fx.seat_label(&first.summary.key).await, "codex-b");
}

#[tokio::test]
async fn each_listed_runner_says_whether_a_codex_thread_starts_on_it() {
    let fx = codex_fx().await;
    codex_bucket(&fx, "codex-a", 4).await;
    assert_eq!(
        codex_on(&fx, 1, "host", "hostp").await.summary.status,
        ThreadStatus::Provisioning
    );
    let options = fx.service.options(&fx.cx(member(2))).await.unwrap();
    let on = |name: &str| {
        options
            .runners
            .iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("runner {name} is listed"))
            .capacity
            .get(&ThreadAgent::Codex)
            .cloned()
            .unwrap_or_else(|| panic!("runner {name} has a Codex preview"))
    };
    // The worktree runner shares the login: a second thread starts there.
    let host = on("hostp");
    assert!(!host.would_queue, "{host:?}");
    assert_eq!(host.message, "Starts now.");
    // On another runner it queues, and so does the runner-less answer.
    assert!(on("dock").would_queue);
    assert!(options.capacity[&ThreadAgent::Codex].would_queue);
    // The member's view names no bucket.
    let wire = serde_json::to_value(&options).unwrap();
    assert!(!wire.to_string().contains("codex-a"));
}
