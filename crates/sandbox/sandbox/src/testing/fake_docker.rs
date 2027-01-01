//! Semantic Docker fake. Docker allows multiple volume references; the provider,
//! rather than this fake, must enforce exclusive mounting.

use crate::{
    local::{docker::*, guest::*},
    provider::{RuntimeOwner, SandboxError},
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    net::{IpAddr, Ipv4Addr},
    ops::Deref,
    sync::Arc,
};
use tokio::{
    io::DuplexStream,
    sync::{Barrier, Mutex, Notify, mpsc, oneshot},
};
use wrapt_runner_sdk::contract::FileTree;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum BootBehavior {
    #[default]
    Running,
    Degraded(Vec<String>),
    Timeout,
    BusNotReady,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HelperFailure {
    CopyBeforeMarker,
    RestoreBeforeMarker,
}

/// Bytes are accessible only deliberately; a call log's Debug never reveals them.
#[derive(Clone)]
pub struct RecordedStdin(Vec<u8>);
impl Deref for RecordedStdin {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}
impl fmt::Debug for RecordedStdin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Clone, Debug)]
pub enum DockerCall {
    Info,
    ImageId(String),
    CreateNetwork(NetworkSpec),
    InspectNetwork(String),
    ListNetworks(Labels),
    ConnectNetwork {
        network: String,
        container: String,
        aliases: Vec<String>,
        gw_priority: Option<i64>,
    },
    DisconnectNetwork {
        network: String,
        container: String,
    },
    RemoveNetwork(String),
    CreateVolume {
        name: String,
        labels: Labels,
    },
    InspectVolume(String),
    ListVolumes(Labels),
    RemoveVolume(String),
    CreateContainer(Box<ContainerSpec>),
    InspectContainer(String),
    ListContainers(Labels),
    StartContainer(String),
    StopContainer {
        name: String,
        timeout_secs: u32,
    },
    RemoveContainer {
        name: String,
        force: bool,
    },
    WaitContainer(String),
    ContainerOutput(String),
    Exec {
        container: String,
        op: GuestOp,
        stdin: Option<RecordedStdin>,
    },
    ExecStream {
        container: String,
        op: GuestOp,
        user: RuntimeOwner,
    },
}

/// Programmable guest side of an attached exec. Read `stdin` (for example with
/// `BufReader::read_line`) to observe writes; send arbitrary chunks or a transport
/// error to `stdout`. `finish` closes stdout and supplies the process exit status.
/// Data is only exposed deliberately and is never included in Debug or call logs.
pub struct FakeExecPeer {
    pub stdin: DuplexStream,
    pub stdout: mpsc::Sender<Result<Vec<u8>, DockerError>>,
    exit: oneshot::Sender<Result<i64, DockerError>>,
}

impl FakeExecPeer {
    pub fn finish(self, code: i64) {
        let _ = self.exit.send(Ok(code));
    }
}

impl fmt::Debug for FakeExecPeer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeExecPeer").finish_non_exhaustive()
    }
}

pub(crate) fn exec_pair() -> (ExecStream, FakeExecPeer) {
    let (stdin, peer_stdin) = tokio::io::duplex(64 * 1024);
    let (stdout_tx, stdout_rx) = mpsc::channel(16);
    let (exit_tx, exit) = oneshot::channel();
    let stdout = futures_util::stream::unfold(stdout_rx, |mut rx| async move {
        rx.recv().await.map(|chunk| (chunk, rx))
    });
    (
        ExecStream {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            exit,
        },
        FakeExecPeer {
            stdin: peer_stdin,
            stdout: stdout_tx,
            exit: exit_tx,
        },
    )
}

#[derive(Clone)]
pub struct FakeDocker {
    state: Arc<Mutex<State>>,
}

struct Network {
    info: NetworkInfo,
    subnet: u8,
    next_ip: u16,
}
struct Volume {
    info: VolumeInfo,
    files: FileTree,
}
struct Container {
    spec: ContainerSpec,
    info: ContainerInfo,
    tmpfs: FileTree,
    output: ExecOutput,
}
struct State {
    info: DaemonInfo,
    images: BTreeMap<String, String>,
    known_images: BTreeSet<String>,
    networks: BTreeMap<String, Network>,
    volumes: BTreeMap<String, Volume>,
    containers: BTreeMap<String, Container>,
    calls: Vec<DockerCall>,
    boot: BootBehavior,
    ready_outputs: VecDeque<ExecOutput>,
    runtime_tmpfs: bool,
    helper_failure: Option<HelperFailure>,
    exec_failure: Option<(GuestOp, Vec<u8>)>,
    exec_peers: BTreeMap<String, VecDeque<ExecStream>>,
    stop: Option<NextStop>,
    held_remove: Option<HeldCall>,
    gate: Option<CreateGate>,
    helper_create_gate: Option<(String, HelperCreatePause)>,
    /// A started helper never exits on its own: `wait_container` returns only once the
    /// helper is removed (a stuck daemon-side copy).
    hang_helper_wait: bool,
    keep_helpers: bool,
    removed: Arc<Notify>,
    helper_started: Arc<Notify>,
    next_subnet: u16,
    max_mounts: BTreeMap<String, usize>,
}

enum CreateGate {
    Pause {
        workspace: String,
        created: Arc<Notify>,
        release: Arc<Notify>,
    },
    Barrier {
        workspace: String,
        barrier: Arc<Barrier>,
        remaining: usize,
    },
}
enum WaitGate {
    Pause {
        created: Arc<Notify>,
        release: Arc<Notify>,
    },
    Barrier(Arc<Barrier>),
}

/// What the next `stop_container` does instead of stopping.
enum NextStop {
    /// Docker answers with a refusal.
    Refused,
    /// The connection is gone before the answer.
    Lost,
    /// Docker has the request and does not answer before the release.
    Held(HeldCall),
}

