//! The provider contract run against the host provider (OS4d plan Task 7, amendment M8).
//!
//! `HostWrapt` implements the conformance probes over temp dirs and a fake `wrapt-threadd`
//! script: no agent, no network. The snapshot cases are skipped only because `Capabilities`
//! declare snapshots absent, and the channel-image part of the resume case only because they
//! declare `image: host-toolchain`; everything else, including exclusive attachment across provider
//! instances and runtime files that never reach the workspace, runs for real.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

use wrapt_runner_api::{ConformanceProbes, FileTree};
use wrapt_sandbox::host::asuser::{AsUser, DirectUser};
use wrapt_sandbox::host::config::HostConfig;
use wrapt_sandbox::host::policy::{BindingKind, FsTypeProbe, ProtectedPaths, SocketProbe};
use wrapt_sandbox::host::process::PsScan;
use wrapt_sandbox::host::volume::{DirVolume, map_runtime_path};
use wrapt_sandbox::host::{HostContext, HostDeps, HostProvider, HostSettings, Resources};
use wrapt_sandbox::provider::*;
use wrapt_sandbox::testing::contract::{self, ContractWrapt};

struct Tmpfs;
impl FsTypeProbe for Tmpfs {
    fn fs_type(&self, _: &Path) -> Option<String> {
        Some("tmpfs".into())
    }
}

struct NoSockets;
impl SocketProbe for NoSockets {
    fn accessible(&self, _: &Path) -> bool {
        false
    }
}

/// The worker tells the provider about a command before every transition; the contract has no
/// commands, so this wrapper does the same for every sandbox it has seen, with a growing
/// generation, before each call. It adds nothing else: the provider underneath is the real one.
struct Fed {
    inner: HostProvider,
    seen: Arc<Mutex<BTreeSet<String>>>,
    generation: Arc<AtomicU64>,
}

impl Fed {
    fn feed(&self, sandbox: Option<&SandboxId>) {
        let mut seen = self.seen.lock().unwrap();
        if let Some(s) = sandbox {
            seen.insert(s.to_string());
        }
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        for s in seen.iter() {
            self.inner.set_context(
                s,
                HostContext {
                    generation,
                    thread: "TH-42".into(),
                    owner_handle: "ana".into(),
                    kind: BindingKind::Interactive,
                    instance_members: Some(1),
                    repos: Vec::new(),
                },
            );
        }
    }
}

#[async_trait::async_trait]
impl SandboxProvider for Fed {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        self.feed(Some(&req.sandbox));
        self.inner.claim(req).await
    }
    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        self.feed(Some(&req.sandbox));
        self.inner.create_workspace(req).await
    }
    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        self.feed(Some(&m.sandbox));
        self.inner.attach(m, ws).await
    }
    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.feed(None);
        self.inner.detach(m, ws).await
    }
    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        self.feed(None);
        self.inner.terminate(m).await
    }
    async fn snapshot(
        &self,
        ws: &WorkspaceId,
        token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError> {
        self.inner.snapshot(ws, token).await
    }
    async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.feed(None);
        self.inner.delete_workspace(ws).await
    }
    async fn delete_snapshot(&self, s: &SnapshotId) -> Result<(), SandboxError> {
        self.inner.delete_snapshot(s).await
    }
    async fn inventory(&self) -> Result<Inventory, SandboxError> {
        self.inner.inventory().await
    }
    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        self.feed(Some(&m.sandbox));
        self.inner.put_runtime_file(m, f).await
    }
    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        self.feed(None);
        self.inner.remove_runtime_files(m, paths).await
    }
}

struct HostWrapt {
    tmp: tempfile::TempDir,
    provider: Fed,
    seen: Arc<Mutex<BTreeSet<String>>>,
    generation: Arc<AtomicU64>,
    settings: HostSettings,
    sequence: AtomicU64,
}

impl Drop for HostWrapt {
    fn drop(&mut self) {
        // Leave no fake daemon behind, whatever a failed case left running.
        if let Ok(rd) = std::fs::read_dir(self.tmp.path().join("root/state/pids")) {
            for e in rd.filter_map(Result::ok) {
                if let Some(pid) = std::fs::read_to_string(e.path())
                    .ok()
                    .and_then(|t| t.split('\t').next()?.trim().parse::<u32>().ok())
                {
                    let _ = std::process::Command::new("kill")
                        .args(["-9", "--", &format!("-{pid}")])
                        .output();
                }
            }
        }
    }
}

