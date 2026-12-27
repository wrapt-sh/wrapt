#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::fake_core;
use crate::fixtures;
use crate::provider;
use secrecy::SecretString;
use std::{sync::Arc, time::Duration};
use wrapt_sandbox::{
    control::{Controller, core_client::CoreClient, worker::WorkerOptions},
    provider::*,
};
use wrapt_threads_api::{SandboxDesiredState as D, SandboxState as S};

async fn until(mut condition: impl FnMut() -> bool) {
    // A deadlock guard, not a performance assertion.
    tokio::time::timeout(Duration::from_secs(20), async {
        while !condition() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
/// The state reports of one sandbox, in order.
fn states_of(
    f: &fake_core::FakeCore,
    sandbox: &str,
) -> Vec<wrapt_threads_api::internal::StateReport> {
    f.records()
        .iter()
        .filter(|r| r.path.contains(&format!("/{sandbox}/")) && r.path.ends_with("/state"))
        .map(|r| serde_json::from_value(r.body.clone()).unwrap())
        .collect()
}

/// A stopped worker's sandbox: never `ready`, no error reported, its last durable report
/// `booting` with its machine, as after a crash (the next owner's planner attaches again).
fn assert_left_booting(f: &fake_core::FakeCore, sandbox: &str) {
    let reports = states_of(f, sandbox);
    let last = reports.last().expect("a report");
    assert_eq!(last.state, S::Booting, "{sandbox}: {reports:?}");
    assert!(last.machine.is_some(), "{sandbox}");
    assert!(
        reports
            .iter()
            .all(|r| r.state != S::Ready && r.error.is_none()),
        "{sandbox}: {reports:?}"
    );
}

fn controller(
    f: &fake_core::FakeCore,
    p: &Arc<provider::Provider>,
    concurrency: usize,
) -> Controller {
    Controller::new(
        p.clone(),
        p.clone(),
        CoreClient::new(&f.url, SecretString::from("fictional-token")).unwrap(),
        WorkerOptions::default(),
        concurrency,
    )
    .unwrap()
}
#[tokio::test]
async fn concurrency_limits_inflight_bringups_and_graceful_stop_finishes_reports() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    for n in [13, 14] {
        let mut c = fixtures::command();
        c.sandbox = format!("th-{n}");
        c.thread = format!("TH-{n}");
        let b = c.binding.as_mut().unwrap();
        b.sandbox = c.sandbox.clone();
        b.thread = c.thread.clone();
        f.set(c);
    }
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let p = Arc::new(provider::Provider {
        open_gate: Some(gate.clone()),
        ..provider::Provider::scripted()
    });
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, &p, 2).run(rx));
    until(|| p.recorded().iter().filter(|s| *s == "open").count() == 2).await;
    // The third worker cannot enter its bring-up while both permits are held.
    for _ in 0..256 {
        tokio::task::yield_now().await;
    }
    assert_eq!(p.recorded().iter().filter(|s| *s == "open").count(), 2);
    stop.send_replace(true);
    gate.add_permits(2);
    run.await.unwrap();
    assert_eq!(p.recorded().iter().filter(|s| *s == "open").count(), 2);
    // The stop ends the hello wait: no worker reports `ready` or an error, and the two sandboxes
    // that were waiting for their guest stay `booting` with their machine (the third was still
    // between provider calls). Every provider call that started had returned: each claim
    // produced its machine.
    assert_eq!(f.states().iter().filter(|r| r.state == S::Ready).count(), 0);
    assert!(f.states().iter().all(|r| r.error.is_none()));
    let booting = ["th-12", "th-13", "th-14"]
        .into_iter()
        .filter(|sandbox| {
            states_of(&f, sandbox)
                .last()
                .is_some_and(|r| r.state == S::Booting && r.machine.is_some())
        })
        .count();
    assert!(booting >= 2, "{booting}");
    let claims = p
        .recorded()
        .iter()
        .filter(|s| s.starts_with("claim:"))
        .count();
    assert_eq!(p.inventory().await.unwrap().machines.len(), claims);
}

