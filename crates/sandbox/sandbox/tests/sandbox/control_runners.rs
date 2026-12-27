//! One control plane serving several runner profiles (OS4b G3): routing, per-profile
//! capabilities, owned-only inventories, lease loss, epochs on reports.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::fake_core;
use crate::fixtures;
use crate::provider;
use secrecy::SecretString;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use wrapt_sandbox::{
    control::{ControlClock, Controller, core_client::CoreClient, worker::WorkerOptions},
    provider::*,
    runner::{GuardedProvider, Lease, Profile, Registry},
};
use wrapt_threads_api::{
    SandboxDesiredState as D, SandboxState as S,
    internal::{InternalErrorCode, SandboxCommand, UnsupportedFeature},
};

async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    // A deadlock guard, not a performance assertion.
    tokio::time::timeout(Duration::from_secs(30), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for: {what}"));
}

fn command_on(n: u32, runner: Option<&str>) -> SandboxCommand {
    let mut c = fixtures::command();
    c.sandbox = format!("th-{n}");
    c.thread = format!("TH-{n}");
    c.runner = runner.map(str::to_owned);
    let b = c.binding.as_mut().unwrap();
    b.sandbox = c.sandbox.clone();
    b.thread = c.thread.clone();
    c
}
fn bump(f: &fake_core::FakeCore, id: &str, desired: D) {
    let mut data = f.data.lock().unwrap();
    let c = data.commands.get_mut(id).unwrap();
    c.generation += 1;
    c.desired = desired;
    c.attempt = 1;
    if let Some(b) = c.binding.as_mut() {
        b.generation = c.generation;
    }
}
fn state(f: &fake_core::FakeCore, id: &str) -> S {
    f.data.lock().unwrap().commands[id].state
}
fn registry(profiles: &[(&str, &Arc<provider::Provider>)]) -> Registry {
    let mut r = Registry::new();
    for (name, p) in profiles {
        r.insert(Profile::new(
            *name,
            "docker",
            (*p).clone(),
            (*p).clone(),
            format!("fake-daemon-{name}"),
        ))
        .unwrap();
    }
    r
}
fn controller(f: &fake_core::FakeCore, registry: Registry) -> Controller {
    Controller::with_registry(
        registry,
        CoreClient::new(&f.url, SecretString::from("fictional-token")).unwrap(),
        WorkerOptions::default(),
        4,
    )
    .unwrap()
    .with_owner("cp-test-1")
}
fn snapshotless() -> Arc<provider::Provider> {
    Arc::new(provider::Provider {
        caps: Some(Capabilities {
            snapshots: false,
            persistence: Persistence::Directory,
            ..Capabilities::default()
        }),
        ..provider::Provider::scripted()
    })
}
fn mentions(p: &provider::Provider, needle: &str) -> bool {
    p.recorded().iter().any(|c| c.contains(needle))
}