fn provider_for(
    settings: &HostSettings,
    tmp: &Path,
    seen: &Arc<Mutex<BTreeSet<String>>>,
    generation: &Arc<AtomicU64>,
) -> Fed {
    let exec: Arc<dyn AsUser> = Arc::new(DirectUser);
    let deps = HostDeps {
        exec: exec.clone(),
        scan: Arc::new(PsScan::new(exec)),
        volume: Arc::new(DirVolume::new(
            Arc::new(DirectUser),
            vec![tmp.join("mem")],
            Arc::new(Tmpfs),
            &tmp.join("volumes"),
        )),
        sockets: Arc::new(NoSockets),
    };
    Fed {
        inner: HostProvider::with_deps(settings.clone(), deps),
        seen: seen.clone(),
        generation: generation.clone(),
    }
}

impl HostWrapt {
    fn new() -> Self {
        assert_ne!(
            wrapt_sandbox::host::current_uid(),
            0,
            "run the tests as an ordinary user"
        );
        let tmp = tempfile::Builder::new()
            .prefix("wp")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::create_dir_all(tmp.path().join("mem")).unwrap();
        let fake = tmp.path().join("fake-threadd");
        std::fs::write(
            &fake,
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in --run-dir) RUN=$2; shift;; esac; shift; done\nmkdir -p \"$RUN\"; : > \"$RUN/threadd.sock\"\nexec /bin/sleep 7778\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut s = HostSettings::from_environment(
            HostConfig {
                enabled: true,
                acknowledge_server_user: true,
                ..HostConfig::default()
            },
            ProtectedPaths::default(),
        );
        s.root = tmp.path().join("root");
        s.toolchain_dir = None;
        s.driver_command = Some("true".into());
        s.threadd_binary = fake;
        s.wait_for_socket = true;
        s.sockets = Vec::new();
        s.max_running = 3;
        s.resources = Resources {
            cpus: 16,
            memory_mib: 65536,
        };
        s.path_env = std::env::var("PATH").unwrap();
        s.agent_home = tmp.path().to_path_buf();
        s.login_accounts = None;
        s.systemd = false;
        s.stop_grace = std::time::Duration::from_millis(500);
        let seen = Arc::new(Mutex::new(BTreeSet::new()));
        let generation = Arc::new(AtomicU64::new(0));
        Self {
            provider: provider_for(&s, tmp.path(), &seen, &generation),
            seen,
            generation,
            settings: s,
            tmp,
            sequence: AtomicU64::new(0),
        }
    }

    fn unique(&self, label: &str) -> String {
        format!(
            "{:x}-{:x}-{label}",
            std::process::id(),
            self.sequence.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// The sandbox whose directory a machine works in: its attached workspace's (a machine and
    /// its workspace may carry different sandbox ids in the contract).
    async fn sandbox_of(&self, machine: &Machine) -> Result<String, SandboxError> {
        let inventory = self.provider.inventory().await?;
        let ws = inventory
            .machines
            .iter()
            .find(|m| m.id == machine.id)
            .and_then(|m| m.attached_workspace.clone())
            .ok_or_else(|| SandboxError::Conflict("machine is not attached".into()))?;
        inventory
            .workspaces
            .iter()
            .find(|w| w.id == ws)
            .map(|w| w.sandbox.to_string())
            .ok_or_else(|| SandboxError::Backend("workspace missing".into()))
    }

    async fn data_path(&self, machine: &Machine, rel: &str) -> Result<PathBuf, SandboxError> {
        if rel.is_empty()
            || rel.starts_with('/')
            || rel.split('/').any(|p| p.is_empty() || p == "..")
        {
            return Err(SandboxError::InvalidRequest("bad probe path".into()));
        }
        let sandbox = self.sandbox_of(machine).await?;
        Ok(self.provider.inner.run_dir(&sandbox)?.join(rel))
    }

    fn workspace_dir(
        &self,
        inventory: &Inventory,
        ws: &WorkspaceId,
    ) -> Result<PathBuf, SandboxError> {
        let entry = inventory
            .workspaces
            .iter()
            .find(|w| w.id == *ws)
            .ok_or_else(|| SandboxError::NotFound {
                kind: "workspace",
                id: ws.to_string(),
            })?;
        self.provider.inner.run_dir(entry.sandbox.as_str())
    }
}

fn collect(root: &Path, dir: &Path, out: &mut FileTree) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.filter_map(Result::ok) {
        let p = e.path();
        // Regular files only, like `find -type f` in the image tests: Codex's auth.json is a link
        // into the memory volume (M5), not a stored credential.
        if e.file_type().is_ok_and(|t| t.is_symlink()) {
            continue;
        }
        if p.is_dir() {
            collect(root, &p, out);
        } else if let Ok(bytes) = std::fs::read(&p) {
            out.insert(
                p.strip_prefix(root).unwrap().to_string_lossy().into_owned(),
                bytes,
            );
        }
    }
}

