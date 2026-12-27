//! `KubeOps` over the Kubernetes API (kube-rs), namespaced to the threads namespace.
//! Error payloads from the API server can echo request data, so only the status code
//! and reason leave this module.

use super::{
    api::{KubeError, KubeOps, VolumeSnapshotInfo, VolumeSnapshotSpec},
    spec::CONTAINER,
};
use crate::local::{
    docker::{DockerError, ExecOutput, ExecStream},
    guest::GuestOp,
};
use k8s_openapi::{
    api::core::v1::{ConfigMap, PersistentVolumeClaim, Pod},
    apimachinery::pkg::apis::meta::v1::Status,
};
use kube::{
    Api, Client,
    api::{
        ApiResource, AttachParams, DeleteParams, DynamicObject, GroupVersionKind, ListParams,
        Patch, PatchParams, PostParams,
    },
};
use serde_json::json;
use std::collections::BTreeMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone)]
pub struct KubeClient {
    client: Client,
    namespace: String,
    config_maps: Api<ConfigMap>,
    pvcs: Api<PersistentVolumeClaim>,
    pods: Api<Pod>,
    snapshots: Api<DynamicObject>,
    snapshot_resource: ApiResource,
}

fn map_error(error: kube::Error) -> KubeError {
    match error {
        kube::Error::Api(status) if status.is_not_found() => KubeError::NotFound,
        kube::Error::Api(status) if status.is_already_exists() => KubeError::AlreadyExists,
        kube::Error::Api(status) if status.is_conflict() => KubeError::Conflict,
        kube::Error::Api(status) => {
            KubeError::Other(format!("Kubernetes API {} {}", status.code, status.reason))
        }
        _ => KubeError::Other("Kubernetes API unreachable".into()),
    }
}

fn not_found_ok(result: Result<(), KubeError>) -> Result<(), KubeError> {
    match result {
        Err(KubeError::NotFound) => Ok(()),
        other => other,
    }
}

/// Where Kubernetes credentials come from, as the controller resolves them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KubeSource {
    /// A kubeconfig document the profile supplied.
    Document,
    /// The first readable file named by `KUBECONFIG`.
    KubeconfigEnv(std::path::PathBuf),
    /// The default local kubeconfig, `~/.kube/config`.
    DefaultKubeconfig(std::path::PathBuf),
    /// The ServiceAccount of the pod this process runs in.
    InCluster,
    /// None of the above exists.
    Missing,
}

const SERVICE_ACCOUNT_TOKEN: &str = "/var/run/secrets/kubernetes.io/serviceaccount/token";

/// The credential source [`KubeClient::connect_with`] would use, in its order: a supplied
/// document, then (as `kube` infers) the files of `KUBECONFIG`, `~/.kube/config` and the
/// in-cluster ServiceAccount. A named `context` is looked up in a kubeconfig file only, so the
/// in-cluster source does not apply to it. Pure: the environment, the home directory and file
/// existence are passed in, so the doctor checks exactly what the controller would use.
#[must_use]
pub fn kube_credential_source(
    has_document: bool,
    context: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
    home: Option<&std::path::Path>,
    exists: &dyn Fn(&std::path::Path) -> bool,
) -> KubeSource {
    if has_document {
        return KubeSource::Document;
    }
    if let Some(list) = env("KUBECONFIG").filter(|v| !v.trim().is_empty())
        && let Some(path) = std::env::split_paths(&list).find(|p| exists(p))
    {
        return KubeSource::KubeconfigEnv(path);
    }
    if let Some(home) = home {
        let path = home.join(".kube").join("config");
        if exists(&path) {
            return KubeSource::DefaultKubeconfig(path);
        }
    }
    if context.is_none()
        && env("KUBERNETES_SERVICE_HOST").is_some()
        && exists(std::path::Path::new(SERVICE_ACCOUNT_TOKEN))
    {
        return KubeSource::InCluster;
    }
    KubeSource::Missing
}

impl KubeClient {
    /// In-cluster configuration (the control plane's ServiceAccount) or the local kubeconfig.
    pub async fn connect(namespace: &str) -> Result<Self, KubeError> {
        let client = Client::try_default()
            .await
            .map_err(|_| KubeError::Other("no Kubernetes configuration found".into()))?;
        Ok(Self::new(client, namespace))
    }

