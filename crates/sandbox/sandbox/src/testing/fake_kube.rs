//! Semantic fake of the threads namespace. Like the API server, it lets two pods use one
//! RWO claim (same node); the provider, not this fake, must enforce exclusive attachment.

use super::contract::FileTree;
use crate::{
    k8s::api::{Annotations, KubeError, KubeOps, VolumeSnapshotInfo, VolumeSnapshotSpec},
    local::{
        docker::{ExecOutput, ExecStream},
        guest::GuestOp,
    },
};
use k8s_openapi::api::core::v1::{ConfigMap, PersistentVolumeClaim, Pod, PodStatus};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::Mutex;

struct FakePvc {
    object: PersistentVolumeClaim,
    files: FileTree,
}

struct FakePod {
    object: Pod,
    runtime: FileTree,
    attached: bool,
}

struct FakeSnapshot {
    info: VolumeSnapshotInfo,
    labels: Annotations,
    files: FileTree,
}

#[derive(Default)]
struct State {
    config_maps: BTreeMap<String, ConfigMap>,
    pvcs: BTreeMap<String, FakePvc>,
    pods: BTreeMap<String, FakePod>,
    snapshots: BTreeMap<String, FakeSnapshot>,
    version: u64,
    next_ip: u32,
    environments: Vec<serde_json::Value>,
    namespace_uid: Option<String>,
}

impl State {
    fn version(&mut self) -> String {
        self.version += 1;
        self.version.to_string()
    }
}

#[derive(Clone, Default)]
pub struct FakeKube {
    state: Arc<Mutex<State>>,
}

fn matches(labels: Option<&BTreeMap<String, String>>, selector: &str) -> bool {
    selector.split(',').filter(|s| !s.is_empty()).all(|term| {
        term.split_once('=')
            .is_some_and(|(k, v)| labels.and_then(|l| l.get(k)).map(String::as_str) == Some(v))
    })
}

fn output(exit_code: i64, stdout: &[u8]) -> ExecOutput {
    ExecOutput {
        exit_code,
        stdout: stdout.to_vec(),
        stderr: Vec::new(),
    }
}

fn claim_of(pod: &Pod) -> Option<String> {
    pod.spec.as_ref()?.volumes.as_ref()?.iter().find_map(|v| {
        v.persistent_volume_claim
            .as_ref()
            .map(|c| c.claim_name.clone())
    })
}

impl FakeKube {
    /// The UID this cluster's namespace has; unset means the cluster cannot tell it.
    pub async fn set_namespace_uid(&self, uid: &str) {
        self.state.lock().await.namespace_uid = Some(uid.into());
    }

    pub async fn pvc_files(&self, name: &str) -> Option<FileTree> {
        self.state
            .lock()
            .await
            .pvcs
            .get(name)
            .map(|p| p.files.clone())
    }

    pub async fn snapshot_files(&self, name: &str) -> Option<FileTree> {
        self.state
            .lock()
            .await
            .snapshots
            .get(name)
            .map(|s| s.files.clone())
    }

    pub async fn pod(&self, name: &str) -> Option<Pod> {
        self.state
            .lock()
            .await
            .pods
            .get(name)
            .map(|p| p.object.clone())
    }

    /// The kubelet evicts the pod: it stays as `Failed/Evicted` and its tmpfs is gone.
    pub async fn evict(&self, name: &str) {
        let mut state = self.state.lock().await;
        if let Some(pod) = state.pods.get_mut(name) {
            pod.object.status = Some(PodStatus {
                phase: Some("Failed".into()),
                reason: Some("Evicted".into()),
                ..PodStatus::default()
            });
            pod.runtime.clear();
            pod.attached = false;
        }
    }

    /// The node is gone and the pod object with it.
    pub async fn remove_pod(&self, name: &str) {
        self.state.lock().await.pods.remove(name);
    }

    /// The start documents applied to pods, in order. Test-only; never logged.
    pub async fn environments(&self) -> Vec<serde_json::Value> {
        self.state.lock().await.environments.clone()
    }
}

