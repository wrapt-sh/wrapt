use std::{fmt, net::IpAddr, str::FromStr};

use secrecy::SecretSlice;
use serde::{Deserialize, Serialize};

use super::SandboxError;

fn valid_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && (value.as_bytes()[0].is_ascii_lowercase() || value.as_bytes()[0].is_ascii_digit())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

macro_rules! string_type {
    ($(#[$doc:meta])* $name:ident, $validate:expr, $description:literal) => {
        $(#[$doc])*
        #[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str { &self.0 }
        }

        impl FromStr for $name {
            type Err = SandboxError;
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                if ($validate)(value) { Ok(Self(value.into())) }
                else { Err(SandboxError::InvalidRequest($description.into())) }
            }
        }

        impl TryFrom<String> for $name {
            type Error = SandboxError;
            fn try_from(value: String) -> Result<Self, Self::Error> { value.parse() }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self { value.0 }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.0) }
        }
    };
}

string_type!(
    SandboxId,
    |s: &str| valid_token(s, 63),
    "sandbox id must match [a-z0-9][a-z0-9-]{0,62}"
);
string_type!(
    ClientToken,
    |s: &str| valid_token(s, 64),
    "client token must match [a-z0-9][a-z0-9-]{0,63}"
);
string_type!(
    /// A human-facing label, never a resource identity or authorization key.
    ThreadKey,
    |s: &str| s.strip_prefix("TH-").is_some_and(|n| !n.is_empty() && n.len() <= 10 && matches!(n.as_bytes()[0], b'1'..=b'9') && n.bytes().all(|b| b.is_ascii_digit())),
    "thread key must match TH-[1-9][0-9]{0,9}"
);
string_type!(
    MachineId,
    |s: &str| s
        .strip_prefix("harness-m-")
        .is_some_and(|token| valid_token(token, 64)),
    "machine id must be harness-m-<client-token>"
);
string_type!(
    WorkspaceId,
    |s: &str| s
        .strip_prefix("harness-ws-")
        .is_some_and(|token| valid_token(token, 64)),
    "workspace id must be harness-ws-<client-token>"
);
string_type!(
    SnapshotId,
    |s: &str| s
        .strip_prefix("harness-snap-")
        .is_some_and(|token| valid_token(token, 64)),
    "snapshot id must be harness-snap-<client-token>"
);
string_type!(Zone, |s: &str| !s.is_empty(), "zone must not be empty");

impl Zone {
    pub fn local() -> Self {
        Self("local".into())
    }
}
string_type!(
    /// An absolute, normalized path confined to the machine's `/run/wrapt/` tmpfs.
    RuntimePath,
    |s: &str| s.len() <= 255 && s.strip_prefix("/run/wrapt/").is_some_and(|tail| tail.split('/').all(|part| !part.is_empty() && part != "." && part != ".." && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))),
    "runtime path must be normalized under /run/wrapt/, use ASCII path segments and be at most 255 bytes"
);

/// Requested vCPU × GiB sizing. Effective limits may be lower under provider caps.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub enum Size {
    #[serde(rename = "2x8")]
    TwoX8,
    #[serde(rename = "4x16")]
    FourX16,
    #[serde(rename = "8x32")]
    EightX32,
    #[serde(rename = "16x64")]
    SixteenX64,
}

impl Size {
    pub const ALL: [Self; 4] = [Self::TwoX8, Self::FourX16, Self::EightX32, Self::SixteenX64];
    pub const fn vcpu(self) -> u32 {
        match self {
            Self::TwoX8 => 2,
            Self::FourX16 => 4,
            Self::EightX32 => 8,
            Self::SixteenX64 => 16,
        }
    }
    pub const fn memory_gib(self) -> u32 {
        self.vcpu() * 4
    }
}

impl FromStr for Size {
    type Err = SandboxError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "2x8" => Ok(Self::TwoX8),
            "4x16" => Ok(Self::FourX16),
            "8x32" => Ok(Self::EightX32),
            "16x64" => Ok(Self::SixteenX64),
            _ => Err(SandboxError::InvalidRequest(
                "size must be 2x8, 4x16, 8x32 or 16x64".into(),
            )),
        }
    }
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TwoX8 => "2x8",
            Self::FourX16 => "4x16",
            Self::EightX32 => "8x32",
            Self::SixteenX64 => "16x64",
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageChannel {
    Stable,
    Canary,
}

