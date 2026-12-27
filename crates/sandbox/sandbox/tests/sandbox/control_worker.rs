#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::fake_core;
use crate::fixtures;
use crate::provider;
use secrecy::SecretString;
use std::sync::Arc;
use wrapt_sandbox::{
    control::{
        core_client::{CoreClient, CoreError},
        worker::{Worker, WorkerError, WorkerOptions},
    },
    provider::*,
};
use wrapt_threads_api::{SandboxDesiredState as D, SandboxState as S, internal::*};

fn worker(f: &fake_core::FakeCore, p: &Arc<provider::Provider>, options: WorkerOptions) -> Worker {
    Worker::new(
        p.clone(),
        p.clone(),
        CoreClient::new(&f.url, SecretString::from("fictional-token")).unwrap(),
        options,
    )
    .with_clock(wrapt_sandbox::control::ControlClock::new(
        "2026-10-26T12:00:00Z".parse().unwrap(),
    ))
}

/// The three tunnel files, in the order they are published (cert last, after its key).
fn tunnel_files() -> Vec<(String, RuntimeOwner, u32)> {
    vec![
        ("/run/wrapt/tunnel/ca.pem".into(), RuntimeOwner::Root, 0o644),
        (
            "/run/wrapt/tunnel/key.pem".into(),
            RuntimeOwner::Root,
            0o600,
        ),
        (
            "/run/wrapt/tunnel/cert.pem".into(),
            RuntimeOwner::Root,
            0o644,
        ),
    ]
}

fn core_tunnel() -> WorkerOptions {
    WorkerOptions {
        tunnel_from_core: true,
        repo_url_template: "https://git.example/{repo}.git".into(),
        ..WorkerOptions::default()
    }
}

/// OV4c D9: without a local CA (a paired machine has none) the control plane asks the core for
/// the identity and writes the same three files as the local CA path does.
#[tokio::test]
async fn the_core_source_installs_the_same_tunnel_files_as_the_local_ca() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    f.data.lock().unwrap().tunnel_ca = Some(Arc::new(
        wrapt_tunnel_api::TunnelCa::generate("2026-10-26T12:00:00Z".parse().unwrap()).unwrap(),
    ));
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, core_tunnel());
    w.converge(f.command()).await.unwrap();
    let mut sequence = f.states().iter().map(|r| r.state).collect::<Vec<_>>();
    sequence.dedup();
    assert_eq!(
        sequence,
        vec![S::Claiming, S::Attaching, S::Booting, S::Ready]
    );
    assert_eq!(*p.files.lock().unwrap(), tunnel_files());
    let asked = f
        .records()
        .into_iter()
        .filter(|r| r.path == paths::full(paths::TUNNEL_IDENTITIES))
        .collect::<Vec<_>>();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].body["sandbox"], "th-12");
    assert!(
        asked[0].body["machine"]
            .as_str()
            .is_some_and(|m| !m.is_empty())
    );
}

/// A core with no tunnel CA (`503 tunnel_unavailable`): no tunnel is installed and the worker
/// keeps going, so chat works without the console.
#[tokio::test]
async fn an_unavailable_core_tunnel_installs_nothing_and_the_worker_keeps_going() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, core_tunnel());
    w.converge(f.command()).await.unwrap();
    assert_eq!(f.command().state, S::Ready);
    assert!(p.files.lock().unwrap().is_empty(), "no tunnel file");
    let asked = f
        .records()
        .into_iter()
        .filter(|r| r.path == paths::full(paths::TUNNEL_IDENTITIES))
        .count();
    assert_eq!(asked, 1, "asked once, never retried into a loop");
}

