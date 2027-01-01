//! The development-only provider for the isolated threads VM.
pub mod bollard;
pub mod config;
pub mod docker;
pub mod environment;
pub mod guest;
pub mod recorded;
pub mod spec;
pub use bollard::BollardDocker;
pub use config::LocalConfig;
pub use recorded::RecordedDocker;

use crate::{GuestLink, GuestSession, fence::EpochCell, provider::*};
use config::PlaneRole;
use docker::*;
use guest::{GuestOp, HelperOp};
use secrecy::ExposeSecret;
use std::{
    collections::{HashMap, hash_map::RandomState},
    hash::BuildHasher,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Mutex as AsyncMutex, OwnedMutexGuard},
    time::{Instant, sleep_until, timeout_at},
};

static CLAIM_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());
static HELPER_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A helper run is cut here, inside the backend, so its container is removed before the
/// provider-wide [`crate::runner::MAX_OPERATION`] drops the call.
const HELPER_DEADLINE: Duration = Duration::from_secs(900);

/// Removes the helper container if the call is dropped (cancelled) before it cleaned up.
struct HelperGuard<D: DockerOps + 'static> {
    docker: Arc<D>,
    name: String,
    armed: bool,
}
impl<D: DockerOps + 'static> Drop for HelperGuard<D> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let (docker, name) = (self.docker.clone(), std::mem::take(&mut self.name));
            runtime.spawn(async move {
                let _ = docker.remove_container(&name, true).await;
            });
        }
    }
}

/// One control-plane instance. Persistent lifecycle state lives only in Docker.
/// The workspace locks serialize this instance; Docker's create/check protocol
/// provides exclusion against other instances and processes.
pub struct LocalProvider<D: DockerOps> {
    config: LocalConfig,
    docker: Arc<D>,
    caps: Limits,
    workspace_locks: Mutex<HashMap<WorkspaceId, Arc<AsyncMutex<()>>>>,
    /// The lease epoch stamped on what this instance creates and checked before it mutates.
    epoch: EpochCell,
}

