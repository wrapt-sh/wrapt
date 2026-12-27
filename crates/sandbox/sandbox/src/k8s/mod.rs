//! The production provider: one pod per active thread on the thread node pool, the
//! workspace on a PVC, snapshots as VolumeSnapshots (ADR-0050 amendment of 2026-10-30).
//!
//! Durable state lives only in the threads namespace:
//! - a claim is a ConfigMap named after the machine, never mounted;
//! - an attachment is the `harness.attached-to` annotation on the workspace PVC, written
//!   with a resourceVersion precondition, so two control-plane instances cannot both
//!   attach one workspace (RWO alone allows two pods on the same node);
//! - suspend deletes the pod and keeps the PVC. An evicted or crashed pod leaves the
//!   attachment in place and reports `running: false`; the next attach of the same pair
//!   replaces the pod, and detach releases it, exactly as after a suspend.
pub mod api;
pub mod client;
pub mod config;
pub mod spec;
pub use api::{KubeOps, backend_identity};
pub use client::{KubeClient, KubeSource, kube_credential_source};
pub use config::{K8sConfig, RuntimeProfile, VolumeMode};

use crate::{
    GuestLink, GuestSession,
    fence::EpochCell,
    local::{environment, guest::GuestOp, spec as labels},
    provider::*,
};
use api::{Annotations, KubeError};
use secrecy::ExposeSecret;
use spec::PodState;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Mutex as AsyncMutex, OwnedMutexGuard},
    time::{Instant, sleep, timeout_at},
};

static CLAIM_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());
const POLL: Duration = Duration::from_millis(500);

pub struct K8sProvider<K: KubeOps> {
    config: K8sConfig,
    kube: K,
    workspace_locks: Mutex<HashMap<WorkspaceId, Arc<AsyncMutex<()>>>>,
    /// The lease epoch stamped on what this instance creates and checked before it mutates.
    epoch: EpochCell,
}

fn not_found(kind: &'static str, id: &str) -> SandboxError {
    SandboxError::NotFound {
        kind,
        id: id.into(),
    }
}

fn kind_matches(a: &Annotations, kind: &str) -> bool {
    a.get("harness.managed").map(String::as_str) == Some("true")
        && a.get("harness.kind").map(String::as_str) == Some(kind)
}

fn annotations_match(actual: &Annotations, expected: &Annotations) -> bool {
    expected
        .iter()
        .all(|(key, value)| actual.get(key) == Some(value))
        && actual.get("harness.thread") == expected.get("harness.thread")
}

fn attached_to(pvc: &k8s_openapi::api::core::v1::PersistentVolumeClaim) -> Option<String> {
    spec::annotations(&pvc.metadata)
        .get(spec::ATTACHED_TO)
        .filter(|m| !m.is_empty())
        .cloned()
}

