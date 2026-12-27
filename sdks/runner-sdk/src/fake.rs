//! In-memory reference provider. All mutations are atomic under a backend-wide
//! mutex shared by fresh provider instances, including snapshot/restore copies.

use std::{
    collections::{BTreeMap, VecDeque},
    net::{IpAddr, Ipv4Addr},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
};

use futures_util::Stream;
use secrecy::ExposeSecret;

use tokio::{
    io::DuplexStream,
    sync::{mpsc, oneshot},
};
use wrapt_runner_api::{ConformanceProbes, GuestLink, GuestSession, Runner, provider::*};

use crate::contract::FileTree;

/// The scripted end of a guest relay: read lines from `stdin`, answer with `stdout` chunks
/// (or a transport error), then `finish` to close the stream. Data is never logged.
pub struct FakeGuest {
    pub stdin: DuplexStream,
    pub stdout: mpsc::Sender<Result<Vec<u8>, std::io::Error>>,
    exit: oneshot::Sender<i64>,
}

impl FakeGuest {
    pub fn finish(self, code: i64) {
        let _ = self.exit.send(code);
    }
}

impl std::fmt::Debug for FakeGuest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeGuest").finish_non_exhaustive()
    }
}

/// The relay's side of a scripted guest: the stream of its stdout and the sink to its stdin.
struct GuestStreams {
    reader: Pin<Box<dyn Stream<Item = Result<Vec<u8>, std::io::Error>> + Send>>,
    writer: DuplexStream,
}

fn guest_pair() -> (GuestStreams, FakeGuest) {
    let (writer, peer_stdin) = tokio::io::duplex(64 * 1024);
    let (stdout_tx, stdout_rx) = mpsc::channel(16);
    let (exit_tx, _exit) = oneshot::channel();
    let reader = futures_util::stream::unfold(stdout_rx, |mut rx| async move {
        rx.recv().await.map(|chunk| (chunk, rx))
    });
    (
        GuestStreams {
            reader: Box::pin(reader),
            writer,
        },
        FakeGuest {
            stdin: peer_stdin,
            stdout: stdout_tx,
            exit: exit_tx,
        },
    )
}

#[derive(Clone, Copy, Debug)]
pub struct FakeConfig {
    pub max_running: u32,
    pub cpu_cap: u32,
    pub memory_cap_mib: u64,
}

impl Default for FakeConfig {
    fn default() -> Self {
        Self {
            max_running: 3,
            cpu_cap: 6,
            memory_cap_mib: 6 * 1024,
        }
    }
}

/// Backend state deliberately survives constructing another `FakeProvider`.
pub struct FakeState {
    config: FakeConfig,
    backend: Mutex<Backend>,
}

impl FakeState {
    pub fn new(config: FakeConfig) -> Result<Self, SandboxError> {
        if config.cpu_cap == 0 || config.memory_cap_mib == 0 {
            return Err(SandboxError::InvalidRequest(
                "fake resource caps must be positive".into(),
            ));
        }
        Ok(Self::configured(config))
    }