#[tokio::test]
async fn commands_go_to_the_provider_of_their_profile_with_its_capabilities() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    f.set(command_on(2, Some("beta")));
    let alpha = Arc::new(provider::Provider::scripted());
    let beta = snapshotless();
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha), ("beta", &beta)])).run(rx));
    until("both sandboxes ready", || {
        state(&f, "th-1") == S::Ready && state(&f, "th-2") == S::Ready
    })
    .await;
    // Each provider saw only its own sandbox.
    assert!(mentions(&alpha, "claim:th-1-") && !mentions(&alpha, "th-2"));
    assert!(mentions(&beta, "claim:th-2-") && !mentions(&beta, "th-1"));
    // Both profiles were announced, with their own capabilities, before they were polled.
    let announces = f.data.lock().unwrap().announces.clone();
    assert_eq!(announces.len(), 2);
    let of = |name: &str| announces.iter().find(|(n, _)| n == name).unwrap().1.clone();
    assert_eq!(of("alpha").kind, "docker");
    assert_eq!(of("alpha").backend_identity, "fake-daemon-alpha");
    assert_eq!(of("alpha").capabilities["snapshots"], Value::Bool(true));
    assert_eq!(of("beta").capabilities["snapshots"], Value::Bool(false));
    let records = f.records();
    let first_announce = records
        .iter()
        .position(|r| r.path.ends_with(":announce"))
        .unwrap();
    let first_poll = records
        .iter()
        .position(|r| r.path.ends_with("/commands"))
        .unwrap();
    assert!(first_announce < first_poll);
    // The poll names both profiles and the process incarnation.
    let poll = records
        .iter()
        .rev()
        .find(|r| r.path.ends_with("/commands"))
        .unwrap();
    assert!(poll.query.contains("runner=alpha%2Cbeta") || poll.query.contains("runner=alpha,beta"));
    assert!(poll.query.contains("owner=cp-test-1"));

    // The snapshot-capable profile tiers to cold; the snapshotless one degrades and says why.
    for id in ["th-1", "th-2"] {
        bump(&f, id, D::Suspended);
    }
    until("suspended hot", || {
        state(&f, "th-1") == S::SuspendedHot && state(&f, "th-2") == S::SuspendedHot
    })
    .await;
    for id in ["th-1", "th-2"] {
        bump(&f, id, D::Cold);
    }
    until("alpha cold", || state(&f, "th-1") == S::SuspendedCold).await;
    until("beta says why not", || {
        f.records().iter().any(|r| {
            r.path.ends_with("/th-2/state")
                && r.body["unsupported"]
                    == serde_json::to_value(UnsupportedFeature::Snapshots).unwrap()
        })
    })
    .await;
    assert_eq!(state(&f, "th-2"), S::SuspendedHot);
    assert!(mentions(&alpha, "snapshot:") && !mentions(&beta, "snapshot:"));
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test]
async fn a_command_without_a_profile_is_default_and_an_unknown_one_is_skipped() {
    let f = fake_core::FakeCore::start(command_on(1, None)).await;
    f.set(command_on(2, Some("ghost")));
    f.data.lock().unwrap().ignore_runner_filter = true;
    let default = Arc::new(provider::Provider::scripted());
    let other = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run =
        tokio::spawn(controller(&f, registry(&[("default", &default), ("other", &other)])).run(rx));
    until("default sandbox ready", || state(&f, "th-1") == S::Ready).await;
    // The fake core answers the ghost's command too: it is skipped (logged), not given to any
    // provider, and no report is made for it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(mentions(&default, "claim:th-1-"));
    assert!(!mentions(&other, "th-"));
    assert!(!mentions(&default, "th-2"));
    assert_eq!(state(&f, "th-2"), S::Pending);
    assert!(f.records().iter().all(|r| !r.path.contains("/th-2/")));
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test]
async fn a_refused_profile_serves_nothing_and_only_owned_inventories_are_scanned() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    f.data
        .lock()
        .unwrap()
        .identity_conflict
        .insert("beta".into());
    let alpha = Arc::new(provider::Provider::scripted());
    let beta = Arc::new(provider::Provider::scripted());
    // An orphan machine on each backend: nothing in the core names either.
    let mut orphans = Vec::new();
    for (name, p) in [("alpha", &alpha), ("beta", &beta)] {
        let machine = p
            .inner
            .claim(&ClaimRequest {
                token: format!("orphan-{name}").parse().unwrap(),
                sandbox: "th-90".parse().unwrap(),
                launch: LaunchSettings {
                    size: Size::TwoX8,
                    channel: ImageChannel::Stable,
                    thread: None,
                },
                zone: None,
            })
            .await
            .unwrap();
        let ws = p
            .inner
            .create_workspace(&WorkspaceRequest {
                token: format!("orphan-ws-{name}").parse().unwrap(),
                sandbox: "th-90".parse().unwrap(),
                size_gb: 1,
                zone: Zone::local(),
                launch: LaunchSettings {
                    size: Size::TwoX8,
                    channel: ImageChannel::Stable,
                    thread: None,
                },
                from: None,
            })
            .await
            .unwrap();
        p.inner.attach(&machine, &ws.id).await.unwrap();
        orphans.push(machine);
    }
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha), ("beta", &beta)])).run(rx));
    until("alpha ready", || state(&f, "th-1") == S::Ready).await;
    until("alpha's orphan reaped", || {
        alpha.recorded().iter().any(|c| c == "terminate")
    })
    .await;
    // beta was refused: its inventory was never read, nothing of its was touched.
    assert!(beta.recorded().is_empty(), "{:?}", beta.recorded());
    assert_eq!(beta.inner.inventory().await.unwrap().machines.len(), 1);
    assert!(
        f.records()
            .iter()
            .all(|r| !r.query.contains("beta") || !r.path.ends_with("/commands")),
        "a refused profile is never polled"
    );
    stop.send_replace(true);
    run.await.unwrap();
}