impl<K: KubeOps> K8sProvider<K> {
    pub fn new(config: K8sConfig, kube: K) -> Result<Self, SandboxError> {
        config.validate()?;
        Ok(Self {
            config,
            kube,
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

    pub fn config(&self) -> &K8sConfig {
        &self.config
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

    fn zone(&self) -> Result<Zone, SandboxError> {
        self.config.zone.parse()
    }

    fn limits(&self, size: Size) -> Limits {
        Limits {
            cpus: size.vcpu().min(self.config.thread_cpu_cap),
            memory_mib: (u64::from(size.memory_gib()) * 1024)
                .min(self.config.thread_memory_cap_mib),
        }
    }

    fn image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError> {
        let reference = format!("{}:{channel}", self.config.image_repository);
        let id = self
            .config
            .images
            .get(&channel)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                SandboxError::ImageMissing(format!("{reference}; set images.{channel}"))
            })?;
        Ok(ImageRef {
            reference,
            id: id.clone(),
        })
    }

    async fn claim_annotations(&self, id: &MachineId) -> Result<Annotations, SandboxError> {
        self.kube
            .get_config_map(id.as_str())
            .await?
            .map(|cm| spec::annotations(&cm.metadata))
            .filter(|a| kind_matches(a, "machine"))
            .ok_or_else(|| not_found("machine", id.as_str()))
    }

    async fn workspace_pvc(
        &self,
        ws: &WorkspaceId,
    ) -> Result<k8s_openapi::api::core::v1::PersistentVolumeClaim, SandboxError> {
        self.kube
            .get_pvc(ws.as_str())
            .await?
            .filter(|pvc| {
                pvc.metadata.deletion_timestamp.is_none()
                    && kind_matches(&spec::annotations(&pvc.metadata), "workspace")
            })
            .ok_or_else(|| not_found("workspace", ws.as_str()))
    }

    async fn set_attachment(
        &self,
        pvc: &k8s_openapi::api::core::v1::PersistentVolumeClaim,
        machine: Option<&MachineId>,
    ) -> Result<(), SandboxError> {
        let name = pvc.metadata.name.clone().unwrap_or_default();
        let version = pvc.metadata.resource_version.clone().unwrap_or_default();
        match self
            .kube
            .patch_pvc_annotations(
                &name,
                &version,
                [(
                    spec::ATTACHED_TO.to_string(),
                    machine.map(ToString::to_string),
                )]
                .into(),
            )
            .await
        {
            Ok(()) => Ok(()),
            Err(KubeError::Conflict) => Err(SandboxError::Busy(
                "workspace attachment changed concurrently".into(),
            )),
            Err(e) => Err(e.into()),
        }
    }

    /// Release every attachment the machine holds; a stale lock must not outlive the pod.
    async fn release(&self, m: &MachineId) -> Result<(), SandboxError> {
        for pvc in self.kube.list_pvcs(&spec::selector("workspace")).await? {
            if attached_to(&pvc).as_deref() == Some(m.as_str()) {
                self.set_attachment(&pvc, None).await?;
            }
        }
        Ok(())
    }

    async fn delete_pod_and_wait(&self, name: &str) -> Result<(), SandboxError> {
        match self
            .kube
            .delete_pod(name, self.config.stop_timeout_secs)
            .await
        {
            Ok(()) | Err(KubeError::NotFound) => {}
            Err(e) => return Err(e.into()),
        }
        // The kubelet must unmount the volume before another pod may mount it.
        let deadline =
            Instant::now() + Duration::from_secs(u64::from(self.config.stop_timeout_secs) + 60);
        while self.kube.get_pod(name).await?.is_some() {
            if Instant::now() >= deadline {
                return Err(SandboxError::Timeout(
                    "waiting for the thread pod to stop".into(),
                ));
            }
            sleep(POLL).await;
        }
        Ok(())
    }

    async fn wait_running(
        &self,
        name: &str,
        deadline: Instant,
    ) -> Result<k8s_openapi::api::core::v1::Pod, SandboxError> {
        loop {
            let pod = self.kube.get_pod(name).await?.ok_or_else(|| {
                SandboxError::Backend("thread pod disappeared while starting".into())
            })?;
            match spec::pod_state(&pod) {
                PodState::Running if spec::pod_address(&pod).is_some() => return Ok(pod),
                PodState::Gone => {
                    return Err(SandboxError::Backend(
                        "thread pod stopped while starting".into(),
                    ));
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(SandboxError::Timeout(
                    "waiting for the thread pod to run".into(),
                ));
            }
            sleep(POLL).await;
        }
    }

    async fn exec(
        &self,
        pod: &str,
        op: &GuestOp,
        stdin: Option<&[u8]>,
    ) -> Result<crate::local::docker::ExecOutput, SandboxError> {
        Ok(self.kube.exec(pod, op, stdin).await?)
    }

    /// Same guest sequence as the local provider: systemd ready, environment, Docker, marker.
    async fn boot(&self, name: &str, deadline: Instant) -> Result<(), SandboxError> {
        let timed_out = || SandboxError::Timeout("waiting for systemd readiness".into());
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(timed_out());
            }
            let timeout_secs =
                u32::try_from(remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0))
                    .unwrap_or(u32::MAX)
                    .max(1);
            let ready = timeout_at(
                deadline,
                self.exec(name, &GuestOp::WaitReady { timeout_secs }, None),
            )
            .await
            .map_err(|_| timed_out())??;
            match String::from_utf8_lossy(&ready.stdout).trim() {
                "running" if ready.exit_code == 0 => break,
                "degraded" => {
                    let failed = self.exec(name, &GuestOp::FailedUnits, None).await?;
                    return Err(SandboxError::Boot {
                        failed_units: String::from_utf8_lossy(&failed.stdout)
                            .lines()
                            .map(String::from)
                            .collect(),
                    });
                }
                "" | "offline" | "starting" | "initializing" => sleep(POLL).await,
                _ => return Err(timed_out()),
            }
        }
        let doc = serde_json::to_vec(&environment::endpoints_document(
            &self.config.core_url,
            self.config.ssh_user_ca.as_deref(),
            self.config.threadd_tunnel_addr.as_deref(),
            self.config.threadd_tunnel_server_name.as_deref(),
        ))
        .map_err(|_| SandboxError::Backend("environment serialization failed".into()))?;
        // No environment values or API error payloads escape this boundary.
        let applied = self
            .kube
            .exec(name, &GuestOp::ApplyEnvironment, Some(&doc))
            .await
            .map_err(|_| SandboxError::Backend("applying sandbox environment failed".into()))?;
        if applied.exit_code != 0 {
            return Err(SandboxError::Backend(
                "applying sandbox environment failed".into(),
            ));
        }
        for op in [GuestOp::RestartDocker, GuestOp::MarkAttached] {
            if self.exec(name, &op, None).await?.exit_code != 0 {
                return Err(SandboxError::Backend(
                    "finalizing sandbox attach failed".into(),
                ));
            }
        }
        Ok(())
    }

