//! The machine's state directory (OV4b D9): what is kept, with which permissions.

use std::{
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use wrapt_runner_pairing::LinkInfo;

/// The files of one machine.
#[derive(Clone, Debug)]
pub struct Paths {
    pub state: PathBuf,
    pub runtime: PathBuf,
    /// The one state lock, shared by every clone (the agent task and the link task).
    lock: Arc<Mutex<()>>,
}

impl Paths {
    #[must_use]
    pub fn new(state: &Path, runtime: &Path) -> Self {
        Self {
            state: state.to_owned(),
            runtime: runtime.to_owned(),
            lock: Arc::default(),
        }
    }
    /// Takes the state lock. The agent task and the link task hold it around every
    /// read-modify-write or removal of `pairing.json`, `runner.json` and `core-token`, so a
    /// write made from a stale in-memory copy cannot erase a move the other task persisted.
    /// It is a plain mutex: never hold the guard across an `.await`.
    pub fn lock_state(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// The machine's Ed25519 key (OpenSSH private key format, `0600`); `.pub` beside it.
    #[must_use]
    pub fn machine_key(&self) -> PathBuf {
        self.state.join("machine_key")
    }
    #[must_use]
    pub fn machine_key_pub(&self) -> PathBuf {
        self.state.join("machine_key.pub")
    }
    /// A one-time pairing token an installer or cloud-init left (`0600`); deleted after the claim.
    #[must_use]
    pub fn pairing_token(&self) -> PathBuf {
        self.state.join("pairing-token")
    }
    /// Marks that this machine's one-time pairing token was spent (`0600`, no secret in it).
    /// `reset` leaves it: a restart with `--wait-for-wrapt` then falls back to the code listener.
    #[must_use]
    pub fn pairing_token_spent(&self) -> PathBuf {
        self.state.join("pairing-token.spent")
    }
    /// Wrapt's public link key beside the token (`0644`, not a secret): the only key a token
    /// join may name (OV4d2).
    #[must_use]
    pub fn wrapt_key(&self) -> PathBuf {
        self.state.join("wrapt-key")
    }
    #[must_use]
    pub fn pairing(&self) -> PathBuf {
        self.state.join("pairing.json")
    }
    /// The account token, written only once the pairing is confirmed (`0600`).
    #[must_use]
    pub fn core_token(&self) -> PathBuf {
        self.state.join("core-token")
    }
    #[must_use]
    pub fn runner(&self) -> PathBuf {
        self.state.join("runner.json")
    }
    /// The current pairing code and its expiry (`0600`, in the runtime directory).
    #[must_use]
    pub fn code(&self) -> PathBuf {
        self.runtime.join("pairing-code")
    }
    /// Present while the agent waits for Wrapt to connect (`0644`, no secrets): the port and
    /// the fingerprint of the Wrapt key it accepts.
    #[must_use]
    pub fn wait_status(&self) -> PathBuf {
        self.runtime.join("waiting.json")
    }
    /// What `runner status` shows about the link (OV4c D8): `0644`, no secrets.
    #[must_use]
    pub fn link_status(&self) -> PathBuf {
        self.runtime.join("link.json")
    }
}

/// What a `moved` answer changed (OV4g): kept in the files that carry the address, so a restart
/// keeps the new address and the way to reach it, and `runner status` can say where it came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedRecord {
    /// The address before: the old core URL, or a note when Wrapt dialed this machine.
    pub from: String,
    /// Unix seconds.
    pub at: i64,
    /// The new origin's certificate comes from its own local authority: the outer TLS of the
    /// upgrade does not need a public chain (the inner pinned TLS still authenticates Wrapt).
    #[serde(default)]
    pub local_certificate: bool,
}

/// `<state>/pairing.json`: the pairing this machine waits on, written when it starts (join or
/// claim) so a restart resumes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingFile {
    /// `code` (Wrapt dialed this machine) or `token` (this machine claimed a token).
    pub method: String,
    pub core_url: String,
    pub pairing_id: String,
    /// Unix seconds.
    pub joined_at: i64,
    /// The link Wrapt named (`pair.v2` or the claim answer, OV4c D8); without it the machine
    /// runs OV4b's direct mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkInfo>,
    /// Set when Wrapt moved (OV4g).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved: Option<MovedRecord>,
    /// Unix seconds of the first link answer `pending` or `confirmed` for this pairing: Wrapt
    /// has recorded it, so the grace and `pairing_unknown` never forget it again (also after a
    /// restart). Absent in files written before OV4d2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_at: Option<i64>,
}

/// `<state>/waiting.json` in the runtime directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitFile {
    pub port: u16,
    /// `SHA256:...` of the Wrapt key this machine accepts.
    pub wrapt_fingerprint: String,
}

/// `<state>/runner.json`: what the confirmed pairing assigned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerFile {
    pub profile: String,
    pub core_url: String,
    pub thread_core_url: String,
    pub thread_console_addr: String,
    /// The pairing's link, kept for the confirmed state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkInfo>,
    /// Set when Wrapt moved (OV4g); once set, this file's `core_url` and `link` are the ones the
    /// agent dials with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved: Option<MovedRecord>,
}

/// `<state>/pairing-code` in the runtime directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeFile {
    /// `XXXXX-XXXXX`.
    pub code: String,
    /// Unix seconds.
    pub expires_at: i64,
}

/// Creates a directory (and parents); a state directory is private to its owner.
pub fn ensure_dir(path: &Path, mode: u32) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(mode)
        .create(path)
}

/// Writes `bytes` to `path` with `mode` through a same-directory temporary file, then renames.
pub fn write_file(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(".tmp");
    let tmp = PathBuf::from(name);
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&tmp, path)
}

/// Writes `value` as JSON.
pub fn write_json(path: &Path, value: &impl Serialize, mode: u32) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    write_file(path, &bytes, mode)
}

/// Reads JSON; `None` when the file is absent or not valid.
#[must_use]
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Removes a file; absent is fine.
pub fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}