#[async_trait::async_trait]
impl KubeOps for FakeKube {
    async fn namespace_uid(&self) -> Result<String, KubeError> {
        self.state
            .lock()
            .await
            .namespace_uid
            .clone()
            .ok_or_else(|| KubeError::Other("namespace is not readable".into()))
    }
    async fn create_config_map(&self, config_map: ConfigMap) -> Result<(), KubeError> {
        let mut state = self.state.lock().await;
        let name = config_map.metadata.name.clone().unwrap_or_default();
        if state.config_maps.contains_key(&name) {
            return Err(KubeError::AlreadyExists);
        }
        state.config_maps.insert(name, config_map);
        Ok(())
    }
    async fn get_config_map(&self, name: &str) -> Result<Option<ConfigMap>, KubeError> {
        Ok(self.state.lock().await.config_maps.get(name).cloned())
    }
    async fn list_config_maps(&self, selector: &str) -> Result<Vec<ConfigMap>, KubeError> {
        Ok(self
            .state
            .lock()
            .await
            .config_maps
            .values()
            .filter(|c| matches(c.metadata.labels.as_ref(), selector))
            .cloned()
            .collect())
    }
    async fn delete_config_map(&self, name: &str) -> Result<(), KubeError> {
        self.state.lock().await.config_maps.remove(name);
        Ok(())
    }

    async fn create_pvc(&self, mut pvc: PersistentVolumeClaim) -> Result<(), KubeError> {
        let mut state = self.state.lock().await;
        let name = pvc.metadata.name.clone().unwrap_or_default();
        if state.pvcs.contains_key(&name) {
            return Err(KubeError::AlreadyExists);
        }
        let source = pvc
            .spec
            .as_ref()
            .and_then(|s| s.data_source.as_ref())
            .map(|d| d.name.clone());
        let files = match source {
            Some(snapshot) => state
                .snapshots
                .get(&snapshot)
                .filter(|s| s.info.ready)
                .map(|s| s.files.clone())
                .ok_or_else(|| KubeError::Other("restore source is not ready".into()))?,
            None => FileTree::new(),
        };
        pvc.metadata.resource_version = Some(state.version());
        state.pvcs.insert(name, FakePvc { object: pvc, files });
        Ok(())
    }
    async fn get_pvc(&self, name: &str) -> Result<Option<PersistentVolumeClaim>, KubeError> {
        Ok(self
            .state
            .lock()
            .await
            .pvcs
            .get(name)
            .map(|p| p.object.clone()))
    }
    async fn list_pvcs(&self, selector: &str) -> Result<Vec<PersistentVolumeClaim>, KubeError> {
        Ok(self
            .state
            .lock()
            .await
            .pvcs
            .values()
            .filter(|p| matches(p.object.metadata.labels.as_ref(), selector))
            .map(|p| p.object.clone())
            .collect())
    }
    async fn delete_pvc(&self, name: &str) -> Result<(), KubeError> {
        self.state.lock().await.pvcs.remove(name);
        Ok(())
    }
    async fn patch_pvc_annotations(
        &self,
        name: &str,
        resource_version: &str,
        annotations: BTreeMap<String, Option<String>>,
    ) -> Result<(), KubeError> {
        let mut state = self.state.lock().await;
        let version = state.version();
        let pvc = state.pvcs.get_mut(name).ok_or(KubeError::NotFound)?;
        if pvc.object.metadata.resource_version.as_deref() != Some(resource_version) {
            return Err(KubeError::Conflict);
        }
        let current = pvc.object.metadata.annotations.get_or_insert_default();
        for (key, value) in annotations {
            match value {
                Some(value) => current.insert(key, value),
                None => current.remove(&key),
            };
        }
        pvc.object.metadata.resource_version = Some(version);
        Ok(())
    }

    async fn create_pod(&self, mut pod: Pod) -> Result<(), KubeError> {
        let mut state = self.state.lock().await;
        let name = pod.metadata.name.clone().unwrap_or_default();
        if state.pods.contains_key(&name) {
            return Err(KubeError::AlreadyExists);
        }
        state.next_ip += 1;
        let ip = std::net::Ipv4Addr::from(0x0a64_0000 + state.next_ip);
        pod.metadata.resource_version = Some(state.version());
        pod.status = Some(PodStatus {
            phase: Some("Running".into()),
            pod_ip: Some(ip.to_string()),
            ..PodStatus::default()
        });
        state.pods.insert(
            name,
            FakePod {
                object: pod,
                runtime: FileTree::new(),
                attached: false,
            },
        );
        Ok(())
    }
    async fn get_pod(&self, name: &str) -> Result<Option<Pod>, KubeError> {
        Ok(self
            .state
            .lock()
            .await
            .pods
            .get(name)
            .map(|p| p.object.clone()))
    }
    async fn list_pods(&self, selector: &str) -> Result<Vec<Pod>, KubeError> {
        Ok(self
            .state
            .lock()
            .await
            .pods
            .values()
            .filter(|p| matches(p.object.metadata.labels.as_ref(), selector))
            .map(|p| p.object.clone())
            .collect())
    }
    async fn delete_pod(&self, name: &str, _grace_period_secs: u32) -> Result<(), KubeError> {
        self.state.lock().await.pods.remove(name);
        Ok(())
    }