    /// A client for the cluster an explicit kubeconfig (its YAML content), or the named context of
    /// the default one, points at, and the configured endpoint (cluster URL plus namespace), the
    /// fallback of [`super::backend_identity`].
    /// The document is read here and never logged or kept; errors say nothing about it.
    pub async fn connect_with(
        kubeconfig: Option<&str>,
        context: Option<&str>,
        namespace: &str,
    ) -> Result<(Self, String), KubeError> {
        use kube::config::{Config, KubeConfigOptions, Kubeconfig};
        let unusable = || KubeError::Other("no usable Kubernetes configuration".into());
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        if kube_credential_source(
            kubeconfig.is_some(),
            context,
            &|name| std::env::var(name).ok(),
            home.as_deref(),
            &|path| path.is_file(),
        ) == KubeSource::Missing
        {
            return Err(unusable());
        }
        let options = KubeConfigOptions {
            context: context.map(str::to_owned),
            ..KubeConfigOptions::default()
        };
        let config = match (kubeconfig, context) {
            (Some(document), _) => {
                let parsed = Kubeconfig::from_yaml(document).map_err(|_| unusable())?;
                Config::from_custom_kubeconfig(parsed, &options)
                    .await
                    .map_err(|_| unusable())?
            }
            (None, Some(_)) => Config::from_kubeconfig(&options)
                .await
                .map_err(|_| unusable())?,
            (None, None) => Config::infer().await.map_err(|_| unusable())?,
        };
        let identity = format!("{}|{namespace}", config.cluster_url);
        let client = Client::try_from(config).map_err(|_| unusable())?;
        Ok((Self::new(client, namespace), identity))
    }

    pub fn new(client: Client, namespace: &str) -> Self {
        let snapshot_resource = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("snapshot.storage.k8s.io", "v1", "VolumeSnapshot"),
            "volumesnapshots",
        );
        Self {
            client: client.clone(),
            namespace: namespace.into(),
            config_maps: Api::namespaced(client.clone(), namespace),
            pvcs: Api::namespaced(client.clone(), namespace),
            pods: Api::namespaced(client.clone(), namespace),
            snapshots: Api::namespaced_with(client, namespace, &snapshot_resource),
            snapshot_resource,
        }
    }

    /// The API server's wall clock, from the `Date` header of `GET /version`. The control
    /// plane seeds its clock from the provider's daemon, as `local` does from Docker.
    pub async fn server_time(&self) -> Result<jiff::Timestamp, KubeError> {
        let request = http::Request::get("/version")
            .body(kube::client::Body::from(Vec::new()))
            .map_err(|_| KubeError::Other("invalid version request".into()))?;
        let response = self.client.send(request).await.map_err(map_error)?;
        let date = response
            .headers()
            .get(http::header::DATE)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| KubeError::Other("Kubernetes API sent no Date header".into()))?;
        http_date(date)
    }

    fn snapshot_info(object: &DynamicObject) -> VolumeSnapshotInfo {
        VolumeSnapshotInfo {
            name: object.metadata.name.clone().unwrap_or_default(),
            annotations: object.metadata.annotations.clone().unwrap_or_default(),
            ready: object
                .data
                .pointer("/status/readyToUse")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            deleting: object.metadata.deletion_timestamp.is_some(),
        }
    }

    fn attach_params(stdin: bool) -> AttachParams {
        AttachParams {
            container: Some(CONTAINER.into()),
            stdin,
            stdout: true,
            stderr: true,
            tty: false,
            ..AttachParams::default()
        }
    }
}

/// The exec API reports a non-zero exit as a failed Status with an `ExitCode` cause.
fn exit_code(status: Option<Status>) -> Result<i64, KubeError> {
    let Some(status) = status else {
        return Err(KubeError::Other("exec ended without a status".into()));
    };
    if status.status.as_deref() == Some("Success") {
        return Ok(0);
    }
    status
        .details
        .and_then(|d| d.causes)
        .unwrap_or_default()
        .into_iter()
        .find(|c| c.reason.as_deref() == Some("ExitCode"))
        .and_then(|c| c.message?.parse().ok())
        .ok_or_else(|| KubeError::Other("exec failed without an exit code".into()))
}

