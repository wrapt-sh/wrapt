//! A failed attempt must not leave an unreferenced workspace or snapshot volume behind
//! (review F2-8). The worker names each attempt's volume after its token, so a retry
//! creates a new volume; the earlier one must be removed and a purge must leave nothing.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::fake_core;
use crate::fixtures;
use secrecy::SecretString;
use std::sync::Arc;
use wrapt_sandbox::{
    control::{
        core_client::CoreClient,
        worker::{Worker, WorkerOptions},
    },
    local::{LocalConfig, LocalProvider},
    provider::*,
    testing::fake_docker::{FakeDocker, HelperFailure},
};
use wrapt_threads_api::{SandboxDesiredState as D, SandboxState as S};

type Local = LocalProvider<FakeDocker>;

fn launch() -> LaunchSettings {
    LaunchSettings {
        size: Size::EightX32,
        channel: ImageChannel::Stable,
        thread: Some("TH-12".parse().unwrap()),
    }
}
fn workspace_request(token: &str, from: Option<SnapshotId>) -> WorkspaceRequest {
    WorkspaceRequest {
        token: token.parse().unwrap(),
        sandbox: "th-12".parse().unwrap(),
        size_gb: 60,
        zone: Zone::local(),
        launch: launch(),
        from,
    }
}
async fn local() -> (Arc<Local>, FakeDocker) {
    let docker = FakeDocker::default();
    let p = LocalProvider::connect(LocalConfig::default(), docker.clone())
        .await
        .unwrap();
    (Arc::new(p), docker)
}
fn worker(f: &fake_core::FakeCore, p: &Arc<Local>) -> Worker {
    Worker::new(
        p.clone(),
        p.clone(),
        CoreClient::new(&f.url, SecretString::from("fictional-token")).unwrap(),
        WorkerOptions::default(),
    )
    .with_clock(wrapt_sandbox::control::ControlClock::new(
        "2026-10-26T12:00:00Z".parse().unwrap(),
    ))
}
async fn virtual_time<F: std::future::Future>(future: F) -> F::Output {
    // A test drives the worker twice; each test's runtime may be paused only once.
    thread_local!(static PAUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if !PAUSED.replace(true) {
        tokio::time::pause();
    }
    tokio::pin!(future);
    loop {
        for _ in 0..256 {
            tokio::select! {biased;value=&mut future=>return value,()=tokio::task::yield_now()=>{}}
        }
        tokio::time::advance(std::time::Duration::from_millis(100)).await;
    }
}
async fn workspaces(p: &Local) -> Vec<String> {
    let mut ids: Vec<_> = p
        .inventory()
        .await
        .unwrap()
        .workspaces
        .into_iter()
        .filter(|w| w.sandbox.as_str() == "th-12")
        .map(|w| w.id.to_string())
        .collect();
    ids.sort();
    ids
}
async fn snapshots(p: &Local) -> Vec<String> {
    let mut ids: Vec<_> = p
        .inventory()
        .await
        .unwrap()
        .snapshots
        .into_iter()
        .filter(|s| s.sandbox.as_str() == "th-12")
        .map(|s| s.id.to_string())
        .collect();
    ids.sort();
    ids
}

/// A resume restores the snapshot into `harness-ws-...-a1`; the restore helper fails once
/// and attempt 2 succeeds into `...-a2`. Only one workspace volume may remain, and a purge
/// removes it. Today `-a1` is referenced by nothing and survives both.
#[tokio::test]
async fn orphan_volume_failed_restore_attempt_leaves_one_workspace_and_purge_none() {
    let (p, docker) = local().await;
    let seed = p
        .create_workspace(&workspace_request("seed", None))
        .await
        .unwrap();
    let snap = p
        .snapshot(&seed.id, &"seed-snap".parse().unwrap())
        .await
        .unwrap();
    p.delete_workspace(&seed.id).await.unwrap();

    let mut c = fixtures::command();
    c.state = S::SuspendedCold;
    c.snapshot_ref = Some(snap.to_string());
    let f = fake_core::FakeCore::start(c).await;

    docker
        .fail_next_helper(HelperFailure::RestoreBeforeMarker)
        .await;
    let mut w = worker(&f, &p);
    virtual_time(w.converge(f.command())).await.unwrap();
    let reports = f.states();
    assert!(
        reports
            .iter()
            .any(|r| r.error.as_ref().is_some_and(|e| e.retryable)),
        "the injected restore failure must have been reported and retried"
    );
    let after_retry = workspaces(&p).await;
    assert_eq!(
        after_retry.len(),
        1,
        "the failed attempt's volume leaked: {after_retry:?}"
    );

    let mut w = worker(&f, &p);
    virtual_time(w.converge(f.desired(D::Purged)))
        .await
        .unwrap();
    assert_eq!(
        workspaces(&p).await,
        Vec::<String>::new(),
        "purge left a workspace volume behind"
    );
}

/// A snapshot whose copy helper fails once is retried under a new token; the incomplete
/// first snapshot volume must not stay, and purge must delete the published one.
#[tokio::test]
async fn orphan_volume_failed_snapshot_attempt_leaves_one_snapshot_and_purge_none() {
    let (p, docker) = local().await;
    let ws = p
        .create_workspace(&workspace_request("work", None))
        .await
        .unwrap();
    let mut c = fixtures::command();
    c.state = S::SuspendedHot;
    c.workspace_ref = Some(ws.id.to_string());
    let f = fake_core::FakeCore::start(c).await;

    docker
        .fail_next_helper(HelperFailure::CopyBeforeMarker)
        .await;
    let mut w = worker(&f, &p);
    virtual_time(w.converge(f.desired(D::Cold))).await.unwrap();
    assert!(
        f.states()
            .iter()
            .any(|r| r.error.as_ref().is_some_and(|e| e.retryable)),
        "the injected copy failure must have been reported and retried"
    );
    assert_eq!(f.command().state, S::SuspendedCold);
    let kept = snapshots(&p).await;
    assert_eq!(
        kept.len(),
        1,
        "the failed attempt's snapshot leaked: {kept:?}"
    );
    assert_eq!(workspaces(&p).await.len(), 0);

    let mut w = worker(&f, &p);
    virtual_time(w.converge(f.desired(D::Purged)))
        .await
        .unwrap();
    assert_eq!(snapshots(&p).await, Vec::<String>::new());
}
