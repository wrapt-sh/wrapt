//! `ProcessWrapt`: the `ContractWrapt` for a runner process, so the conformance suite
//! runs through the protocol. The probes are the `conformance.*` methods; a runner that offers
//! none makes the cases that need them "not run" (the suite is then incomplete).

use std::{
    collections::{HashSet, hash_map::RandomState},
    hash::BuildHasher,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use wrapt_runner_api::{ConformanceProbes, provider::*};

use crate::{
    contract::{ContractWrapt, FileTree},
    host::{HostConfig, ProcessRunner},
};

/// The ids this wrapt created. Cleanup touches nothing else, so a runner shared with
/// other users keeps their machines, workspaces and snapshots.
#[derive(Default)]
struct Owned {
    machines: HashSet<MachineId>,
    workspaces: HashSet<WorkspaceId>,
    snapshots: HashSet<SnapshotId>,
}

fn owned_lock(owned: &Mutex<Owned>) -> MutexGuard<'_, Owned> {
    owned.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A provider handle that records the resources it creates.
struct Tracking {
    inner: ProcessRunner,
    owned: Arc<Mutex<Owned>>,
}

#[async_trait::async_trait]
impl SandboxProvider for Tracking {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        let machine = self.inner.claim(req).await?;
        owned_lock(&self.owned).machines.insert(machine.id.clone());
        Ok(machine)
    }
    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        let ws = self.inner.create_workspace(req).await?;
        owned_lock(&self.owned).workspaces.insert(ws.id.clone());
        Ok(ws)
    }
    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        let machine = self.inner.attach(m, ws).await?;
        owned_lock(&self.owned).machines.insert(machine.id.clone());
        Ok(machine)
    }
    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.inner.detach(m, ws).await
    }
    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        self.inner.terminate(m).await
    }
    async fn snapshot(
        &self,
        ws: &WorkspaceId,
        token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError> {
        let snap = self.inner.snapshot(ws, token).await?;
        owned_lock(&self.owned).snapshots.insert(snap.clone());
        Ok(snap)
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
        self.inner.put_runtime_file(m, f).await
    }
    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        self.inner.remove_runtime_files(m, paths).await
    }
}

pub struct ProcessWrapt {
    runner: ProcessRunner,
    tracking: Tracking,
    prefix: String,
    sequence: AtomicU64,
}

impl ProcessWrapt {
    /// Wraps a connected runner. Probes are available only if it was connected with
    /// `HostConfig::conformance(true)` and the runner offers them.
    pub fn new(runner: ProcessRunner) -> Self {
        static RUN: AtomicU64 = AtomicU64::new(0);
        Self {
            tracking: Tracking {
                inner: runner.clone(),
                owned: Arc::default(),
            },
            runner,
            prefix: format!(
                "{:x}-{:x}",
                std::process::id(),
                RandomState::new().hash_one(RUN.fetch_add(1, Ordering::Relaxed))
            ),
            sequence: AtomicU64::new(0),
        }
    }

    /// Starts the runner process asking for conformance probes.
    pub async fn spawn(config: HostConfig) -> Result<Self, SandboxError> {
        Ok(Self::new(
            ProcessRunner::spawn(config.conformance(true)).await?,
        ))
    }

    pub const fn runner(&self) -> &ProcessRunner {
        &self.runner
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
impl ContractWrapt for ProcessWrapt {
    fn provider(&self) -> &dyn SandboxProvider {
        &self.tracking
    }

    async fn fresh_provider(&self) -> Result<Arc<dyn SandboxProvider>, SandboxError> {
        Ok(Arc::new(Tracking {
            inner: self.runner.fresh_instance().await?,
            owned: Arc::clone(&self.tracking.owned),
        }))
    }

    async fn publish_channel_image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError> {
        self.runner.publish_channel_image(channel).await
    }

    fn unique_token(&self, label: &str) -> ClientToken {
        parse_or_fallback(&self.unique(label))
    }

    fn unique_sandbox(&self, label: &str) -> SandboxId {
        parse_or_fallback(&self.unique(label))
    }

    async fn write_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError> {
        self.runner.write_data_file(machine, rel_path, bytes).await
    }

    async fn read_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        self.runner.read_data_file(machine, rel_path).await
    }

    async fn read_runtime_file(
        &self,
        machine: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        self.runner.read_runtime_file(machine, path).await
    }

    async fn workspace_files(&self, ws: &WorkspaceId) -> Result<FileTree, SandboxError> {
        self.runner.workspace_files(ws).await
    }

    async fn snapshot_files(&self, snap: &SnapshotId) -> Result<FileTree, SandboxError> {
        self.runner.snapshot_files(snap).await
    }

    /// Deletes every resource of the runner, then undoes the channel images this run
    /// published. Both steps always run; the first error is returned.
    async fn cleanup(&self) -> Result<(), SandboxError> {
        let resources = self.delete_everything().await;
        let images = if self.runner.has_probes() {
            self.runner.restore_channel_images().await
        } else {
            Ok(())
        };
        resources.and(images)
    }
}

impl ProcessWrapt {
    async fn delete_everything(&self) -> Result<(), SandboxError> {
        let (machines, workspaces, snapshots) = {
            let owned = owned_lock(&self.tracking.owned);
            (
                owned.machines.clone(),
                owned.workspaces.clone(),
                owned.snapshots.clone(),
            )
        };
        let inventory = self.runner.inventory().await?;
        for entry in inventory.machines {
            if machines.contains(&entry.id) {
                self.runner.terminate(&entry.into()).await?;
            }
        }
        for entry in inventory.workspaces {
            if workspaces.contains(&entry.id) {
                self.runner.delete_workspace(&entry.id).await?;
            }
        }
        for entry in inventory.snapshots {
            if snapshots.contains(&entry.id) {
                self.runner.delete_snapshot(&entry.id).await?;
            }
        }
        let rest = self.runner.inventory().await?;
        if rest.machines.iter().all(|m| !machines.contains(&m.id))
            && rest.workspaces.iter().all(|w| !workspaces.contains(&w.id))
            && rest.snapshots.iter().all(|s| !snapshots.contains(&s.id))
        {
            Ok(())
        } else {
            Err(SandboxError::Backend(
                "provider contract: cleanup left resources behind".into(),
            ))
        }
    }
}

/// The generated names always satisfy the id rules; the fallback only avoids a panic path.
fn parse_or_fallback<T: std::str::FromStr>(text: &str) -> T
where
    T::Err: std::fmt::Debug,
{
    #[allow(clippy::expect_used)]
    text.parse().expect("generated names are valid ids")
}