#[tokio::test]
async fn a_busy_worker_takes_the_newest_desired_state_after_stale_report() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let p = Arc::new(provider::Provider {
        open_gate: Some(gate.clone()),
        ..provider::Provider::scripted()
    });
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, &p, 1).run(rx));
    until(|| p.recorded().iter().any(|s| s == "open")).await;
    f.desired(D::Suspended);
    let latest = f.desired(D::Cold);
    until(|| {
        f.records()
            .iter()
            .filter(|r| r.path.ends_with("/commands"))
            .count()
            > 2
    })
    .await;
    gate.add_permits(8);
    until(|| f.command().state == S::SuspendedCold).await;
    assert_eq!(f.command().generation, latest.generation);
    stop.send_replace(true);
    run.await.unwrap();
    assert!(p.inventory().await.unwrap().machines.is_empty());
    assert!(p.recorded().iter().any(|s| s == "relay:shutdown"));
}

#[tokio::test]
async fn reconciliation_is_immediate_then_every_five_minutes_and_only_enqueues() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    // No commands: inventory is the only provider call in this case.
    f.data.lock().unwrap().commands.clear();
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, &p, 1).run(rx));
    until(|| p.recorded().contains(&"inventory".into())).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(299)).await;
    for _ in 0..128 {
        tokio::task::yield_now().await;
    }
    assert_eq!(p.recorded().iter().filter(|s| *s == "inventory").count(), 1);
    tokio::time::advance(Duration::from_secs(1)).await;
    for _ in 0..128 {
        tokio::task::yield_now().await;
    }
    assert_eq!(p.recorded().iter().filter(|s| *s == "inventory").count(), 2);
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test]
async fn a_stop_ends_a_worker_whose_report_meets_a_dead_core_after_its_provider_call_finished() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let p = Arc::new(provider::Provider {
        claim_gate: Some(gate.clone()),
        ..provider::Provider::scripted()
    });
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, &p, 1).run(rx));
    until(|| p.recorded().iter().any(|s| s.starts_with("claim:"))).await;
    // The core's transport dies while the provider call is in flight: every state report fails
    // from now on, as after a move whose old Wrapt is gone.
    for _ in 0..64 {
        f.fail(
            "/state",
            wrapt_threads_api::internal::InternalErrorCode::Unavailable,
        );
    }
    stop.send_replace(true);
    gate.add_permits(1);
    // A deadlock guard, not a performance assertion: the join must end although no report
    // can be delivered.
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .expect("the control plane ended after the stop")
        .unwrap();
    // The provider call (a claim) that was in flight when the stop arrived was not cut: its
    // machine exists.
    assert_eq!(p.inventory().await.unwrap().machines.len(), 1);
    // The worker attempted the report of the finished claim once, and did not retry it.
    assert_eq!(
        f.states()
            .iter()
            .filter(|r| r.state == S::Attaching)
            .count(),
        1
    );
}

/// A stop while the worker clears away a machine that died: the machine is gone then, so the
/// core must hear of it. Nothing would tell the next control plane, and the thread would look
/// idle without an agent.
#[tokio::test]
async fn a_stop_while_a_dead_machine_is_cleared_away_still_reports_it() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let p = Arc::new(provider::Provider {
        detach_gate: Some(gate.clone()),
        ..provider::Provider::scripted()
    });
    *p.disconnect.lock().unwrap() = true;
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, &p, 1).run(rx));
    // The first relays belong to the start and to its repeated command; the third is a
    // reconnect. It is up, so the next thing the worker does is to look at the machine.
    until(|| {
        p.recorded()
            .iter()
            .filter(|s| *s == "relay:binding")
            .count()
            == 3
    })
    .await;
    *p.dead.lock().unwrap() = true;
    until(|| p.recorded().iter().any(|s| s == "detach")).await;
    stop.send_replace(true);
    for _ in 0..256 {
        tokio::task::yield_now().await;
    }
    gate.add_permits(1);
    run.await.unwrap();
    assert!(p.recorded().iter().any(|s| s == "terminate"));
    let c = f.command();
    assert_eq!((c.desired, c.state), (D::Suspended, S::SuspendedHot));
    assert!(c.machine.is_none());
}

#[tokio::test]
async fn a_stop_ends_the_hello_wait_of_a_guest_that_never_speaks_without_a_report() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    *p.hello.lock().unwrap() = false;
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, &p, 1).run(rx));
    until(|| p.recorded().iter().any(|s| s == "open")).await;
    stop.send_replace(true);
    // A deadlock guard, not a performance assertion: the hello wait lasts 60 s without the stop.
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .expect("the stop ended the hello wait")
        .unwrap();
    assert_left_booting(&f, "th-12");
}