impl fmt::Display for ImageChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stable => "stable",
            Self::Canary => "canary",
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    pub cpus: u32,
    pub memory_mib: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ImageRef {
    pub reference: String,
    pub id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LaunchSettings {
    pub size: Size,
    pub channel: ImageChannel,
    pub thread: Option<ThreadKey>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClaimRequest {
    pub token: ClientToken,
    pub sandbox: SandboxId,
    pub launch: LaunchSettings,
    pub zone: Option<Zone>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceRequest {
    pub token: ClientToken,
    pub sandbox: SandboxId,
    pub size_gb: u32,
    pub zone: Zone,
    pub launch: LaunchSettings,
    pub from: Option<SnapshotId>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Machine {
    pub id: MachineId,
    pub sandbox: SandboxId,
    pub zone: Zone,
    pub launch: LaunchSettings,
    pub limits: Limits,
    pub image: ImageRef,
    pub address: Option<IpAddr>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub sandbox: SandboxId,
    pub zone: Zone,
    pub size_gb: u32,
    pub launch: LaunchSettings,
    pub from: Option<SnapshotId>,
}

/// How strongly the sandbox is isolated from the host (ADR-0117 section 1).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Isolation {
    /// No isolation from the server user.
    Process,
    /// A container on a dedicated daemon.
    Container,
    /// User-namespace isolation (Sysbox).
    Userns,
    /// A sandboxed runtime of the gVisor class.
    SandboxedRuntime,
    #[default]
    /// A virtual machine, or a dedicated host.
    Vm,
}

/// What outlives the machine (ADR-0117 section 1).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Persistence {
    #[default]
    /// An exclusive volume, as today.
    Volume,
    /// A retained host directory.
    Directory,
    /// Ephemeral: nothing outlives the machine.
    None,
}

/// How snapshots are made. No meaning when `snapshots` is false.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnapshotKind {
    #[default]
    /// A volume copy.
    Copy,
    /// A native volume snapshot.
    Native,
}

/// How the thread image runs Docker and Compose.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DockerInThread {
    /// No Docker in the thread.
    None,
    /// Unprivileged, through Sysbox or Kata.
    Unprivileged,
    #[default]
    /// A privileged container inside a dedicated VM.
    PrivilegedVm,
    /// The host daemon; forbidden by default.
    HostDaemon,
}

/// How the console (ADR-0053) reaches the thread; `none` means chat only.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConsoleKind {
    #[default]
    /// Threadd's outbound mTLS tunnel works.
    Tunnel,
    /// Only the vendor terminal.
    VendorTerminal,
    /// No console.
    None,
}

/// What controls the sandbox network egress.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EgressKind {
    /// Nothing is enforced.
    Open,
    #[default]
    /// A host firewall guard (nft).
    HostGuard,
    /// The provider filters by domain and CIDR.
    ProviderAllowlist,
    /// An egress proxy.
    Proxy,
}

/// How the guest reaches the core.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reachability {
    #[default]
    /// Directly.
    Lan,
    /// Through an SSH forward.
    Forwarded,
    /// The core must be publicly reachable.
    Public,
}

/// Who opens the guest relay stream.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GuestTransport {
    #[default]
    /// The control plane execs into the guest, as today.
    Exec,
    /// Threadd connects out to the control plane.
    DialOut,
}

/// Where runtime credentials live.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SecretsKind {
    #[default]
    /// A tmpfs in the machine.
    Tmpfs,
    /// Memory only.
    Memory,
    /// The vendor can read them.
    VendorVisible,
}

/// Where the thread environment comes from.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageKind {
    #[default]
    /// An OCI image (ADR-0051).
    Oci,
    /// A vendor template.
    VendorTemplate,
    /// The host toolchain.
    HostToolchain,
}

