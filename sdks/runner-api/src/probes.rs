//! Backend-specific reads and writes the conformance suite needs and no production method offers.
//! A runner that wants to be conformance-tested implements `ConformanceProbes` and returns it from
//! `Runner::probes`. Probes can read secrets, so a host serves them only on request.

use std::collections::BTreeMap;

use crate::provider::*;

/// File names relative to `/data`, with their bytes.
pub type FileTree = BTreeMap<String, Vec<u8>>;

#[async_trait::async_trait]
pub trait ConformanceProbes: Send + Sync {
    async fn write_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError>;
    async fn read_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError>;
    async fn read_runtime_file(
        &self,
        machine: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError>;
    async fn workspace_files(&self, ws: &WorkspaceId) -> Result<FileTree, SandboxError>;
    async fn snapshot_files(&self, snap: &SnapshotId) -> Result<FileTree, SandboxError>;
    /// Publish a different, still bootable image behind the channel and return its identity.
    async fn publish_channel_image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError>;
    /// Undo every `publish_channel_image` of this connection (the cleanup duty for shared tags).
    async fn restore_channel_images(&self) -> Result<(), SandboxError>;
}