/// OS4b PR review M4: two profiles share a daemon, so both inventories list the machine of a
/// sandbox the core pins to `beta`. Alpha's scan must not bind that sandbox to alpha's provider.
#[tokio::test]
async fn a_shared_backend_inventory_does_not_bind_a_sandbox_to_the_wrong_profile() {
    let f = fake_core::FakeCore::start(command_on(1, Some("beta"))).await;
    let alpha = Arc::new(provider::Provider::scripted());
    let beta = Arc::new(provider::Provider::scripted());
    // The sandbox's earlier machine is visible on alpha's backend too.
    alpha
        .inner
        .claim(&ClaimRequest {
            token: "shared-daemon-machine".parse().unwrap(),
            sandbox: "th-1".parse().unwrap(),
            launch: LaunchSettings {
                size: Size::TwoX8,
                channel: ImageChannel::Stable,
                thread: None,
            },
            zone: None,
        })
        .await
        .unwrap();
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha), ("beta", &beta)])).run(rx));
    until("beta serves the sandbox", || state(&f, "th-1") == S::Ready).await;
    assert!(mentions(&beta, "claim:th-1-"), "{:?}", beta.recorded());
    assert!(!mentions(&alpha, "th-1"), "{:?}", alpha.recorded());
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test]
async fn a_profile_owned_elsewhere_serves_nothing_until_it_is_free() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    f.data
        .lock()
        .unwrap()
        .held
        .insert("alpha".into(), "cp-someone-else".into());
    let alpha = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha)])).run(rx));
    until("announced and refused", || {
        f.records()
            .iter()
            .filter(|r| r.path.ends_with("/commands"))
            .count()
            >= 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(alpha.recorded().is_empty());
    assert_eq!(state(&f, "th-1"), S::Pending);
    // The other owner goes away; the retry (2 s backoff) takes the profile and serves it.
    f.data.lock().unwrap().held.clear();
    until("served after release", || state(&f, "th-1") == S::Ready).await;
    stop.send_replace(true);
    run.await.unwrap();
}

/// OS4b PR review M1: the announce succeeded, the lease was refused; the next attempt repeats the
/// announce with the same key, the real idempotency layer answers it as a completed replay, and
/// that must not stop the lease acquisition.
#[tokio::test]
async fn a_replayed_announce_does_not_block_the_lease_acquisition() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    {
        let mut d = f.data.lock().unwrap();
        d.replay_conflict = true;
        d.held.insert("alpha".into(), "cp-someone-else".into());
    }
    let alpha = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha)])).run(rx));
    until("announced and refused", || {
        f.records()
            .iter()
            .filter(|r| r.path.ends_with("/commands"))
            .count()
            >= 1
    })
    .await;
    f.data.lock().unwrap().held.clear();
    until("served after release", || state(&f, "th-1") == S::Ready).await;
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test]
async fn a_taken_over_profile_is_dropped_and_the_others_keep_serving() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    f.set(command_on(2, Some("beta")));
    let alpha = Arc::new(provider::Provider::scripted());
    let beta = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha), ("beta", &beta)])).run(rx));
    until("both ready", || {
        state(&f, "th-1") == S::Ready && state(&f, "th-2") == S::Ready
    })
    .await;
    // Another control plane takes alpha over (higher epoch) while this one sleeps on its poll.
    {
        let mut d = f.data.lock().unwrap();
        d.held.insert("alpha".into(), "cp-new-owner".into());
        d.leases.insert("alpha".into(), ("cp-new-owner".into(), 9));
    }
    bump(&f, "th-1", D::Suspended);
    bump(&f, "th-2", D::Suspended);
    until("beta still served", || state(&f, "th-2") == S::SuspendedHot).await;
    // Alpha is not: its worker was never told to suspend.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(state(&f, "th-1"), S::Ready);
    assert!(!alpha.recorded().iter().any(|c| c == "detach"));
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test]
async fn reports_carry_the_lease_epoch() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    let alpha = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha)])).run(rx));
    until("ready", || state(&f, "th-1") == S::Ready).await;
    let epoch = f.data.lock().unwrap().leases["alpha"].1;
    assert_eq!(epoch, 1);
    let states = f.states();
    assert!(!states.is_empty());
    assert!(states.iter().all(|r| r.epoch == Some(epoch)), "{states:?}");
    let steps: Vec<_> = f
        .records()
        .into_iter()
        .filter(|r| r.path.ends_with("/steps"))
        .collect();
    assert!(!steps.is_empty());
    assert!(steps.iter().all(|r| r.body["epoch"] == epoch));
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test]
async fn a_stale_epoch_report_is_dropped_not_retried() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    let alpha = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha)])).run(rx));
    until("ready", || state(&f, "th-1") == S::Ready).await;
    // The core now knows a newer epoch (a takeover this process has not noticed yet).
    f.data
        .lock()
        .unwrap()
        .leases
        .insert("alpha".into(), ("cp-new-owner".into(), 9));
    let before = f.states().len();
    bump(&f, "th-1", D::Suspended);
    until("the stale report was refused", || {
        f.records().iter().any(|r| {
            r.path.ends_with("/state") && r.body["epoch"] == 1 && r.body["state"] != "ready"
        })
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Dropped, not hammered: one refused report per transition step, no tight retry loop.
    assert!(
        f.states().len() < before + 6,
        "{}",
        f.states().len() - before
    );
    stop.send_replace(true);
    run.await.unwrap();
    let _ = InternalErrorCode::StaleEpoch;
}

#[tokio::test]
async fn mutations_stop_when_the_lease_cannot_be_renewed() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let alpha = Arc::new(provider::Provider {
        detach_gate: Some(gate.clone()),
        ..provider::Provider::scripted()
    });
    let (clock, skew) = ControlClock::default().with_skew();
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(
        controller(&f, registry(&[("alpha", &alpha)]))
            .with_clock(clock)
            .run(rx),
    );
    until("ready", || state(&f, "th-1") == S::Ready).await;
    bump(&f, "th-1", D::Suspended);
    until("detach in flight", || {
        alpha.recorded().iter().any(|c| c == "detach")
    })
    .await;
    // The next poll hangs, so the lease is not renewed; the clock moves past TTL minus margin.
    let poll_gate = Arc::new(tokio::sync::Semaphore::new(0));
    f.respond_gated(
        axum::http::Method::GET,
        "/commands",
        204,
        Value::Null,
        Some(poll_gate.clone()),
    );
    until("a poll hangs", || {
        f.data.lock().unwrap().scripted.is_empty()
    })
    .await;
    skew.advance(Duration::from_secs(100));
    // The call already in flight finishes; the next mutation (terminate) is refused.
    gate.add_permits(1);
    until("refusal reported", || {
        f.states().iter().any(|r| r.error.is_some())
    })
    .await;
    assert!(!alpha.recorded().iter().any(|c| c == "terminate"));
    // The refusal was the lease's, nothing else: the report says the provider is unavailable and
    // retryable (the worker retries after its own delay), and a fenced late write cannot happen.
    let refusal = f.states().into_iter().find(|r| r.error.is_some()).unwrap();
    assert!(refusal.error.unwrap().retryable);
    poll_gate.add_permits(1);
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_provider_call_is_bounded_and_the_lease_gates_mutations() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let p = Arc::new(provider::Provider {
        claim_gate: Some(gate),
        ..provider::Provider::scripted()
    });
    let clock = ControlClock::default();
    let lease = Arc::new(Lease::default());
    let guarded = GuardedProvider::new(p.clone(), lease.clone(), clock.clone());
    let request = ClaimRequest {
        token: "guard-claim".parse().unwrap(),
        sandbox: "th-1".parse().unwrap(),
        launch: LaunchSettings {
            size: Size::TwoX8,
            channel: ImageChannel::Stable,
            thread: None,
        },
        zone: None,
    };
    // No confirmed lease: a mutation is refused before the provider sees it; a read is not.
    assert!(guarded.claim(&request).await.is_err());
    assert!(p.recorded().is_empty());
    assert!(guarded.inventory().await.is_ok());
    // A live lease lets the call start; a call that never returns is cut at the longest
    // operation (960 s), not left to hang the worker.
    lease.renewed(clock.now());
    let started = tokio::time::Instant::now();
    let error = guarded.claim(&request).await.unwrap_err();
    assert!(matches!(error, SandboxError::Timeout(_)), "{error:?}");
    assert_eq!(started.elapsed(), wrapt_sandbox::runner::MAX_OPERATION);
    // The lease ages out 75 s (90 minus a 15 s margin) after its last renewal.
    let renewed = clock.now();
    lease.renewed(renewed);
    assert!(lease.live(renewed + jiff::SignedDuration::from_secs(74)));
    assert!(!lease.live(renewed + jiff::SignedDuration::from_secs(75)));
    lease.revoke();
    assert!(!lease.live(renewed));
}

