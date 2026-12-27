#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use wrapt_sandbox::{
    local::{LocalConfig, LocalProvider, docker::DockerOps, guest::GuestOp},
    provider::*,
    testing::{
        contract::{ContractWrapt, FileTree},
        fake_docker::{ExtraLabelDocker, FakeDocker},
    },
};

struct LocalWrapt<D: DockerOps> {
    provider: LocalProvider<D>,
    backend: D,
    docker: FakeDocker,
    sequence: AtomicU64,
}

impl LocalWrapt<FakeDocker> {
    async fn new() -> Self {
        let docker = FakeDocker::default();
        Self::with_backend(docker.clone(), docker).await
    }
}

impl LocalWrapt<ExtraLabelDocker> {
    async fn with_extra_labels() -> Self {
        let backend = ExtraLabelDocker::default();
        Self::with_backend(backend.clone(), backend.docker).await
    }
}

impl<D: DockerOps + Clone + 'static> LocalWrapt<D> {
    async fn with_backend(backend: D, docker: FakeDocker) -> Self {
        Self {
            provider: LocalProvider::connect(LocalConfig::default(), backend.clone())
                .await
                .unwrap(),
            backend,
            docker,
            sequence: AtomicU64::new(0),
        }
    }

    fn unique(&self, label: &str) -> String {
        format!("{label}-{}", self.sequence.fetch_add(1, Ordering::Relaxed))
    }

    async fn read(&self, m: &Machine, path: String) -> Result<Option<Vec<u8>>, SandboxError> {
        let out = self
            .docker
            .exec(m.id.as_str(), &GuestOp::ReadFile { path }, None)
            .await?;
        Ok((out.exit_code == 0).then_some(out.stdout))
    }
}

#[async_trait::async_trait]
impl<D: DockerOps + Clone + 'static> ContractWrapt for LocalWrapt<D> {
    fn provider(&self) -> &dyn SandboxProvider {
        &self.provider
    }
    async fn fresh_provider(&self) -> Result<Arc<dyn SandboxProvider>, SandboxError> {
        Ok(Arc::new(
            LocalProvider::connect(LocalConfig::default(), self.backend.clone()).await?,
        ))
    }
    async fn publish_channel_image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError> {
        let reference = format!("wrapt-thread:{channel}");
        let id = format!("sha256:{}", self.unique("published"));
        self.docker.publish_image(&reference, &id).await;
        Ok(ImageRef { reference, id })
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
            .docker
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
        Ok(self.docker.volume_files(ws.as_str()).await?)
    }
    async fn snapshot_files(&self, s: &SnapshotId) -> Result<FileTree, SandboxError> {
        Ok(self
            .docker
            .volume_files(s.as_str())
            .await?
            .into_iter()
            .filter_map(|(path, bytes)| {
                path.strip_prefix("data/")
                    .map(|rel| (rel.to_string(), bytes))
            })
            .collect())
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
            self.docker
                .list_containers(&[("harness.kind".into(), "helper".into())].into())
                .await?
                .is_empty()
        );
        Ok(())
    }
}

wrapt_sandbox::provider_contract_tests!(LocalWrapt::new().await);

mod extra_labels {
    use super::*;
    wrapt_sandbox::provider_contract_tests!(LocalWrapt::with_extra_labels().await);
}

#[tokio::test]
async fn local_declares_its_capability_matrix() {
    use wrapt_sandbox::provider::{
        ConsoleKind, DockerInThread, EgressKind, GuestTransport, ImageKind, Isolation, Persistence,
        Reachability, SecretsKind, SnapshotKind,
    };
    let caps = LocalWrapt::new().await.provider.capabilities();
    assert_eq!(caps.isolation, Isolation::Vm);
    assert_eq!(caps.persistence, Persistence::Volume);
    assert_eq!(caps.snapshot_kind, SnapshotKind::Copy);
    assert_eq!(caps.docker_in_thread, DockerInThread::PrivilegedVm);
    assert_eq!(caps.console, ConsoleKind::Tunnel);
    assert_eq!(caps.egress, EgressKind::HostGuard);
    assert_eq!(caps.reachability, Reachability::Lan);
    assert_eq!(caps.guest_transport, GuestTransport::Exec);
    assert_eq!(caps.secrets, SecretsKind::Tmpfs);
    assert_eq!(caps.image, ImageKind::Oci);
    assert_eq!(caps.max_session_hours, None);
}
