//! Resource fencing by lease epoch: the `local` and `k8s` providers stamp what
//! they create with `workplace.epoch` and refuse a mutation of a resource a newer epoch stamped.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_sandbox::{
    fence::{EPOCH_LABEL, EpochCell},
    k8s::{K8sConfig, K8sProvider, KubeOps},
    local::{LocalConfig, LocalProvider, docker::DockerOps},
    provider::*,
    testing::{fake_docker::FakeDocker, fake_kube::FakeKube},
};

fn launch() -> LaunchSettings {
    LaunchSettings {
        size: Size::TwoX8,
        channel: ImageChannel::Stable,
        thread: None,
    }
}
fn claim(token: &str) -> ClaimRequest {
    ClaimRequest {
        token: token.parse().unwrap(),
        sandbox: "th-1".parse().unwrap(),
        launch: launch(),
        zone: None,
    }
}
fn workspace(token: &str) -> WorkspaceRequest {
    WorkspaceRequest {
        token: token.parse().unwrap(),
        sandbox: "th-1".parse().unwrap(),
        size_gb: 1,
        zone: Zone::local(),
        launch: launch(),
        from: None,
    }
}
fn newer(error: SandboxError) -> bool {
    matches!(error, SandboxError::Conflict(m) if m.contains("newer lease epoch"))
}

async fn local(docker: &FakeDocker, epoch: u64) -> LocalProvider<FakeDocker> {
    LocalProvider::connect(LocalConfig::default(), docker.clone())
        .await
        .unwrap()
        .with_epoch(EpochCell::with(epoch))
}
fn kube(kube: &FakeKube, epoch: u64) -> K8sProvider<FakeKube> {
    let mut config = K8sConfig {
        zone: "local".into(),
        ..K8sConfig::default()
    };
    config.images.insert(
        ImageChannel::Stable,
        "registry.example/thread@sha256:aa".into(),
    );
    K8sProvider::new(config, kube.clone())
        .unwrap()
        .with_epoch(EpochCell::with(epoch))
}

#[tokio::test]
async fn local_resources_carry_the_epoch_of_their_creator() {
    let docker = FakeDocker::default();
    let owner = local(&docker, 7).await;
    let machine = owner.claim(&claim("claim-a")).await.unwrap();
    let ws = owner.create_workspace(&workspace("ws-a")).await.unwrap();
    let network = docker
        .inspect_network("harness-net-claim-a")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        network.labels.get(EPOCH_LABEL).map(String::as_str),
        Some("7")
    );
    let volume = docker
        .inspect_volume(ws.id.as_str())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        volume.labels.get(EPOCH_LABEL).map(String::as_str),
        Some("7")
    );
    // The same owner (and a later one) keeps working: a retry with the same token is idempotent
    // even though the stamp is not part of the request.
    assert_eq!(owner.claim(&claim("claim-a")).await.unwrap().id, machine.id);
    let next = local(&docker, 8).await;
    assert_eq!(next.claim(&claim("claim-a")).await.unwrap().id, machine.id);
}

#[tokio::test]
async fn local_an_old_owner_cannot_mutate_what_the_new_owner_created() {
    let docker = FakeDocker::default();
    let old = local(&docker, 1).await;
    let new = local(&docker, 2).await;
    // The new owner (epoch 2) creates; the old owner's late calls are refused by the label.
    let machine = new.claim(&claim("claim-n")).await.unwrap();
    let ws = new.create_workspace(&workspace("ws-n")).await.unwrap();
    assert!(newer(old.terminate(&machine).await.unwrap_err()));
    assert!(newer(old.attach(&machine, &ws.id).await.unwrap_err()));
    assert!(newer(old.delete_workspace(&ws.id).await.unwrap_err()));
    assert!(newer(
        old.snapshot(&ws.id, &"snap-late".parse().unwrap())
            .await
            .unwrap_err()
    ));
    // Nothing was removed.
    let inventory = new.inventory().await.unwrap();
    assert_eq!(inventory.machines.len(), 1);
    assert_eq!(inventory.workspaces.len(), 1);
    // The new owner can still do all of it, including on the old owner's older resources.
    let stale = old.claim(&claim("claim-o")).await.unwrap();
    new.terminate(&stale).await.unwrap();
    new.terminate(&machine).await.unwrap();
    new.delete_workspace(&ws.id).await.unwrap();
}