/// A runner hook that names an OS user, like the host runner's.
struct NamesUser;
impl wrapt_sandbox::runner::CommandContext for NamesUser {
    fn prepare(&self, _command: &SandboxCommand) {}
    fn runner_user(&self, _sandbox: &str) -> Option<String> {
        Some("wp-agent".to_owned())
    }
}

#[tokio::test]
async fn a_runner_with_an_os_user_sends_it_with_ready_and_only_then() {
    // OS4d prohibition 7: the core audits the start from `runner_user` of the first `ready`.
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    let alpha = Arc::new(provider::Provider::scripted());
    let mut registry = Registry::new();
    registry
        .insert(
            Profile::new(
                "alpha",
                "host",
                alpha.clone(),
                alpha.clone(),
                "host:example".to_owned(),
            )
            .with_context(Arc::new(NamesUser)),
        )
        .unwrap();
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry).run(rx));
    until("ready", || state(&f, "th-1") == S::Ready).await;
    let states = f.states();
    let ready: Vec<_> = states.iter().filter(|r| r.state == S::Ready).collect();
    assert!(!ready.is_empty());
    assert!(
        ready
            .iter()
            .all(|r| r.runner_user.as_deref() == Some("wp-agent"))
    );
    assert!(
        states
            .iter()
            .filter(|r| r.state != S::Ready)
            .all(|r| r.runner_user.is_none())
    );
    stop.send_replace(true);
    run.await.unwrap();
}

/// Notes how many provider calls had been made at each [`release_unused`].
struct NotesReleases(Arc<provider::Provider>, Arc<std::sync::Mutex<Vec<usize>>>);
impl wrapt_sandbox::runner::CommandContext for NotesReleases {
    fn prepare(&self, _command: &SandboxCommand) {}
    fn release_unused(&self) {
        self.1.lock().unwrap().push(self.0.recorded().len());
    }
}

/// The runner gives back what nobody uses (the Codex login volume) when it starts to serve,
/// before the first command, and when it ends, after the last one; never without the lease.
#[tokio::test]
async fn a_runner_gives_back_what_nobody_uses_when_it_starts_and_when_it_ends() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    f.data
        .lock()
        .unwrap()
        .held
        .insert("alpha".into(), "cp-someone-else".into());
    let alpha = Arc::new(provider::Provider::scripted());
    let releases = Arc::new(std::sync::Mutex::new(Vec::new()));
    let serve = || {
        let mut registry = Registry::new();
        registry
            .insert(
                Profile::new(
                    "alpha",
                    "host",
                    alpha.clone(),
                    alpha.clone(),
                    "host:example".to_owned(),
                )
                .with_context(Arc::new(NotesReleases(alpha.clone(), releases.clone()))),
            )
            .unwrap();
        let (stop, rx) = tokio::sync::watch::channel(false);
        (stop, tokio::spawn(controller(&f, registry).run(rx)))
    };
    let polled = || f.records().iter().any(|r| r.path.ends_with("/commands"));

    let (stop, run) = serve();
    until("refused", polled).await;
    stop.send_replace(true);
    run.await.unwrap();
    assert!(
        releases.lock().unwrap().is_empty(),
        "another owner serves it"
    );

    f.data.lock().unwrap().held.clear();
    let (stop, run) = serve();
    until("ready", || state(&f, "th-1") == S::Ready).await;
    assert_eq!(*releases.lock().unwrap(), [0], "before the first command");
    stop.send_replace(true);
    run.await.unwrap();
    assert_eq!(*releases.lock().unwrap(), [0, alpha.recorded().len()]);
}

#[tokio::test]
async fn a_runner_without_an_os_user_sends_none() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    let alpha = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha)])).run(rx));
    until("ready", || state(&f, "th-1") == S::Ready).await;
    assert!(f.states().iter().all(|r| r.runner_user.is_none()));
    stop.send_replace(true);
    run.await.unwrap();
}