impl<D: DockerOps + 'static> LocalProvider<D> {
    pub async fn connect(config: LocalConfig, docker: D) -> Result<Self, SandboxError> {
        let info = docker.info().await?;
        if !info.labels.iter().any(|l| l == "harness.threads-vm=true")
            || info.operating_system.contains("Docker Desktop")
        {
            return Err(SandboxError::NotThreadsVm(
                "requires harness.threads-vm=true on a non-Desktop daemon".into(),
            ));
        }
        if config.sysbox && !info.runtimes.iter().any(|r| r == spec::SYSBOX_RUNTIME) {
            return Err(SandboxError::NotThreadsVm(
                "a sysbox profile needs the sysbox-runc runtime installed on the Docker daemon"
                    .into(),
            ));
        }
        if info.ncpu == 0 || config.thread_cpu_cap == Some(0) || config.max_running == 0 {
            return Err(SandboxError::InvalidRequest(
                "CPU and capacity must be positive".into(),
            ));
        }
        if config.thread_memory_cap_mib < 1024 {
            return Err(SandboxError::InvalidRequest(
                "thread_memory_cap_mib requires a supported minimum of 1 GiB (1024 MiB)".into(),
            ));
        }
        let _: Zone = config.zone.parse()?;
        let caps = Limits {
            cpus: config.thread_cpu_cap.unwrap_or(info.ncpu).min(info.ncpu),
            memory_mib: config.thread_memory_cap_mib.min(
                (info.mem_total_bytes / (1024 * 1024))
                    .saturating_sub(1024)
                    .max(1024),
            ),
        };
        Ok(Self {
            config,
            docker: Arc::new(docker),
            caps,
            workspace_locks: Mutex::new(HashMap::new()),
            epoch: EpochCell::new(),
        })
    }

    /// Fences this instance by the lease epoch `epoch` holds (OS4b): new resources are stamped
    /// with it and a resource stamped with a higher one is not mutated.
    #[must_use]
    pub fn with_epoch(mut self, epoch: EpochCell) -> Self {
        self.epoch = epoch;
        self
    }

    async fn workspace_lock(&self, ws: &WorkspaceId) -> Result<OwnedMutexGuard<()>, SandboxError> {
        let lock = self
            .workspace_locks
            .lock()
            .map_err(|_| SandboxError::Backend("workspace lock poisoned".into()))?
            .entry(ws.clone())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone();
        Ok(lock.lock_owned().await)
    }

    fn limits(&self, size: Size) -> Limits {
        Limits {
            cpus: size.vcpu().min(self.caps.cpus),
            memory_mib: (u64::from(size.memory_gib()) * 1024).min(self.caps.memory_mib),
        }
    }

    fn network_name(id: &MachineId) -> String {
        format!(
            "harness-net-{}",
            id.as_str().strip_prefix("harness-m-").unwrap_or_default()
        )
    }

    async fn machine_network(&self, id: &MachineId) -> Result<NetworkInfo, SandboxError> {
        self.docker
            .inspect_network(&Self::network_name(id))
            .await?
            .filter(|n| Self::kind(&n.labels, "machine"))
            .ok_or_else(|| Self::not_found("machine", id.as_str()))
    }

    fn not_found(kind: &'static str, id: &str) -> SandboxError {
        SandboxError::NotFound {
            kind,
            id: id.into(),
        }
    }
    fn kind(labels: &Labels, kind: &str) -> bool {
        labels.get("harness.managed").map(String::as_str) == Some("true")
            && labels.get("harness.kind").map(String::as_str) == Some(kind)
    }

    fn labels_match(actual: &Labels, expected: &Labels) -> bool {
        expected.iter().all(|(key, value)| actual.get(key) == Some(value))
            // The provider's optional thread label must also match its absence.
            && actual.get("harness.thread") == expected.get("harness.thread")
    }

    async fn volume(&self, name: &str, kind: &'static str) -> Result<VolumeInfo, SandboxError> {
        self.docker
            .inspect_volume(name)
            .await?
            .filter(|v| Self::kind(&v.labels, kind))
            .ok_or_else(|| Self::not_found(kind, name))
    }

    async fn image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError> {
        let reference = format!("{}:{channel}", self.config.image_repository);
        let id = self.docker.image_id(&reference).await?.ok_or_else(|| {
            SandboxError::ImageMissing(format!("{reference}; run dev/threads-vm.sh build-image"))
        })?;
        Ok(ImageRef { reference, id })
    }

    async fn helper_image(&self) -> Result<String, SandboxError> {
        for channel in [ImageChannel::Stable, ImageChannel::Canary] {
            if let Some(id) = self
                .docker
                .image_id(&format!("{}:{channel}", self.config.image_repository))
                .await?
            {
                return Ok(id);
            }
        }
        Err(SandboxError::ImageMissing(format!(
            "{}:stable or :canary; run dev/threads-vm.sh build-image",
            self.config.image_repository
        )))
    }

    async fn ensure_plane(&self, network: &str) -> Result<(), SandboxError> {
        for plane in &self.config.plane {
            let info = self
                .docker
                .inspect_container(&plane.name)
                .await?
                .filter(|c| c.running)
                .ok_or_else(|| SandboxError::PlaneUnavailable(plane.name.clone()))?;
            if !info.networks.contains_key(network) {
                let aliases = plane
                    .aliases
                    .iter()
                    .map(|a| format!("{a}.{}", self.config.domain))
                    .collect::<Vec<_>>();
                self.docker
                    // Thread networks are ordinary NAT bridges: a plane container must keep
                    // its default route on harness-plane-out (started with gw-priority 10).
                    .connect_network(network, &plane.name, &aliases, Some(-1))
                    .await
                    .map_err(|_| SandboxError::PlaneUnavailable(plane.name.clone()))?;
            }
        }
        Ok(())
    }

    async fn remove_machine_network(&self, name: &str) -> Result<(), SandboxError> {
        let Some(network) = self.docker.inspect_network(name).await? else {
            return Ok(());
        };
        // Use actual membership: even a plane removed from configuration must be
        // disconnected when recovering an older machine after a restart.
        for container in network.containers.keys() {
            match self.docker.disconnect_network(name, container).await {
                Ok(()) | Err(DockerError::NotFound) => {}
                Err(e) => return Err(e.into()),
            }
        }
        match self.docker.remove_network(name).await {
            Ok(()) | Err(DockerError::NotFound) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    async fn references(&self, key: &str, name: &str) -> Result<Vec<ContainerInfo>, SandboxError> {
        let containers = self
            .docker
            .list_containers(&[(format!("harness.{key}"), name.into())].into())
            .await?;
        let mut now = None;
        let mut references = Vec::with_capacity(containers.len());
        for container in containers {
            if Self::kind(&container.labels, "helper")
                && !container.running
                && let Some(created) = container.created_at
            {
                let daemon_time = match now {
                    Some(time) => time,
                    None => {
                        let time = self
                            .docker
                            .info()
                            .await?
                            .system_time
                            .parse::<jiff::Timestamp>()
                            .map_err(|_| {
                                SandboxError::Backend("Docker info has no valid system time".into())
                            })?;
                        now = Some(time);
                        time
                    }
                };
                if daemon_time.as_nanosecond() - created.as_nanosecond() > 60_000_000_000 {
                    match self.docker.remove_container(&container.name, true).await {
                        Ok(()) | Err(DockerError::NotFound) => continue,
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            references.push(container);
        }
        Ok(references)
    }

    fn reference_error(containers: &[ContainerInfo]) -> Option<SandboxError> {
        if containers.iter().any(|c| Self::kind(&c.labels, "machine")) {
            Some(SandboxError::Conflict(
                "workspace is referenced by a machine".into(),
            ))
        } else if !containers.is_empty() {
            Some(SandboxError::Busy(
                "volume is referenced by a helper".into(),
            ))
        } else {
            None
        }
    }

    async fn check_exclusive(&self, ws: &str, own: &str) -> Result<(), SandboxError> {
        let others = self
            .references("workspace", ws)
            .await?
            .into_iter()
            .filter(|c| c.name != own)
            .collect::<Vec<_>>();
        match Self::reference_error(&others) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Run-and-remove is shared by marker reads and copies, including all error paths.
    async fn helper(
        &self,
        op: HelperOp,
        mounts: Vec<VolumeMount>,
    ) -> Result<ExecOutput, SandboxError> {
        let sequence = HELPER_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let nonce = RandomState::new().hash_one(sequence);
        let name = format!("wrapt-helper-{}-{nonce:x}-{sequence}", std::process::id(),);
        let image = self.helper_image().await?;
        let workspace = mounts
            .iter()
            .find(|m| m.target == "/ws")
            .map(|m| m.volume.clone());
        self.docker
            .create_container(spec::helper_container(name.clone(), image, &op, mounts))
            .await?;
        let mut guard = HelperGuard {
            docker: self.docker.clone(),
            name: name.clone(),
            armed: true,
        };
        let run = async {
            if let Some(ws) = &workspace {
                self.check_exclusive(ws, &name).await?;
            }
            self.docker.start_container(&name).await?;
            let exit_code = self.docker.wait_container(&name).await?;
            let (stdout, stderr) = self.docker.container_output(&name).await?;
            if exit_code != 0 {
                return Err(SandboxError::Backend(format!(
                    "volume helper exited {exit_code}: {}",
                    String::from_utf8_lossy(&stderr)
                )));
            }
            Ok(ExecOutput {
                exit_code,
                stdout,
                stderr,
            })
        };
        let result = tokio::time::timeout(HELPER_DEADLINE, run)
            .await
            .unwrap_or_else(|_| {
                Err(SandboxError::Timeout(
                    "a volume helper exceeded its deadline and was removed".into(),
                ))
            });
        guard.armed = false;
        let cleanup = match self.docker.remove_container(&name, true).await {
            Ok(()) | Err(DockerError::NotFound) => Ok(()),
            Err(e) => Err(SandboxError::from(e)),
        };
        match result {
            Err(e) => {
                let _ = cleanup;
                Err(e)
            }
            Ok(out) => {
                cleanup?;
                Ok(out)
            }
        }
    }

    fn mount(volume: &str, target: &str, read_only: bool) -> VolumeMount {
        VolumeMount {
            volume: volume.into(),
            target: target.into(),
            read_only,
        }
    }

    async fn snapshot_complete(&self, volume: &VolumeInfo) -> Result<bool, SandboxError> {
        let output = self
            .helper(
                HelperOp::ReadSnapshotMarker,
                vec![Self::mount(&volume.name, "/snap", true)],
            )
            .await?;
        Ok(Self::marker_matches(
            &output.stdout,
            spec::label(&volume.labels, "token")?,
        ))
    }

    fn marker_matches(bytes: &[u8], token: &str) -> bool {
        serde_json::from_slice::<serde_json::Value>(bytes)
            .ok()
            .and_then(|v| {
                v.get("token")
                    .and_then(serde_json::Value::as_str)
                    .map(|t| t == token)
            })
            .unwrap_or(false)
    }

    async fn boot(&self, name: &str, network: &str) -> Result<(), SandboxError> {
        let deadline =
            Instant::now() + Duration::from_secs(u64::from(self.config.ready_timeout_secs));
        let timed_out = || SandboxError::Timeout("waiting for systemd readiness".into());
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(timed_out());
            }
            // Round up for the guest's whole-second timeout; the Tokio deadline
            // still bounds the entire readiness operation, including this exec.
            let timeout_secs =
                u32::try_from(remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0))
                    .unwrap_or(u32::MAX)
                    .max(1);
            let ready = timeout_at(
                deadline,
                self.docker
                    .exec(name, &GuestOp::WaitReady { timeout_secs }, None),
            )
            .await
            .map_err(|_| timed_out())??;
            if Instant::now() >= deadline {
                return Err(timed_out());
            }
            match String::from_utf8_lossy(&ready.stdout).trim() {
                "running" if ready.exit_code == 0 => break,
                "degraded" => {
                    let failed = self.docker.exec(name, &GuestOp::FailedUnits, None).await?;
                    return Err(SandboxError::Boot {
                        failed_units: String::from_utf8_lossy(&failed.stdout)
                            .lines()
                            .map(String::from)
                            .collect(),
                    });
                }
                // PID 1 can be running before systemd has created its bus.
                "" | "offline" => {
                    sleep_until((Instant::now() + Duration::from_millis(250)).min(deadline)).await;
                }
                _ => return Err(timed_out()),
            }
        }
        let net = self
            .docker
            .inspect_network(network)
            .await?
            .ok_or_else(|| Self::not_found("network", network))?;
        let mirror = self
            .config
            .plane
            .iter()
            .any(|p| p.role == PlaneRole::Mirror && net.containers.contains_key(&p.name));
        let doc = serde_json::to_vec(&environment::document(&self.config, mirror))
            .map_err(|_| SandboxError::Backend("environment serialization failed".into()))?;
        // No environment values or daemon error payloads escape this boundary.
        let output = self
            .docker
            .exec(name, &GuestOp::ApplyEnvironment, Some(&doc))
            .await
            .map_err(|_| SandboxError::Backend("applying sandbox environment failed".into()))?;
        if output.exit_code != 0 {
            return Err(SandboxError::Backend(
                "applying sandbox environment failed".into(),
            ));
        }
        for op in [GuestOp::RestartDocker, GuestOp::MarkAttached] {
            if self.docker.exec(name, &op, None).await?.exit_code != 0 {
                return Err(SandboxError::Backend(
                    "finalizing sandbox attach failed".into(),
                ));
            }
        }
        Ok(())
    }

    fn attached_workspace(container: &ContainerInfo) -> Result<WorkspaceId, SandboxError> {
        let ws: WorkspaceId = spec::label(&container.labels, "workspace")?.parse()?;
        if !container
            .mounts
            .iter()
            .any(|(volume, target, ro)| volume == ws.as_str() && target == "/data" && !ro)
        {
            return Err(SandboxError::Conflict(
                "machine workspace mount differs from its labels".into(),
            ));
        }
        Ok(ws)
    }

    async fn running_container(&self, m: &Machine) -> Result<ContainerInfo, SandboxError> {
        self.machine_network(&m.id).await?;
        self.docker
            .inspect_container(m.id.as_str())
            .await?
            .filter(|c| c.running)
            .ok_or_else(|| SandboxError::Conflict("machine is not running".into()))
    }

    async fn delete_volume(&self, name: &str, label: &str) -> Result<(), SandboxError> {
        if let Some(volume) = self.docker.inspect_volume(name).await? {
            self.epoch.check(&volume.labels)?;
        }
        let refs = self.references(label, name).await?;
        if let Some(e) = Self::reference_error(&refs) {
            return Err(e);
        }
        match self.docker.remove_volume(name).await {
            Ok(()) | Err(DockerError::NotFound) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[async_trait::async_trait]
impl<D: DockerOps + 'static> GuestLink for LocalProvider<D> {
    async fn open(&self, machine: &Machine) -> Result<GuestSession, SandboxError> {
        let container = self.running_container(machine).await?;
        let exec = self
            .docker
            .exec_stream(&container.name, &GuestOp::Relay)
            .await?;
        Ok(crate::guest_link::session_from_exec(exec))
    }
}

#[async_trait::async_trait]
impl<D: DockerOps + 'static> SandboxProvider for LocalProvider<D> {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            provider: "local".into(),
            zones: vec![self.config.zone.parse().unwrap_or_else(|_| Zone::local())],
            sizes: Size::ALL.into(),
            max_limits: self.caps,
            max_running: Some(self.config.max_running),
            memory_suspend: false,
            workspace_quota: false,
            snapshots: true,
            runtime_files: true,
            // A privileged container in a dedicated VM (Lima or a remote host): ADR-0117
            // section 3. `reachability` stays `lan`; the remote profile's `forwarded` comes
            // with runner profiles.
            isolation: if self.config.sysbox {
                Isolation::Userns
            } else {
                Isolation::Vm
            },
            persistence: Persistence::Volume,
            snapshot_kind: SnapshotKind::Copy,
            docker_in_thread: if self.config.sysbox {
                DockerInThread::Unprivileged
            } else {
                DockerInThread::PrivilegedVm
            },
            console: ConsoleKind::Tunnel,
            egress: EgressKind::HostGuard,
            reachability: Reachability::Lan,
            guest_transport: GuestTransport::Exec,
            secrets: SecretsKind::Tmpfs,
            image: ImageKind::Oci,
            max_session_hours: None,
        }
    }

    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        let _claim = CLAIM_LOCK.lock().await;
        let name = format!("harness-net-{}", req.token);
        let zone: Zone = self.config.zone.parse()?;
        if let Some(network) = self.docker.inspect_network(&name).await? {
            let m = spec::machine(&network)
                .map_err(|_| SandboxError::Conflict("claim name has incompatible labels".into()))?;
            if !Self::labels_match(
                &network.labels,
                &spec::machine_labels(req, &zone, &m.image, m.limits),
            ) {
                return Err(SandboxError::Conflict(
                    "claim token has different arguments".into(),
                ));
            }
            return Ok(m);
        }
        if req.zone.as_ref().is_some_and(|z| z != &zone) {
            return Err(SandboxError::InvalidRequest(
                "unsupported local zone".into(),
            ));
        }
        let count = self
            .docker
            .list_networks(&spec::managed("machine"))
            .await?
            .len();
        let running = u32::try_from(count).unwrap_or(u32::MAX);
        if running >= self.config.max_running {
            return Err(SandboxError::CapacityExhausted {
                running,
                max: self.config.max_running,
            });
        }
        let image = self.image(req.launch.channel).await?;
        let mut labels = spec::machine_labels(req, &zone, &image, self.limits(req.launch.size));
        self.epoch.stamp(&mut labels);
        self.docker
            .create_network(spec::network(name.clone(), labels))
            .await?;
        if let Err(e) = self.ensure_plane(&name).await {
            self.remove_machine_network(&name).await?;
            return Err(e);
        }
        let net = self
            .docker
            .inspect_network(&name)
            .await?
            .ok_or_else(|| Self::not_found("network", &name))?;
        spec::machine(&net)
    }

    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        let id: WorkspaceId = format!("harness-ws-{}", req.token).parse()?;
        let _lock = self.workspace_lock(&id).await?;
        let labels = spec::workspace_labels(req);
        if let Some(existing) = self.docker.inspect_volume(id.as_str()).await?
            && !Self::labels_match(&existing.labels, &labels)
        {
            return Err(SandboxError::Conflict(
                "workspace token has different arguments".into(),
            ));
        }
        if req.zone.as_str() != self.config.zone || req.size_gb == 0 {
            return Err(SandboxError::InvalidRequest(
                "workspace requires a supported zone and positive size".into(),
            ));
        }
        if let Some(from) = &req.from {
            if let Some(error) =
                Self::reference_error(&self.references("workspace", id.as_str()).await?)
            {
                return Err(error);
            }
            let snapshot = self.volume(from.as_str(), "snapshot").await?;
            if !self.snapshot_complete(&snapshot).await? {
                return Err(SandboxError::Conflict("snapshot copy is incomplete".into()));
            }
        }
        let mut stamped = labels.clone();
        self.epoch.stamp(&mut stamped);
        self.docker.create_volume(id.as_str(), &stamped).await?;
        let volume = self.volume(id.as_str(), "workspace").await?;
        if !Self::labels_match(&volume.labels, &labels) {
            return Err(SandboxError::Conflict(
                "workspace token has different arguments".into(),
            ));
        }
        if let Some(from) = &req.from {
            let marker = self
                .helper(
                    HelperOp::ReadWorkspaceMarker,
                    vec![Self::mount(id.as_str(), "/ws", true)],
                )
                .await?;
            if !Self::marker_matches(&marker.stdout, req.token.as_str()) {
                self.helper(
                    HelperOp::RestoreSnapshotToWorkspace {
                        token: req.token.to_string(),
                        from: from.to_string(),
                    },
                    vec![
                        Self::mount(from.as_str(), "/snap", true),
                        Self::mount(id.as_str(), "/ws", false),
                    ],
                )
                .await?;
                let marker = self
                    .helper(
                        HelperOp::ReadWorkspaceMarker,
                        vec![Self::mount(id.as_str(), "/ws", true)],
                    )
                    .await?;
                if !Self::marker_matches(&marker.stdout, req.token.as_str()) {
                    return Err(SandboxError::Backend(
                        "workspace restore has no matching completion marker".into(),
                    ));
                }
            }
        }
        spec::workspace(&volume)
    }

    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        let _lock = self.workspace_lock(ws).await?;
        let network = self.machine_network(&m.id).await?;
        self.epoch.check(&network.labels)?;
        let machine = spec::machine(&network)?;
        self.epoch
            .check(&self.volume(ws.as_str(), "workspace").await?.labels)?;
        let name = machine.id.as_str();
        if let Some(existing) = self.docker.inspect_container(name).await? {
            if Self::attached_workspace(&existing)? != *ws {
                return Err(SandboxError::Conflict(
                    "machine is attached to another workspace".into(),
                ));
            }
            self.check_exclusive(ws.as_str(), name).await?;
            if existing.running
                && self
                    .docker
                    .exec(name, &GuestOp::IsAttached, None)
                    .await?
                    .exit_code
                    == 0
            {
                return Ok(machine);
            }
            self.ensure_plane(&network.name).await?;
            if !existing.running {
                self.docker.start_container(name).await?;
            }
        } else {
            self.ensure_plane(&network.name).await?;
            self.docker
                .create_container(spec::machine_container(
                    &self.config,
                    &machine,
                    ws,
                    &network,
                )?)
                .await?;
            if let Err(e) = self.check_exclusive(ws.as_str(), name).await {
                self.docker.remove_container(name, true).await?;
                return Err(e);
            }
            self.docker.start_container(name).await?;
        }
        self.boot(name, &network.name).await?;
        let network = self.machine_network(&machine.id).await?;
        let machine = spec::machine(&network)?;
        if machine.address.is_none() {
            return Err(SandboxError::Backend(
                "running machine has no network address".into(),
            ));
        }
        Ok(machine)
    }

    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        let _lock = self.workspace_lock(ws).await?;
        if let Some(network) = self
            .docker
            .inspect_network(&Self::network_name(&m.id))
            .await?
        {
            self.epoch.check(&network.labels)?;
        }
        let Some(container) = self.docker.inspect_container(m.id.as_str()).await? else {
            return Ok(());
        };
        if Self::attached_workspace(&container)? != *ws {
            return Err(SandboxError::Conflict(
                "machine is attached to another workspace".into(),
            ));
        }
        let force = self
            .docker
            .stop_container(m.id.as_str(), self.config.stop_timeout_secs)
            .await
            .is_err();
        match self.docker.remove_container(m.id.as_str(), force).await {
            Ok(()) | Err(DockerError::NotFound) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        if let Some(network) = self
            .docker
            .inspect_network(&Self::network_name(&m.id))
            .await?
        {
            self.epoch.check(&network.labels)?;
        }
        match self.docker.remove_container(m.id.as_str(), true).await {
            Ok(()) | Err(DockerError::NotFound) => {}
            Err(e) => return Err(e.into()),
        }
        self.remove_machine_network(&Self::network_name(&m.id))
            .await
    }

    async fn snapshot(
        &self,
        ws: &WorkspaceId,
        token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError> {
        let _lock = self.workspace_lock(ws).await?;
        let id: SnapshotId = format!("harness-snap-{token}").parse()?;
        let refs = self.references("workspace", ws.as_str()).await?;
        if let Some(e) = Self::reference_error(&refs) {
            return Err(e);
        }
        if let Some(existing) = self.docker.inspect_volume(id.as_str()).await? {
            if !Self::kind(&existing.labels, "snapshot")
                || spec::label(&existing.labels, "source")? != ws.as_str()
            {
                return Err(SandboxError::Conflict(
                    "snapshot token has another source".into(),
                ));
            }
            if self.snapshot_complete(&existing).await? {
                return Ok(id);
            }
        }
        let source = self.volume(ws.as_str(), "workspace").await?;
        self.epoch.check(&source.labels)?;
        let workspace = spec::workspace(&source)?;
        let labels = spec::snapshot_labels(&workspace, token);
        let mut stamped = labels.clone();
        self.epoch.stamp(&mut stamped);
        self.docker.create_volume(id.as_str(), &stamped).await?;
        let snapshot = self.volume(id.as_str(), "snapshot").await?;
        if !Self::labels_match(&snapshot.labels, &labels) {
            return Err(SandboxError::Conflict(
                "snapshot token has different arguments".into(),
            ));
        }
        self.helper(
            HelperOp::CopyWorkspaceToSnapshot {
                token: token.to_string(),
                source: ws.to_string(),
                created_at: self.docker.info().await?.system_time,
            },
            vec![
                Self::mount(ws.as_str(), "/ws", true),
                Self::mount(id.as_str(), "/snap", false),
            ],
        )
        .await?;
        if !self.snapshot_complete(&snapshot).await? {
            return Err(SandboxError::Backend(
                "snapshot has no matching completion marker".into(),
            ));
        }
        Ok(id)
    }

    async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError> {
        let _lock = self.workspace_lock(ws).await?;
        self.delete_volume(ws.as_str(), "workspace").await
    }

    async fn delete_snapshot(&self, s: &SnapshotId) -> Result<(), SandboxError> {
        self.delete_volume(s.as_str(), "snapshot").await
    }

    async fn inventory(&self) -> Result<Inventory, SandboxError> {
        let containers = self
            .docker
            .list_containers(&[("harness.managed".into(), "true".into())].into())
            .await?;
        let mut inventory = Inventory::default();
        for net in self.docker.list_networks(&spec::managed("machine")).await? {
            let machine = spec::machine(&net)?;
            let container = containers.iter().find(|c| c.name == machine.id.as_str());
            let attached_workspace = container.map(Self::attached_workspace).transpose()?;
            inventory.machines.push(MachineEntry {
                id: machine.id,
                sandbox: machine.sandbox,
                zone: machine.zone,
                launch: machine.launch,
                limits: machine.limits,
                image: machine.image,
                address: machine.address,
                attached_workspace,
                running: container.is_some_and(|c| c.running),
            });
        }
        for volume in self
            .docker
            .list_volumes(&spec::managed("workspace"))
            .await?
        {
            let ws = spec::workspace(&volume)?;
            let attached_to = containers
                .iter()
                .find(|c| {
                    Self::kind(&c.labels, "machine")
                        && c.labels.get("harness.workspace").map(String::as_str)
                            == Some(ws.id.as_str())
                })
                .map(|c| c.name.parse())
                .transpose()?;
            inventory.workspaces.push(WorkspaceEntry {
                id: ws.id,
                sandbox: ws.sandbox,
                zone: ws.zone,
                size_gb: ws.size_gb,
                launch: ws.launch,
                from: ws.from,
                attached_to,
            });
        }
        for volume in self.docker.list_volumes(&spec::managed("snapshot")).await? {
            inventory.snapshots.push(SnapshotEntry {
                id: volume.name.parse()?,
                sandbox: spec::label(&volume.labels, "sandbox")?.parse()?,
                zone: spec::label(&volume.labels, "zone")?.parse()?,
                launch: spec::launch(&volume.labels)?,
                source: spec::label(&volume.labels, "source")?.parse()?,
                complete: self.snapshot_complete(&volume).await?,
            });
        }
        Ok(inventory)
    }

    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        self.running_container(m).await?;
        let bytes = f.contents().expose_secret();
        let sanitize = |message: &str| {
            let needle = String::from_utf8_lossy(bytes);
            if needle.is_empty() {
                message.to_string()
            } else {
                message.replace(needle.as_ref(), "[REDACTED]")
            }
        };
        let out = self
            .docker
            .exec(
                m.id.as_str(),
                &GuestOp::PutFile {
                    path: f.path().to_string(),
                    owner: f.owner(),
                    mode: f.mode(),
                },
                Some(bytes),
            )
            .await
            .map_err(|e| SandboxError::Backend(sanitize(&e.to_string())))?;
        match out.exit_code {
            0 => Ok(()),
            3 => Err(SandboxError::InvalidRequest(
                "runtime path is not on tmpfs".into(),
            )),
            _ => Err(SandboxError::Backend(sanitize(&String::from_utf8_lossy(
                &out.stderr,
            )))),
        }
    }

    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        self.running_container(m).await?;
        let out = self
            .docker
            .exec(
                m.id.as_str(),
                &GuestOp::RemoveFiles {
                    paths: paths.iter().map(ToString::to_string).collect(),
                },
                None,
            )
            .await?;
        if out.exit_code != 0 {
            return Err(SandboxError::Backend(
                "removing runtime files failed".into(),
            ));
        }
        Ok(())
    }
}