#[async_trait::async_trait]
impl KubeOps for KubeClient {
    async fn namespace_uid(&self) -> Result<String, KubeError> {
        let namespaces: Api<k8s_openapi::api::core::v1::Namespace> = Api::all(self.client.clone());
        namespaces
            .get(&self.namespace)
            .await
            .map_err(map_error)?
            .metadata
            .uid
            .ok_or_else(|| KubeError::Other("the namespace has no uid".into()))
    }
    async fn create_config_map(&self, config_map: ConfigMap) -> Result<(), KubeError> {
        self.config_maps
            .create(&PostParams::default(), &config_map)
            .await
            .map(drop)
            .map_err(map_error)
    }
    async fn get_config_map(&self, name: &str) -> Result<Option<ConfigMap>, KubeError> {
        self.config_maps.get_opt(name).await.map_err(map_error)
    }
    async fn list_config_maps(&self, selector: &str) -> Result<Vec<ConfigMap>, KubeError> {
        Ok(self
            .config_maps
            .list(&ListParams::default().labels(selector))
            .await
            .map_err(map_error)?
            .items)
    }
    async fn delete_config_map(&self, name: &str) -> Result<(), KubeError> {
        not_found_ok(
            self.config_maps
                .delete(name, &DeleteParams::default())
                .await
                .map(drop)
                .map_err(map_error),
        )
    }

    async fn create_pvc(&self, pvc: PersistentVolumeClaim) -> Result<(), KubeError> {
        self.pvcs
            .create(&PostParams::default(), &pvc)
            .await
            .map(drop)
            .map_err(map_error)
    }
    async fn get_pvc(&self, name: &str) -> Result<Option<PersistentVolumeClaim>, KubeError> {
        self.pvcs.get_opt(name).await.map_err(map_error)
    }
    async fn list_pvcs(&self, selector: &str) -> Result<Vec<PersistentVolumeClaim>, KubeError> {
        Ok(self
            .pvcs
            .list(&ListParams::default().labels(selector))
            .await
            .map_err(map_error)?
            .items)
    }
    async fn delete_pvc(&self, name: &str) -> Result<(), KubeError> {
        not_found_ok(
            self.pvcs
                .delete(name, &DeleteParams::default())
                .await
                .map(drop)
                .map_err(map_error),
        )
    }
    async fn patch_pvc_annotations(
        &self,
        name: &str,
        resource_version: &str,
        annotations: BTreeMap<String, Option<String>>,
    ) -> Result<(), KubeError> {
        // A merge patch that names a resourceVersion is rejected with 409 if it is stale.
        let patch = json!({"metadata": {
            "resourceVersion": resource_version,
            "annotations": annotations,
        }});
        self.pvcs
            .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await
            .map(drop)
            .map_err(map_error)
    }

    async fn create_pod(&self, pod: Pod) -> Result<(), KubeError> {
        self.pods
            .create(&PostParams::default(), &pod)
            .await
            .map(drop)
            .map_err(map_error)
    }
    async fn get_pod(&self, name: &str) -> Result<Option<Pod>, KubeError> {
        self.pods.get_opt(name).await.map_err(map_error)
    }
    async fn list_pods(&self, selector: &str) -> Result<Vec<Pod>, KubeError> {
        Ok(self
            .pods
            .list(&ListParams::default().labels(selector))
            .await
            .map_err(map_error)?
            .items)
    }
    async fn delete_pod(&self, name: &str, grace_period_secs: u32) -> Result<(), KubeError> {
        not_found_ok(
            self.pods
                .delete(
                    name,
                    &DeleteParams {
                        grace_period_seconds: Some(grace_period_secs),
                        ..DeleteParams::default()
                    },
                )
                .await
                .map(drop)
                .map_err(map_error),
        )
    }

    async fn create_snapshot(&self, spec: VolumeSnapshotSpec) -> Result<(), KubeError> {
        let mut source = json!({"source": {"persistentVolumeClaimName": spec.source_pvc}});
        if let Some(class) = spec.class {
            source["volumeSnapshotClassName"] = json!(class);
        }
        let mut object = DynamicObject::new(&spec.name, &self.snapshot_resource)
            .within(&self.namespace)
            .data(json!({ "spec": source }));
        object.metadata.labels = Some(spec.labels);
        object.metadata.annotations = Some(spec.annotations);
        self.snapshots
            .create(&PostParams::default(), &object)
            .await
            .map(drop)
            .map_err(map_error)
    }
    async fn get_snapshot(&self, name: &str) -> Result<Option<VolumeSnapshotInfo>, KubeError> {
        Ok(self
            .snapshots
            .get_opt(name)
            .await
            .map_err(map_error)?
            .as_ref()
            .map(Self::snapshot_info))
    }
    async fn list_snapshots(&self, selector: &str) -> Result<Vec<VolumeSnapshotInfo>, KubeError> {
        Ok(self
            .snapshots
            .list(&ListParams::default().labels(selector))
            .await
            .map_err(map_error)?
            .items
            .iter()
            .map(Self::snapshot_info)
            .collect())
    }
    async fn delete_snapshot(&self, name: &str) -> Result<(), KubeError> {
        not_found_ok(
            self.snapshots
                .delete(name, &DeleteParams::default())
                .await
                .map(drop)
                .map_err(map_error),
        )
    }

