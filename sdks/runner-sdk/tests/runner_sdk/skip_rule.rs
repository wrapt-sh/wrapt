//! The conformance skip rule (ADR-0117 section 1): a runner may skip a case only when its
//! `Capabilities` declare the feature absent.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use wrapt_runner_api::provider::*;
use wrapt_runner_sdk::{
    FakeProvider,
    contract::{self, ContractWrapt, FileTree},
};

/// A fake whose declared snapshot support is chosen by the test; its snapshot calls always
/// answer `Unsupported`, like a runner without snapshots.
struct Declaring {
    inner: FakeProvider,
    declares_snapshots: bool,
    /// When false the runner declares `runtime_files: false` and answers `Unsupported`.
    declares_runtime_files: bool,
    /// The declared `Capabilities.image`; a non-OCI runner has no channel image to publish.
    image: ImageKind,
    /// Counts `publish_channel_image` calls.
    published: AtomicU64,
    sequence: AtomicU64,
}

impl Declaring {
    fn new(declares_snapshots: bool) -> Self {
        Self {
            inner: FakeProvider::default(),
            declares_snapshots,
            declares_runtime_files: true,
            image: ImageKind::Oci,
            published: AtomicU64::new(0),
            sequence: AtomicU64::new(0),
        }
    }
    fn with_image(image: ImageKind) -> Self {
        Self {
            image,
            ..Self::new(false)
        }
    }
    fn without_runtime_files() -> Self {
        Self {
            declares_runtime_files: false,
            ..Self::new(false)
        }
    }
    fn unique(&self, label: &str) -> String {
        format!(
            "{}-{:x}-{label}",
            std::process::id(),
            self.sequence.fetch_add(1, Ordering::Relaxed)
        )
    }
}

#[async_trait::async_trait]
impl SandboxProvider for Declaring {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            snapshots: self.declares_snapshots,
            runtime_files: self.declares_runtime_files,
            image: self.image,
            ..self.inner.capabilities()
        }
    }
    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        self.inner.claim(req).await
    }
    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        self.inner.create_workspace(req).await
    }
    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        self.inner.attach(m, ws).await
    }
    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.inner.detach(m, ws).await
    }
    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        self.inner.terminate(m).await
    }
    async fn snapshot(
        &self,
        _ws: &WorkspaceId,
        _token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError> {
        Err(SandboxError::Unsupported("snapshots"))
    }
    async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.inner.delete_workspace(ws).await
    }
    async fn delete_snapshot(&self, s: &SnapshotId) -> Result<(), SandboxError> {
        self.inner.delete_snapshot(s).await
    }
    async fn inventory(&self) -> Result<Inventory, SandboxError> {
        self.inner.inventory().await
    }
    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        if !self.declares_runtime_files {
            return Err(SandboxError::Unsupported("runtime files"));
        }
        self.inner.put_runtime_file(m, f).await
    }
    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        if !self.declares_runtime_files {
            return Err(SandboxError::Unsupported("runtime files"));
        }
        self.inner.remove_runtime_files(m, paths).await
    }
}

#[async_trait::async_trait]
impl ContractWrapt for Declaring {
    fn provider(&self) -> &dyn SandboxProvider {
        self
    }
    async fn fresh_provider(&self) -> Result<Arc<dyn SandboxProvider>, SandboxError> {
        Ok(Arc::new(Self {
            inner: FakeProvider::with_state(self.inner.state()),
            declares_snapshots: self.declares_snapshots,
            declares_runtime_files: self.declares_runtime_files,
            image: self.image,
            published: AtomicU64::new(0),
            sequence: AtomicU64::new(1_000),
        }))
    }
    async fn publish_channel_image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError> {
        self.published.fetch_add(1, Ordering::SeqCst);
        let id = format!("sha256:{}", self.unique("published"));
        self.inner.set_channel_image(channel, id.clone())?;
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
        self.inner.write_data_file(machine, rel_path, bytes)
    }
    async fn read_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        self.inner.read_data_file(machine, rel_path)
    }
    async fn read_runtime_file(
        &self,
        machine: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        self.inner.read_runtime_file(machine, path)
    }
    async fn workspace_files(&self, ws: &WorkspaceId) -> Result<FileTree, SandboxError> {
        self.inner.workspace_files(ws)
    }
    async fn snapshot_files(&self, snap: &SnapshotId) -> Result<FileTree, SandboxError> {
        self.inner.snapshot_files(snap)
    }
    async fn cleanup(&self) -> Result<(), SandboxError> {
        let inventory = self.inner.inventory().await?;
        for entry in inventory.machines {
            self.inner.terminate(&entry.into()).await?;
        }
        for entry in inventory.workspaces {
            self.inner.delete_workspace(&entry.id).await?;
        }
        for entry in inventory.snapshots {
            self.inner.delete_snapshot(&entry.id).await?;
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_runner_declaring_no_snapshots_skips_the_snapshot_cases_and_passes_the_rest() {
    let h = Declaring::new(false);
    assert!(!h.provider().capabilities().snapshots);
    contract::snapshot_refused_while_attached(&h).await.unwrap();
    contract::snapshot_restores_files_and_launch(&h)
        .await
        .unwrap();
    contract::snapshot_is_idempotent(&h).await.unwrap();
    // Cases that only touch snapshots in part still run and pass without them.
    contract::runtime_files_are_ephemeral(&h).await.unwrap();
    contract::inventory_retains_ownership(&h).await.unwrap();
    contract::unknown_ids_are_not_found(&h).await.unwrap();
    contract::data_survives_suspend(&h).await.unwrap();
}

#[tokio::test]
async fn a_runner_declaring_snapshots_but_failing_them_fails_the_suite() {
    let h = Declaring::new(true);
    assert!(
        contract::snapshot_restores_files_and_launch(&h)
            .await
            .is_err()
    );
    assert!(contract::snapshot_is_idempotent(&h).await.is_err());
    assert!(contract::inventory_retains_ownership(&h).await.is_err());
}

#[tokio::test]
async fn a_runner_declaring_no_runtime_files_passes_the_cases_that_touch_them_in_part() {
    let h = Declaring::without_runtime_files();
    assert!(!h.provider().capabilities().runtime_files);
    contract::unknown_ids_are_not_found(&h).await.unwrap();
    contract::runtime_files_are_ephemeral(&h).await.unwrap();
    contract::runtime_validation_precedes_backend(&h)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_runner_whose_image_is_not_oci_is_not_asked_for_channel_images() {
    // Host runners have no image channel: the image and channel assertions of the resume case
    // run only when `Capabilities.image == oci`, while the launch-settings checks still run.
    let h = Declaring::with_image(ImageKind::HostToolchain);
    contract::resume_retains_launch_settings(&h).await.unwrap();
    assert_eq!(
        h.published.load(Ordering::SeqCst),
        0,
        "a non-OCI runner never publishes a channel image"
    );
    contract::attach_returns_address_and_launch(&h)
        .await
        .unwrap();
    contract::claim_is_idempotent(&h).await.unwrap();
}

#[tokio::test]
async fn an_oci_runner_is_still_held_to_the_current_image_on_resume() {
    let h = Declaring::new(false);
    contract::resume_retains_launch_settings(&h).await.unwrap();
    assert_eq!(h.published.load(Ordering::SeqCst), 1);
}