#[tokio::test]
async fn fresh_start_reports_tokens_tunnel_binding_and_steps() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let ca = Arc::new(
        wrapt_tunnel_api::TunnelCa::generate("2026-10-26T12:00:00Z".parse().unwrap()).unwrap(),
    );
    let mut w = worker(
        &f,
        &p,
        WorkerOptions {
            tunnel_ca: Some(ca),
            repo_url_template: "https://git.example/{repo}.git".into(),
            ..WorkerOptions::default()
        },
    );
    w.converge(f.command()).await.unwrap();
    let states = f.states();
    let mut sequence = states.iter().map(|r| r.state).collect::<Vec<_>>();
    sequence.dedup();
    assert_eq!(
        sequence,
        vec![S::Claiming, S::Attaching, S::Booting, S::Ready]
    );
    let ready = states.iter().find(|r| r.state == S::Ready).unwrap();
    assert!(ready.machine.as_ref().unwrap().address.is_some());
    assert!(p.recorded().contains(&"claim:th-12-g1-claim-a1".into()));
    assert!(
        p.recorded()
            .contains(&"workspace:th-12-g1-create-workspace-a1".into())
    );
    assert_eq!(*p.files.lock().unwrap(), tunnel_files());
    let messages = p.messages.lock().unwrap().clone();
    assert_eq!(messages[0]["t"], "hello_ack");
    assert_eq!(messages[0]["generation"], 1);
    assert_eq!(messages[1]["t"], "binding");
    assert_eq!(
        messages[1]["repo_urls"]["example/project"],
        "https://git.example/example/project.git"
    );
    let reports = f
        .records()
        .into_iter()
        .filter(|r| r.path.ends_with("/steps"))
        .collect::<Vec<_>>();
    let steps: StepReport = serde_json::from_value(reports[0].body.clone()).unwrap();
    assert_eq!(
        steps
            .steps
            .iter()
            .map(|s| s.key.as_str())
            .collect::<Vec<_>>(),
        vec!["start_vm", "attach_workspace"]
    );
    assert!(
        steps
            .steps
            .iter()
            .all(|s| s.state == wrapt_threads_api::StepState::Done
                && s.started_at.is_some()
                && s.finished_at.is_some())
    );
}

#[tokio::test]
async fn suspend_hot_resume_cold_resume_cold_finish_purge_has_no_orphans() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    w.converge(f.desired(D::Suspended)).await.unwrap();
    let c = f.command();
    assert_eq!(c.state, S::SuspendedHot);
    assert!(c.workspace_ref.is_some());
    assert!(c.machine.is_none());
    let calls = p.recorded();
    let shutdown = calls.iter().position(|c| c == "relay:shutdown").unwrap();
    let detach = calls.iter().position(|c| c == "detach").unwrap();
    let terminate = calls.iter().position(|c| c == "terminate").unwrap();
    assert!(shutdown < detach && detach < terminate);
    assert!(
        f.states()
            .iter()
            .any(|r| r.state == S::SuspendedHot && r.dirty == Some(true))
    );
    for desired in [
        D::Running,
        D::Cold,
        D::Running,
        D::Cold,
        D::Finished,
        D::Purged,
    ] {
        w.converge(f.desired(desired)).await.unwrap();
        let c = f.command();
        match desired {
            D::Running => {
                assert_eq!(c.state, S::Ready);
                assert!(c.snapshot_ref.is_none());
                assert_eq!(p.inventory().await.unwrap().snapshots.len(), 0);
            }
            D::Cold => {
                assert_eq!(c.state, S::SuspendedCold);
                assert!(c.workspace_ref.is_none());
                assert!(c.snapshot_ref.is_some());
            }
            D::Finished => {
                assert_eq!(c.state, S::Terminated);
                assert!(c.snapshot_ref.is_some());
            }
            D::Purged => {
                assert_eq!(c.state, S::Terminated);
                assert!(c.snapshot_ref.is_none());
                assert!(c.workspace_ref.is_none());
            }
            D::Suspended => unreachable!(),
        }
    }
    assert_eq!(p.inventory().await.unwrap(), Inventory::default());
    let reports = f.states();
    assert!(
        reports
            .iter()
            .any(|r| r.transition == Transition::DeleteSnapshot && r.state == S::Ready)
    );
    assert_eq!(
        reports
            .iter()
            .filter(|r| r.transition == Transition::Snapshot && r.error.is_none())
            .count(),
        2
    );
}

