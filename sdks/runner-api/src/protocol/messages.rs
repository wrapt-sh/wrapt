//! Parameter and result types of every `runner.v1` method. A request's params are the trait's
//! arguments as a JSON object by parameter name; a unit result is `null`.

use std::{collections::BTreeMap, fmt};

use base64::{Engine, engine::general_purpose::STANDARD};
use secrecy::{ExposeSecret, SecretSlice};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::provider::*;

/// Any request except `initialize` may carry `instance`: the number a
/// `conformance.new_instance` answer returned; absent means instance 0.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Instanced<T> {
    #[serde(flatten)]
    pub params: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<u32>,
}

/// Params of a method with none.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct NoParams {}

#[derive(Clone, Serialize, Deserialize)]
pub struct InitializeParams {
    /// Every protocol version the host speaks.
    pub protocol_versions: Vec<u32>,
    /// The profile name the runner serves.
    pub profile: String,
    /// The profile's configuration, validated by the runner.
    #[serde(default)]
    pub config: Value,
    /// Secrets by name; never logged.
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
    /// Ask for the `conformance.*` probes.
    #[serde(default)]
    pub conformance: bool,
}

impl fmt::Debug for InitializeParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InitializeParams")
            .field("protocol_versions", &self.protocol_versions)
            .field("profile", &self.profile)
            .field("config", &self.config)
            .field(
                "secrets",
                &format_args!("[REDACTED; {}]", self.secrets.len()),
            )
            .field("conformance", &self.conformance)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InitializeResult {
    pub protocol_version: u32,
    pub name: String,
    pub version: String,
    pub capabilities: Capabilities,
    /// Whether the runner serves the `conformance.*` probes.
    #[serde(default)]
    pub conformance: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClaimParams {
    pub req: ClaimRequest,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateWorkspaceParams {
    pub req: WorkspaceRequest,
}

/// Params of `attach` and `detach`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MachineWorkspaceParams {
    pub m: Machine,
    pub ws: WorkspaceId,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TerminateParams {
    pub m: Machine,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotParams {
    pub ws: WorkspaceId,
    pub token: ClientToken,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeleteWorkspaceParams {
    pub ws: WorkspaceId,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeleteSnapshotParams {
    pub s: SnapshotId,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PutRuntimeFileParams {
    pub m: Machine,
    pub f: RuntimeFileWire,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoveRuntimeFilesParams {
    pub m: Machine,
    pub paths: Vec<RuntimePath>,
}

/// The wire form of `RuntimeFile`: contents are base64 and redacted in `Debug`. Converting back
/// goes through `RuntimeFile::new`, so the mode rule is enforced on both ends.
#[derive(Clone, Serialize, Deserialize)]
pub struct RuntimeFileWire {
    pub path: RuntimePath,
    pub owner: RuntimeOwner,
    pub mode: u32,
    pub contents_b64: String,
}

impl RuntimeFileWire {
    pub fn from_file(file: &RuntimeFile) -> Self {
        Self {
            path: file.path().clone(),
            owner: file.owner(),
            mode: file.mode(),
            contents_b64: STANDARD.encode(file.contents().expose_secret()),
        }
    }

    /// Fails with `InvalidRequest` on bad base64 or a mode `RuntimeFile::new` refuses; the
    /// error never echoes the contents.
    pub fn into_file(self) -> Result<RuntimeFile, SandboxError> {
        let bytes = STANDARD.decode(self.contents_b64.as_bytes()).map_err(|_| {
            SandboxError::InvalidRequest("runtime file contents are not base64".into())
        })?;
        RuntimeFile::new(self.path, self.owner, self.mode, SecretSlice::from(bytes))
    }
}

impl fmt::Debug for RuntimeFileWire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeFileWire")
            .field("path", &self.path)
            .field("owner", &self.owner)
            .field("mode", &self.mode)
            .field("contents_b64", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GuestOpenParams {
    pub machine: Machine,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GuestOpenResult {
    /// A string id chosen by the runner.
    pub session: String,
}

/// Params of the `guest.line` notification, in either direction.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GuestLineParams {
    pub session: String,
    pub line: String,
}

/// Params of the `guest.eof` and `guest.close` notifications.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GuestSessionParams {
    pub session: String,
}

/// Probe bytes on the wire: a base64 string.
#[derive(Clone, Eq, PartialEq)]
pub struct Bytes(pub Vec<u8>);

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bytes({} bytes)", self.0.len())
    }
}

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD
            .decode(text.as_bytes())
            .map(Self)
            .map_err(|_| serde::de::Error::custom("not base64"))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WriteDataFileParams {
    pub machine: Machine,
    pub rel_path: String,
    pub bytes: Bytes,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadDataFileParams {
    pub machine: Machine,
    pub rel_path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadRuntimeFileParams {
    pub machine: Machine,
    pub path: RuntimePath,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceFilesParams {
    pub ws: WorkspaceId,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotFilesParams {
    pub snap: SnapshotId,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct PublishChannelImageParams {
    pub channel: ImageChannel,
}

/// A file tree on the wire: names to base64 contents.
pub type FileTreeWire = BTreeMap<String, Bytes>;

pub fn file_tree_to_wire(tree: crate::FileTree) -> FileTreeWire {
    tree.into_iter()
        .map(|(name, bytes)| (name, Bytes(bytes)))
        .collect()
}

pub fn file_tree_from_wire(tree: FileTreeWire) -> crate::FileTree {
    tree.into_iter()
        .map(|(name, bytes)| (name, bytes.0))
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct NewInstanceResult {
    pub instance: u32,
}