#[tokio::test]
async fn local_a_snapshot_stamped_by_a_newer_owner_is_not_deleted_by_an_older_one() {
    let docker = FakeDocker::default();
    let old = local(&docker, 1).await;
    let new = local(&docker, 2).await;
    let ws = new.create_workspace(&workspace("ws-s")).await.unwrap();
    let snapshot = new
        .snapshot(&ws.id, &"snap-n".parse().unwrap())
        .await
        .unwrap();
    assert!(newer(old.delete_snapshot(&snapshot).await.unwrap_err()));
    new.delete_snapshot(&snapshot).await.unwrap();
}

#[tokio::test]
async fn local_an_unfenced_provider_stamps_nothing_and_checks_nothing() {
    let docker = FakeDocker::default();
    let plain = LocalProvider::connect(LocalConfig::default(), docker.clone())
        .await
        .unwrap();
    let fenced = local(&docker, 9).await;
    let machine = plain.claim(&claim("claim-p")).await.unwrap();
    let network = docker
        .inspect_network("harness-net-claim-p")
        .await
        .unwrap()
        .unwrap();
    assert!(!network.labels.contains_key(EPOCH_LABEL));
    let theirs = fenced.claim(&claim("claim-f")).await.unwrap();
    plain.terminate(&theirs).await.unwrap();
    fenced.terminate(&machine).await.unwrap();
}

#[tokio::test]
async fn k8s_resources_carry_the_epoch_and_a_lower_epoch_is_refused() {
    let backend = FakeKube::default();
    let old = kube(&backend, 1);
    let new = kube(&backend, 2);
    let machine = new.claim(&claim("claim-n")).await.unwrap();
    let ws = new.create_workspace(&workspace("ws-n")).await.unwrap();
    let record = backend
        .get_config_map(machine.id.as_str())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        record
            .metadata
            .annotations
            .unwrap()
            .get(EPOCH_LABEL)
            .map(String::as_str),
        Some("2")
    );
    let pvc = backend.get_pvc(ws.id.as_str()).await.unwrap().unwrap();
    assert_eq!(
        pvc.metadata
            .annotations
            .unwrap()
            .get(EPOCH_LABEL)
            .map(String::as_str),
        Some("2")
    );
    assert!(newer(old.terminate(&machine).await.unwrap_err()));
    assert!(newer(old.attach(&machine, &ws.id).await.unwrap_err()));
    assert!(newer(old.delete_workspace(&ws.id).await.unwrap_err()));
    assert!(newer(
        old.snapshot(&ws.id, &"snap-late".parse().unwrap())
            .await
            .unwrap_err()
    ));
    // An idempotent retry by the older owner of what the newer one created is a read, and works.
    new.terminate(&machine).await.unwrap();
    new.delete_workspace(&ws.id).await.unwrap();
}

#[tokio::test]
async fn k8s_a_newer_owner_adopts_what_an_older_one_created() {
    let backend = FakeKube::default();
    let old = kube(&backend, 1);
    let new = kube(&backend, 2);
    let machine = old.claim(&claim("claim-o")).await.unwrap();
    let ws = old.create_workspace(&workspace("ws-o")).await.unwrap();
    new.terminate(&machine).await.unwrap();
    new.delete_workspace(&ws.id).await.unwrap();
}

/// OS4b PR review B2: two clusters reached through the same endpoint string (a local forward, the
/// in-cluster service address) must not share a backend identity.
#[tokio::test]
async fn backends_sharing_an_endpoint_have_distinct_identities() {
    let (first, second) = (FakeKube::default(), FakeKube::default());
    first.set_namespace_uid("uid-cluster-a").await;
    second.set_namespace_uid("uid-cluster-b").await;
    let endpoint = "https://127.0.0.1:6443/";
    let a = wrapt_sandbox::k8s::backend_identity(&first, endpoint, "threads").await;
    let b = wrapt_sandbox::k8s::backend_identity(&second, endpoint, "threads").await;
    assert_ne!(a, b);
    assert_eq!(
        a,
        wrapt_sandbox::k8s::backend_identity(&first, endpoint, "threads").await,
        "the identity is stable for one backend"
    );
}

#[tokio::test]
async fn an_unreadable_namespace_falls_back_to_the_endpoint_and_namespace() {
    let silent = FakeKube::default();
    let identity =
        wrapt_sandbox::k8s::backend_identity(&silent, "https://k8s.example:6443/", "threads").await;
    assert_eq!(identity, "https://k8s.example:6443/|threads");
}
