//! Small Kubernetes boundary shared by the real client and the semantic fake.
//! Every call is scoped to the threads namespace; it cannot reach any other namespace.

use crate::local::{
    docker::{ExecOutput, ExecStream},
    guest::GuestOp,
};
use k8s_openapi::api::core::v1::{ConfigMap, PersistentVolumeClaim, Pod};
use std::collections::BTreeMap;

pub type Annotations = BTreeMap<String, String>;

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum KubeError {
    #[error("Kubernetes object already exists")]
    AlreadyExists,
    /// The object changed since it was read (optimistic concurrency).
    #[error("Kubernetes object changed concurrently")]
    Conflict,
    #[error("Kubernetes object not found")]
    NotFound,
    #[error("Kubernetes error: {0}")]
    Other(String),
}

impl From<KubeError> for crate::provider::SandboxError {
    fn from(error: KubeError) -> Self {
        match error {
            KubeError::AlreadyExists => Self::Conflict("Kubernetes object already exists".into()),
            KubeError::Conflict => Self::Busy("Kubernetes object changed concurrently".into()),
            KubeError::NotFound => Self::Backend("Kubernetes object disappeared".into()),
            KubeError::Other(message) => Self::Backend(message),
        }
    }
}

/// A `snapshot.storage.k8s.io/v1` VolumeSnapshot, reduced to what the provider uses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeSnapshotSpec {
    pub name: String,
    pub labels: Annotations,
    pub annotations: Annotations,
    pub source_pvc: String,
    pub class: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeSnapshotInfo {
    pub name: String,
    pub annotations: Annotations,
    pub ready: bool,
    pub deleting: bool,
}

/// One Kubernetes permission: an API group (empty for the core group), a resource with its
/// subresource, and a verb, as an RBAC rule names them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KubeCall {
    pub group: &'static str,
    pub resource: &'static str,
    pub verb: &'static str,
}

const fn call(group: &'static str, resource: &'static str, verb: &'static str) -> KubeCall {
    KubeCall {
        group,
        resource,
        verb,
    }
}

/// Every namespaced (group, resource, verb) the [`KubeOps`] implementation calls: the table the
/// runner chart's Role is checked against (OV4d). Keep it beside the trait: a method
/// that reaches a new resource or verb adds its row here, and a test sends every method through
/// the real client against a fake API server and fails on a request that has no row.
///
/// `pods/exec` lists both verbs: the exec upgrade is a `GET` that older API servers authorize as
/// `get` and newer ones as `create`.
pub const KUBE_CALLS: &[KubeCall] = &[
    // create_pod, get_pod, list_pods, delete_pod
    call("", "pods", "create"),
    call("", "pods", "delete"),
    call("", "pods", "get"),
    call("", "pods", "list"),
    // exec, exec_stream
    call("", "pods/exec", "create"),
    call("", "pods/exec", "get"),
    // create_pvc, get_pvc, list_pvcs, delete_pvc, patch_pvc_annotations
    call("", "persistentvolumeclaims", "create"),
    call("", "persistentvolumeclaims", "delete"),
    call("", "persistentvolumeclaims", "get"),
    call("", "persistentvolumeclaims", "list"),
    call("", "persistentvolumeclaims", "patch"),
    // create_config_map, get_config_map, list_config_maps, delete_config_map (claim records)
    call("", "configmaps", "create"),
    call("", "configmaps", "delete"),
    call("", "configmaps", "get"),
    call("", "configmaps", "list"),
    // create_snapshot, get_snapshot, list_snapshots, delete_snapshot
    call("snapshot.storage.k8s.io", "volumesnapshots", "create"),
    call("snapshot.storage.k8s.io", "volumesnapshots", "delete"),
    call("snapshot.storage.k8s.io", "volumesnapshots", "get"),
    call("snapshot.storage.k8s.io", "volumesnapshots", "list"),
];

