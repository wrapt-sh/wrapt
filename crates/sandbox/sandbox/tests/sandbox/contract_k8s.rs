#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

use wrapt_sandbox::{
    k8s::{K8sConfig, K8sProvider, KubeOps, spec},
    local::guest::GuestOp,
    provider::*,
    testing::{
        contract::{ContractWrapt, FileTree},
        fake_kube::FakeKube,
    },
};

struct K8sWrapt {
    provider: K8sProvider<FakeKube>,
    kube: FakeKube,
    config: Arc<Mutex<K8sConfig>>,
    sequence: AtomicU64,
}

fn config() -> K8sConfig {
    K8sConfig {
        images: [
            (
                ImageChannel::Stable,
                "registry.example/wrapt-thread@sha256:aa".into(),
            ),
            (
                ImageChannel::Canary,
                "registry.example/wrapt-thread@sha256:bb".into(),
            ),
        ]
        .into(),
        max_running: 3,
        ..K8sConfig::default()
    }
}

impl K8sWrapt {
    fn new() -> Self {
        let kube = FakeKube::default();
        let config = config();
        Self {
            provider: K8sProvider::new(config.clone(), kube.clone()).unwrap(),
            kube,
            config: Arc::new(Mutex::new(config)),
            sequence: AtomicU64::new(0),
        }
    }

    fn unique(&self, label: &str) -> String {
        format!("{label}-{}", self.sequence.fetch_add(1, Ordering::Relaxed))
    }

    async fn read(&self, m: &Machine, path: String) -> Result<Option<Vec<u8>>, SandboxError> {
        let out = self
            .kube
            .exec(m.id.as_str(), &GuestOp::ReadFile { path }, None)
            .await?;
        Ok((out.exit_code == 0).then_some(out.stdout))
    }
}