/// What a runner can do. The first block exists since contract version 1. The second block
/// is Capabilities v2 (ADR-0117 section 1): every field is optional on the wire and defaults to
/// today's `local` provider, so a runner written against v1 still loads.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    pub provider: String,
    pub zones: Vec<Zone>,
    pub sizes: Vec<Size>,
    pub max_limits: Limits,
    /// Counts claims, including machines which have not attached yet.
    pub max_running: Option<u32>,
    pub memory_suspend: bool,
    pub workspace_quota: bool,
    pub snapshots: bool,
    pub runtime_files: bool,
    #[serde(default)]
    pub isolation: Isolation,
    #[serde(default)]
    pub persistence: Persistence,
    /// No meaning when `snapshots` is false.
    #[serde(default)]
    pub snapshot_kind: SnapshotKind,
    #[serde(default)]
    pub docker_in_thread: DockerInThread,
    #[serde(default)]
    pub console: ConsoleKind,
    #[serde(default)]
    pub egress: EgressKind,
    #[serde(default)]
    pub reachability: Reachability,
    #[serde(default)]
    pub guest_transport: GuestTransport,
    #[serde(default)]
    pub secrets: SecretsKind,
    #[serde(default)]
    pub image: ImageKind,
    /// The vendor's session limit, so the planner can reconnect before it; `None` is unlimited.
    #[serde(default)]
    pub max_session_hours: Option<u32>,
}