/// OV4b review M7: the core says this account is not (or no longer) bound to `alpha` (it was
/// adopted by another machine). The controller drops that one profile, stops mutating it at once
/// and keeps serving `beta`.
#[tokio::test]
async fn a_profile_the_core_says_is_not_bound_is_dropped_and_the_others_keep_serving() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    f.set(command_on(2, Some("beta")));
    let alpha = Arc::new(provider::Provider::scripted());
    let beta = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha), ("beta", &beta)])).run(rx));
    until("both ready", || {
        state(&f, "th-1") == S::Ready && state(&f, "th-2") == S::Ready
    })
    .await;
    f.data.lock().unwrap().unbound.insert("alpha".into());
    bump(&f, "th-1", D::Suspended);
    bump(&f, "th-2", D::Suspended);
    until("beta still served", || state(&f, "th-2") == S::SuspendedHot).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(state(&f, "th-1"), S::Ready);
    assert!(!alpha.recorded().iter().any(|c| c == "detach"));
    // It is not polled for again: no later poll names alpha.
    let after = f.records().len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        f.records()[after..]
            .iter()
            .filter(|r| r.path.ends_with("/commands"))
            .all(|r| !r.query.contains("alpha")),
        "{:?}",
        f.records()[after..].to_vec()
    );
    stop.send_replace(true);
    run.await.unwrap();
}

/// OV4b review M7: a profile the core refuses at announce is dropped the same way, and a control
/// plane left with no profile says so and ends instead of polling for nothing.
#[tokio::test]
async fn a_controller_with_no_profile_left_ends_with_an_error() {
    use wrapt_sandbox::control::ControlEnd;
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    f.data.lock().unwrap().unbound.insert("alpha".into());
    let alpha = Arc::new(provider::Provider::scripted());
    let (_stop, rx) = tokio::sync::watch::channel(false);
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        controller(&f, registry(&[("alpha", &alpha)])).run_checked(rx),
    )
    .await
    .expect("the controller ends by itself");
    assert_eq!(end, ControlEnd::NoProfilesLeft);
    assert!(alpha.recorded().is_empty());
}

/// Logs of the current thread (the tests run on one thread), as text.
fn capture_logs() -> (
    Arc<std::sync::Mutex<Vec<u8>>>,
    tracing::subscriber::DefaultGuard,
) {
    #[derive(Clone)]
    struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let store = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Sink(store.clone());
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || sink.clone())
        .finish();
    (store, tracing::subscriber::set_default(subscriber))
}

/// OV4e plan D8: the core lists an unpaired profile in the poll answer; the control
/// plane drops it, logs it once and keeps serving the others.
#[tokio::test]
async fn a_profile_the_poll_lists_as_retired_is_dropped_and_the_others_keep_serving() {
    let (logs, _guard) = capture_logs();
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    f.set(command_on(2, Some("beta")));
    let alpha = Arc::new(provider::Provider::scripted());
    let beta = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha), ("beta", &beta)])).run(rx));
    until("both ready", || {
        state(&f, "th-1") == S::Ready && state(&f, "th-2") == S::Ready
    })
    .await;
    // The administrator unpairs alpha; the core stops feeding it and lists it as retired.
    f.data.lock().unwrap().retired.insert("alpha".into());
    until("alpha dropped", || {
        String::from_utf8_lossy(&logs.lock().unwrap()).contains("no longer serving it")
    })
    .await;
    bump(&f, "th-1", D::Suspended);
    bump(&f, "th-2", D::Suspended);
    until("beta still served", || state(&f, "th-2") == S::SuspendedHot).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Alpha is not: nothing was told to its provider, and later polls name beta only.
    assert_eq!(state(&f, "th-1"), S::Ready);
    assert!(!alpha.recorded().iter().any(|c| c == "detach"));
    let last = f
        .records()
        .into_iter()
        .rev()
        .find(|r| r.path.ends_with("/commands"))
        .unwrap();
    assert!(
        last.query.contains("runner=beta") && !last.query.contains("alpha"),
        "{}",
        last.query
    );
    assert!(!run.is_finished(), "beta is still served");
    let text = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert_eq!(
        text.matches("runner alpha was unpaired; no longer serving it")
            .count(),
        1,
        "{text}"
    );
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test]
async fn an_announce_answered_runner_retired_drops_that_profile_only() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    f.set(command_on(2, Some("beta")));
    f.data.lock().unwrap().retired.insert("alpha".into());
    let alpha = Arc::new(provider::Provider::scripted());
    let beta = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha), ("beta", &beta)])).run(rx));
    until("beta ready", || state(&f, "th-2") == S::Ready).await;
    // Longer than the first retry backoff (2 s): a retried announce would show.
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert_eq!(state(&f, "th-1"), S::Pending);
    assert!(alpha.recorded().is_empty(), "{:?}", alpha.recorded());
    let announces = f.data.lock().unwrap().announces.clone();
    assert_eq!(
        announces.iter().filter(|(n, _)| n == "alpha").count(),
        1,
        "not announced again"
    );
    assert!(
        f.records()
            .iter()
            .all(|r| !r.path.ends_with("/commands") || !r.query.contains("alpha")),
        "a retired profile is never polled"
    );
    assert!(!run.is_finished());
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test]
async fn with_no_profile_left_the_control_plane_exits_with_a_clear_error() {
    // Retired before it ever announced.
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    f.data.lock().unwrap().retired.insert("alpha".into());
    let alpha = Arc::new(provider::Provider::scripted());
    let (_stop, rx) = tokio::sync::watch::channel(false);
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        controller(&f, registry(&[("alpha", &alpha)])).serve(rx),
    )
    .await
    .expect("the control plane exits by itself");
    let error = result.unwrap_err();
    assert_eq!(
        error.to_string(),
        "runner alpha was unpaired; no runner is left to serve"
    );

    // Retired while serving, the last one of two.
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    f.set(command_on(2, Some("beta")));
    let alpha = Arc::new(provider::Provider::scripted());
    let beta = Arc::new(provider::Provider::scripted());
    let (_stop, rx) = tokio::sync::watch::channel(false);
    let run =
        tokio::spawn(controller(&f, registry(&[("alpha", &alpha), ("beta", &beta)])).serve(rx));
    until("both ready", || {
        state(&f, "th-1") == S::Ready && state(&f, "th-2") == S::Ready
    })
    .await;
    f.data.lock().unwrap().retired.insert("alpha".into());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!run.is_finished(), "beta is left");
    f.data.lock().unwrap().retired.insert("beta".into());
    let error = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("the control plane exits by itself")
        .unwrap()
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "runners alpha, beta were unpaired; no runner is left to serve"
    );
}