/// A stop or a removal that Docker has taken and not answered yet.
#[derive(Clone)]
pub struct HeldCall {
    reached: Arc<Notify>,
    release: Arc<Notify>,
}
impl HeldCall {
    fn new() -> Self {
        Self {
            reached: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        }
    }
    pub async fn wait_reached(&self) {
        self.reached.notified().await;
    }
    pub fn release(&self) {
        self.release.notify_one();
    }
}

pub struct CreatePause {
    created: Arc<Notify>,
    release: Arc<Notify>,
}

/// Pause before a helper registers its volume references, after the provider's
/// outer marker check. Other providers can finish while this caller is delayed.
#[derive(Clone)]
pub struct HelperCreatePause {
    reached: Arc<Notify>,
    release: Arc<Notify>,
}
impl HelperCreatePause {
    pub async fn wait_reached(&self) {
        self.reached.notified().await;
    }
    pub fn release(&self) {
        self.release.notify_one();
    }
}
impl CreatePause {
    pub async fn wait_created(&self) {
        self.created.notified().await;
    }
    pub fn release(&self) {
        self.release.notify_one();
    }
}

impl Default for FakeDocker {
    fn default() -> Self {
        let images: BTreeMap<String, String> = [
            ("wrapt-thread:stable".into(), "sha256:stable-v1".into()),
            ("wrapt-thread:canary".into(), "sha256:canary-v1".into()),
        ]
        .into();
        let mut containers = BTreeMap::new();
        for name in ["wrapt-egress", "workplace-mirror"] {
            let spec = ContainerSpec {
                name: name.into(),
                image: "plane-fixture".into(),
                hostname: None,
                labels: Labels::new(),
                privileged: false,
                runtime: None,
                cgroupns_private: false,
                tmpfs: BTreeMap::new(),
                mounts: vec![],
                network: NetworkAttachment::None,
                memory_bytes: None,
                memory_swap_bytes: None,
                nano_cpus: None,
                cap_add: vec![],
                entrypoint: None,
                cmd: None,
                stop_timeout_secs: None,
                env: vec![],
            };
            let mut container = Container::new(spec, "plane-fixture".into(), None);
            container.info.running = true;
            containers.insert(name.into(), container);
        }
        Self {
            state: Arc::new(Mutex::new(State {
                info: DaemonInfo {
                    id: "FAKE:DAEMON:0001".into(),
                    operating_system: "Ubuntu 24.04".into(),
                    labels: vec!["harness.threads-vm=true".into()],
                    runtimes: vec!["runc".into()],
                    ncpu: 4,
                    mem_total_bytes: 8 * 1024 * 1024 * 1024,
                    server_version: "29.8.2".into(),
                    system_time: "2026-10-25T00:00:00Z".into(),
                },
                known_images: images.values().cloned().collect(),
                images,
                networks: BTreeMap::new(),
                volumes: BTreeMap::new(),
                containers,
                calls: vec![],
                boot: BootBehavior::Running,
                ready_outputs: VecDeque::new(),
                runtime_tmpfs: true,
                helper_failure: None,
                exec_failure: None,
                exec_peers: BTreeMap::new(),
                stop: None,
                held_remove: None,
                gate: None,
                helper_create_gate: None,
                hang_helper_wait: false,
                keep_helpers: false,
                removed: Arc::new(Notify::new()),
                helper_started: Arc::new(Notify::new()),
                next_subnet: 1,
                max_mounts: BTreeMap::new(),
            })),
        }
    }
}

impl Container {
    fn new(spec: ContainerSpec, image_id: String, created_at: Option<jiff::Timestamp>) -> Self {
        let info = ContainerInfo {
            name: spec.name.clone(),
            image_id,
            running: false,
            created_at,
            labels: spec.labels.clone(),
            mounts: spec
                .mounts
                .iter()
                .map(|m| (m.volume.clone(), m.target.clone(), m.read_only))
                .collect(),
            networks: BTreeMap::new(),
            exit_code: None,
        };
        Self {
            spec,
            info,
            tmpfs: FileTree::new(),
            output: ExecOutput::default(),
        }
    }
}

impl FakeDocker {
    /// Queue a scripted peer for the next streaming exec on this running container.
    /// Multiple peers support reconnects without replacing an active session.
    pub async fn exec_peer(&self, container: &str) -> Result<FakeExecPeer, DockerError> {
        let mut state = self.state.lock().await;
        let c = state
            .containers
            .get(container)
            .ok_or(DockerError::NotFound)?;
        if !c.info.running {
            return Err(fail("container is stopped"));
        }
        let (exec, peer) = exec_pair();
        state
            .exec_peers
            .entry(container.into())
            .or_default()
            .push_back(exec);
        Ok(peer)
    }