    async fn exec(
        &self,
        pod: &str,
        op: &GuestOp,
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput, KubeError> {
        let failed = || KubeError::Other("exec transport failed".into());
        let mut process = self
            .pods
            .exec(pod, op.argv(), &Self::attach_params(stdin.is_some()))
            .await
            .map_err(map_error)?;
        let status = process.take_status().ok_or_else(failed)?;
        let mut stdout = process.stdout().ok_or_else(failed)?;
        let mut stderr = process.stderr().ok_or_else(failed)?;
        let write = async {
            if let (Some(bytes), Some(mut writer)) = (stdin, process.stdin()) {
                writer.write_all(bytes).await.map_err(|_| failed())?;
                writer.shutdown().await.map_err(|_| failed())?;
            }
            Ok::<(), KubeError>(())
        };
        let mut out = Vec::new();
        let mut err = Vec::new();
        let (written, read_out, read_err) = tokio::join!(
            write,
            stdout.read_to_end(&mut out),
            stderr.read_to_end(&mut err)
        );
        written?;
        read_out.map_err(|_| failed())?;
        read_err.map_err(|_| failed())?;
        let exit_code = exit_code(status.await)?;
        Ok(ExecOutput {
            exit_code,
            stdout: out,
            stderr: err,
        })
    }

    async fn exec_stream(&self, pod: &str, op: &GuestOp) -> Result<ExecStream, KubeError> {
        let failed = || KubeError::Other("exec transport failed".into());
        let mut process = self
            .pods
            .exec(pod, op.argv(), &Self::attach_params(true))
            .await
            .map_err(map_error)?;
        let stdin = process.stdin().ok_or_else(failed)?;
        let stdout = process.stdout().ok_or_else(failed)?;
        let mut stderr = process.stderr().ok_or_else(failed)?;
        let status = process.take_status().ok_or_else(failed)?;
        tokio::spawn(async move {
            let mut sink = tokio::io::sink();
            let _ = tokio::io::copy(&mut stderr, &mut sink).await;
        });
        let (exit_tx, exit) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let code = exit_code(status.await)
                .map_err(|_| DockerError::Other("exec failed without an exit code".into()));
            let _ = exit_tx.send(code);
            drop(process);
        });
        let stdout = futures_util::stream::unfold(stdout, |mut reader| async move {
            let mut buffer = vec![0; 64 * 1024];
            match reader.read(&mut buffer).await {
                Ok(0) => None,
                Ok(n) => {
                    buffer.truncate(n);
                    Some((Ok(buffer), reader))
                }
                Err(_) => Some((Err(DockerError::Other("exec stdout failed".into())), reader)),
            }
        });
        Ok(ExecStream {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            exit,
        })
    }
}

fn http_date(value: &str) -> Result<jiff::Timestamp, KubeError> {
    jiff::fmt::rfc2822::parse(value)
        .map(|zoned| zoned.timestamp())
        .map_err(|_| KubeError::Other("Kubernetes API sent an invalid Date header".into()))
}

impl std::fmt::Debug for KubeClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KubeClient")
            .field("namespace", &self.namespace)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{StatusCause, StatusDetails};

    fn status(value: &str, causes: Option<Vec<StatusCause>>) -> Option<Status> {
        Some(Status {
            status: Some(value.into()),
            details: Some(StatusDetails {
                causes,
                ..StatusDetails::default()
            }),
            ..Status::default()
        })
    }

    #[test]
    fn server_time_reads_the_http_date() {
        assert_eq!(
            http_date("Fri, 30 Oct 2026 12:00:00 GMT").unwrap(),
            "2026-10-30T12:00:00Z".parse::<jiff::Timestamp>().unwrap()
        );
        assert!(http_date("yesterday").is_err());
    }

    #[test]
    fn exec_exit_codes_come_from_the_status() {
        assert_eq!(exit_code(status("Success", None)), Ok(0));
        let cause = StatusCause {
            reason: Some("ExitCode".into()),
            message: Some("3".into()),
            ..StatusCause::default()
        };
        assert_eq!(exit_code(status("Failure", Some(vec![cause]))), Ok(3));
        assert!(exit_code(None).is_err());
        assert!(exit_code(status("Failure", None)).is_err());
    }
}