#[tokio::test]
async fn a_revoked_token_ends_the_control_plane_with_a_clear_error() {
    // The unpair of the last runner signs its account out after it commits, so the next poll is
    // answered 401 before it can be answered `retired`.
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    let alpha = Arc::new(provider::Provider::scripted());
    let (_stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha)])).serve(rx));
    until("alpha ready", || state(&f, "th-1") == S::Ready).await;
    f.data.lock().unwrap().token_revoked = true;
    let error = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("a revoked token is terminal: the control plane exits by itself")
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("token was revoked"), "{error}");
}

#[tokio::test]
async fn a_poll_refused_for_the_machines_clock_is_retried_and_never_reported_as_a_revoked_token() {
    let f = fake_core::FakeCore::start(command_on(1, Some("alpha"))).await;
    let alpha = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, registry(&[("alpha", &alpha)])).serve(rx));
    until("alpha ready", || state(&f, "th-1") == S::Ready).await;
    let polls = |f: &fake_core::FakeCore| {
        f.records()
            .iter()
            .filter(|r| r.path.ends_with("/commands"))
            .count()
    };
    for _ in 0..3 {
        f.respond(
            axum::http::Method::GET,
            "/commands",
            401,
            serde_json::json!({"code": "runner_proof_invalid"}),
        );
    }
    until("the refused polls were answered", || {
        f.data.lock().unwrap().scripted.is_empty()
    })
    .await;
    let seen = polls(&f);
    // It keeps polling after the refusals, and it did not end.
    until("polling goes on", || polls(&f) > seen + 1).await;
    assert!(!run.is_finished());
    stop.send_replace(true);
    let ended = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("a stop ends the control plane")
        .unwrap();
    assert!(ended.is_ok(), "{ended:?}");
}

// ---- OV3 G1, T2: the key identity and the one fenced rebind (plan D6) -------------------------

const OLD: &str = "host:laptop.example";
const KEY: &str = "host-key:SHA256:Zm9vYmFyZmljdGlvbmFsa2V5QQ";
const MANAGED: &str = "managed-local";

/// The managed profile as the desktop supervisor serves it: a host profile announcing `identity`.
fn managed(p: &Arc<provider::Provider>, identity: &str) -> Registry {
    let mut r = Registry::new();
    r.insert(Profile::new(
        MANAGED,
        "host",
        p.clone(),
        p.clone(),
        identity,
    ))
    .unwrap();
    r
}

fn announced(f: &fake_core::FakeCore) -> Vec<String> {
    f.data
        .lock()
        .unwrap()
        .announces
        .iter()
        .map(|(_, a)| a.backend_identity.clone())
        .collect()
}

/// The records that matter to the sequence: announces, polls and rebinds, in order, as
/// `(kind, detail)`.
fn sequence(f: &fake_core::FakeCore) -> Vec<(&'static str, String)> {
    f.records()
        .iter()
        .filter_map(|r| {
            if r.path.ends_with(":announce") {
                Some((
                    "announce",
                    r.body["backend_identity"].as_str().unwrap().to_owned(),
                ))
            } else if r.path.ends_with(":rebind") {
                Some(("rebind", r.body["incarnation"].as_str().unwrap().to_owned()))
            } else if r.path.ends_with("/commands") {
                Some(("poll", r.query.clone()))
            } else {
                None
            }
        })
        .collect()
}