    async fn create_snapshot(&self, spec: VolumeSnapshotSpec) -> Result<(), KubeError> {
        let mut state = self.state.lock().await;
        if state.snapshots.contains_key(&spec.name) {
            return Err(KubeError::AlreadyExists);
        }
        let files = state.pvcs.get(&spec.source_pvc).map(|p| p.files.clone());
        state.snapshots.insert(
            spec.name.clone(),
            FakeSnapshot {
                info: VolumeSnapshotInfo {
                    name: spec.name,
                    annotations: spec.annotations,
                    ready: files.is_some(),
                    deleting: false,
                },
                labels: spec.labels,
                files: files.unwrap_or_default(),
            },
        );
        Ok(())
    }
    async fn get_snapshot(&self, name: &str) -> Result<Option<VolumeSnapshotInfo>, KubeError> {
        Ok(self
            .state
            .lock()
            .await
            .snapshots
            .get(name)
            .map(|s| s.info.clone()))
    }
    async fn list_snapshots(&self, selector: &str) -> Result<Vec<VolumeSnapshotInfo>, KubeError> {
        Ok(self
            .state
            .lock()
            .await
            .snapshots
            .values()
            .filter(|s| matches(Some(&s.labels), selector))
            .map(|s| s.info.clone())
            .collect())
    }
    async fn delete_snapshot(&self, name: &str) -> Result<(), KubeError> {
        self.state.lock().await.snapshots.remove(name);
        Ok(())
    }

    async fn exec(
        &self,
        pod: &str,
        op: &GuestOp,
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput, KubeError> {
        let mut state = self.state.lock().await;
        let State {
            pods,
            pvcs,
            environments,
            ..
        } = &mut *state;
        let pod = pods.get_mut(pod).ok_or(KubeError::NotFound)?;
        if pod.object.status.as_ref().and_then(|s| s.phase.as_deref()) != Some("Running") {
            return Err(KubeError::Other("container is not running".into()));
        }
        let mut data = claim_of(&pod.object).and_then(|claim| pvcs.get_mut(&claim));
        Ok(match op {
            GuestOp::WaitReady { .. } => output(0, b"running\n"),
            GuestOp::FailedUnits | GuestOp::RestartDocker => output(0, b""),
            GuestOp::ApplyEnvironment => {
                let doc = serde_json::from_slice(stdin.unwrap_or_default())
                    .map_err(|_| KubeError::Other("invalid start document".into()))?;
                environments.push(doc);
                output(0, b"")
            }
            GuestOp::MarkAttached => {
                pod.attached = true;
                output(0, b"")
            }
            GuestOp::IsAttached => output(i64::from(!pod.attached), b""),
            GuestOp::PutFile { path, .. } => {
                if !path.starts_with("/run/") {
                    return Ok(output(3, b""));
                }
                pod.runtime
                    .insert(path.clone(), stdin.unwrap_or_default().to_vec());
                output(0, b"")
            }
            GuestOp::RemoveFiles { paths } => {
                for path in paths {
                    pod.runtime.remove(path);
                }
                output(0, b"")
            }
            GuestOp::ReadFile { path } => {
                let found = match path.strip_prefix("/data/") {
                    Some(rel) => data.as_ref().and_then(|d| d.files.get(rel)).cloned(),
                    None => pod.runtime.get(path).cloned(),
                };
                match found {
                    Some(bytes) => output(0, &bytes),
                    None => output(1, b""),
                }
            }
            GuestOp::WriteDataFile { rel } => {
                let pvc = data
                    .as_mut()
                    .ok_or_else(|| KubeError::Other("pod has no workspace".into()))?;
                pvc.files
                    .insert(rel.clone(), stdin.unwrap_or_default().to_vec());
                output(0, b"")
            }
            GuestOp::Relay => return Err(KubeError::Other("relay requires streaming exec".into())),
        })
    }

    async fn exec_stream(&self, _pod: &str, _op: &GuestOp) -> Result<ExecStream, KubeError> {
        Err(KubeError::Other("the fake has no streaming exec".into()))
    }
}
