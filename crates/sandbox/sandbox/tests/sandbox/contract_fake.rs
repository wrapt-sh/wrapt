#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::hash_map::RandomState,
    hash::BuildHasher,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use wrapt_sandbox::{
    provider::*,
    testing::{
        FakeConfig, FakeProvider,
        contract::{ContractWrapt, FileTree},
    },
};

struct FakeWrapt {
    provider: FakeProvider,
    prefix: String,
    sequence: AtomicU64,
    cleanup_calls: AtomicU64,
    fail_data_write: bool,
}

impl FakeWrapt {
    fn new() -> Self {
        static RUN: AtomicU64 = AtomicU64::new(0);
        Self {
            provider: FakeProvider::default(),
            prefix: format!(
                "{:x}-{:x}",
                std::process::id(),
                RandomState::new().hash_one(RUN.fetch_add(1, Ordering::Relaxed))
            ),
            sequence: AtomicU64::new(0),
            cleanup_calls: AtomicU64::new(0),
            fail_data_write: false,
        }
    }

    fn unique(&self, label: &str) -> String {
        let label: String = label
            .chars()
            .filter(char::is_ascii_lowercase)
            .take(12)
            .collect();
        format!(
            "{}-{label}-{:x}",
            self.prefix,
            self.sequence.fetch_add(1, Ordering::Relaxed)
        )
    }
}