    fn configured(config: FakeConfig) -> Self {
        Self {
            config,
            backend: Mutex::new(Backend {
                images: [
                    (
                        ImageChannel::Stable,
                        ImageRef {
                            reference: "wrapt-thread:stable".into(),
                            id: "sha256:fake-stable-v1".into(),
                        },
                    ),
                    (
                        ImageChannel::Canary,
                        ImageRef {
                            reference: "wrapt-thread:canary".into(),
                            id: "sha256:fake-canary-v1".into(),
                        },
                    ),
                ]
                .into_iter()
                .collect(),
                ..Backend::default()
            }),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, Backend>, SandboxError> {
        self.backend
            .lock()
            .map_err(|_| SandboxError::Backend("fake backend lock poisoned".into()))
    }
}

impl Default for FakeState {
    fn default() -> Self {
        Self::configured(FakeConfig::default())
    }
}

#[derive(Default)]
struct Backend {
    machines: BTreeMap<MachineId, MachineEntry>,
    workspaces: BTreeMap<WorkspaceId, StoredWorkspace>,
    snapshots: BTreeMap<SnapshotId, StoredSnapshot>,
    claims: BTreeMap<ClientToken, (ClaimRequest, Machine)>,
    workspace_tokens: BTreeMap<ClientToken, (WorkspaceRequest, Workspace)>,
    snapshot_tokens: BTreeMap<ClientToken, (WorkspaceId, SnapshotId)>,
    runtime: BTreeMap<MachineId, BTreeMap<RuntimePath, RuntimeFile>>,
    images: BTreeMap<ImageChannel, ImageRef>,
    guests: BTreeMap<MachineId, VecDeque<GuestStreams>>,
    /// The image each channel had before the first probe publish, to restore on cleanup.
    original_images: BTreeMap<ImageChannel, ImageRef>,
    published: u64,
}

struct StoredWorkspace {
    entry: WorkspaceEntry,
    files: FileTree,
}
struct StoredSnapshot {
    entry: SnapshotEntry,
    files: FileTree,
}

#[derive(Clone, Default)]
pub struct FakeProvider {
    state: Arc<FakeState>,
}

impl FakeProvider {
    pub fn new(config: FakeConfig) -> Result<Self, SandboxError> {
        Ok(Self::with_state(Arc::new(FakeState::new(config)?)))
    }
    pub fn with_state(state: Arc<FakeState>) -> Self {
        Self { state }
    }
    pub fn state(&self) -> Arc<FakeState> {
        Arc::clone(&self.state)
    }

    /// Attach a programmable peer for the next relay open on this running machine.
    /// Read lines from its stdin and answer with stdout chunks; finish it to close.
    pub fn guest(&self, machine: &MachineId) -> Result<FakeGuest, SandboxError> {
        let mut state = self.state.lock()?;
        running_machine(&state, machine)?;
        let (exec, peer) = guest_pair();
        state
            .guests
            .entry(machine.clone())
            .or_default()
            .push_back(exec);
        Ok(peer)
    }

    /// Publish a new image behind a channel without changing existing claims.
    pub fn set_channel_image(
        &self,
        channel: ImageChannel,
        id: impl Into<String>,
    ) -> Result<(), SandboxError> {
        let id = id.into();
        if id.is_empty() {
            return Err(SandboxError::InvalidRequest(
                "image id must not be empty".into(),
            ));
        }
        self.state.lock()?.images.insert(
            channel,
            ImageRef {
                reference: format!("wrapt-thread:{channel}"),
                id,
            },
        );
        Ok(())
    }

    /// Test-only guest probes. These use the actual stored attachment, not the
    /// address or other potentially stale fields in the caller's `Machine`.
    pub fn write_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError> {
        validate_data_path(rel_path)?;
        let mut state = self.state.lock()?;
        let ws = attached_workspace(&state, &machine.id)?.clone();
        state
            .workspaces
            .get_mut(&ws)
            .ok_or_else(|| missing("workspace", &ws))?
            .files
            .insert(rel_path.into(), bytes.to_vec());
        Ok(())
    }

    pub fn read_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        validate_data_path(rel_path)?;
        let state = self.state.lock()?;
        let ws = attached_workspace(&state, &machine.id)?;
        Ok(state
            .workspaces
            .get(ws)
            .ok_or_else(|| missing("workspace", ws))?
            .files
            .get(rel_path)
            .cloned())
    }

    pub fn read_runtime_file(
        &self,
        machine: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        let state = self.state.lock()?;
        attached_workspace(&state, &machine.id)?;
        Ok(state
            .runtime
            .get(&machine.id)
            .and_then(|files| files.get(path))
            .map(|file| file.contents().expose_secret().to_vec()))
    }

    pub fn workspace_files(&self, ws: &WorkspaceId) -> Result<FileTree, SandboxError> {
        Ok(self
            .state
            .lock()?
            .workspaces
            .get(ws)
            .ok_or_else(|| missing("workspace", ws))?
            .files
            .clone())
    }

    pub fn snapshot_files(&self, snap: &SnapshotId) -> Result<FileTree, SandboxError> {
        Ok(self
            .state
            .lock()?
            .snapshots
            .get(snap)
            .ok_or_else(|| missing("snapshot", snap))?
            .files
            .clone())
    }
}

fn missing(kind: &'static str, id: &impl std::fmt::Display) -> SandboxError {
    SandboxError::NotFound {
        kind,
        id: id.to_string(),
    }
}

fn validate_zone(zone: &Zone) -> Result<(), SandboxError> {
    if zone == &Zone::local() {
        Ok(())
    } else {
        Err(SandboxError::InvalidRequest(
            "fake provider supports only the local zone".into(),
        ))
    }
}

fn validate_data_path(path: &str) -> Result<(), SandboxError> {
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == ".." || part.contains('\0'))
    {
        return Err(SandboxError::InvalidRequest(
            "data path must be normalized and relative to /data".into(),
        ));
    }
    Ok(())
}