    pub async fn calls(&self) -> Vec<DockerCall> {
        self.state.lock().await.calls.clone()
    }
    pub async fn set_info(&self, info: DaemonInfo) {
        self.state.lock().await.info = info;
    }
    pub async fn publish_image(&self, reference: &str, id: &str) {
        let mut s = self.state.lock().await;
        s.images.insert(reference.into(), id.into());
        s.known_images.insert(id.into());
    }
    pub async fn remove_image(&self, reference: &str) {
        self.state.lock().await.images.remove(reference);
    }
    pub async fn set_boot(&self, behavior: BootBehavior) {
        self.state.lock().await.boot = behavior;
    }
    /// Consume these WaitReady results before falling back to the boot behavior.
    pub async fn script_readiness(&self, outputs: Vec<ExecOutput>) {
        self.state.lock().await.ready_outputs = outputs.into();
    }
    pub async fn set_runtime_tmpfs(&self, tmpfs: bool) {
        self.state.lock().await.runtime_tmpfs = tmpfs;
    }
    /// Make the helpers started from now on hang until removed.
    pub async fn hang_helpers(&self) {
        self.state.lock().await.hang_helper_wait = true;
    }
    /// Docker refuses to remove a helper from now on.
    pub async fn keep_helpers(&self) {
        self.state.lock().await.keep_helpers = true;
    }
    pub async fn fail_next_helper(&self, failure: HelperFailure) {
        self.state.lock().await.helper_failure = Some(failure);
    }
    pub async fn fail_next_exec(&self, op: GuestOp, stderr: Vec<u8>) {
        self.state.lock().await.exec_failure = Some((op, stderr));
    }
    pub async fn fail_next_stop(&self) {
        self.state.lock().await.stop = Some(NextStop::Refused);
    }
    /// The next stop reaches Docker, and the connection is gone before the answer.
    pub async fn lose_next_stop(&self) {
        self.state.lock().await.stop = Some(NextStop::Lost);
    }
    /// The next stop reaches Docker and is not answered before the release.
    pub async fn hold_next_stop(&self) -> HeldCall {
        let held = HeldCall::new();
        self.state.lock().await.stop = Some(NextStop::Held(held.clone()));
        held
    }
    /// The next removal of a container reaches Docker and is not answered before the release.
    pub async fn hold_next_remove(&self) -> HeldCall {
        let held = HeldCall::new();
        self.state.lock().await.held_remove = Some(held.clone());
        held
    }
    /// Returns once a helper was started (see [`FakeDocker::hang_helpers`]).
    pub async fn helper_started(&self) {
        let started = self.state.lock().await.helper_started.clone();
        started.notified().await;
    }
    pub async fn container_spec(&self, name: &str) -> Option<ContainerSpec> {
        self.state
            .lock()
            .await
            .containers
            .get(name)
            .map(|c| c.spec.clone())
    }
    /// Model a helper that is still executing when another provider checks it.
    pub async fn set_container_running(&self, name: &str) -> Result<(), DockerError> {
        let mut s = self.state.lock().await;
        let container = s.containers.get_mut(name).ok_or(DockerError::NotFound)?;
        container.info.running = true;
        container.info.exit_code = None;
        Ok(())
    }
    pub async fn volume_files(&self, name: &str) -> Result<FileTree, DockerError> {
        Ok(self
            .state
            .lock()
            .await
            .volumes
            .get(name)
            .ok_or(DockerError::NotFound)?
            .files
            .clone())
    }
    pub async fn set_volume_file(
        &self,
        name: &str,
        path: &str,
        bytes: &[u8],
    ) -> Result<(), DockerError> {
        self.state
            .lock()
            .await
            .volumes
            .get_mut(name)
            .ok_or(DockerError::NotFound)?
            .files
            .insert(path.into(), bytes.into());
        Ok(())
    }
    pub async fn max_running_mounts(&self, ws: &str) -> usize {
        self.state
            .lock()
            .await
            .max_mounts
            .get(ws)
            .copied()
            .unwrap_or(0)
    }
    pub async fn barrier_next_workspace_creates(
        &self,
        ws: &str,
        barrier: Arc<Barrier>,
        count: usize,
    ) {
        self.state.lock().await.gate = Some(CreateGate::Barrier {
            workspace: ws.into(),
            barrier,
            remaining: count,
        });
    }
    pub async fn pause_next_workspace_create(&self, ws: &str) -> CreatePause {
        let pause = CreatePause {
            created: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        };
        self.state.lock().await.gate = Some(CreateGate::Pause {
            workspace: ws.into(),
            created: pause.created.clone(),
            release: pause.release.clone(),
        });
        pause
    }

    pub async fn pause_next_helper_create(&self, op: &HelperOp) -> HelperCreatePause {
        let pause = HelperCreatePause {
            reached: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        };
        self.state.lock().await.helper_create_gate = Some((op.argv()[2].clone(), pause.clone()));
        pause
    }
}

fn matches(labels: &Labels, filter: &Labels) -> bool {
    filter.iter().all(|(k, v)| labels.get(k) == Some(v))
}
fn fail(message: &str) -> DockerError {
    DockerError::Other(message.into())
}
fn output(code: i64, stdout: &[u8], stderr: &[u8]) -> ExecOutput {
    ExecOutput {
        exit_code: code,
        stdout: stdout.into(),
        stderr: stderr.into(),
    }
}
fn valid_rel(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\0')
        && path
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != "..")
}

impl State {
    fn connect(&mut self, network: &str, container: &str) -> Result<(), DockerError> {
        if !self.containers.contains_key(container) {
            return Err(DockerError::NotFound);
        }
        let n = self
            .networks
            .get_mut(network)
            .ok_or(DockerError::NotFound)?;
        let ip = if let Some(ip) = n.info.containers.get(container) {
            *ip
        } else {
            let host = u8::try_from(n.next_ip).map_err(|_| fail("fake subnet exhausted"))?;
            n.next_ip += 1;
            let ip = IpAddr::V4(Ipv4Addr::new(10, 210, n.subnet, host));
            n.info.containers.insert(container.into(), ip);
            ip
        };
        self.containers
            .get_mut(container)
            .ok_or(DockerError::NotFound)?
            .info
            .networks
            .insert(network.into(), ip);
        Ok(())
    }