#[async_trait::async_trait]
impl ContractWrapt for FakeWrapt {
    fn provider(&self) -> &dyn SandboxProvider {
        &self.provider
    }
    async fn fresh_provider(&self) -> Result<Arc<dyn SandboxProvider>, SandboxError> {
        Ok(Arc::new(FakeProvider::with_state(self.provider.state())))
    }
    async fn publish_channel_image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError> {
        let id = format!("sha256:{}", self.unique_token("published"));
        self.provider.set_channel_image(channel, id.clone())?;
        Ok(ImageRef {
            reference: format!("wrapt-thread:{channel}"),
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
        machine: &Machine,
        rel_path: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError> {
        if self.fail_data_write {
            return Err(SandboxError::Backend("injected test probe failure".into()));
        }
        self.provider.write_data_file(machine, rel_path, bytes)
    }
    async fn read_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        self.provider.read_data_file(machine, rel_path)
    }
    async fn read_runtime_file(
        &self,
        machine: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        self.provider.read_runtime_file(machine, path)
    }
    async fn workspace_files(&self, ws: &WorkspaceId) -> Result<FileTree, SandboxError> {
        self.provider.workspace_files(ws)
    }
    async fn snapshot_files(&self, snap: &SnapshotId) -> Result<FileTree, SandboxError> {
        self.provider.snapshot_files(snap)
    }
    async fn cleanup(&self) -> Result<(), SandboxError> {
        self.cleanup_calls.fetch_add(1, Ordering::Relaxed);
        let inventory = self.provider.inventory().await?;
        for entry in inventory.machines {
            self.provider.terminate(&entry.into()).await?;
        }
        for entry in inventory.workspaces {
            self.provider.delete_workspace(&entry.id).await?;
        }
        for entry in inventory.snapshots {
            self.provider.delete_snapshot(&entry.id).await?;
        }
        let empty = self.provider.inventory().await?;
        assert!(
            empty.machines.is_empty() && empty.workspaces.is_empty() && empty.snapshots.is_empty()
        );
        Ok(())
    }
}

wrapt_sandbox::provider_contract_tests!(FakeWrapt::new());

#[tokio::test]
async fn fake_caps_limits_and_resolves_each_channels_current_image() {
    let provider = FakeProvider::new(FakeConfig {
        max_running: 3,
        cpu_cap: 3,
        memory_cap_mib: 4096,
    })
    .unwrap();
    assert_eq!(provider.capabilities().sizes, Size::ALL);
    assert_eq!(
        provider.capabilities().max_limits,
        Limits {
            cpus: 3,
            memory_mib: 4096
        }
    );
    assert_eq!(provider.capabilities().max_running, Some(3));
    assert!(!provider.capabilities().memory_suspend);
    assert!(!provider.capabilities().workspace_quota);
    for channel in [ImageChannel::Stable, ImageChannel::Canary] {
        let first_req = ClaimRequest {
            token: format!("{channel}-first").parse().unwrap(),
            sandbox: format!("{channel}-sandbox").parse().unwrap(),
            launch: LaunchSettings {
                size: "16x64".parse().unwrap(),
                channel,
                thread: None,
            },
            zone: None,
        };
        let first = provider.claim(&first_req).await.unwrap();
        assert_eq!(
            first.limits,
            Limits {
                cpus: 3,
                memory_mib: 4096
            }
        );
        let ws = provider
            .create_workspace(&WorkspaceRequest {
                token: format!("{channel}-ws").parse().unwrap(),
                sandbox: first.sandbox.clone(),
                size_gb: 60,
                zone: first.zone.clone(),
                launch: first.launch.clone(),
                from: None,
            })
            .await
            .unwrap();
        let first = provider.attach(&first, &ws.id).await.unwrap();
        provider.detach(&first, &ws.id).await.unwrap();
        provider.terminate(&first).await.unwrap();
        let published = format!("sha256:fake-{channel}-v2");
        provider
            .set_channel_image(channel, published.clone())
            .unwrap();
        let fresh = FakeProvider::with_state(provider.state());
        let stored = fresh
            .inventory()
            .await
            .unwrap()
            .workspaces
            .into_iter()
            .find(|entry| entry.id == ws.id)
            .unwrap();
        let second = fresh
            .claim(&ClaimRequest {
                token: format!("{channel}-second").parse().unwrap(),
                sandbox: stored.sandbox,
                launch: stored.launch,
                zone: Some(stored.zone),
            })
            .await
            .unwrap();
        assert_eq!(second.launch, first.launch);
        assert_eq!(second.image.reference, first.image.reference);
        assert_ne!(second.image.id, first.image.id);
        assert_eq!(second.image.id, published);
        let second = fresh.attach(&second, &ws.id).await.unwrap();
        fresh.terminate(&second).await.unwrap();
        fresh.delete_workspace(&ws.id).await.unwrap();
    }
}

#[tokio::test]
async fn fake_claim_retry_keeps_the_original_image_after_publication() {
    let h = FakeWrapt::new();
    let req = ClaimRequest {
        token: h.unique_token("image"),
        sandbox: h.unique_sandbox("image"),
        launch: LaunchSettings {
            size: "2x8".parse().unwrap(),
            channel: ImageChannel::Stable,
            thread: None,
        },
        zone: None,
    };
    let first = h.provider.claim(&req).await.unwrap();
    h.provider
        .set_channel_image(ImageChannel::Stable, "sha256:published-v2")
        .unwrap();
    assert_eq!(h.provider.claim(&req).await.unwrap(), first);
    h.cleanup().await.unwrap();
}

#[test]
fn fake_rejects_zero_resource_caps() {
    assert!(
        FakeProvider::new(FakeConfig {
            cpu_cap: 0,
            ..FakeConfig::default()
        })
        .is_err()
    );
    assert!(
        FakeProvider::new(FakeConfig {
            memory_cap_mib: 0,
            ..FakeConfig::default()
        })
        .is_err()
    );
}

#[tokio::test]
async fn fake_file_probes_are_confined_to_data() {
    let h = FakeWrapt::new();
    let req = ClaimRequest {
        token: h.unique_token("probe"),
        sandbox: h.unique_sandbox("probe"),
        launch: LaunchSettings {
            size: "2x8".parse().unwrap(),
            channel: ImageChannel::Stable,
            thread: None,
        },
        zone: None,
    };
    let m = h.provider.claim(&req).await.unwrap();
    let ws = h
        .provider
        .create_workspace(&WorkspaceRequest {
            token: h.unique_token("probe"),
            sandbox: m.sandbox.clone(),
            size_gb: 60,
            zone: m.zone.clone(),
            launch: m.launch.clone(),
            from: None,
        })
        .await
        .unwrap();
    let m = h.provider.attach(&m, &ws.id).await.unwrap();
    for path in [
        "",
        "../run/wrapt/a",
        "/run/wrapt/a",
        "a/../b",
        "a//b",
        "./a",
        "a\0",
    ] {
        assert!(h.provider.write_data_file(&m, path, b"data").is_err());
        assert!(h.provider.read_data_file(&m, path).is_err());
    }
    h.cleanup().await.unwrap();
}

#[tokio::test]
async fn contract_attempts_cleanup_after_a_failed_check() {
    // Fail a probe after resources exist: the contract must still clean them up.
    let mut h = FakeWrapt::new();
    h.fail_data_write = true;
    assert!(
        wrapt_sandbox::testing::contract::data_survives_suspend(&h)
            .await
            .is_err()
    );
    assert_eq!(h.cleanup_calls.load(Ordering::Relaxed), 1);
    let inventory = h.provider.inventory().await.unwrap();
    assert!(inventory.machines.is_empty() && inventory.workspaces.is_empty());
    h.cleanup().await.unwrap();
}

#[test]
fn fake_declares_the_default_runner_matrix() {
    use wrapt_sandbox::provider::{
        ConsoleKind, DockerInThread, EgressKind, GuestTransport, ImageKind, Isolation, Persistence,
        Reachability, SecretsKind, SnapshotKind,
    };
    // The fake mirrors today's local provider, so the suite exercises the default matrix.
    let caps = FakeProvider::default().capabilities();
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