fn attached_workspace<'a>(
    state: &'a Backend,
    machine: &MachineId,
) -> Result<&'a WorkspaceId, SandboxError> {
    state
        .machines
        .get(machine)
        .ok_or_else(|| missing("machine", machine))?
        .attached_workspace
        .as_ref()
        .ok_or_else(|| SandboxError::Conflict("machine is not attached".into()))
}

fn running_machine(state: &Backend, id: &MachineId) -> Result<(), SandboxError> {
    let machine = state
        .machines
        .get(id)
        .ok_or_else(|| missing("machine", id))?;
    if !machine.running || machine.attached_workspace.is_none() {
        return Err(SandboxError::Conflict("machine is not running".into()));
    }
    Ok(())
}

/// The conformance probes over the inherent test probes, plus publish and restore of channel
/// images (restore undoes every publish of this backend).
#[async_trait::async_trait]
impl ConformanceProbes for FakeProvider {
    async fn write_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError> {
        Self::write_data_file(self, machine, rel_path, bytes)
    }
    async fn read_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        Self::read_data_file(self, machine, rel_path)
    }
    async fn read_runtime_file(
        &self,
        machine: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        Self::read_runtime_file(self, machine, path)
    }
    async fn workspace_files(&self, ws: &WorkspaceId) -> Result<FileTree, SandboxError> {
        Self::workspace_files(self, ws)
    }
    async fn snapshot_files(&self, snap: &SnapshotId) -> Result<FileTree, SandboxError> {
        Self::snapshot_files(self, snap)
    }
    async fn publish_channel_image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError> {
        let mut state = self.state.lock()?;
        state.published += 1;
        let image = ImageRef {
            reference: format!("wrapt-thread:{channel}"),
            id: format!("sha256:fake-published-{}", state.published),
        };
        if let Some(current) = state.images.get(&channel).cloned() {
            state.original_images.entry(channel).or_insert(current);
        }
        state.images.insert(channel, image.clone());
        Ok(image)
    }
    async fn restore_channel_images(&self) -> Result<(), SandboxError> {
        let mut state = self.state.lock()?;
        for (channel, image) in std::mem::take(&mut state.original_images) {
            state.images.insert(channel, image);
        }
        Ok(())
    }
}

impl Runner for FakeProvider {
    fn probes(&self) -> Option<&dyn ConformanceProbes> {
        Some(self)
    }
}

#[async_trait::async_trait]
impl GuestLink for FakeProvider {
    async fn open(&self, machine: &Machine) -> Result<GuestSession, SandboxError> {
        let mut state = self.state.lock()?;
        running_machine(&state, &machine.id)?;
        let exec = state
            .guests
            .get_mut(&machine.id)
            .and_then(VecDeque::pop_front)
            .ok_or_else(|| SandboxError::Backend("no scripted guest peer".into()))?;
        Ok(GuestSession::from_streams(exec.reader, exec.writer))
    }
}

