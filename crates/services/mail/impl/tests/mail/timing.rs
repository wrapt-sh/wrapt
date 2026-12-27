//! G3.9–10: real-worker timeouts, dropped futures, leases and concurrent jobs.
#![allow(clippy::unwrap_used)]
use crate::g3;

use g3::*;
use std::{sync::Arc, time::Duration};
use wrapt_jobs::Jobs;
use wrapt_mail::testing::ScriptedTransport;
use wrapt_mail::{MAX_SEND_ATTEMPTS, Mail, SendTiming, queue_spec, send_job_with};
use wrapt_mail_api::{EmailSender, codes};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

async fn timed(e: &Env, mail: &Mail, timing: SendTiming) -> Jobs {
    let (spec, handler) = send_job_with(mail.core(), timing);
    assert_eq!(
        (spec.kind, spec.queue, spec.max_attempts, spec.critical),
        ("mail.send", "mail", 12, false)
    );
    assert_eq!(spec.timeout, timing.job_timeout);
    let jobs = Jobs::builder(e.clock.clone())
        .queue(queue_spec())
        .job_kind(spec, handler)
        .build()
        .unwrap();
    sync(&jobs, &e.db, &e.clock).await;
    jobs
}

fn drop_timing() -> SendTiming {
    // KR6 rejects JobSpec timeouts below one second; use its minimum for real-worker drops.
    SendTiming {
        attempt_budget: Duration::from_secs(5),
        job_timeout: Duration::from_secs(1),
        lease: Duration::from_secs(30),
    }
}