#[async_trait::async_trait]
impl ContractWrapt for K8sWrapt {
    fn provider(&self) -> &dyn SandboxProvider {
        &self.provider
    }
    async fn fresh_provider(&self) -> Result<Arc<dyn SandboxProvider>, SandboxError> {
        let config = self.config.lock().unwrap().clone();
        Ok(Arc::new(K8sProvider::new(config, self.kube.clone())?))
    }
    async fn publish_channel_image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError> {
        let id = format!(
            "registry.example/wrapt-thread@sha256:{}",
            self.unique("published")
        );
        let mut config = self.config.lock().unwrap();
        config.images.insert(channel, id.clone());
        Ok(ImageRef {
            reference: format!("{}:{channel}", config.image_repository),
            id,
        })
    }
    fn unique_token(&self, label: &str) -> ClientToken {
        self.unique(label).parse().unwrap()
    }
    fn unique_sandbox(&self, label: &str) -> SandboxId {
        self.unique(label).parse().unwrap()
    }
    async fn write_data_file(
        &self,
        m: &Machine,
        rel: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError> {
        let out = self
            .kube
            .exec(
                m.id.as_str(),
                &GuestOp::WriteDataFile { rel: rel.into() },
                Some(bytes),
            )
            .await?;
        if out.exit_code != 0 {
            return Err(SandboxError::Backend("data probe failed".into()));
        }
        Ok(())
    }
    async fn read_data_file(
        &self,
        m: &Machine,
        rel: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        self.read(m, format!("/data/{rel}")).await
    }
    async fn read_runtime_file(
        &self,
        m: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        self.read(m, path.to_string()).await
    }
    async fn workspace_files(&self, ws: &WorkspaceId) -> Result<FileTree, SandboxError> {
        Ok(self.kube.pvc_files(ws.as_str()).await.unwrap_or_default())
    }
    async fn snapshot_files(&self, s: &SnapshotId) -> Result<FileTree, SandboxError> {
        Ok(self
            .kube
            .snapshot_files(s.as_str())
            .await
            .unwrap_or_default())
    }
    async fn cleanup(&self) -> Result<(), SandboxError> {
        let inventory = self.provider.inventory().await?;
        for m in inventory.machines {
            self.provider.terminate(&m.into()).await?;
        }
        for ws in inventory.workspaces {
            self.provider.delete_workspace(&ws.id).await?;
        }
        for s in inventory.snapshots {
            self.provider.delete_snapshot(&s.id).await?;
        }
        let inventory = self.provider.inventory().await?;
        assert!(
            inventory.machines.is_empty()
                && inventory.workspaces.is_empty()
                && inventory.snapshots.is_empty()
        );
        assert!(
            self.kube
                .list_pods(&spec::selector("machine"))
                .await?
                .is_empty()
        );
        Ok(())
    }
}

wrapt_sandbox::provider_contract_tests!(K8sWrapt::new());

async fn attached(h: &K8sWrapt, label: &str) -> (Machine, Workspace) {
    let machine = h
        .provider
        .claim(&ClaimRequest {
            token: h.unique_token(label),
            sandbox: h.unique_sandbox(label),
            launch: LaunchSettings {
                size: "4x16".parse().unwrap(),
                channel: ImageChannel::Stable,
                thread: Some("TH-7".parse().unwrap()),
            },
            zone: None,
        })
        .await
        .unwrap();
    let workspace = h
        .provider
        .create_workspace(&WorkspaceRequest {
            token: h.unique_token(label),
            sandbox: machine.sandbox.clone(),
            size_gb: 30,
            zone: machine.zone.clone(),
            launch: machine.launch.clone(),
            from: None,
        })
        .await
        .unwrap();
    let machine = h.provider.attach(&machine, &workspace.id).await.unwrap();
    (machine, workspace)
}

/// Node rotation evicts a pod after `terminationGracePeriod`; the thread resumes from its PVC.
#[tokio::test]
async fn evicted_pod_is_suspended_and_resumes_from_its_pvc() {
    let h = K8sWrapt::new();
    let (machine, workspace) = attached(&h, "evict").await;
    h.write_data_file(&machine, "workspace/kept.txt", b"before eviction")
        .await
        .unwrap();
    h.kube.evict(machine.id.as_str()).await;

    let inventory = h.provider.inventory().await.unwrap();
    let entry = inventory
        .machines
        .iter()
        .find(|m| m.id == machine.id)
        .unwrap();
    assert!(!entry.running && entry.address.is_none());
    assert_eq!(entry.attached_workspace.as_ref(), Some(&workspace.id));
    assert!(matches!(
        h.provider
            .put_runtime_file(
                &machine,
                RuntimeFile::new(
                    "/run/wrapt/auth.json".parse().unwrap(),
                    RuntimeOwner::Dev,
                    0o600,
                    b"fictional".to_vec().into()
                )
                .unwrap()
            )
            .await,
        Err(SandboxError::Conflict(_))
    ));

    let resumed = h.provider.attach(&machine, &workspace.id).await.unwrap();
    assert!(resumed.address.is_some());
    assert_eq!(
        h.read_data_file(&resumed, "workspace/kept.txt")
            .await
            .unwrap(),
        Some(b"before eviction".to_vec())
    );
    h.cleanup().await.unwrap();
}

#[tokio::test]
async fn evicted_pod_detaches_like_a_suspend() {
    let h = K8sWrapt::new();
    let (machine, workspace) = attached(&h, "evict-detach").await;
    h.kube.evict(machine.id.as_str()).await;
    h.provider.detach(&machine, &workspace.id).await.unwrap();
    assert!(h.kube.pod(machine.id.as_str()).await.is_none());
    let inventory = h.provider.inventory().await.unwrap();
    assert!(
        inventory
            .workspaces
            .iter()
            .any(|w| w.id == workspace.id && w.attached_to.is_none())
    );
    h.provider
        .snapshot(&workspace.id, &h.unique_token("after-evict"))
        .await
        .unwrap();
    h.cleanup().await.unwrap();
}

#[tokio::test]
async fn a_deleted_pod_still_holds_its_workspace_until_released() {
    let h = K8sWrapt::new();
    let (machine, workspace) = attached(&h, "node-gone").await;
    h.kube.remove_pod(machine.id.as_str()).await;
    let other = h
        .provider
        .claim(&ClaimRequest {
            token: h.unique_token("other"),
            sandbox: machine.sandbox.clone(),
            launch: machine.launch.clone(),
            zone: None,
        })
        .await
        .unwrap();
    assert!(matches!(
        h.provider.attach(&other, &workspace.id).await,
        Err(SandboxError::Conflict(_))
    ));
    let resumed = h.provider.attach(&machine, &workspace.id).await.unwrap();
    assert!(resumed.address.is_some());
    h.cleanup().await.unwrap();
}

#[tokio::test]
async fn suspend_deletes_the_pod_and_keeps_the_pvc() {
    let h = K8sWrapt::new();
    let (machine, workspace) = attached(&h, "suspend").await;
    let pod = h.kube.pod(machine.id.as_str()).await.unwrap();
    assert_eq!(
        pod.metadata.annotations.unwrap()["karpenter.sh/do-not-disrupt"],
        "true"
    );
    h.provider.detach(&machine, &workspace.id).await.unwrap();
    assert!(h.kube.pod(machine.id.as_str()).await.is_none());
    assert!(h.kube.pvc_files(workspace.id.as_str()).await.is_some());
    h.cleanup().await.unwrap();
}

#[tokio::test]
async fn attach_applies_the_configured_core_endpoint() {
    let h = K8sWrapt::new();
    attached(&h, "environment").await;
    let docs = h.kube.environments().await;
    assert_eq!(
        docs.last().unwrap()["endpoints"]["wrapt_url"],
        "http://wrapt-server.wrapt.svc:8081"
    );
    h.cleanup().await.unwrap();
}

#[tokio::test]
async fn a_channel_without_an_image_is_image_missing() {
    let kube = FakeKube::default();
    let provider = K8sProvider::new(
        K8sConfig {
            images: [(ImageChannel::Stable, "registry.example/t@sha256:aa".into())].into(),
            ..K8sConfig::default()
        },
        kube,
    )
    .unwrap();
    let result = provider
        .claim(&ClaimRequest {
            token: "canary-1".parse().unwrap(),
            sandbox: "sb-1".parse().unwrap(),
            launch: LaunchSettings {
                size: "2x8".parse().unwrap(),
                channel: ImageChannel::Canary,
                thread: None,
            },
            zone: None,
        })
        .await;
    assert!(matches!(result, Err(SandboxError::ImageMissing(_))));
}

#[test]
fn k8s_declares_its_capability_matrix() {
    use wrapt_sandbox::provider::{
        ConsoleKind, DockerInThread, EgressKind, GuestTransport, ImageKind, Isolation, Persistence,
        Reachability, SecretsKind, SnapshotKind,
    };
    let caps = K8sWrapt::new().provider.capabilities();
    assert_eq!(caps.isolation, Isolation::Userns);
    assert_eq!(caps.persistence, Persistence::Volume);
    assert_eq!(caps.snapshot_kind, SnapshotKind::Native);
    assert_eq!(caps.docker_in_thread, DockerInThread::Unprivileged);
    assert_eq!(caps.console, ConsoleKind::Tunnel);
    assert_eq!(caps.egress, EgressKind::Open);
    assert_eq!(caps.reachability, Reachability::Lan);
    assert_eq!(caps.guest_transport, GuestTransport::Exec);
    assert_eq!(caps.secrets, SecretsKind::Tmpfs);
    assert_eq!(caps.image, ImageKind::Oci);
    assert_eq!(caps.max_session_hours, None);
}