    fn creation_gate(&mut self, spec: &ContainerSpec) -> Option<WaitGate> {
        let gate = self.gate.take()?;
        let workspace = spec.labels.get("harness.workspace");
        match gate {
            CreateGate::Pause {
                workspace: ws,
                created,
                release,
            } if workspace == Some(&ws) => Some(WaitGate::Pause { created, release }),
            CreateGate::Barrier {
                workspace: ws,
                barrier,
                remaining,
            } if workspace == Some(&ws) && remaining > 0 => {
                if remaining > 1 {
                    self.gate = Some(CreateGate::Barrier {
                        workspace: ws,
                        barrier: barrier.clone(),
                        remaining: remaining - 1,
                    });
                }
                Some(WaitGate::Barrier(barrier))
            }
            other => {
                self.gate = Some(other);
                None
            }
        }
    }

    fn helper(&mut self, spec: &ContainerSpec) -> Result<ExecOutput, DockerError> {
        let cmd = spec
            .cmd
            .as_ref()
            .ok_or_else(|| fail("helper has no command"))?;
        let script = cmd.get(1).ok_or_else(|| fail("helper has no script"))?;
        let mount = |target: &str| -> Result<&VolumeMount, DockerError> {
            spec.mounts
                .iter()
                .find(|m| m.target == target)
                .ok_or_else(|| fail("helper mount missing"))
        };
        let marker = || {
            cmd.get(3)
                .map(|s| format!("{s}\n").into_bytes())
                .ok_or_else(|| fail("helper marker missing"))
        };
        let completed = |files: &FileTree, path: &str| -> Result<bool, DockerError> {
            let token = cmd.get(4).ok_or_else(|| fail("helper token missing"))?;
            Ok(files.get(path).is_some_and(|bytes| {
                serde_json::from_slice::<serde_json::Value>(bytes)
                    .ok()
                    .is_some_and(|value| {
                        value.get("token").and_then(serde_json::Value::as_str)
                            == Some(token.as_str())
                    })
            }))
        };
        match script.as_str() {
            COPY_SCRIPT => {
                let ws = mount("/ws")?;
                let snap = mount("/snap")?;
                if !ws.read_only || snap.read_only {
                    return Err(fail("invalid copy mount access"));
                }
                if completed(
                    &self
                        .volumes
                        .get(&snap.volume)
                        .ok_or(DockerError::NotFound)?
                        .files,
                    "snapshot.json",
                )? {
                    return Ok(ExecOutput::default());
                }
                let files = self
                    .volumes
                    .get(&ws.volume)
                    .ok_or(DockerError::NotFound)?
                    .files
                    .clone();
                let dest = &mut self
                    .volumes
                    .get_mut(&snap.volume)
                    .ok_or(DockerError::NotFound)?
                    .files;
                dest.clear();
                for (path, bytes) in files {
                    if path != ".harness-workspace.json" {
                        dest.insert(format!("data/{path}"), bytes);
                    }
                }
                if self.helper_failure == Some(HelperFailure::CopyBeforeMarker) {
                    self.helper_failure = None;
                    return Ok(output(1, b"", b"injected copy interruption before marker"));
                }
                dest.insert("snapshot.json".into(), marker()?);
                Ok(ExecOutput::default())
            }
            RESTORE_SCRIPT => {
                let ws = mount("/ws")?;
                let snap = mount("/snap")?;
                if ws.read_only || !snap.read_only {
                    return Err(fail("invalid restore mount access"));
                }
                if completed(
                    &self
                        .volumes
                        .get(&ws.volume)
                        .ok_or(DockerError::NotFound)?
                        .files,
                    ".harness-workspace.json",
                )? {
                    return Ok(ExecOutput::default());
                }
                let files = self
                    .volumes
                    .get(&snap.volume)
                    .ok_or(DockerError::NotFound)?
                    .files
                    .clone();
                let dest = &mut self
                    .volumes
                    .get_mut(&ws.volume)
                    .ok_or(DockerError::NotFound)?
                    .files;
                dest.clear();
                for (path, bytes) in files {
                    if let Some(path) = path.strip_prefix("data/")
                        && path != ".harness-workspace.json"
                    {
                        dest.insert(path.into(), bytes);
                    }
                }
                if self.helper_failure == Some(HelperFailure::RestoreBeforeMarker) {
                    self.helper_failure = None;
                    return Ok(output(
                        1,
                        b"",
                        b"injected restore interruption before marker",
                    ));
                }
                dest.insert(".harness-workspace.json".into(), marker()?);
                Ok(ExecOutput::default())
            }
            READ_SNAPSHOT_SCRIPT | READ_WORKSPACE_SCRIPT => {
                let (target, path) = if script == READ_SNAPSHOT_SCRIPT {
                    ("/snap", "snapshot.json")
                } else {
                    ("/ws", ".harness-workspace.json")
                };
                let files = &self
                    .volumes
                    .get(&mount(target)?.volume)
                    .ok_or(DockerError::NotFound)?
                    .files;
                Ok(output(
                    0,
                    files.get(path).map(Vec::as_slice).unwrap_or_default(),
                    b"",
                ))
            }
            LIST_FILES_SCRIPT => {
                let root = cmd.get(3).ok_or_else(|| fail("listing root missing"))?;
                let files = &self
                    .volumes
                    .get(&mount(root)?.volume)
                    .ok_or(DockerError::NotFound)?
                    .files;
                Ok(output(0, &encode_file_listing(files), b""))
            }
            _ => Err(fail("unknown helper operation")),
        }
    }
}