#[async_trait::async_trait]
impl ConformanceProbes for HostWrapt {
    async fn write_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError> {
        let path = self.data_path(machine, rel_path).await?;
        std::fs::create_dir_all(path.parent().unwrap())
            .map_err(|e| SandboxError::Backend(e.to_string()))?;
        std::fs::write(path, bytes).map_err(|e| SandboxError::Backend(e.to_string()))
    }
    async fn read_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        Ok(std::fs::read(self.data_path(machine, rel_path).await?).ok())
    }
    async fn read_runtime_file(
        &self,
        machine: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        let Ok(sandbox) = self.sandbox_of(machine).await else {
            return Ok(None);
        };
        let Some(mem) = self.provider.inner.runtime_dir(&sandbox) else {
            return Ok(None);
        };
        let target = map_runtime_path(&mem, path.as_str()).unwrap();
        Ok(std::fs::read(target).ok())
    }
    async fn workspace_files(&self, ws: &WorkspaceId) -> Result<FileTree, SandboxError> {
        let inventory = self.provider.inventory().await?;
        let dir = self.workspace_dir(&inventory, ws)?;
        let mut out = FileTree::new();
        collect(&dir, &dir, &mut out);
        Ok(out)
    }
    async fn snapshot_files(&self, snap: &SnapshotId) -> Result<FileTree, SandboxError> {
        Err(SandboxError::NotFound {
            kind: "snapshot",
            id: snap.to_string(),
        })
    }
    async fn publish_channel_image(
        &self,
        _channel: ImageChannel,
    ) -> Result<ImageRef, SandboxError> {
        Err(SandboxError::Unsupported("image channels"))
    }
    async fn restore_channel_images(&self) -> Result<(), SandboxError> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl ContractWrapt for HostWrapt {
    fn provider(&self) -> &dyn SandboxProvider {
        &self.provider
    }
    async fn fresh_provider(&self) -> Result<Arc<dyn SandboxProvider>, SandboxError> {
        Ok(Arc::new(provider_for(
            &self.settings,
            self.tmp.path(),
            &self.seen,
            &self.generation,
        )))
    }
    async fn publish_channel_image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError> {
        ConformanceProbes::publish_channel_image(self, channel).await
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
        ConformanceProbes::write_data_file(self, machine, rel_path, bytes).await
    }
    async fn read_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        ConformanceProbes::read_data_file(self, machine, rel_path).await
    }
    async fn read_runtime_file(
        &self,
        machine: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        ConformanceProbes::read_runtime_file(self, machine, path).await
    }
    async fn workspace_files(&self, ws: &WorkspaceId) -> Result<contract::FileTree, SandboxError> {
        ConformanceProbes::workspace_files(self, ws).await
    }
    async fn snapshot_files(&self, snap: &SnapshotId) -> Result<contract::FileTree, SandboxError> {
        ConformanceProbes::snapshot_files(self, snap).await
    }
    async fn cleanup(&self) -> Result<(), SandboxError> {
        let inventory = self.provider.inventory().await?;
        for m in inventory.machines {
            self.provider.terminate(&m.into()).await?;
        }
        for ws in inventory.workspaces {
            self.provider.delete_workspace(&ws.id).await?;
        }
        let inventory = self.provider.inventory().await?;
        assert!(
            inventory.machines.is_empty() && inventory.workspaces.is_empty(),
            "cleanup left resources behind"
        );
        assert!(
            std::fs::read_dir(self.tmp.path().join("root/run"))
                .map_or(true, |mut rd| rd.next().is_none()),
            "cleanup left a run directory behind"
        );
        Ok(())
    }
}

wrapt_sandbox::provider_contract_tests!(HostWrapt::new());

#[tokio::test]
async fn host_declares_its_capability_matrix() {
    let caps = HostWrapt::new().provider.capabilities();
    assert_eq!(caps.isolation, Isolation::Process);
    assert_eq!(caps.persistence, Persistence::Directory);
    assert!(!caps.snapshots);
    assert_eq!(caps.docker_in_thread, DockerInThread::None);
    // No tunnel is configured for this fixture: chat only (ADR-0117 principle 4, LC1).
    assert_eq!(caps.console, ConsoleKind::None);
    assert_eq!(caps.egress, EgressKind::Open);
    assert_eq!(caps.reachability, Reachability::Lan);
    assert_eq!(caps.guest_transport, GuestTransport::Exec);
    assert_eq!(caps.secrets, SecretsKind::Memory);
    assert_eq!(caps.image, ImageKind::HostToolchain);
}

#[tokio::test]
async fn the_suite_report_skips_only_what_the_capabilities_declare_absent() {
    let h = HostWrapt::new();
    let report = contract::run_suite(&h).await;
    let text = format!("{report:?}");
    for case in [
        "snapshot_refused_while_attached",
        "snapshot_restores_files_and_launch",
        "snapshot_is_idempotent",
    ] {
        assert!(text.contains(case), "{case} is reported");
    }
    assert_eq!(report.failed(), 0, "{text}");
    assert_eq!(report.skipped(), 3, "exactly the snapshot cases: {text}");
    assert_eq!(report.not_run(), 0, "{text}");
}