impl Default for Capabilities {
    /// The `local` provider as it is today. The machine-shaped fields (`provider`, zones,
    /// sizes, limits, `max_running`) are placeholders that every real runner overrides.
    fn default() -> Self {
        Self {
            provider: "local".into(),
            zones: vec![Zone::local()],
            sizes: Size::ALL.to_vec(),
            max_limits: Limits {
                cpus: 6,
                memory_mib: 6 * 1024,
            },
            max_running: Some(3),
            memory_suspend: false,
            workspace_quota: false,
            snapshots: true,
            runtime_files: true,
            isolation: Isolation::default(),
            persistence: Persistence::default(),
            snapshot_kind: SnapshotKind::default(),
            docker_in_thread: DockerInThread::default(),
            console: ConsoleKind::default(),
            egress: EgressKind::default(),
            reachability: Reachability::default(),
            guest_transport: GuestTransport::default(),
            secrets: SecretsKind::default(),
            image: ImageKind::default(),
            max_session_hours: None,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Inventory {
    pub machines: Vec<MachineEntry>,
    pub workspaces: Vec<WorkspaceEntry>,
    pub snapshots: Vec<SnapshotEntry>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MachineEntry {
    pub id: MachineId,
    pub sandbox: SandboxId,
    pub zone: Zone,
    pub launch: LaunchSettings,
    pub limits: Limits,
    pub image: ImageRef,
    pub address: Option<IpAddr>,
    pub attached_workspace: Option<WorkspaceId>,
    pub running: bool,
}

impl From<MachineEntry> for Machine {
    fn from(entry: MachineEntry) -> Self {
        Self {
            id: entry.id,
            sandbox: entry.sandbox,
            zone: entry.zone,
            launch: entry.launch,
            limits: entry.limits,
            image: entry.image,
            address: entry.address,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceEntry {
    pub id: WorkspaceId,
    pub sandbox: SandboxId,
    pub zone: Zone,
    pub size_gb: u32,
    pub launch: LaunchSettings,
    pub from: Option<SnapshotId>,
    pub attached_to: Option<MachineId>,
}

impl From<WorkspaceEntry> for Workspace {
    fn from(entry: WorkspaceEntry) -> Self {
        Self {
            id: entry.id,
            sandbox: entry.sandbox,
            zone: entry.zone,
            size_gb: entry.size_gb,
            launch: entry.launch,
            from: entry.from,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SnapshotEntry {
    pub id: SnapshotId,
    pub sandbox: SandboxId,
    pub zone: Zone,
    pub launch: LaunchSettings,
    pub source: WorkspaceId,
    pub complete: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeOwner {
    Root,
    Dev,
}

impl fmt::Display for RuntimeOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Root => "root",
            Self::Dev => "dev",
        })
    }
}

/// Validated runtime input. Private fields prevent bypassing the mode check.
/// Secret bytes are never serialized and are always redacted from `Debug`.
pub struct RuntimeFile {
    path: RuntimePath,
    owner: RuntimeOwner,
    mode: u32,
    contents: SecretSlice<u8>,
}

impl RuntimeFile {
    pub fn new(
        path: RuntimePath,
        owner: RuntimeOwner,
        mode: u32,
        contents: SecretSlice<u8>,
    ) -> Result<Self, SandboxError> {
        let public_certificate = owner == RuntimeOwner::Root
            && matches!(
                path.as_str(),
                "/run/wrapt/tunnel/ca.pem" | "/run/wrapt/tunnel/cert.pem"
            )
            && mode == 0o644;
        if mode & !0o700 != 0 && !public_certificate {
            return Err(SandboxError::InvalidRequest(
                "runtime file mode must contain owner bits only".into(),
            ));
        }
        Ok(Self {
            path,
            owner,
            mode,
            contents,
        })
    }
    pub fn path(&self) -> &RuntimePath {
        &self.path
    }
    pub const fn owner(&self) -> RuntimeOwner {
        self.owner
    }
    pub const fn mode(&self) -> u32 {
        self.mode
    }
    pub fn contents(&self) -> &SecretSlice<u8> {
        &self.contents
    }
    pub fn into_parts(self) -> (RuntimePath, RuntimeOwner, u32, SecretSlice<u8>) {
        (self.path, self.owner, self.mode, self.contents)
    }
}

impl fmt::Debug for RuntimeFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeFile")
            .field("path", &self.path)
            .field("owner", &self.owner)
            .field("mode", &self.mode)
            .field("contents", &"[REDACTED]")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use serde::{Serialize, de::DeserializeOwned};
    use std::fmt::{Debug, Display};

    fn round_trip<T>(value: &str)
    where
        T: FromStr + Display + Serialize + DeserializeOwned + Debug + PartialEq,
        T::Err: Debug,
    {
        let parsed: T = value.parse().unwrap();
        assert_eq!(parsed.to_string(), value);
        let json = serde_json::to_string(&parsed).unwrap();
        assert_eq!(json, serde_json::to_string(value).unwrap());
        assert_eq!(serde_json::from_str::<T>(&json).unwrap(), parsed);
    }

    fn rejects<T: FromStr + DeserializeOwned>(values: &[&str]) {
        for value in values {
            assert!(value.parse::<T>().is_err(), "accepted {value:?}");
            let json = serde_json::to_string(value).unwrap();
            assert!(
                serde_json::from_str::<T>(&json).is_err(),
                "deserialized {value:?}"
            );
        }
    }

    #[test]
    fn size_accepts_exactly_four_values() {
        assert_eq!(Size::ALL.len(), 4);
        for (size, text, cpus, gib) in Size::ALL
            .into_iter()
            .zip([
                ("2x8", 2, 8),
                ("4x16", 4, 16),
                ("8x32", 8, 32),
                ("16x64", 16, 64),
            ])
            .map(|(size, (text, cpus, gib))| (size, text, cpus, gib))
        {
            round_trip::<Size>(text);
            assert_eq!(size.to_string(), text);
            assert_eq!(size.vcpu(), cpus);
            assert_eq!(size.memory_gib(), gib);
        }
        rejects::<Size>(&["3x12", "4x8", "", "4X16", " 4x16", "04x16", "4x16\n"]);
        assert!(serde_json::from_str::<Size>("4").is_err());
    }

    #[test]
    fn sandbox_ids_validate_including_deserialization() {
        for value in ["a", "0", "thread-42", "a-", &"a".repeat(63)] {
            round_trip::<SandboxId>(value);
        }
        rejects::<SandboxId>(&[
            "",
            "Upper",
            "-start",
            "a_b",
            "a/b",
            "é",
            "a\n",
            &"a".repeat(64),
        ]);
    }

    #[test]
    fn client_tokens_validate_including_deserialization() {
        for value in ["a", "0", "sb-claim-1", &"a".repeat(64)] {
            round_trip::<ClientToken>(value);
        }
        rejects::<ClientToken>(&["", "Upper", "-start", "a_b", "é", "a\n", &"a".repeat(65)]);
    }

    #[test]
    fn thread_keys_are_display_labels() {
        for value in ["TH-1", "TH-42", "TH-9999999999"] {
            round_trip::<ThreadKey>(value);
        }
        rejects::<ThreadKey>(&[
            "",
            "th-1",
            "TH-0",
            "TH-01",
            "TH--1",
            "TH-10000000000",
            "TH-1\n",
            "TH-１",
        ]);
    }

    #[test]
    fn provider_ids_have_typed_prefixes_and_valid_tokens() {
        round_trip::<MachineId>("harness-m-start-1");
        round_trip::<WorkspaceId>("harness-ws-workspace-1");
        round_trip::<SnapshotId>("harness-snap-save-1");
        round_trip::<MachineId>(&format!("harness-m-{}", "a".repeat(64)));
        round_trip::<WorkspaceId>(&format!("harness-ws-{}", "a".repeat(64)));
        round_trip::<SnapshotId>(&format!("harness-snap-{}", "a".repeat(64)));
        rejects::<MachineId>(&[
            "",
            "harness-m-",
            "harness-m-Upper",
            "harness-m--a",
            "harness-ws-a",
            "-a",
            &format!("harness-m-{}", "a".repeat(65)),
        ]);
        rejects::<WorkspaceId>(&[
            "",
            "harness-ws-",
            "harness-ws-Upper",
            "harness-ws--a",
            "harness-m-a",
            "-a",
            &format!("harness-ws-{}", "a".repeat(65)),
        ]);
        rejects::<SnapshotId>(&[
            "",
            "harness-snap-",
            "harness-snap-Upper",
            "harness-snap--a",
            "harness-ws-a",
            "-a",
            &format!("harness-snap-{}", "a".repeat(65)),
        ]);
    }

    #[test]
    fn zones_and_image_channels_round_trip() {
        round_trip::<Zone>("local");
        round_trip::<Zone>("eu-central-1a");
        rejects::<Zone>(&[""]);
        assert_eq!(
            serde_json::to_string(&ImageChannel::Stable).unwrap(),
            "\"stable\""
        );
        assert_eq!(
            serde_json::to_string(&ImageChannel::Canary).unwrap(),
            "\"canary\""
        );
        assert_eq!(
            serde_json::from_str::<ImageChannel>("\"canary\"").unwrap(),
            ImageChannel::Canary
        );
        assert!(serde_json::from_str::<ImageChannel>("\"Stable\"").is_err());
    }

    #[test]
    fn runtime_paths_are_confined_and_normalized() {
        for value in [
            "/run/wrapt/a",
            "/run/wrapt/codex-auth/auth.json",
            "/run/wrapt/A_1/.config-2",
            &format!("/run/wrapt/{}", "a".repeat(244)),
        ] {
            round_trip::<RuntimePath>(value);
        }
        rejects::<RuntimePath>(&[
            "",
            "relative",
            "run/wrapt/a",
            "/run/wraptx/a",
            "/run/wrapt",
            "/run/wrapt/",
            "/run/wrapt/../etc/passwd",
            "/run/wrapt//a",
            "/run/wrapt/./a",
            "/run/wrapt/a/",
            "/run/wrapt/a/..",
            "/run/wrapt/é",
            "/run/wrapt/a b",
            "/run/wrapt/a\\b",
            "/run/wrapt/a\n",
            "/run/wrapt/a\0",
            &format!("/run/wrapt/{}", "a".repeat(245)),
        ]);
    }

    #[test]
    fn runtime_modes_allow_only_owner_bits() {
        for mode in [0, 0o100, 0o400, 0o600, 0o700] {
            assert!(
                RuntimeFile::new(
                    "/run/wrapt/auth.json".parse().unwrap(),
                    RuntimeOwner::Dev,
                    mode,
                    vec![1, 2].into()
                )
                .is_ok()
            );
        }
        for mode in [0o644, 0o666, 0o777, 0o010, 0o001, 0o1700, 0o4700, u32::MAX] {
            assert!(
                RuntimeFile::new(
                    "/run/wrapt/auth.json".parse().unwrap(),
                    RuntimeOwner::Root,
                    mode,
                    vec![1, 2].into()
                )
                .is_err()
            );
        }
    }

    #[test]
    fn runtime_debug_never_contains_the_secret() {
        let marker = "fictional-seat-secret-unique";
        let file = RuntimeFile::new(
            "/run/wrapt/auth.json".parse().unwrap(),
            RuntimeOwner::Dev,
            0o600,
            marker.as_bytes().to_vec().into(),
        )
        .unwrap();
        let debug = format!("{file:?}");
        assert!(!debug.contains(marker));
        assert!(!debug.contains(&format!("{:?}", marker.as_bytes())));
        assert!(debug.contains("/run/wrapt/auth.json"));
    }
}