#[async_trait::async_trait]
impl DockerOps for FakeDocker {
    async fn info(&self) -> Result<DaemonInfo, DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::Info);
        Ok(s.info.clone())
    }
    async fn image_id(&self, reference: &str) -> Result<Option<String>, DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::ImageId(reference.into()));
        Ok(s.images.get(reference).cloned())
    }
    async fn create_network(&self, spec: NetworkSpec) -> Result<(), DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::CreateNetwork(spec.clone()));
        if s.networks.contains_key(&spec.name) {
            return Err(DockerError::NameConflict);
        }
        let subnet =
            u8::try_from(s.next_subnet).map_err(|_| fail("fake network pool exhausted"))?;
        s.next_subnet += 1;
        let name = spec.name.clone();
        s.networks.insert(
            name,
            Network {
                subnet,
                next_ip: 1,
                info: NetworkInfo {
                    name: spec.name,
                    labels: spec.labels,
                    internal: spec.internal,
                    options: spec.options,
                    containers: BTreeMap::new(),
                },
            },
        );
        Ok(())
    }
    async fn inspect_network(&self, name: &str) -> Result<Option<NetworkInfo>, DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::InspectNetwork(name.into()));
        Ok(s.networks.get(name).map(|n| n.info.clone()))
    }
    async fn list_networks(&self, labels: &Labels) -> Result<Vec<NetworkInfo>, DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::ListNetworks(labels.clone()));
        Ok(s.networks
            .values()
            .filter(|n| matches(&n.info.labels, labels))
            .map(|n| n.info.clone())
            .collect())
    }
    async fn connect_network(
        &self,
        network: &str,
        container: &str,
        aliases: &[String],
        gw_priority: Option<i64>,
    ) -> Result<(), DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::ConnectNetwork {
            network: network.into(),
            container: container.into(),
            aliases: aliases.into(),
            gw_priority,
        });
        s.connect(network, container)
    }
    async fn disconnect_network(&self, network: &str, container: &str) -> Result<(), DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::DisconnectNetwork {
            network: network.into(),
            container: container.into(),
        });
        s.networks
            .get_mut(network)
            .ok_or(DockerError::NotFound)?
            .info
            .containers
            .remove(container);
        if let Some(c) = s.containers.get_mut(container) {
            c.info.networks.remove(network);
        }
        Ok(())
    }
    async fn remove_network(&self, name: &str) -> Result<(), DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::RemoveNetwork(name.into()));
        if !s
            .networks
            .get(name)
            .ok_or(DockerError::NotFound)?
            .info
            .containers
            .is_empty()
        {
            return Err(DockerError::InUse);
        }
        s.networks.remove(name);
        Ok(())
    }
    async fn create_volume(&self, name: &str, labels: &Labels) -> Result<(), DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::CreateVolume {
            name: name.into(),
            labels: labels.clone(),
        });
        s.volumes.entry(name.into()).or_insert_with(|| Volume {
            info: VolumeInfo {
                name: name.into(),
                labels: labels.clone(),
            },
            files: FileTree::new(),
        });
        Ok(())
    }
    async fn inspect_volume(&self, name: &str) -> Result<Option<VolumeInfo>, DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::InspectVolume(name.into()));
        Ok(s.volumes.get(name).map(|v| v.info.clone()))
    }
    async fn list_volumes(&self, labels: &Labels) -> Result<Vec<VolumeInfo>, DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::ListVolumes(labels.clone()));
        Ok(s.volumes
            .values()
            .filter(|v| matches(&v.info.labels, labels))
            .map(|v| v.info.clone())
            .collect())
    }
    async fn remove_volume(&self, name: &str) -> Result<(), DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::RemoveVolume(name.into()));
        if s.containers
            .values()
            .any(|c| c.spec.mounts.iter().any(|m| m.volume == name))
        {
            return Err(DockerError::InUse);
        }
        s.volumes.remove(name).ok_or(DockerError::NotFound)?;
        Ok(())
    }
    async fn create_container(&self, spec: ContainerSpec) -> Result<(), DockerError> {
        let pause = {
            let mut s = self.state.lock().await;
            if s.helper_create_gate.as_ref().is_some_and(|(script, _)| {
                spec.cmd.as_ref().and_then(|cmd| cmd.get(1)) == Some(script)
            }) {
                s.helper_create_gate.take().map(|(_, pause)| pause)
            } else {
                None
            }
        };
        if let Some(pause) = pause {
            pause.reached.notify_one();
            pause.release.notified().await;
        }
        let gate = {
            let mut s = self.state.lock().await;
            s.calls
                .push(DockerCall::CreateContainer(Box::new(spec.clone())));
            if s.containers.contains_key(&spec.name) {
                return Err(DockerError::NameConflict);
            }
            let image_id = s
                .images
                .get(&spec.image)
                .cloned()
                .or_else(|| s.known_images.get(&spec.image).cloned())
                .ok_or(DockerError::NotFound)?;
            for m in &spec.mounts {
                if !s.volumes.contains_key(&m.volume) {
                    return Err(DockerError::NotFound);
                }
            }
            if let NetworkAttachment::Named(net) = &spec.network
                && !s.networks.contains_key(net)
            {
                return Err(DockerError::NotFound);
            }
            let created_at = s.info.system_time.parse().ok();
            s.containers.insert(
                spec.name.clone(),
                Container::new(spec.clone(), image_id, created_at),
            );
            if let NetworkAttachment::Named(net) = &spec.network {
                s.connect(net, &spec.name)?;
            }
            s.creation_gate(&spec)
        };
        match gate {
            Some(WaitGate::Pause { created, release }) => {
                created.notify_one();
                release.notified().await;
            }
            Some(WaitGate::Barrier(barrier)) => {
                barrier.wait().await;
            }
            None => {}
        }
        Ok(())
    }
    async fn inspect_container(&self, name: &str) -> Result<Option<ContainerInfo>, DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::InspectContainer(name.into()));
        Ok(s.containers.get(name).map(|c| c.info.clone()))
    }
    async fn list_containers(&self, labels: &Labels) -> Result<Vec<ContainerInfo>, DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::ListContainers(labels.clone()));
        Ok(s.containers
            .values()
            .filter(|c| matches(&c.info.labels, labels))
            .map(|c| c.info.clone())
            .collect())
    }
    async fn start_container(&self, name: &str) -> Result<(), DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::StartContainer(name.into()));
        let spec = {
            let c = s.containers.get_mut(name).ok_or(DockerError::NotFound)?;
            c.info.running = true;
            c.info.exit_code = None;
            c.spec.clone()
        };
        for mount in &spec.mounts {
            let running = s
                .containers
                .values()
                .filter(|c| {
                    c.info.running && c.spec.mounts.iter().any(|m| m.volume == mount.volume)
                })
                .count();
            let high = s.max_mounts.entry(mount.volume.clone()).or_default();
            *high = (*high).max(running);
        }
        if spec.labels.get("harness.kind").map(String::as_str) == Some("helper") {
            let result = s
                .helper(&spec)
                .unwrap_or_else(|_| output(1, b"", b"fake helper failed"));
            let c = s.containers.get_mut(name).ok_or(DockerError::NotFound)?;
            c.info.running = false;
            c.info.exit_code = Some(result.exit_code);
            c.output = result;
            s.helper_started.notify_one();
        }
        Ok(())
    }
    async fn stop_container(&self, name: &str, timeout_secs: u32) -> Result<(), DockerError> {
        let next = {
            let mut s = self.state.lock().await;
            s.calls.push(DockerCall::StopContainer {
                name: name.into(),
                timeout_secs,
            });
            s.stop.take()
        };
        match next {
            Some(NextStop::Refused) => return Err(fail("injected stop failure")),
            Some(NextStop::Lost) => {
                return Err(DockerError::Unanswered("injected lost connection".into()));
            }
            Some(NextStop::Held(held)) => {
                held.reached.notify_one();
                held.release.notified().await;
            }
            None => {}
        }
        let mut s = self.state.lock().await;
        let c = s.containers.get_mut(name).ok_or(DockerError::NotFound)?;
        c.info.running = false;
        c.info.exit_code = Some(0);
        c.tmpfs.clear();
        s.exec_peers.remove(name);
        Ok(())
    }
    async fn remove_container(&self, name: &str, force: bool) -> Result<(), DockerError> {
        let held = {
            let mut s = self.state.lock().await;
            s.calls.push(DockerCall::RemoveContainer {
                name: name.into(),
                force,
            });
            s.held_remove.take()
        };
        if let Some(held) = held {
            held.reached.notify_one();
            held.release.notified().await;
        }
        let mut s = self.state.lock().await;
        let c = s.containers.get(name).ok_or(DockerError::NotFound)?;
        if c.info.running && !force {
            return Err(DockerError::InUse);
        }
        if s.keep_helpers && c.info.labels.get("harness.kind").map(String::as_str) == Some("helper")
        {
            return Err(fail("injected remove failure"));
        }
        s.containers.remove(name);
        s.removed.notify_waiters();
        s.exec_peers.remove(name);
        for net in s.networks.values_mut() {
            net.info.containers.remove(name);
        }
        Ok(())
    }
    async fn wait_container(&self, name: &str) -> Result<i64, DockerError> {
        let removed = {
            let mut s = self.state.lock().await;
            s.calls.push(DockerCall::WaitContainer(name.into()));
            s.removed.clone()
        };
        loop {
            let gone = removed.notified();
            {
                let s = self.state.lock().await;
                let c = s.containers.get(name).ok_or(DockerError::NotFound)?;
                let helper =
                    c.info.labels.get("harness.kind").map(String::as_str) == Some("helper");
                if !(s.hang_helper_wait && helper) {
                    return c
                        .info
                        .exit_code
                        .ok_or_else(|| fail("container has not exited"));
                }
            }
            gone.await;
        }
    }
    async fn container_output(&self, name: &str) -> Result<(Vec<u8>, Vec<u8>), DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::ContainerOutput(name.into()));
        let out = &s.containers.get(name).ok_or(DockerError::NotFound)?.output;
        Ok((out.stdout.clone(), out.stderr.clone()))
    }
    async fn exec(
        &self,
        name: &str,
        op: &GuestOp,
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput, DockerError> {
        let mut s = self.state.lock().await;
        s.calls.push(DockerCall::Exec {
            container: name.into(),
            op: op.clone(),
            stdin: stdin.map(|b| RecordedStdin(b.into())),
        });
        let c = s.containers.get(name).ok_or(DockerError::NotFound)?;
        if !c.info.running {
            return Err(fail("container is stopped"));
        }
        if s.exec_failure
            .as_ref()
            .is_some_and(|(expected, _)| expected == op)
        {
            let (_, stderr) = s
                .exec_failure
                .take()
                .ok_or_else(|| fail("missing exec failure"))?;
            return Ok(output(1, b"", &stderr));
        }
        match op {
            GuestOp::Relay => Err(fail("relay requires streaming exec")),
            GuestOp::WaitReady { .. } => {
                Ok(s.ready_outputs.pop_front().unwrap_or_else(|| match s.boot {
                    BootBehavior::Running => output(0, b"running\n", b""),
                    BootBehavior::Degraded(_) => output(1, b"degraded\n", b""),
                    BootBehavior::Timeout => output(124, b"starting\n", b""),
                    BootBehavior::BusNotReady => output(
                        1,
                        b"",
                        b"Failed to connect to bus: No such file or directory\n",
                    ),
                }))
            }
            GuestOp::FailedUnits => {
                let units = match &s.boot {
                    BootBehavior::Degraded(units) => units.join("\n"),
                    _ => String::new(),
                };
                Ok(output(0, units.as_bytes(), b""))
            }
            GuestOp::ApplyEnvironment => {
                if serde_json::from_slice::<serde_json::Value>(stdin.unwrap_or_default()).is_err() {
                    return Ok(output(1, b"", b"invalid environment document"));
                }
                Ok(ExecOutput::default())
            }
            GuestOp::RestartDocker => Ok(ExecOutput::default()),
            GuestOp::IsAttached => Ok(output(
                if c.tmpfs.contains_key("/run/wrapt/.sandbox-attached")
                    || c.tmpfs.contains_key("/run/workplace/.sandbox-attached")
                {
                    0
                } else {
                    1
                },
                b"",
                b"",
            )),
            GuestOp::MarkAttached => {
                if !s.runtime_tmpfs {
                    return Ok(output(3, b"", b"runtime path is not on tmpfs"));
                }
                s.containers
                    .get_mut(name)
                    .ok_or(DockerError::NotFound)?
                    .tmpfs
                    .insert("/run/wrapt/.sandbox-attached".into(), vec![]);
                Ok(ExecOutput::default())
            }
            GuestOp::PutFile { path, .. } => {
                if !s.runtime_tmpfs {
                    return Ok(output(3, b"", b"runtime path is not on tmpfs"));
                }
                if path.parse::<crate::provider::RuntimePath>().is_err() {
                    return Err(fail("invalid runtime path"));
                }
                s.containers
                    .get_mut(name)
                    .ok_or(DockerError::NotFound)?
                    .tmpfs
                    .insert(path.clone(), stdin.unwrap_or_default().into());
                Ok(ExecOutput::default())
            }
            GuestOp::RemoveFiles { paths } => {
                let c = s.containers.get_mut(name).ok_or(DockerError::NotFound)?;
                for path in paths {
                    c.tmpfs.remove(path);
                }
                Ok(ExecOutput::default())
            }
            GuestOp::ReadFile { path } => {
                let bytes = if let Some(rel) = path.strip_prefix("/data/") {
                    if !valid_rel(rel) {
                        return Err(fail("invalid data probe path"));
                    }
                    let mount = c
                        .spec
                        .mounts
                        .iter()
                        .find(|m| m.target == "/data")
                        .ok_or_else(|| fail("data mount missing"))?;
                    s.volumes
                        .get(&mount.volume)
                        .ok_or(DockerError::NotFound)?
                        .files
                        .get(rel)
                } else {
                    c.tmpfs.get(path)
                };
                Ok(match bytes {
                    Some(bytes) => output(0, bytes, b""),
                    None => output(1, b"", b"file not found"),
                })
            }
            GuestOp::WriteDataFile { rel } => {
                if !valid_rel(rel) {
                    return Err(fail("invalid data probe path"));
                }
                let mount = c
                    .spec
                    .mounts
                    .iter()
                    .find(|m| m.target == "/data")
                    .ok_or_else(|| fail("data mount missing"))?;
                if mount.read_only {
                    return Err(fail("read-only data mount"));
                }
                let volume = mount.volume.clone();
                s.volumes
                    .get_mut(&volume)
                    .ok_or(DockerError::NotFound)?
                    .files
                    .insert(rel.clone(), stdin.unwrap_or_default().into());
                Ok(ExecOutput::default())
            }
        }
    }

    async fn exec_stream(&self, container: &str, op: &GuestOp) -> Result<ExecStream, DockerError> {
        let mut state = self.state.lock().await;
        state.calls.push(DockerCall::ExecStream {
            container: container.into(),
            op: op.clone(),
            user: RuntimeOwner::Root,
        });
        let c = state
            .containers
            .get(container)
            .ok_or(DockerError::NotFound)?;
        if !c.info.running {
            return Err(fail("container is stopped"));
        }
        state
            .exec_peers
            .get_mut(container)
            .and_then(VecDeque::pop_front)
            .ok_or_else(|| fail("no scripted streaming exec peer"))
    }
}