    async fn running_pod(
        &self,
        m: &Machine,
    ) -> Result<k8s_openapi::api::core::v1::Pod, SandboxError> {
        self.claim_annotations(&m.id).await?;
        self.kube
            .get_pod(m.id.as_str())
            .await?
            .filter(|pod| spec::pod_state(pod) == PodState::Running)
            .ok_or_else(|| SandboxError::Conflict("machine is not running".into()))
    }

    fn pod_workspace(pod: &k8s_openapi::api::core::v1::Pod) -> Option<String> {
        spec::annotations(&pod.metadata)
            .get(spec::WORKSPACE)
            .cloned()
    }
}

#[async_trait::async_trait]
impl<K: KubeOps> GuestLink for K8sProvider<K> {
    async fn open(&self, machine: &Machine) -> Result<GuestSession, SandboxError> {
        self.running_pod(machine).await?;
        let exec = self
            .kube
            .exec_stream(machine.id.as_str(), &GuestOp::Relay)
            .await?;
        Ok(crate::guest_link::session_from_exec(exec))
    }
}

#[async_trait::async_trait]
impl<K: KubeOps> SandboxProvider for K8sProvider<K> {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            provider: "k8s".into(),
            zones: self.zone().into_iter().collect(),
            sizes: Size::ALL.into(),
            max_limits: Limits {
                cpus: self.config.thread_cpu_cap,
                memory_mib: self.config.thread_memory_cap_mib,
            },
            max_running: Some(self.config.max_running),
            memory_suspend: false,
            workspace_quota: true,
            snapshots: true,
            runtime_files: true,
            // Sysbox user namespaces, PVCs with native snapshots; the egress tier is not
            // wired (ADR-0117 section 3, ADR-0055).
            isolation: Isolation::Userns,
            persistence: Persistence::Volume,
            snapshot_kind: SnapshotKind::Native,
            docker_in_thread: DockerInThread::Unprivileged,
            console: ConsoleKind::Tunnel,
            egress: EgressKind::Open,
            reachability: Reachability::Lan,
            guest_transport: GuestTransport::Exec,
            secrets: SecretsKind::Tmpfs,
            image: ImageKind::Oci,
            max_session_hours: None,
        }
    }

    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        let _claim = CLAIM_LOCK.lock().await;
        let id: MachineId = format!("harness-m-{}", req.token).parse()?;
        let zone = self.zone()?;
        let existing = |a: &Annotations| -> Result<Machine, SandboxError> {
            let m = spec::machine(a).map_err(|_| {
                SandboxError::Conflict("claim name has incompatible annotations".into())
            })?;
            if !kind_matches(a, "machine")
                || !annotations_match(a, &labels::machine_labels(req, &zone, &m.image, m.limits))
            {
                return Err(SandboxError::Conflict(
                    "claim token has different arguments".into(),
                ));
            }
            Ok(m)
        };
        if let Some(cm) = self.kube.get_config_map(id.as_str()).await? {
            return existing(&spec::annotations(&cm.metadata));
        }
        if req.zone.as_ref().is_some_and(|z| z != &zone) {
            return Err(SandboxError::InvalidRequest("unsupported zone".into()));
        }
        let count = self
            .kube
            .list_config_maps(&spec::selector("machine"))
            .await?
            .len();
        let running = u32::try_from(count).unwrap_or(u32::MAX);
        if running >= self.config.max_running {
            return Err(SandboxError::CapacityExhausted {
                running,
                max: self.config.max_running,
            });
        }
        let image = self.image(req.launch.channel)?;
        let mut annotations =
            labels::machine_labels(req, &zone, &image, self.limits(req.launch.size));
        self.epoch.stamp(&mut annotations);
        match self
            .kube
            .create_config_map(spec::claim_record(
                &self.config,
                &id,
                &req.sandbox,
                annotations,
            ))
            .await
        {
            Ok(()) | Err(KubeError::AlreadyExists) => {}
            Err(e) => return Err(e.into()),
        }
        existing(&self.claim_annotations(&id).await?)
    }

    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        let id: WorkspaceId = format!("harness-ws-{}", req.token).parse()?;
        let _lock = self.workspace_lock(&id).await?;
        let expected = labels::workspace_labels(req);
        let matching = |pvc: &k8s_openapi::api::core::v1::PersistentVolumeClaim| {
            let a = spec::annotations(&pvc.metadata);
            if kind_matches(&a, "workspace") && annotations_match(&a, &expected) {
                spec::workspace(id.as_str(), &a)
            } else {
                Err(SandboxError::Conflict(
                    "workspace token has different arguments".into(),
                ))
            }
        };
        if let Some(existing) = self.kube.get_pvc(id.as_str()).await? {
            return matching(&existing);
        }
        if req.zone.as_str() != self.config.zone || req.size_gb == 0 {
            return Err(SandboxError::InvalidRequest(
                "workspace requires a supported zone and positive size".into(),
            ));
        }
        if let Some(from) = &req.from {
            let snapshot = self
                .kube
                .get_snapshot(from.as_str())
                .await?
                .filter(|s| !s.deleting && kind_matches(&s.annotations, "snapshot"))
                .ok_or_else(|| not_found("snapshot", from.as_str()))?;
            if !snapshot.ready {
                return Err(SandboxError::Conflict("snapshot is not ready".into()));
            }
        }
        let mut pvc = spec::workspace_pvc(&self.config, req, &id);
        if let Some(annotations) = pvc.metadata.annotations.as_mut() {
            self.epoch.stamp(annotations);
        }
        match self.kube.create_pvc(pvc).await {
            Ok(()) | Err(KubeError::AlreadyExists) => {}
            Err(e) => return Err(e.into()),
        }
        let created = self
            .kube
            .get_pvc(id.as_str())
            .await?
            .ok_or_else(|| not_found("workspace", id.as_str()))?;
        matching(&created)
    }

    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        let _lock = self.workspace_lock(ws).await?;
        let claim = self.claim_annotations(&m.id).await?;
        self.epoch.check(&claim)?;
        let machine = spec::machine(&claim)?;
        let pvc = self.workspace_pvc(ws).await?;
        self.epoch.check(&spec::annotations(&pvc.metadata))?;
        let name = machine.id.as_str();
        let pod = self.kube.get_pod(name).await?;
        if let Some(pod) = &pod
            && Self::pod_workspace(pod).as_deref() != Some(ws.as_str())
        {
            return Err(SandboxError::Conflict(
                "machine is attached to another workspace".into(),
            ));
        }
        match attached_to(&pvc) {
            Some(holder) if holder == name => {}
            Some(_) => {
                return Err(SandboxError::Conflict(
                    "workspace is attached to another machine".into(),
                ));
            }
            None => {
                for other in self.kube.list_pvcs(&spec::selector("workspace")).await? {
                    if attached_to(&other).as_deref() == Some(name) {
                        return Err(SandboxError::Conflict(
                            "machine is attached to another workspace".into(),
                        ));
                    }
                }
                for other in self.kube.list_pods(&spec::selector("machine")).await? {
                    if other.metadata.name.as_deref() != Some(name)
                        && Self::pod_workspace(&other).as_deref() == Some(ws.as_str())
                    {
                        return Err(SandboxError::Conflict(
                            "workspace is referenced by another pod".into(),
                        ));
                    }
                }
                self.set_attachment(&pvc, Some(&machine.id)).await?;
            }
        }
        let deadline =
            Instant::now() + Duration::from_secs(u64::from(self.config.ready_timeout_secs));
        let state = pod.as_ref().map(spec::pod_state);
        if state == Some(PodState::Running)
            && self.exec(name, &GuestOp::IsAttached, None).await?.exit_code == 0
            && let Some(pod) = &pod
        {
            return Ok(Machine {
                address: spec::pod_address(pod),
                ..machine
            });
        }
        if state == Some(PodState::Gone) {
            // Evicted or crashed: resume as after a suspend, on a new pod.
            self.delete_pod_and_wait(name).await?;
        }
        if state.is_none() || state == Some(PodState::Gone) {
            match self
                .kube
                .create_pod(spec::thread_pod(&self.config, &machine, &claim, ws))
                .await
            {
                Ok(()) | Err(KubeError::AlreadyExists) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let pod = self.wait_running(name, deadline).await?;
        self.boot(name, deadline).await?;
        let address = spec::pod_address(&pod)
            .ok_or_else(|| SandboxError::Backend("running machine has no pod address".into()))?;
        Ok(Machine {
            address: Some(address),
            ..machine
        })
    }

    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        let _lock = self.workspace_lock(ws).await?;
        if let Some(cm) = self.kube.get_config_map(m.id.as_str()).await? {
            self.epoch.check(&spec::annotations(&cm.metadata))?;
        }
        if let Some(pod) = self.kube.get_pod(m.id.as_str()).await? {
            if Self::pod_workspace(&pod).as_deref() != Some(ws.as_str()) {
                return Err(SandboxError::Conflict(
                    "machine is attached to another workspace".into(),
                ));
            }
            self.delete_pod_and_wait(m.id.as_str()).await?;
        }
        if let Some(pvc) = self.kube.get_pvc(ws.as_str()).await?
            && attached_to(&pvc).as_deref() == Some(m.id.as_str())
        {
            self.set_attachment(&pvc, None).await?;
        }
        Ok(())
    }

    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        if let Some(cm) = self.kube.get_config_map(m.id.as_str()).await? {
            self.epoch.check(&spec::annotations(&cm.metadata))?;
        }
        self.delete_pod_and_wait(m.id.as_str()).await?;
        self.release(&m.id).await?;
        match self.kube.delete_config_map(m.id.as_str()).await {
            Ok(()) | Err(KubeError::NotFound) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    async fn snapshot(
        &self,
        ws: &WorkspaceId,
        token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError> {
        let _lock = self.workspace_lock(ws).await?;
        let id: SnapshotId = format!("harness-snap-{token}").parse()?;
        let existing = self.kube.get_snapshot(id.as_str()).await?;
        if let Some(existing) = &existing {
            if !kind_matches(&existing.annotations, "snapshot")
                || labels::label(&existing.annotations, "source")? != ws.as_str()
            {
                return Err(SandboxError::Conflict(
                    "snapshot token has another source".into(),
                ));
            }
            if existing.ready {
                return Ok(id);
            }
        }
        let pvc = self.workspace_pvc(ws).await?;
        self.epoch.check(&spec::annotations(&pvc.metadata))?;
        if attached_to(&pvc).is_some() {
            return Err(SandboxError::Conflict(
                "workspace is attached to a machine".into(),
            ));
        }
        if existing.is_none() {
            let workspace = spec::workspace(ws.as_str(), &spec::annotations(&pvc.metadata))?;
            let mut request = spec::volume_snapshot(&self.config, &workspace, &id, token);
            self.epoch.stamp(&mut request.annotations);
            match self.kube.create_snapshot(request).await {
                Ok(()) | Err(KubeError::AlreadyExists) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let deadline =
            Instant::now() + Duration::from_secs(u64::from(self.config.snapshot_timeout_secs));
        loop {
            match self.kube.get_snapshot(id.as_str()).await? {
                Some(s) if s.ready => return Ok(id),
                Some(s) if labels::label(&s.annotations, "source")? != ws.as_str() => {
                    return Err(SandboxError::Conflict(
                        "snapshot token has another source".into(),
                    ));
                }
                Some(_) => {}
                None => return Err(SandboxError::Backend("snapshot disappeared".into())),
            }
            if Instant::now() >= deadline {
                return Err(SandboxError::Timeout(
                    "waiting for the volume snapshot".into(),
                ));
            }
            sleep(POLL).await;
        }
    }

    async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError> {
        let _lock = self.workspace_lock(ws).await?;
        let Some(pvc) = self.kube.get_pvc(ws.as_str()).await? else {
            return Ok(());
        };
        self.epoch.check(&spec::annotations(&pvc.metadata))?;
        if attached_to(&pvc).is_some() {
            return Err(SandboxError::Conflict(
                "workspace is attached to a machine".into(),
            ));
        }
        for pod in self.kube.list_pods(&spec::selector("machine")).await? {
            if Self::pod_workspace(&pod).as_deref() == Some(ws.as_str()) {
                return Err(SandboxError::Conflict(
                    "workspace is referenced by a machine".into(),
                ));
            }
        }
        match self.kube.delete_pvc(ws.as_str()).await {
            Ok(()) | Err(KubeError::NotFound) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    async fn delete_snapshot(&self, s: &SnapshotId) -> Result<(), SandboxError> {
        if let Some(existing) = self.kube.get_snapshot(s.as_str()).await? {
            self.epoch.check(&existing.annotations)?;
        }
        // A PVC that is still restoring from it is protected by the snapshot controller's
        // source-protection finalizer, so the delete waits for the restore.
        match self.kube.delete_snapshot(s.as_str()).await {
            Ok(()) | Err(KubeError::NotFound) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    async fn inventory(&self) -> Result<Inventory, SandboxError> {
        let pods = self.kube.list_pods(&spec::selector("machine")).await?;
        let pvcs: Vec<_> = self
            .kube
            .list_pvcs(&spec::selector("workspace"))
            .await?
            .into_iter()
            .filter(|pvc| pvc.metadata.deletion_timestamp.is_none())
            .collect();
        let mut inventory = Inventory::default();
        for cm in self
            .kube
            .list_config_maps(&spec::selector("machine"))
            .await?
        {
            let machine = spec::machine(&spec::annotations(&cm.metadata))?;
            let pod = pods
                .iter()
                .find(|p| p.metadata.name.as_deref() == Some(machine.id.as_str()));
            let running = pod.is_some_and(|p| spec::pod_state(p) == PodState::Running);
            let attached_workspace = pvcs
                .iter()
                .find(|pvc| attached_to(pvc).as_deref() == Some(machine.id.as_str()))
                .and_then(|pvc| pvc.metadata.name.as_deref())
                .map(str::parse)
                .transpose()?;
            inventory.machines.push(MachineEntry {
                address: pod.filter(|_| running).and_then(spec::pod_address),
                id: machine.id,
                sandbox: machine.sandbox,
                zone: machine.zone,
                launch: machine.launch,
                limits: machine.limits,
                image: machine.image,
                attached_workspace,
                running,
            });
        }
        for pvc in &pvcs {
            let name = pvc.metadata.name.clone().unwrap_or_default();
            let ws = spec::workspace(&name, &spec::annotations(&pvc.metadata))?;
            inventory.workspaces.push(WorkspaceEntry {
                attached_to: attached_to(pvc).map(|m| m.parse()).transpose()?,
                id: ws.id,
                sandbox: ws.sandbox,
                zone: ws.zone,
                size_gb: ws.size_gb,
                launch: ws.launch,
                from: ws.from,
            });
        }
        for snapshot in self
            .kube
            .list_snapshots(&spec::selector("snapshot"))
            .await?
        {
            if snapshot.deleting {
                continue;
            }
            let a = &snapshot.annotations;
            inventory.snapshots.push(SnapshotEntry {
                id: snapshot.name.parse()?,
                sandbox: labels::label(a, "sandbox")?.parse()?,
                zone: labels::label(a, "zone")?.parse()?,
                launch: labels::launch(a)?,
                source: labels::label(a, "source")?.parse()?,
                complete: snapshot.ready,
            });
        }
        Ok(inventory)
    }

    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        self.running_pod(m).await?;
        let bytes = f.contents().expose_secret();
        let out = self
            .kube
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
            .map_err(|_| SandboxError::Backend("writing runtime file failed".into()))?;
        match out.exit_code {
            0 => Ok(()),
            3 => Err(SandboxError::InvalidRequest(
                "runtime path is not on tmpfs".into(),
            )),
            _ => Err(SandboxError::Backend("writing runtime file failed".into())),
        }
    }

    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        self.running_pod(m).await?;
        let out = self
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