#[tokio::test]
async fn capacity_is_not_retried_and_stale_command_is_dropped() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    p.claim_errors
        .lock()
        .unwrap()
        .push_back(SandboxError::CapacityExhausted { running: 3, max: 3 });
    worker(&f, &p, WorkerOptions::default())
        .converge(f.command())
        .await
        .unwrap();
    let error = f.states().into_iter().find_map(|r| r.error).unwrap();
    assert_eq!(error.class, ReportErrorClass::Capacity);
    assert!(!error.retryable);
    assert_eq!(
        p.recorded()
            .iter()
            .filter(|s| s.starts_with("claim:"))
            .count(),
        1
    );
    f.fail("/state", InternalErrorCode::StaleGeneration);
    assert!(matches!(
        worker(&f, &p, WorkerOptions::default())
            .converge(f.command())
            .await,
        Err(WorkerError::Core(CoreError::StaleGeneration))
    ));
    assert_eq!(
        p.recorded()
            .iter()
            .filter(|s| s.starts_with("claim:"))
            .count(),
        1
    );
}

#[tokio::test]
async fn restart_observes_identity_readopts_reaps_orphans_and_orders_suspend() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    drop(w);
    let entry = p.inventory().await.unwrap().machines.remove(0);
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.observe(entry.clone()).await.unwrap();
    assert!(
        f.records()
            .iter()
            .any(|r| r.path == "/api/internal/sandbox/th-12")
    );
    assert_eq!(p.inventory().await.unwrap().machines.len(), 1);
    let mut c = f.desired(D::Suspended);
    c.state = S::Suspending;
    f.set(c.clone());
    drop(w);
    let mut w = worker(&f, &p, WorkerOptions::default());
    let mark = p.recorded().len();
    w.observe(entry.clone()).await.unwrap();
    assert!(!p.recorded()[mark..].contains(&"terminate".into()));
    w.converge(c).await.unwrap();
    let calls = p.recorded();
    let recent = &calls[mark..];
    assert!(
        recent.iter().position(|s| s == "relay:shutdown").unwrap()
            < recent.iter().position(|s| s == "detach").unwrap()
    );
    w.converge(f.desired(D::Running)).await.unwrap();
    drop(w);
    let entry = p.inventory().await.unwrap().machines.remove(0);
    let mut c = f.command();
    c.machine.as_mut().unwrap().id = "harness-m-another".into();
    f.set(c);
    worker(&f, &p, WorkerOptions::default())
        .observe(entry)
        .await
        .unwrap();
    assert!(p.inventory().await.unwrap().machines.is_empty());
    assert!(!p.inventory().await.unwrap().workspaces.is_empty());
}

#[tokio::test]
async fn public_modes_are_only_allowed_for_root_tunnel_certificates() {
    for path in ["/run/wrapt/tunnel/ca.pem", "/run/wrapt/tunnel/cert.pem"] {
        assert!(
            RuntimeFile::new(
                path.parse().unwrap(),
                RuntimeOwner::Root,
                0o644,
                vec![1].into()
            )
            .is_ok()
        );
        assert!(
            RuntimeFile::new(
                path.parse().unwrap(),
                RuntimeOwner::Dev,
                0o644,
                vec![1].into()
            )
            .is_err()
        );
    }
    for path in ["/run/wrapt/tunnel/key.pem", "/run/wrapt/token"] {
        assert!(
            RuntimeFile::new(
                path.parse().unwrap(),
                RuntimeOwner::Root,
                0o644,
                vec![1].into()
            )
            .is_err()
        );
    }
}