/// Models tooling that adds an unrelated label to every created resource.
#[derive(Clone, Default)]
pub struct ExtraLabelDocker {
    pub docker: FakeDocker,
}

impl ExtraLabelDocker {
    fn labels(&self, labels: &Labels) -> Labels {
        let mut labels = labels.clone();
        labels.insert("harness.test-run".into(), "offline-extra-labels".into());
        labels
    }
}

#[async_trait::async_trait]
impl DockerOps for ExtraLabelDocker {
    async fn info(&self) -> Result<DaemonInfo, DockerError> {
        self.docker.info().await
    }
    async fn image_id(&self, reference: &str) -> Result<Option<String>, DockerError> {
        self.docker.image_id(reference).await
    }
    async fn create_network(&self, mut spec: NetworkSpec) -> Result<(), DockerError> {
        spec.labels = self.labels(&spec.labels);
        self.docker.create_network(spec).await
    }
    async fn inspect_network(&self, name: &str) -> Result<Option<NetworkInfo>, DockerError> {
        self.docker.inspect_network(name).await
    }
    async fn list_networks(&self, labels: &Labels) -> Result<Vec<NetworkInfo>, DockerError> {
        self.docker.list_networks(&self.labels(labels)).await
    }
    async fn connect_network(
        &self,
        network: &str,
        container: &str,
        aliases: &[String],
        gw_priority: Option<i64>,
    ) -> Result<(), DockerError> {
        self.docker
            .connect_network(network, container, aliases, gw_priority)
            .await
    }
    async fn disconnect_network(&self, network: &str, container: &str) -> Result<(), DockerError> {
        self.docker.disconnect_network(network, container).await
    }
    async fn remove_network(&self, name: &str) -> Result<(), DockerError> {
        self.docker.remove_network(name).await
    }
    async fn create_volume(&self, name: &str, labels: &Labels) -> Result<(), DockerError> {
        self.docker.create_volume(name, &self.labels(labels)).await
    }
    async fn inspect_volume(&self, name: &str) -> Result<Option<VolumeInfo>, DockerError> {
        self.docker.inspect_volume(name).await
    }
    async fn list_volumes(&self, labels: &Labels) -> Result<Vec<VolumeInfo>, DockerError> {
        self.docker.list_volumes(&self.labels(labels)).await
    }
    async fn remove_volume(&self, name: &str) -> Result<(), DockerError> {
        self.docker.remove_volume(name).await
    }
    async fn create_container(&self, mut spec: ContainerSpec) -> Result<(), DockerError> {
        spec.labels = self.labels(&spec.labels);
        self.docker.create_container(spec).await
    }
    async fn inspect_container(&self, name: &str) -> Result<Option<ContainerInfo>, DockerError> {
        self.docker.inspect_container(name).await
    }
    async fn list_containers(&self, labels: &Labels) -> Result<Vec<ContainerInfo>, DockerError> {
        self.docker.list_containers(&self.labels(labels)).await
    }
    async fn start_container(&self, name: &str) -> Result<(), DockerError> {
        self.docker.start_container(name).await
    }
    async fn stop_container(&self, name: &str, timeout_secs: u32) -> Result<(), DockerError> {
        self.docker.stop_container(name, timeout_secs).await
    }
    async fn remove_container(&self, name: &str, force: bool) -> Result<(), DockerError> {
        self.docker.remove_container(name, force).await
    }
    async fn wait_container(&self, name: &str) -> Result<i64, DockerError> {
        self.docker.wait_container(name).await
    }
    async fn container_output(&self, name: &str) -> Result<(Vec<u8>, Vec<u8>), DockerError> {
        self.docker.container_output(name).await
    }
    async fn exec(
        &self,
        container: &str,
        op: &GuestOp,
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput, DockerError> {
        self.docker.exec(container, op, stdin).await
    }

    async fn exec_stream(&self, container: &str, op: &GuestOp) -> Result<ExecStream, DockerError> {
        self.docker.exec_stream(container, op).await
    }
}

pub fn encode_file_listing(files: &FileTree) -> Vec<u8> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = vec![];
    for (path, bytes) in files {
        out.extend_from_slice(path.as_bytes());
        out.push(0);
        for byte in bytes {
            out.push(HEX[usize::from(byte >> 4)]);
            out.push(HEX[usize::from(byte & 15)]);
        }
        out.push(0);
    }
    out
}

