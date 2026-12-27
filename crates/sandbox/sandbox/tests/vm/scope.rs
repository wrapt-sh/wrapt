//! Scope list operations to one contract case on the shared real daemon. Every
//! operation still goes to Bollard; the capacity case gets its own three slots
//! without counting or removing the owner's threads or another test's threads.

use wrapt_sandbox::local::{BollardDocker, docker::*, guest::GuestOp};

#[derive(Clone)]
pub struct RunDocker {
    pub docker: BollardDocker,
    pub run: String,
}

impl RunDocker {
    fn labels(&self, labels: &Labels) -> Labels {
        let mut labels = labels.clone();
        labels.insert("harness.test-run".into(), self.run.clone());
        labels
    }
}

#[async_trait::async_trait]
impl DockerOps for RunDocker {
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