async fn virtual_time<F: std::future::Future>(future: F) -> F::Output {
    tokio::time::pause();
    tokio::pin!(future);
    loop {
        // Keep the runtime runnable while loopback I/O settles. Advance only the
        // virtual clock; no wall-time thresholds or latency gates are involved.
        for _ in 0..256 {
            tokio::select! {biased;value=&mut future=>return value,()=tokio::task::yield_now()=>{}}
        }
        tokio::time::advance(std::time::Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn retries_increment_attempt_and_start_stops_after_five_failures() {
    let mut c = fixtures::command();
    c.attempt = 3;
    let f = fake_core::FakeCore::start(c).await;
    let p = Arc::new(provider::Provider::scripted());
    for _ in 0..5 {
        p.claim_errors
            .lock()
            .unwrap()
            .push_back(SandboxError::Backend("fictional failure".into()));
    }
    let mut w = worker(&f, &p, WorkerOptions::default());
    virtual_time(w.converge(f.command())).await.unwrap();
    let claims = p
        .recorded()
        .into_iter()
        .filter(|s| s.starts_with("claim:"))
        .collect::<Vec<_>>();
    assert_eq!(
        claims,
        (3..8)
            .map(|a| format!("claim:th-12-g1-claim-a{a}"))
            .collect::<Vec<_>>()
    );
    let reports = f
        .states()
        .into_iter()
        .filter(|r| r.error.is_some())
        .collect::<Vec<_>>();
    assert_eq!(reports.len(), 5);
    let last = reports.last().unwrap().error.as_ref().unwrap();
    assert_eq!(last.class, ReportErrorClass::Boot);
    assert!(!last.retryable);
    assert!(
        reports[..4]
            .iter()
            .all(|r| r.error.as_ref().unwrap().retryable)
    );
}

#[tokio::test]
async fn no_stopped_answer_is_dirty_and_missing_hello_is_boot_failure() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    *p.dirty.lock().unwrap() = None;
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    virtual_time(w.converge(f.desired(D::Suspended)))
        .await
        .unwrap();
    assert!(
        f.states()
            .iter()
            .any(|r| r.state == S::SuspendedHot && r.dirty == Some(true))
    );
    tokio::time::resume();
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    *p.hello.lock().unwrap() = false;
    let mut w = worker(&f, &p, WorkerOptions::default());
    virtual_time(w.converge(f.command())).await.unwrap();
    let error = f.states().into_iter().find_map(|r| r.error).unwrap();
    assert_eq!(error.class, ReportErrorClass::Boot);
    assert!(!error.retryable);
}

/// ADR-0050 amendment: an eviction is a suspend. The provider reports the named machine as not
/// running; the worker releases it and reports `suspended_hot`, which the core accepts as an
/// unrequested suspend (desired becomes suspended, one generation bump).
#[tokio::test]
async fn stopped_ready_machine_is_reported_suspended_and_resumes_on_its_workspace() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    let ready = f.command();
    let workspace = ready.workspace_ref.clone().unwrap();
    let mut entry = p.inventory().await.unwrap().machines.remove(0);
    entry.running = false;
    let mark = p.recorded().len();

    w.observe(entry).await.unwrap();

    let recent = p.recorded()[mark..].to_vec();
    let detach = recent.iter().position(|c| c == "detach").unwrap();
    let terminate = recent.iter().position(|c| c == "terminate").unwrap();
    assert!(detach < terminate);
    assert!(!recent.iter().any(|c| c == "relay:shutdown" || c == "open"));
    let report = f.states().pop().unwrap();
    assert_eq!(report.generation, ready.generation);
    assert_eq!(report.transition, Transition::Observe);
    assert_eq!(report.state, S::SuspendedHot);
    assert_eq!(report.dirty, Some(true));
    assert!(report.machine.is_none() && report.error.is_none());
    assert_eq!(report.workspace_ref.as_deref(), Some(workspace.as_str()));
    let c = f.command();
    assert_eq!((c.desired, c.state), (D::Suspended, S::SuspendedHot));
    assert_eq!(c.generation, ready.generation + 1);
    let inventory = p.inventory().await.unwrap();
    assert!(inventory.machines.is_empty());
    assert!(
        inventory
            .workspaces
            .iter()
            .any(|ws| ws.id.as_str() == workspace && ws.attached_to.is_none())
    );

    w.converge(f.desired(D::Running)).await.unwrap();
    let c = f.command();
    assert_eq!(c.state, S::Ready);
    assert_eq!(c.workspace_ref.as_deref(), Some(workspace.as_str()));
    assert_ne!(c.machine.unwrap().id, ready.machine.unwrap().id);
    let calls = p.recorded();
    assert_eq!(calls.iter().filter(|c| c.starts_with("claim:")).count(), 2);
    assert_eq!(
        calls.iter().filter(|c| c.starts_with("workspace:")).count(),
        1
    );
}

/// The thread is resumed while the worker still suspends it: what the worker reports then is
/// about the generation before, and the core refuses it. The next command finds the sandbox
/// `suspending`. It used to be ignored, and the thread stayed "resuming" for good.
#[tokio::test]
async fn a_resume_during_a_suspend_ends_the_suspend_and_starts_the_thread() {
    for answers in [true, false] {
        let f = fake_core::FakeCore::start(fixtures::command()).await;
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut p = provider::Provider::scripted();
        p.detach_gate = Some(gate.clone());
        let p = Arc::new(p);
        let mut w = worker(&f, &p, WorkerOptions::default());
        w.converge(f.command()).await.unwrap();
        let before = f.command();

        let suspend = f.desired(D::Suspended);
        let resumed = async {
            while !p.recorded().contains(&"detach".to_owned()) {
                tokio::task::yield_now().await;
            }
            let resumed = f.desired(D::Running);
            gate.add_permits(10);
            resumed
        };
        let (ended, resumed) = tokio::join!(w.converge(suspend), resumed);
        assert!(matches!(
            ended,
            Err(WorkerError::Core(CoreError::StaleGeneration))
        ));
        assert_eq!(
            (resumed.desired, resumed.state),
            (D::Running, S::Suspending)
        );
        let mark = f.states().len();
        // Whether the old machine still runs or has ended by now.
        *p.dirty.lock().unwrap() = answers.then_some(true);

        virtual_time(w.converge(f.command())).await.unwrap();
        tokio::time::resume();

        let c = f.command();
        assert_eq!(
            (c.generation, c.desired, c.state),
            (resumed.generation, D::Running, S::Ready)
        );
        assert_eq!(c.workspace_ref, before.workspace_ref);
        assert_ne!(c.machine.unwrap().id, before.machine.unwrap().id);
        assert_eq!(p.inventory().await.unwrap().machines.len(), 1);
        // The core takes a suspended state for the end of the resume.
        assert!(
            f.states()[mark..]
                .iter()
                .all(|r| !matches!(r.state, S::SuspendedHot | S::SuspendedCold))
        );
        // The credentials of the generation before are confirmed as gone.
        assert!(
            f.states()[mark..]
                .iter()
                .any(|r| r.transition == Transition::Detach && r.error.is_none())
        );
    }
}

/// A machine that ended by itself is noticed when its relay ends, not at the next inventory
/// scan minutes later, and nobody waits for an answer from it.
#[tokio::test]
async fn a_machine_that_died_is_reported_when_its_relay_ends() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    *p.disconnect.lock().unwrap() = true;
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    let ready = f.command();
    *p.dead.lock().unwrap() = true;
    let opens = p.recorded().iter().filter(|c| *c == "open").count();

    for _ in 0..200 {
        w.maintain_relay().await.unwrap();
        if f.command().state != S::Ready {
            break;
        }
        // The relay's own task ends a moment after the guest closed it.
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    let c = f.command();
    assert_eq!((c.desired, c.state), (D::Suspended, S::SuspendedHot));
    assert_eq!(c.generation, ready.generation + 1);
    assert_eq!(c.workspace_ref, ready.workspace_ref);
    assert!(p.inventory().await.unwrap().machines.is_empty());
    assert_eq!(
        p.recorded().iter().filter(|c| *c == "open").count(),
        opens,
        "no reconnect to a dead machine"
    );
}

/// A suspend of a machine that has ended does not wait a minute for its answer.
#[tokio::test]
async fn a_dead_machine_is_not_asked_to_shut_down() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    *p.dead.lock().unwrap() = true;
    let mark = p.recorded().len();
    w.converge(f.desired(D::Suspended)).await.unwrap();
    assert_eq!(f.command().state, S::SuspendedHot);
    assert!(f.command().machine.is_none());
    let calls = p.recorded()[mark..].to_vec();
    assert!(
        !calls.iter().any(|c| c == "open" || c == "relay:shutdown"),
        "{calls:?}"
    );
    // Nobody confirmed that the workspace is clean.
    assert_eq!(f.states().pop().unwrap().dirty, Some(true));
}