pub fn decode_file_listing(bytes: &[u8]) -> Result<FileTree, SandboxError> {
    let invalid = || SandboxError::Backend("invalid file listing encoding".into());
    if !bytes.is_empty() && bytes.last() != Some(&0) {
        return Err(invalid());
    }
    let mut parts = bytes.split(|b| *b == 0);
    let mut files = FileTree::new();
    while let Some(path) = parts.next() {
        if path.is_empty() {
            if parts.next().is_none() {
                break;
            }
            return Err(invalid());
        }
        let hex = parts.next().ok_or_else(invalid)?;
        if hex.len() % 2 != 0 {
            return Err(invalid());
        }
        let mut decoded = Vec::with_capacity(hex.len() / 2);
        for pair in hex.as_chunks::<2>().0 {
            let digit = |b: u8| {
                char::from(b)
                    .to_digit(16)
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(invalid)
            };
            decoded.push((digit(pair[0])? << 4) | digit(pair[1])?);
        }
        files.insert(
            std::str::from_utf8(path).map_err(|_| invalid())?.into(),
            decoded,
        );
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::local::spec;

    #[test]
    fn binary_file_listing_round_trips_and_rejects_malformed_records() {
        let files = FileTree::from([
            ("a b\nc".into(), vec![0, 1, 255, b'\n']),
            ("empty".into(), vec![]),
        ]);
        assert_eq!(
            decode_file_listing(&encode_file_listing(&files)).unwrap(),
            files
        );
        assert!(decode_file_listing(b"file\0aa").is_err());
        assert!(decode_file_listing(b"file\0g0\0").is_err());
        assert!(decode_file_listing(b"file\0a\0").is_err());
    }

    #[tokio::test]
    async fn docker_allows_shared_mounts_but_holds_references_in_all_states() {
        let d = FakeDocker::default();
        d.create_volume("fixture", &Labels::new()).await.unwrap();
        d.set_volume_file("fixture", "binary\nfile", &[0, 255])
            .await
            .unwrap();
        let mount = VolumeMount {
            volume: "fixture".into(),
            target: "/ws".into(),
            read_only: true,
        };
        let mut first = spec::helper_container(
            "first".into(),
            "sha256:stable-v1".into(),
            &HelperOp::ListFiles { root: "/ws".into() },
            vec![mount],
        );
        d.create_container(first.clone()).await.unwrap();
        assert_eq!(
            d.create_container(first.clone()).await,
            Err(DockerError::NameConflict)
        );
        first.name = "second".into();
        d.create_container(first).await.unwrap();
        assert_eq!(d.list_containers(&Labels::new()).await.unwrap().len(), 4);
        assert_eq!(d.remove_volume("fixture").await, Err(DockerError::InUse));
        d.start_container("first").await.unwrap();
        assert_eq!(d.wait_container("first").await.unwrap(), 0);
        let (bytes, _) = d.container_output("first").await.unwrap();
        assert_eq!(
            decode_file_listing(&bytes).unwrap(),
            d.volume_files("fixture").await.unwrap()
        );
        d.create_network(spec::network("network".into(), Labels::new()))
            .await
            .unwrap();
        d.connect_network("network", "wrapt-egress", &[], None)
            .await
            .unwrap();
        assert_eq!(d.remove_network("network").await, Err(DockerError::InUse));
        d.disconnect_network("network", "wrapt-egress")
            .await
            .unwrap();
        d.remove_network("network").await.unwrap();
        for name in ["first", "second"] {
            d.remove_container(name, false).await.unwrap();
        }
        d.remove_volume("fixture").await.unwrap();
    }
}
