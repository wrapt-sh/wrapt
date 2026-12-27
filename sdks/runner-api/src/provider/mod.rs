//! Provider-independent lifecycle contract (ADR-0050; AG2 plan D2).
//!
//! Resources outlive a provider instance. Idempotency tokens bind to the entire
//! request; reusing a token with different arguments is a non-retryable conflict.
//! Workspace mounts are exclusive across instances and processes. Providers may
//! return `Busy` for a transient exclusivity race, but never mount concurrently.

mod error;
mod types;

pub use error::*;
pub use types::*;

#[async_trait::async_trait]
pub trait SandboxProvider: Send + Sync {
    /// Accepted sizes and zones, effective resource caps and supported operations.
    fn capabilities(&self) -> Capabilities;

    /// Reserve a machine and resolve the channel's current image. The same token
    /// and arguments return the same machine and image; changed arguments conflict.
    /// All claims count against `max_running`, even before attach; exceeding it
    /// returns `CapacityExhausted`. The address is `None` until attach.
    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError>;

    /// Create a persistent workspace, restoring files from `from` when provided.
    /// Equal retries return the same workspace; changed arguments conflict.
    /// An unknown source snapshot returns `NotFound`. Launch settings are stored
    /// with the volume for resume, independent of the lifetime of any machine.
    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError>;

    /// Boot with `/data` mounted and the start environment applied; return the
    /// machine with an address. Unknown ids return `NotFound`. A workspace attached
    /// elsewhere or a machine attached to another workspace returns `Conflict`;
    /// an in-flight exclusivity race may return `Busy`. The same pair is idempotent.
    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError>;

    /// Unmount this pair and remove every runtime file of the machine. Repeated
    /// calls and absent resources succeed; detaching a different attached pair
    /// conflicts. Workspace files and launch settings survive.
    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError>;

    /// Dispose of the machine, including runtime files. Absent machines succeed.
    /// If attached, detach as part of the crash path and keep the workspace intact.
    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError>;

    /// Make an immutable filesystem copy, preserving the workspace's launch
    /// settings and source id. An attached workspace conflicts; an unknown one is
    /// `NotFound`. The same token and workspace return the same snapshot; a token
    /// reused for another workspace conflicts. Never include runtime files.
    async fn snapshot(
        &self,
        ws: &WorkspaceId,
        token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError>;

    /// Delete a detached workspace. Mounted workspaces conflict; absent ones
    /// succeed. Existing snapshots remain valid independently of the source.
    async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError>;

    /// Delete a snapshot. Mounted snapshots (including restore helpers) conflict;
    /// absent snapshots succeed. Restored workspaces remain intact.
    async fn delete_snapshot(&self, s: &SnapshotId) -> Result<(), SandboxError>;

    /// List ownership, launch settings and attachment/completion state of all
    /// managed resources, including resources created by older provider instances.
    async fn inventory(&self) -> Result<Inventory, SandboxError>;

    /// Write a validated file on the machine's runtime tmpfs. Files are owner-only
    /// except the root-owned public tunnel CA and certificate (0644). The
    /// machine must exist (`NotFound`) and be attached (`Conflict` otherwise).
    /// The file is readable at its path inside the machine, never in a workspace,
    /// snapshot, image, backend configuration, log, error or debug output.
    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError>;

    /// Remove runtime paths for handover. Missing paths succeed; an unknown
    /// machine is `NotFound`. Repeating the same removal is safe.
    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError>;
}