#[tokio::test]
async fn a_running_ready_machine_is_not_suspended_by_an_observation() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    let ready = f.command();
    let entry = p.inventory().await.unwrap().machines.remove(0);
    assert!(entry.running);
    let reports = f.states().len();
    w.observe(entry).await.unwrap();
    assert_eq!(f.states().len(), reports);
    let c = f.command();
    assert_eq!(
        (c.generation, c.desired, c.state),
        (ready.generation, D::Running, S::Ready)
    );
    assert!(!p.recorded().iter().any(|c| c == "detach"));
}

#[tokio::test]
async fn orphan_404_never_deletes_persistent_resources() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    drop(w);
    let entry = p.inventory().await.unwrap().machines.remove(0);
    f.data.lock().unwrap().commands.clear();
    let reports = f.states().len();
    worker(&f, &p, WorkerOptions::default())
        .observe(entry)
        .await
        .unwrap();
    let inventory = p.inventory().await.unwrap();
    assert!(inventory.machines.is_empty());
    assert_eq!(inventory.workspaces.len(), 1);
    assert_eq!(f.states().len(), reports);
}

#[tokio::test]
async fn repeated_ready_command_keeps_the_existing_session_and_snapshot_cleanup_is_idempotent() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    let opens = p.recorded().iter().filter(|s| *s == "open").count();
    w.converge(f.command()).await.unwrap();
    assert_eq!(p.recorded().iter().filter(|s| *s == "open").count(), opens);
}

