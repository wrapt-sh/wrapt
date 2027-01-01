//! A Docker daemon whose changes are written down (see [`crate::runner::calls`]): what the runner
//! agent of a paired machine serves its threads with.

use std::{future::Future, sync::Arc};

use super::docker::{
    ContainerInfo, ContainerSpec, DaemonInfo, DockerError, DockerOps, ExecOutput, ExecStream,
    Labels, NetworkInfo, NetworkSpec, VolumeInfo,
};
use super::guest::GuestOp;
use crate::runner::calls::{CallRecord, Scope};

/// `inner`, with each change written into the record before it begins. Without a record it is
/// `inner` alone.
#[derive(Clone)]
pub struct RecordedDocker<D> {
    inner: D,
    record: Option<Arc<CallRecord>>,
}

impl<D> RecordedDocker<D> {
    #[must_use]
    pub fn new(inner: D, record: Option<Arc<CallRecord>>) -> Self {
        Self { inner, record }
    }

    /// Runs one change of the running provider call; a change outside of one is a call of its own.
    async fn change<T>(
        &self,
        change: impl Future<Output = Result<T, DockerError>>,
        then: impl FnOnce(&Scope, &Result<T, DockerError>),
    ) -> Result<T, DockerError> {
        let Some(record) = &self.record else {
            return change.await;
        };
        let current = CallRecord::current();
        let own = current.is_none();
        let scope = current.unwrap_or_else(|| Arc::new(Scope::new(record.clone())));
        scope
            .open()
            .map_err(|error| DockerError::Other(error.to_string()))?;
        let result = scope
            .change(change, |result| {
                !matches!(result, Err(DockerError::Unanswered(_)))
            })
            .await;
        then(&scope, &result);
        if own {
            scope.close();
        }
        result
    }
}

fn nothing<T>(_: &Scope, _: &Result<T, DockerError>) {}

#[async_trait::async_trait]
impl<D: DockerOps> DockerOps for RecordedDocker<D> {
    async fn info(&self) -> Result<DaemonInfo, DockerError> {
        self.inner.info().await
    }
    async fn image_id(&self, reference: &str) -> Result<Option<String>, DockerError> {
        self.inner.image_id(reference).await
    }
    async fn create_network(&self, spec: NetworkSpec) -> Result<(), DockerError> {
        self.change(self.inner.create_network(spec), nothing).await
    }
    async fn inspect_network(&self, name: &str) -> Result<Option<NetworkInfo>, DockerError> {
        self.inner.inspect_network(name).await
    }
    async fn list_networks(&self, labels: &Labels) -> Result<Vec<NetworkInfo>, DockerError> {
        self.inner.list_networks(labels).await
    }
    async fn connect_network(
        &self,
        network: &str,
        container: &str,
        aliases: &[String],
        gw_priority: Option<i64>,
    ) -> Result<(), DockerError> {
        let change = self
            .inner
            .connect_network(network, container, aliases, gw_priority);
        self.change(change, nothing).await
    }
    async fn disconnect_network(&self, network: &str, container: &str) -> Result<(), DockerError> {
        self.change(self.inner.disconnect_network(network, container), nothing)
            .await
    }
    async fn remove_network(&self, name: &str) -> Result<(), DockerError> {
        self.change(self.inner.remove_network(name), nothing).await
    }
    async fn create_volume(&self, name: &str, labels: &Labels) -> Result<(), DockerError> {
        self.change(self.inner.create_volume(name, labels), nothing)
            .await
    }
    async fn inspect_volume(&self, name: &str) -> Result<Option<VolumeInfo>, DockerError> {
        self.inner.inspect_volume(name).await
    }
    async fn list_volumes(&self, labels: &Labels) -> Result<Vec<VolumeInfo>, DockerError> {
        self.inner.list_volumes(labels).await
    }
    async fn remove_volume(&self, name: &str) -> Result<(), DockerError> {
        self.change(self.inner.remove_volume(name), nothing).await
    }
    async fn create_container(&self, spec: ContainerSpec) -> Result<(), DockerError> {
        // A helper copies a volume on its own after its start was answered: the provider call is
        // in flight until the helper has ended. A machine is the sandbox, not a call.
        let helper = (spec.labels.get("harness.kind").map(String::as_str) == Some("helper"))
            .then(|| spec.name.clone());
        self.change(self.inner.create_container(spec), |scope, result| {
            if let (Some(name), Ok(())) = (&helper, result) {
                scope.started(name);
            }
        })
        .await
    }
    async fn inspect_container(&self, name: &str) -> Result<Option<ContainerInfo>, DockerError> {
        self.inner.inspect_container(name).await
    }
    async fn list_containers(&self, labels: &Labels) -> Result<Vec<ContainerInfo>, DockerError> {
        self.inner.list_containers(labels).await
    }
    async fn start_container(&self, name: &str) -> Result<(), DockerError> {
        self.change(self.inner.start_container(name), nothing).await
    }
    async fn stop_container(&self, name: &str, timeout_secs: u32) -> Result<(), DockerError> {
        self.change(self.inner.stop_container(name, timeout_secs), nothing)
            .await
    }
    async fn remove_container(&self, name: &str, force: bool) -> Result<(), DockerError> {
        self.change(self.inner.remove_container(name, force), |scope, result| {
            if matches!(result, Ok(()) | Err(DockerError::NotFound)) {
                scope.ended(name);
            }
        })
        .await
    }
    async fn wait_container(&self, name: &str) -> Result<i64, DockerError> {
        let result = self.inner.wait_container(name).await;
        if result.is_ok()
            && let Some(scope) = CallRecord::current()
        {
            scope.ended(name);
        }
        result
    }
    async fn container_output(&self, name: &str) -> Result<(Vec<u8>, Vec<u8>), DockerError> {
        self.inner.container_output(name).await
    }
    async fn exec(
        &self,
        container: &str,
        op: &GuestOp,
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput, DockerError> {
        self.change(self.inner.exec(container, op, stdin), nothing)
            .await
    }
    /// The relay to a guest, open for as long as the thread is served. It is no provider call and
    /// is not written down: it only copies lines, and ends when its connection to this process
    /// does.
    async fn exec_stream(&self, container: &str, op: &GuestOp) -> Result<ExecStream, DockerError> {
        self.inner.exec_stream(container, op).await
    }
}