#[async_trait::async_trait]
impl SandboxProvider for FakeProvider {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            provider: "fake".into(),
            zones: vec![Zone::local()],
            sizes: Size::ALL.to_vec(),
            max_limits: Limits {
                cpus: self.state.config.cpu_cap.min(16),
                memory_mib: self.state.config.memory_cap_mib.min(64 * 1024),
            },
            max_running: Some(self.state.config.max_running),
            memory_suspend: false,
            workspace_quota: false,
            snapshots: true,
            runtime_files: true,
            // The fake mirrors today's local provider, so the conformance suite runs against
            // the default matrix; tests change fields with struct update syntax.
            ..Capabilities::default()
        }
    }

    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        let mut state = self.state.lock()?;
        if let Some((original, machine)) = state.claims.get(&req.token) {
            if original != req {
                return Err(SandboxError::Conflict(
                    "claim token belongs to a different request".into(),
                ));
            }
            return Ok(state
                .machines
                .get(&machine.id)
                .cloned()
                .map_or_else(|| machine.clone(), Machine::from));
        }
        let zone = req.zone.clone().unwrap_or_else(Zone::local);
        validate_zone(&zone)?;
        let running = u32::try_from(state.machines.len())
            .map_err(|_| SandboxError::Backend("fake claim count exceeds u32".into()))?;
        if running >= self.state.config.max_running {
            return Err(SandboxError::CapacityExhausted {
                running,
                max: self.state.config.max_running,
            });
        }
        let image = state
            .images
            .get(&req.launch.channel)
            .cloned()
            .ok_or_else(|| SandboxError::ImageMissing(req.launch.channel.to_string()))?;
        let machine = Machine {
            id: format!("harness-m-{}", req.token).parse()?,
            sandbox: req.sandbox.clone(),
            zone,
            launch: req.launch.clone(),
            limits: Limits {
                cpus: req.launch.size.vcpu().min(self.state.config.cpu_cap),
                memory_mib: (u64::from(req.launch.size.memory_gib()) * 1024)
                    .min(self.state.config.memory_cap_mib),
            },
            image,
            address: None,
        };
        state.machines.insert(
            machine.id.clone(),
            MachineEntry {
                id: machine.id.clone(),
                sandbox: machine.sandbox.clone(),
                zone: machine.zone.clone(),
                launch: machine.launch.clone(),
                limits: machine.limits,
                image: machine.image.clone(),
                address: None,
                attached_workspace: None,
                running: false,
            },
        );
        state
            .claims
            .insert(req.token.clone(), (req.clone(), machine.clone()));
        Ok(machine)
    }

    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        let mut state = self.state.lock()?;
        if let Some((original, workspace)) = state.workspace_tokens.get(&req.token) {
            if original != req {
                return Err(SandboxError::Conflict(
                    "workspace token belongs to a different request".into(),
                ));
            }
            return Ok(workspace.clone());
        }
        validate_zone(&req.zone)?;
        if req.size_gb == 0 {
            return Err(SandboxError::InvalidRequest(
                "workspace size must be positive".into(),
            ));
        }
        let files = match &req.from {
            Some(snap) => state
                .snapshots
                .get(snap)
                .ok_or_else(|| missing("snapshot", snap))?
                .files
                .clone(),
            None => FileTree::new(),
        };
        let workspace = Workspace {
            id: format!("harness-ws-{}", req.token).parse()?,
            sandbox: req.sandbox.clone(),
            zone: req.zone.clone(),
            size_gb: req.size_gb,
            launch: req.launch.clone(),
            from: req.from.clone(),
        };
        state.workspaces.insert(
            workspace.id.clone(),
            StoredWorkspace {
                entry: WorkspaceEntry {
                    id: workspace.id.clone(),
                    sandbox: workspace.sandbox.clone(),
                    zone: workspace.zone.clone(),
                    size_gb: workspace.size_gb,
                    launch: workspace.launch.clone(),
                    from: workspace.from.clone(),
                    attached_to: None,
                },
                files,
            },
        );
        state
            .workspace_tokens
            .insert(req.token.clone(), (req.clone(), workspace.clone()));
        Ok(workspace)
    }

    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        let mut state = self.state.lock()?;
        let machine = state
            .machines
            .get(&m.id)
            .ok_or_else(|| missing("machine", &m.id))?;
        let workspace = state
            .workspaces
            .get(ws)
            .ok_or_else(|| missing("workspace", ws))?;
        if machine
            .attached_workspace
            .as_ref()
            .is_some_and(|id| id != ws)
        {
            return Err(SandboxError::Conflict(
                "machine is attached to another workspace".into(),
            ));
        }
        if workspace
            .entry
            .attached_to
            .as_ref()
            .is_some_and(|id| id != &m.id)
        {
            return Err(SandboxError::Conflict(
                "workspace is attached to another machine".into(),
            ));
        }
        if machine.zone != workspace.entry.zone {
            return Err(SandboxError::Conflict(
                "machine and workspace zones differ".into(),
            ));
        }
        if machine.attached_workspace.as_ref() == Some(ws) {
            return Ok(machine.clone().into());
        }
        let address = (0..=u8::MAX)
            .map(|n| IpAddr::V4(Ipv4Addr::new(10, 210, n, 2)))
            .find(|candidate| {
                state
                    .machines
                    .values()
                    .all(|other| other.address != Some(*candidate))
            })
            .ok_or_else(|| SandboxError::Backend("fake address pool exhausted".into()))?;
        state
            .workspaces
            .get_mut(ws)
            .ok_or_else(|| missing("workspace", ws))?
            .entry
            .attached_to = Some(m.id.clone());
        let machine = state
            .machines
            .get_mut(&m.id)
            .ok_or_else(|| missing("machine", &m.id))?;
        machine.attached_workspace = Some(ws.clone());
        machine.address = Some(address);
        machine.running = true;
        Ok(machine.clone().into())
    }

    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        let mut state = self.state.lock()?;
        let Some(machine) = state.machines.get(&m.id) else {
            return Ok(());
        };
        let Some(workspace) = state.workspaces.get(ws) else {
            return Ok(());
        };
        if machine
            .attached_workspace
            .as_ref()
            .is_some_and(|id| id != ws)
            || workspace
                .entry
                .attached_to
                .as_ref()
                .is_some_and(|id| id != &m.id)
        {
            return Err(SandboxError::Conflict(
                "detach does not match the attached pair".into(),
            ));
        }
        state
            .workspaces
            .get_mut(ws)
            .ok_or_else(|| missing("workspace", ws))?
            .entry
            .attached_to = None;
        let machine = state
            .machines
            .get_mut(&m.id)
            .ok_or_else(|| missing("machine", &m.id))?;
        machine.attached_workspace = None;
        machine.address = None;
        machine.running = false;
        state.runtime.remove(&m.id);
        state.guests.remove(&m.id);
        Ok(())
    }

    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        let mut state = self.state.lock()?;
        if let Some(machine) = state.machines.remove(&m.id)
            && let Some(ws) = machine.attached_workspace
            && let Some(workspace) = state.workspaces.get_mut(&ws)
        {
            workspace.entry.attached_to = None;
        }
        state.runtime.remove(&m.id);
        state.guests.remove(&m.id);
        Ok(())
    }

    async fn snapshot(
        &self,
        ws: &WorkspaceId,
        token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError> {
        let mut state = self.state.lock()?;
        if let Some((original, snapshot)) = state.snapshot_tokens.get(token) {
            if original != ws {
                return Err(SandboxError::Conflict(
                    "snapshot token belongs to another workspace".into(),
                ));
            }
            if state
                .workspaces
                .get(ws)
                .is_some_and(|workspace| workspace.entry.attached_to.is_some())
            {
                return Err(SandboxError::Conflict(
                    "cannot snapshot an attached workspace".into(),
                ));
            }
            return Ok(snapshot.clone());
        }
        let workspace = state
            .workspaces
            .get(ws)
            .ok_or_else(|| missing("workspace", ws))?;
        if workspace.entry.attached_to.is_some() {
            return Err(SandboxError::Conflict(
                "cannot snapshot an attached workspace".into(),
            ));
        }
        let snapshot: SnapshotId = format!("harness-snap-{token}").parse()?;
        let entry = SnapshotEntry {
            id: snapshot.clone(),
            sandbox: workspace.entry.sandbox.clone(),
            zone: workspace.entry.zone.clone(),
            launch: workspace.entry.launch.clone(),
            source: ws.clone(),
            complete: true,
        };
        let files = workspace
            .files
            .iter()
            .filter(|(path, _)| path.as_str() != ".harness-workspace.json")
            .map(|(path, bytes)| (path.clone(), bytes.clone()))
            .collect();
        state
            .snapshots
            .insert(snapshot.clone(), StoredSnapshot { entry, files });
        state
            .snapshot_tokens
            .insert(token.clone(), (ws.clone(), snapshot.clone()));
        Ok(snapshot)
    }

    async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError> {
        let mut state = self.state.lock()?;
        if state
            .workspaces
            .get(ws)
            .is_some_and(|workspace| workspace.entry.attached_to.is_some())
        {
            return Err(SandboxError::Conflict(
                "cannot delete an attached workspace".into(),
            ));
        }
        state.workspaces.remove(ws);
        Ok(())
    }

    async fn delete_snapshot(&self, s: &SnapshotId) -> Result<(), SandboxError> {
        // Copies are atomic while holding this same backend lock: a snapshot
        // cannot be observed or deleted halfway through an in-flight restore.
        self.state.lock()?.snapshots.remove(s);
        Ok(())
    }

    async fn inventory(&self) -> Result<Inventory, SandboxError> {
        let state = self.state.lock()?;
        Ok(Inventory {
            machines: state.machines.values().cloned().collect(),
            workspaces: state
                .workspaces
                .values()
                .map(|workspace| workspace.entry.clone())
                .collect(),
            snapshots: state
                .snapshots
                .values()
                .map(|snapshot| snapshot.entry.clone())
                .collect(),
        })
    }

    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        let mut state = self.state.lock()?;
        attached_workspace(&state, &m.id)?;
        state
            .runtime
            .entry(m.id.clone())
            .or_default()
            .insert(f.path().clone(), f);
        Ok(())
    }

    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        let mut state = self.state.lock()?;
        if !state.machines.contains_key(&m.id) {
            return Err(missing("machine", &m.id));
        }
        if let Some(files) = state.runtime.get_mut(&m.id) {
            for path in paths {
                files.remove(path);
            }
        }
        Ok(())
    }
}