#[tokio::test]
async fn leftover_snapshot_retirement_does_not_cancel_a_hot_resume() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    w.converge(f.desired(D::Cold)).await.unwrap();
    let mut c = f.desired(D::Running);
    let ws = p
        .create_workspace(&WorkspaceRequest {
            token: "example-restored".parse().unwrap(),
            sandbox: "th-12".parse().unwrap(),
            size_gb: 60,
            zone: Zone::local(),
            launch: LaunchSettings {
                size: Size::FourX16,
                channel: ImageChannel::Stable,
                thread: Some("TH-12".parse().unwrap()),
            },
            from: Some(c.snapshot_ref.as_ref().unwrap().parse().unwrap()),
        })
        .await
        .unwrap();
    c.workspace_ref = Some(ws.id.to_string());
    c.state = S::SuspendedHot;
    f.set(c.clone());
    w.converge(c).await.unwrap();
    assert_eq!(f.command().desired, D::Running);
    assert_eq!(f.command().state, S::Ready);
    assert!(p.inventory().await.unwrap().snapshots.is_empty());
}

#[tokio::test]
async fn restart_after_snapshot_report_preserves_the_published_snapshot() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    w.converge(f.desired(D::Suspended)).await.unwrap();
    let mut c = f.desired(D::Cold);
    let ws = c.workspace_ref.as_ref().unwrap().parse().unwrap();
    let token = wrapt_threads_api::internal::ClientToken::for_transition(
        &c.sandbox,
        c.generation,
        Transition::Snapshot,
        1,
    )
    .unwrap();
    let snapshot = p
        .snapshot(&ws, &token.as_str().parse().unwrap())
        .await
        .unwrap();
    c.snapshot_ref = Some(snapshot.to_string());
    f.set(c.clone());
    w.converge(c).await.unwrap();
    let inventory = p.inventory().await.unwrap();
    assert_eq!(inventory.snapshots.len(), 1);
    assert!(inventory.workspaces.is_empty());
    assert_eq!(inventory.snapshots[0].id, snapshot);
}

#[tokio::test]
async fn restart_after_workspace_delete_restores_the_only_snapshot_instead_of_retiring_it() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    let machine: Machine = p.inventory().await.unwrap().machines.remove(0).into();
    p.inner
        .write_data_file(&machine, "example.txt", b"fictional workspace data")
        .unwrap();
    w.converge(f.desired(D::Suspended)).await.unwrap();
    let mut c = f.desired(D::Running);
    let ws = c.workspace_ref.as_ref().unwrap().parse().unwrap();
    let snapshot = p
        .snapshot(&ws, &"example-published-snapshot".parse().unwrap())
        .await
        .unwrap();
    p.delete_workspace(&ws).await.unwrap();
    c.snapshot_ref = Some(snapshot.to_string());
    f.set(c.clone());
    w.converge(c).await.unwrap();
    assert_eq!(f.command().state, S::Ready);
    let machine: Machine = p.inventory().await.unwrap().machines.remove(0).into();
    assert_eq!(
        p.inner.read_data_file(&machine, "example.txt").unwrap(),
        Some(b"fictional workspace data".to_vec())
    );
    assert!(p.inventory().await.unwrap().snapshots.is_empty());
}

#[tokio::test]
async fn successful_retry_carries_its_attempt_into_following_transition_tokens() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    p.claim_errors
        .lock()
        .unwrap()
        .push_back(SandboxError::Backend("fictional transient failure".into()));
    let mut w = worker(&f, &p, WorkerOptions::default());
    virtual_time(w.converge(f.command())).await.unwrap();
    assert!(
        p.recorded()
            .contains(&"workspace:th-12-g1-create-workspace-a2".into())
    );
    assert_eq!(f.command().attempt, 2);
}