#[tokio::test]
async fn a_core_holding_the_old_identity_is_rebound_once_in_the_fenced_order() {
    let f = fake_core::FakeCore::start(command_on(1, Some(MANAGED))).await;
    f.data
        .lock()
        .unwrap()
        .recorded_identity
        .insert(MANAGED.into(), OLD.into());
    let p = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(
        controller(&f, managed(&p, KEY))
            .with_rebind_from(OLD)
            .run(rx),
    );
    until("served", || state(&f, "th-1") == S::Ready).await;
    // key announce -> refused -> old announce -> the lease through a poll -> rebind with the
    // claiming incarnation.
    let seq = sequence(&f);
    assert_eq!(seq[0], ("announce", KEY.to_owned()));
    assert_eq!(seq[1], ("announce", OLD.to_owned()));
    assert_eq!(seq[2].0, "poll");
    assert!(seq[2].1.contains("owner=cp-test-1"), "{seq:?}");
    assert_eq!(seq[3], ("rebind", "cp-test-1".to_owned()));
    {
        let d = f.data.lock().unwrap();
        assert_eq!(d.rebinds.len(), 1);
        let (name, body, holder) = &d.rebinds[0];
        assert_eq!(name, MANAGED);
        assert_eq!(body["from"], OLD);
        assert_eq!(body["to"], KEY);
        assert_eq!(
            holder.as_deref(),
            Some("cp-test-1"),
            "the lease holder rebinds"
        );
        assert_eq!(d.recorded_identity[MANAGED], KEY);
    }
    // The two announces of the first start do not share an idempotency key.
    let keys: Vec<_> = f
        .records()
        .iter()
        .filter(|r| r.path.ends_with(":announce"))
        .map(|r| r.key.clone().unwrap())
        .collect();
    assert_ne!(keys[0], keys[1]);
    stop.send_replace(true);
    run.await.unwrap();
}

/// A later join of the same process (after the lease was lost): it announces the key identity,
/// which the core now accepts plainly, and rebinds nothing more.
#[tokio::test]
async fn a_later_join_announces_the_key_identity_after_the_rebind() {
    let f = fake_core::FakeCore::start(command_on(1, Some(MANAGED))).await;
    f.data
        .lock()
        .unwrap()
        .recorded_identity
        .insert(MANAGED.into(), OLD.into());
    let p = Arc::new(provider::Provider::scripted());
    let c = controller(&f, managed(&p, KEY)).with_rebind_from(OLD);
    assert!(c.join_for_tests(MANAGED).await);
    assert!(c.join_for_tests(MANAGED).await);
    assert_eq!(announced(&f), [KEY, OLD, KEY]);
    assert_eq!(f.data.lock().unwrap().rebinds.len(), 1);
    // The next process start finds the key identity recorded: one announce, no rebind.
    let f2 = fake_core::FakeCore::start(command_on(1, Some(MANAGED))).await;
    f2.data
        .lock()
        .unwrap()
        .recorded_identity
        .insert(MANAGED.into(), KEY.into());
    assert!(
        controller(&f2, managed(&p, KEY))
            .with_rebind_from(OLD)
            .join_for_tests(MANAGED)
            .await
    );
    assert_eq!(announced(&f2), [KEY]);
}

/// A refused rebind leaves the profile served under the old identity: this process announces
/// the old identity from then on, does not ask again, and the next start tries again.
#[tokio::test]
async fn a_refused_rebind_announces_the_old_identity_for_the_rest_of_the_process() {
    let f = fake_core::FakeCore::start(command_on(1, Some(MANAGED))).await;
    {
        let mut d = f.data.lock().unwrap();
        d.recorded_identity.insert(MANAGED.into(), OLD.into());
        d.refuse_rebind = true;
    }
    let p = Arc::new(provider::Provider::scripted());
    let c = controller(&f, managed(&p, KEY)).with_rebind_from(OLD);
    assert!(c.join_for_tests(MANAGED).await, "served, not refused");
    assert!(c.join_for_tests(MANAGED).await);
    assert_eq!(announced(&f), [KEY, OLD, OLD]);
    assert_eq!(f.data.lock().unwrap().rebinds.len(), 1);
    // The next process start tries again, and this time the core accepts.
    f.data.lock().unwrap().refuse_rebind = false;
    let next = controller(&f, managed(&p, KEY)).with_rebind_from(OLD);
    assert!(next.join_for_tests(MANAGED).await);
    assert_eq!(f.data.lock().unwrap().rebinds.len(), 2);
    assert_eq!(f.data.lock().unwrap().recorded_identity[MANAGED], KEY);
}

#[tokio::test]
async fn a_refused_rebind_keeps_serving_under_the_old_identity() {
    let (logs, _guard) = capture_logs();
    let f = fake_core::FakeCore::start(command_on(1, Some(MANAGED))).await;
    {
        let mut d = f.data.lock().unwrap();
        d.recorded_identity.insert(MANAGED.into(), OLD.into());
        d.refuse_rebind = true;
    }
    let p = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(
        controller(&f, managed(&p, KEY))
            .with_rebind_from(OLD)
            .run(rx),
    );
    // Not refused, not dropped: the command is served.
    until("served", || state(&f, "th-1") == S::Ready).await;
    assert_eq!(f.data.lock().unwrap().rebinds.len(), 1);
    assert_eq!(f.data.lock().unwrap().recorded_identity[MANAGED], OLD);
    let text = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(text.contains("refused the identity rebind"), "{text}");
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test]
async fn a_core_that_already_holds_the_key_identity_sees_one_announce_and_no_rebind() {
    let f = fake_core::FakeCore::start(command_on(1, Some(MANAGED))).await;
    f.data
        .lock()
        .unwrap()
        .recorded_identity
        .insert(MANAGED.into(), KEY.into());
    let p = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(
        controller(&f, managed(&p, KEY))
            .with_rebind_from(OLD)
            .run(rx),
    );
    until("served", || state(&f, "th-1") == S::Ready).await;
    assert_eq!(announced(&f), [KEY]);
    assert!(f.data.lock().unwrap().rebinds.is_empty());
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test]
async fn without_rebind_from_a_changed_identity_stays_final() {
    let f = fake_core::FakeCore::start(command_on(1, Some(MANAGED))).await;
    f.data
        .lock()
        .unwrap()
        .recorded_identity
        .insert(MANAGED.into(), OLD.into());
    let p = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller(&f, managed(&p, KEY)).run(rx));
    until("announced", || !announced(&f).is_empty()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(announced(&f), [KEY], "one announce, nothing else");
    assert!(f.data.lock().unwrap().rebinds.is_empty());
    assert_eq!(state(&f, "th-1"), S::Pending);
    assert!(p.recorded().is_empty());
    stop.send_replace(true);
    run.await.unwrap();
}

