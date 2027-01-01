//! Small Docker boundary shared by the real transport and the semantic fake.
//! It deliberately cannot express host mounts, published ports or host namespaces.

use super::guest::GuestOp;
use futures_util::Stream;
use std::{collections::BTreeMap, fmt, net::IpAddr, pin::Pin};
use tokio::{io::AsyncWrite, sync::oneshot};

pub type Labels = BTreeMap<String, String>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DaemonInfo {
    /// The daemon's own id: what a runner profile's backend identity is derived from.
    pub id: String,
    pub operating_system: String,
    pub labels: Vec<String>,
    /// Names of the container runtimes the daemon has registered (`docker info`).
    pub runtimes: Vec<String>,
    pub ncpu: u32,
    pub mem_total_bytes: u64,
    pub server_version: String,
    /// Docker's SystemTime (RFC 3339). Snapshot metadata uses the daemon clock,
    /// so lifecycle tests can control time without a platform-core dependency.
    pub system_time: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkSpec {
    pub name: String,
    pub internal: bool,
    pub options: BTreeMap<String, String>,
    pub labels: Labels,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkInfo {
    pub name: String,
    pub internal: bool,
    pub options: BTreeMap<String, String>,
    pub labels: Labels,
    pub containers: BTreeMap<String, IpAddr>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeInfo {
    pub name: String,
    pub labels: Labels,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeMount {
    pub volume: String,
    pub target: String,
    pub read_only: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NetworkAttachment {
    Named(String),
    None,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerSpec {
    pub name: String,
    pub image: String,
    pub hostname: Option<String>,
    pub labels: Labels,
    pub privileged: bool,
    /// The OCI runtime to create the container with; `None` is the daemon's default.
    pub runtime: Option<String>,
    pub cgroupns_private: bool,
    pub tmpfs: BTreeMap<String, String>,
    pub mounts: Vec<VolumeMount>,
    pub network: NetworkAttachment,
    pub memory_bytes: Option<i64>,
    /// Equal to memory_bytes on machines: swapping must not escape the cap.
    pub memory_swap_bytes: Option<i64>,
    pub nano_cpus: Option<i64>,
    pub cap_add: Vec<String>,
    pub entrypoint: Option<Vec<String>>,
    pub cmd: Option<Vec<String>>,
    pub stop_timeout_secs: Option<u32>,
    /// Provider-created machines and helpers always leave this empty.
    pub env: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerInfo {
    pub name: String,
    pub image_id: String,
    pub running: bool,
    /// Docker's creation timestamp; unknown times never qualify for helper recovery.
    pub created_at: Option<jiff::Timestamp>,
    pub labels: Labels,
    pub mounts: Vec<(String, String, bool)>,
    pub networks: BTreeMap<String, IpAddr>,
    pub exit_code: Option<i64>,
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct ExecOutput {
    pub exit_code: i64,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

// ReadFile may return credentials. Even diagnostic output must stay opaque.
impl fmt::Debug for ExecOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecOutput")
            .field("exit_code", &self.exit_code)
            .field("stdout", &"[REDACTED]")
            .field("stderr", &"[REDACTED]")
            .finish()
    }
}

/// Attached exec. Stdin remains open until shut down or dropped. Stdout preserves
/// chunk boundaries, excludes stderr, and ends at process exit. Drain stdout to
/// EOF before awaiting `exit`; dropping stdout cancels the transport.
/// Neither data nor transport error payloads may be logged by implementations.
pub struct ExecStream {
    pub stdin: Pin<Box<dyn AsyncWrite + Send>>,
    pub stdout: Pin<Box<dyn Stream<Item = Result<Vec<u8>, DockerError>> + Send>>,
    pub exit: oneshot::Receiver<Result<i64, DockerError>>,
}

impl fmt::Debug for ExecStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecStream").finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DockerError {
    #[error("Docker resource name already exists")]
    NameConflict,
    #[error("Docker resource not found")]
    NotFound,
    #[error("Docker resource is in use")]
    InUse,
    #[error("Docker error: {0}")]
    Other(String),
    /// Docker gave no answer (a lost connection, a timeout): the operation may still go on.
    #[error("Docker error: {0}")]
    Unanswered(String),
}

impl From<DockerError> for crate::provider::SandboxError {
    fn from(error: DockerError) -> Self {
        match error {
            DockerError::NameConflict => {
                Self::Conflict("Docker resource name already exists".into())
            }
            DockerError::NotFound => Self::Backend("Docker resource disappeared".into()),
            DockerError::InUse => Self::Conflict("Docker resource is in use".into()),
            DockerError::Other(message) | DockerError::Unanswered(message) => {
                Self::Backend(message)
            }
        }
    }
}

#[async_trait::async_trait]
pub trait DockerOps: Send + Sync {
    async fn info(&self) -> Result<DaemonInfo, DockerError>;
    async fn image_id(&self, reference: &str) -> Result<Option<String>, DockerError>;
    async fn create_network(&self, spec: NetworkSpec) -> Result<(), DockerError>;
    async fn inspect_network(&self, name: &str) -> Result<Option<NetworkInfo>, DockerError>;
    async fn list_networks(&self, labels: &Labels) -> Result<Vec<NetworkInfo>, DockerError>;
    async fn connect_network(
        &self,
        network: &str,
        container: &str,
        aliases: &[String],
        gw_priority: Option<i64>,
    ) -> Result<(), DockerError>;
    async fn disconnect_network(&self, network: &str, container: &str) -> Result<(), DockerError>;
    async fn remove_network(&self, name: &str) -> Result<(), DockerError>;
    async fn create_volume(&self, name: &str, labels: &Labels) -> Result<(), DockerError>;
    async fn inspect_volume(&self, name: &str) -> Result<Option<VolumeInfo>, DockerError>;
    async fn list_volumes(&self, labels: &Labels) -> Result<Vec<VolumeInfo>, DockerError>;
    async fn remove_volume(&self, name: &str) -> Result<(), DockerError>;
    async fn create_container(&self, spec: ContainerSpec) -> Result<(), DockerError>;
    async fn inspect_container(&self, name: &str) -> Result<Option<ContainerInfo>, DockerError>;
    /// Includes stopped and created containers: they also hold volume references.
    async fn list_containers(&self, labels: &Labels) -> Result<Vec<ContainerInfo>, DockerError>;
    async fn start_container(&self, name: &str) -> Result<(), DockerError>;
    async fn stop_container(&self, name: &str, timeout_secs: u32) -> Result<(), DockerError>;
    async fn remove_container(&self, name: &str, force: bool) -> Result<(), DockerError>;
    async fn wait_container(&self, name: &str) -> Result<i64, DockerError>;
    async fn container_output(&self, name: &str) -> Result<(Vec<u8>, Vec<u8>), DockerError>;
    /// Executes as root. Implementations must never log stdin or output bytes.
    async fn exec(
        &self,
        container: &str,
        op: &GuestOp,
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput, DockerError>;
    /// Executes as root with stdin kept open and stderr drained and discarded.
    /// Implementations must never log stdin, stdout or stderr bytes.
    async fn exec_stream(&self, container: &str, op: &GuestOp) -> Result<ExecStream, DockerError>;
}