#[tokio::test]
async fn cleanup_retries_past_five_attempts_and_keeps_the_machine_until_success() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    for _ in 0..6 {
        p.detach_errors
            .lock()
            .unwrap()
            .push_back(SandboxError::Backend("fictional transient failure".into()));
    }
    virtual_time(w.converge(f.desired(D::Suspended)))
        .await
        .unwrap();
    let errors = f
        .states()
        .into_iter()
        .filter(|r| r.error.is_some())
        .collect::<Vec<_>>();
    assert_eq!(errors.len(), 6);
    assert!(errors.iter().all(|r| r.error.as_ref().unwrap().retryable
        && r.state == S::Suspending
        && r.machine.is_some()));
    assert_eq!(f.command().state, S::SuspendedHot);
    assert_eq!(f.command().attempt, 7);
}

#[tokio::test]
async fn core_retry_replays_the_same_report_without_another_provider_call() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    f.fail("/state", InternalErrorCode::Unavailable);
    virtual_time(w.converge(f.command())).await.unwrap();
    let reports = f
        .records()
        .into_iter()
        .filter(|r| r.path.ends_with("/state"))
        .collect::<Vec<_>>();
    assert_eq!(reports[0].key, reports[1].key);
    assert_eq!(reports[0].body, reports[1].body);
    assert_eq!(
        p.recorded()
            .iter()
            .filter(|s| s.starts_with("claim:"))
            .count(),
        1
    );
}

#[test]
fn provider_errors_have_the_d8_classes_and_retry_policy() {
    use wrapt_sandbox::control::worker::classify;
    for (error, class, retry) in [
        (
            SandboxError::CapacityExhausted { running: 3, max: 3 },
            ReportErrorClass::Capacity,
            false,
        ),
        (
            SandboxError::ImageMissing("fictional".into()),
            ReportErrorClass::Boot,
            false,
        ),
        (
            SandboxError::Boot {
                failed_units: vec![],
            },
            ReportErrorClass::Boot,
            false,
        ),
        (
            SandboxError::NotThreadsVm("fictional".into()),
            ReportErrorClass::Boot,
            false,
        ),
        (
            SandboxError::PlaneUnavailable("fictional".into()),
            ReportErrorClass::Boot,
            false,
        ),
        (
            SandboxError::Timeout("fictional".into()),
            ReportErrorClass::Timeout,
            true,
        ),
        (
            SandboxError::Busy("fictional".into()),
            ReportErrorClass::Provider,
            true,
        ),
        (
            SandboxError::Backend("fictional".into()),
            ReportErrorClass::Provider,
            true,
        ),
        (
            SandboxError::Conflict("fictional".into()),
            ReportErrorClass::Provider,
            false,
        ),
        (
            SandboxError::InvalidRequest("fictional".into()),
            ReportErrorClass::Provider,
            false,
        ),
        (
            SandboxError::NotFound {
                kind: "machine",
                id: "fictional".into(),
            },
            ReportErrorClass::Provider,
            false,
        ),
        (
            SandboxError::Unsupported("fictional"),
            ReportErrorClass::Provider,
            false,
        ),
    ] {
        let report = classify(&error);
        assert_eq!(report.class, class);
        assert_eq!(report.retryable, retry);
    }
}

#[test]
fn a_start_branch_no_repository_has_is_reported_as_repo_access() {
    let report = wrapt_sandbox::control::worker::classify(&SandboxError::InvalidRequest(
        "host_refused:start_branch_missing: No repository has the branch release-2".into(),
    ));
    assert_eq!(report.class, ReportErrorClass::RepoAccess);
    assert!(!report.retryable);
    assert_eq!(report.detail, "No repository has the branch release-2");
}

fn with_caps(caps: Capabilities) -> Arc<provider::Provider> {
    Arc::new(provider::Provider {
        caps: Some(caps),
        ..provider::Provider::scripted()
    })
}

async fn attached_machine(p: &provider::Provider) -> Machine {
    p.inventory().await.unwrap().machines[0].clone().into()
}