#[tokio::test]
async fn attempt_budget_expires_before_worker_timeout_and_records_a_transient_timeout() {
    let transport = Arc::new(ScriptedTransport::hanging());
    let e = env(transport.clone()).await;
    let id = e
        .mail
        .enqueue(&e.cx, message("timeout.budget"))
        .await
        .unwrap()
        .id;
    let jobs = timed(
        &e,
        &e.mail,
        SendTiming {
            attempt_budget: Duration::from_millis(200),
            job_timeout: Duration::from_secs(2),
            lease: Duration::from_secs(3),
        },
    )
    .await;
    let report = drain_until_idle(&jobs, &e.db, DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(report.retried, 1);
    assert_eq!(transport.calls(), 1);
    let row = row(&e.test, id).await;
    assert_eq!(
        (row.status.as_str(), row.error.as_deref()),
        ("pending", Some(codes::TIMEOUT))
    );
    assert!(row.lease.is_none());
    let job = jobs_of_kind(&jobs, &e.db, "mail.send")
        .await
        .unwrap()
        .remove(0);
    assert_eq!(job.errors[0]["code"], "failed");
    assert_eq!(job.errors[0]["message"], "timeout");
    let success = Arc::new(ScriptedTransport::new(vec![accepted()]));
    let mail = Mail::new(
        e.db.clone(),
        e.clock.clone(),
        config(),
        Some(success.clone()),
    )
    .unwrap();
    let jobs = timed(&e, &mail, drop_timing()).await;
    let report = drain_until_idle(
        &jobs,
        &e.db,
        DrainOptions::new().with_clock(e.clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(report.completed, 1);
    assert_eq!(success.calls(), 1);
}

#[tokio::test]
async fn dropped_handler_keeps_lease_then_snoozes_and_reclaims_once() {
    let transport = Arc::new(ScriptedTransport::hanging());
    let e = env(transport.clone()).await;
    let id = e
        .mail
        .enqueue(&e.cx, message("timeout.worker"))
        .await
        .unwrap()
        .id;
    let jobs = timed(&e, &e.mail, drop_timing()).await;
    let report = drain_until_idle(&jobs, &e.db, DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(report.retried, 1);
    let row = row(&e.test, id).await;
    assert_eq!(row.status, "sending");
    assert_eq!(row.attempts, 1);
    assert_eq!(row.lease, Some(plus(now(&e), 30)));
    assert!(row.error.is_none());
    let job = jobs_of_kind(&jobs, &e.db, "mail.send")
        .await
        .unwrap()
        .remove(0);
    assert_eq!(job.errors[0]["code"], "timeout");
    e.clock.set(job.run_at);
    let success = Arc::new(ScriptedTransport::new(vec![accepted()]));
    let mail = Mail::new(
        e.db.clone(),
        e.clock.clone(),
        config(),
        Some(success.clone()),
    )
    .unwrap();
    let jobs = timed(&e, &mail, drop_timing()).await;
    let report = drain_until_idle(&jobs, &e.db, DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(report.snoozed, 1);
    assert_eq!(success.calls(), 0);
    let snoozed = jobs_of_kind(&jobs, &e.db, "mail.send")
        .await
        .unwrap()
        .remove(0);
    assert_eq!(snoozed.run_at, row.lease.unwrap());
    assert_eq!(snoozed.attempt, 1);
    let report = drain_until_idle(
        &jobs,
        &e.db,
        DrainOptions::new().with_clock(e.clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(report.completed, 1);
    assert_eq!(success.calls(), 1);
    let row = g3::row(&e.test, id).await;
    assert_eq!((row.status.as_str(), row.attempts), ("sent", 2));
    assert_cleared(&row);
}

#[tokio::test]
async fn repeatedly_dropped_attempts_exhaust_at_claim_and_the_job_settles() {
    let transport = Arc::new(ScriptedTransport::hanging());
    let e = env(transport.clone()).await;
    let id = e
        .mail
        .enqueue(&e.cx, message("timeout.exhaust"))
        .await
        .unwrap()
        .id;
    let jobs = timed(&e, &e.mail, drop_timing()).await;
    let report = tokio::time::timeout(
        Duration::from_secs(25),
        drain_until_idle(
            &jobs,
            &e.db,
            DrainOptions::new().with_clock(e.clock.clone()),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(report.pending.is_empty());
    assert_eq!(report.discarded, 1);
    assert_eq!(
        transport.calls(),
        usize::try_from(MAX_SEND_ATTEMPTS).unwrap()
    );
    let row = row(&e.test, id).await;
    assert_eq!(
        (row.status.as_str(), row.error.as_deref()),
        ("failed", Some(codes::ATTEMPTS_EXHAUSTED))
    );
    assert_cleared(&row);
    let job = jobs_of_kind(&jobs, &e.db, "mail.send")
        .await
        .unwrap()
        .remove(0);
    assert!(job.state.is_final());
    assert_eq!(job.attempt, 11);
}

#[tokio::test]
async fn duplicate_queued_job_snoozes_while_the_first_worker_is_in_the_transport() {
    let (transport, gate) = ScriptedTransport::new(vec![accepted()]).with_gate();
    let transport = Arc::new(transport);
    let e = env(transport.clone()).await;
    let id = e
        .mail
        .enqueue(&e.cx, message("inflight.queued"))
        .await
        .unwrap()
        .id;
    let jobs = e.jobs.clone();
    let db = e.db.clone();
    let first =
        tokio::spawn(async move { drain_until_idle(&jobs, &db, DrainOptions::new()).await });
    tokio::time::timeout(Duration::from_secs(5), gate.wait_until_blocked())
        .await
        .unwrap();
    let duplicate = duplicate(&e, id).await;
    let report = once(&e).await;
    assert_eq!(report.snoozed, 1);
    assert_eq!(transport.calls(), 1);
    let job = jobs_of_kind(&e.jobs, &e.db, "mail.send")
        .await
        .unwrap()
        .into_iter()
        .find(|job| job.id == duplicate)
        .unwrap();
    assert_eq!(job.attempt, 0);
    assert_eq!(job.run_at, row(&e.test, id).await.lease.unwrap());
    assert_eq!(job.errors, serde_json::json!([]));
    gate.release();
    first.await.unwrap().unwrap();
    drain(&e).await;
    assert_eq!(transport.calls(), 1);
}