#[tokio::test]
async fn a_profile_without_a_key_announces_the_hostname_and_never_rebinds() {
    let f = fake_core::FakeCore::start(command_on(1, Some(MANAGED))).await;
    f.data
        .lock()
        .unwrap()
        .recorded_identity
        .insert(MANAGED.into(), OLD.into());
    let p = Arc::new(provider::Provider::scripted());
    let (stop, rx) = tokio::sync::watch::channel(false);
    // Even a controller told where to rebind from does nothing for a `host:` profile.
    let run = tokio::spawn(
        controller(&f, managed(&p, OLD))
            .with_rebind_from(OLD)
            .run(rx),
    );
    until("served", || state(&f, "th-1") == S::Ready).await;
    assert_eq!(announced(&f), [OLD]);
    assert!(f.data.lock().unwrap().rebinds.is_empty());
    stop.send_replace(true);
    run.await.unwrap();
}

mod host_key_cli {
    use clap::{CommandFactory, FromArgMatches};
    use serde_json::json;
    use std::collections::BTreeMap;
    use wrapt_sandbox::{
        cli::{Command, build_profile},
        host_key,
        runner::SecretResolver,
        testing::fake_docker::FakeDocker,
    };
    use wrapt_threads_api::internal::RunnerProfileView;

    fn parse(args: &[&str]) -> Result<Command, clap::Error> {
        let parser = Command::command().mut_arg("core_url", |a| a.env(None::<&str>));
        let mut argv = vec!["wrapt-sandbox"];
        argv.extend_from_slice(args);
        Command::from_arg_matches(&parser.try_get_matches_from(argv)?)
    }

    fn view() -> RunnerProfileView {
        serde_json::from_value(json!({
            "name": "managed-local", "kind": "host", "config": {}, "secret_refs": {},
            "capabilities": {}, "backend_identity": null, "enabled": true, "implicit": true,
            "cross_thread": "shared", "version": 1
        }))
        .unwrap()
    }

    async fn identity_of(cmd: &Command) -> String {
        let docker = FakeDocker::default();
        let resolver = SecretResolver::new(None).with_env(|_| None::<String>);
        let (profile, _) = build_profile(
            cmd,
            "managed-local",
            Some(&view()),
            &resolver,
            None,
            |_host| {
                let docker = docker.clone();
                async move { Ok(docker) }
            },
        )
        .await
        .unwrap();
        assert_eq!(profile.kind, "host");
        profile.backend_identity.clone()
    }

    #[test]
    fn the_key_is_created_0600_once_and_reused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join("host_key");
        let first = host_key::identity(&path).unwrap();
        assert!(first.starts_with("host-key:SHA256:"), "{first}");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let bytes = std::fs::read(&path).unwrap();
        // A second start reads the same key and does not rewrite it.
        assert_eq!(host_key::identity(&path).unwrap(), first);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // A file that is not a key is refused, not overwritten.
        let bad = dir.path().join("bad");
        std::fs::write(&bad, "not a key").unwrap();
        assert!(host_key::identity(&bad).is_err());
        assert_eq!(std::fs::read_to_string(&bad).unwrap(), "not a key");
    }

    #[tokio::test]
    async fn with_host_key_the_host_profile_announces_the_key_and_without_it_the_hostname() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host_key");
        let flag = path.to_str().unwrap();
        let with = parse(&[
            "control",
            "--runner",
            "managed-local",
            "--host-key",
            flag,
            "--rebind-from",
            "host:laptop.example",
        ])
        .unwrap();
        let identity = identity_of(&with).await;
        assert_eq!(identity, host_key::identity(&path).unwrap());
        assert!(identity.starts_with("host-key:SHA256:"));
        let without = parse(&["control", "--runner", "managed-local"]).unwrap();
        let hostname = identity_of(&without).await;
        assert!(hostname.starts_with("host:"), "{hostname}");
        assert_eq!(hostname, host_key::hostname_identity());
        // No key file was made for the profile without the flag.
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            2,
            "key and .pub"
        );
    }

    #[test]
    fn rebind_from_needs_a_key_and_a_host_identity() {
        assert!(parse(&["control", "--rebind-from", "host:laptop.example"]).is_err());
        assert!(
            parse(&[
                "control",
                "--host-key",
                "/tmp/k",
                "--rebind-from",
                "docker:abc"
            ])
            .is_err()
        );
        assert!(
            parse(&[
                "control",
                "--host-key",
                "/tmp/k",
                "--rebind-from",
                "host:laptop.example"
            ])
            .is_ok()
        );
        let _ = BTreeMap::<String, String>::new();
    }
}