#[tokio::test]
async fn snapshotless_runner_finishes_retains_reopens_and_purges() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = with_caps(Capabilities {
        snapshots: false,
        persistence: wrapt_sandbox::provider::Persistence::Directory,
        ..Capabilities::default()
    });
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    assert_eq!(f.command().state, S::Ready);
    p.inner
        .write_data_file(&attached_machine(&p).await, "notes.txt", b"kept work")
        .unwrap();

    // Cold is not offered: the sandbox stays suspended hot and says why.
    w.converge(f.desired(D::Suspended)).await.unwrap();
    w.converge(f.desired(D::Cold)).await.unwrap();
    let c = f.command();
    assert_eq!(c.state, S::SuspendedHot);
    assert!(c.workspace_ref.is_some() && c.snapshot_ref.is_none());
    let last = f.states().into_iter().last().unwrap();
    assert_eq!(last.state, S::SuspendedHot);
    assert_eq!(
        last.unsupported,
        Some(wrapt_threads_api::internal::UnsupportedFeature::Snapshots)
    );

    // Finish retains the workspace: no snapshot, no delete, workspace_ref kept.
    w.converge(f.desired(D::Finished)).await.unwrap();
    let c = f.command();
    assert_eq!(c.state, S::Terminated);
    assert!(c.workspace_ref.is_some() && c.snapshot_ref.is_none() && c.machine.is_none());
    let calls = p.recorded();
    assert!(!calls.iter().any(|c| c.starts_with("snapshot:")));
    assert!(!calls.iter().any(|c| c == "delete_workspace"));
    let ws: WorkspaceId = c.workspace_ref.clone().unwrap().parse().unwrap();
    assert_eq!(
        p.inner
            .workspace_files(&ws)
            .unwrap()
            .get("notes.txt")
            .map(Vec::as_slice),
        Some(b"kept work".as_slice())
    );

    // Reopen resumes on the same workspace with its contents.
    w.converge(f.desired(D::Running)).await.unwrap();
    let c = f.command();
    assert_eq!(c.state, S::Ready);
    assert_eq!(c.workspace_ref.as_deref(), Some(ws.as_str()));
    assert_eq!(
        p.inner
            .read_data_file(&attached_machine(&p).await, "notes.txt")
            .unwrap(),
        Some(b"kept work".to_vec())
    );
    let created = |p: &provider::Provider| {
        p.recorded()
            .iter()
            .filter(|c| c.starts_with("workspace:"))
            .count()
    };
    assert_eq!(created(&p), 1, "reopen must not create a second workspace");

    // Finish again, then purge deletes it.
    w.converge(f.desired(D::Finished)).await.unwrap();
    w.converge(f.desired(D::Purged)).await.unwrap();
    let c = f.command();
    assert_eq!(c.state, S::Terminated);
    assert!(c.workspace_ref.is_none());
    assert_eq!(p.inventory().await.unwrap(), Inventory::default());
}

#[tokio::test]
async fn supported_runner_never_reports_the_snapshot_reason() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    w.converge(f.desired(D::Suspended)).await.unwrap();
    w.converge(f.desired(D::Cold)).await.unwrap();
    assert_eq!(f.command().state, S::SuspendedCold);
    assert!(f.states().iter().all(|r| r.unsupported.is_none()));
}

#[tokio::test]
async fn consoleless_runner_reaches_ready_and_keeps_the_chat_relay() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = with_caps(Capabilities {
        console: wrapt_sandbox::provider::ConsoleKind::None,
        ..Capabilities::default()
    });
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    assert_eq!(f.command().state, S::Ready);
    assert!(f.states().iter().all(|r| r.error.is_none()));
    let messages = p.messages.lock().unwrap().clone();
    assert_eq!(messages[0]["t"], "hello_ack");
    assert_eq!(messages[1]["t"], "binding");
}

#[tokio::test]
async fn persistence_none_refuses_suspend_without_touching_the_machine() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = with_caps(Capabilities {
        persistence: wrapt_sandbox::provider::Persistence::None,
        ..Capabilities::default()
    });
    let mut w = worker(&f, &p, WorkerOptions::default());
    w.converge(f.command()).await.unwrap();
    let before = p.recorded().len();
    w.converge(f.desired(D::Suspended)).await.unwrap();
    assert_eq!(f.command().state, S::Ready);
    assert!(!p.recorded()[before..].iter().any(|c| c == "terminate"));
}