/// What [`KubeOps::namespace_uid`] reads: the namespace object itself. A namespaced Role cannot
/// grant it; the chart binds a ClusterRole that names this one namespace by a RoleBinding in it.
/// (`/version` is a non-resource URL every authenticated client may read.)
pub const NAMESPACE_OBJECT_CALLS: &[KubeCall] = &[call("", "namespaces", "get")];

/// Permissions the runner's Role also holds although no [`KubeOps`] method needs them, so that an
/// operator can read what the runner and the thread pods do (`kubectl logs`). Read-only.
pub const ROLE_EXTRAS: &[KubeCall] = &[call("", "pods/log", "get")];

#[async_trait::async_trait]
pub trait KubeOps: Send + Sync {
    /// Claim records: one ConfigMap per claimed machine, never mounted into a pod.
    async fn create_config_map(&self, config_map: ConfigMap) -> Result<(), KubeError>;
    async fn get_config_map(&self, name: &str) -> Result<Option<ConfigMap>, KubeError>;
    async fn list_config_maps(&self, selector: &str) -> Result<Vec<ConfigMap>, KubeError>;
    async fn delete_config_map(&self, name: &str) -> Result<(), KubeError>;

    async fn create_pvc(&self, pvc: PersistentVolumeClaim) -> Result<(), KubeError>;
    async fn get_pvc(&self, name: &str) -> Result<Option<PersistentVolumeClaim>, KubeError>;
    async fn list_pvcs(&self, selector: &str) -> Result<Vec<PersistentVolumeClaim>, KubeError>;
    async fn delete_pvc(&self, name: &str) -> Result<(), KubeError>;
    /// Merge annotations (`None` removes a key) only if the PVC still has
    /// `resource_version`; otherwise `KubeError::Conflict`.
    async fn patch_pvc_annotations(
        &self,
        name: &str,
        resource_version: &str,
        annotations: BTreeMap<String, Option<String>>,
    ) -> Result<(), KubeError>;

    async fn create_pod(&self, pod: Pod) -> Result<(), KubeError>;
    async fn get_pod(&self, name: &str) -> Result<Option<Pod>, KubeError>;
    async fn list_pods(&self, selector: &str) -> Result<Vec<Pod>, KubeError>;
    async fn delete_pod(&self, name: &str, grace_period_secs: u32) -> Result<(), KubeError>;

    async fn create_snapshot(&self, spec: VolumeSnapshotSpec) -> Result<(), KubeError>;
    async fn get_snapshot(&self, name: &str) -> Result<Option<VolumeSnapshotInfo>, KubeError>;
    async fn list_snapshots(&self, selector: &str) -> Result<Vec<VolumeSnapshotInfo>, KubeError>;
    async fn delete_snapshot(&self, name: &str) -> Result<(), KubeError>;

    /// The UID of the threads namespace: it exists once per cluster and never repeats across
    /// clusters, so it tells apart backends reached through the same endpoint string.
    async fn namespace_uid(&self) -> Result<String, KubeError>;

    /// Runs in the thread container. Implementations must never log stdin or output bytes.
    async fn exec(
        &self,
        pod: &str,
        op: &GuestOp,
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput, KubeError>;
    /// Stdin stays open; stderr is drained and discarded. Never log any bytes.
    async fn exec_stream(&self, pod: &str, op: &GuestOp) -> Result<ExecStream, KubeError>;
}

/// What identifies the backend: the live namespace UID when the cluster tells it, otherwise the
/// configured endpoint plus namespace (a weaker identity: the same endpoint string can hide
/// another cluster).
pub async fn backend_identity<K: KubeOps + ?Sized>(
    kube: &K,
    endpoint: &str,
    namespace: &str,
) -> String {
    match kube.namespace_uid().await {
        Ok(uid) if !uid.is_empty() => format!("namespace-uid:{uid}"),
        _ => format!("{endpoint}|{namespace}"),
    }
}
