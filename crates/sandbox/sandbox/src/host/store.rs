//! Lifecycle state of the host runner: small JSON records under `<root>/state/`, written by
//! the controller (never by the agent identity), changed under a cross-process lock.
//!
//! Resources outlive a provider instance (the provider contract), so claims, machines and
//! workspaces are files, not memory. The lock is a file created exclusively; a lock older than
//! [`STALE_LOCK`] belongs to a dead holder and is taken over.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::provider::{
    ClaimRequest, Machine, MachineId, SandboxError, Workspace, WorkspaceId, WorkspaceRequest,
};

/// A lock this old is stale.
pub const STALE_LOCK: Duration = Duration::from_secs(60);
/// How long taking the lock may wait before the caller gets `Busy`.
pub const LOCK_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimRec {
    pub request: ClaimRequest,
    pub machine: Machine,
    pub epoch: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineRec {
    pub machine: Machine,
    pub attached: Option<WorkspaceId>,
    pub token: String,
    pub epoch: Option<u64>,
    /// The loopback MCP port chosen at attach.
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceRec {
    pub request: WorkspaceRequest,
    pub workspace: Workspace,
    pub attached_to: Option<MachineId>,
    pub epoch: Option<u64>,
}

/// A repository worktree made for a sandbox (so cleanup needs no command context).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRec {
    pub project: String,
    pub repo: String,
}

fn backend(e: impl std::fmt::Display) -> SandboxError {
    SandboxError::Backend(format!("host state: {e}"))
}

pub struct Store {
    dir: PathBuf,
}

/// Held while the state is read and changed; released on drop.
pub struct StoreLock {
    path: PathBuf,
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Store {
    #[must_use]
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Take the lock, waiting up to [`LOCK_WAIT`].
    ///
    /// # Errors
    /// `Busy` when it stays held; `Backend` for an unusable state directory.
    pub fn lock(&self) -> Result<StoreLock, SandboxError> {
        std::fs::create_dir_all(&self.dir).map_err(backend)?;
        let path = self.dir.join(".lock");
        let deadline = std::time::Instant::now() + LOCK_WAIT;
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut f) => {
                    let _ = writeln!(f, "{}", std::process::id());
                    return Ok(StoreLock { path });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = self.lock_age(&path).is_some_and(|age| age > STALE_LOCK);
                    if stale {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(SandboxError::Busy("host state is locked".into()));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => return Err(backend(e)),
            }
        }
    }

    /// How old the lock file is, measured against a file written now, so no wall clock is read
    /// (the file system's own clock is the one both stamps came from).
    fn lock_age(&self, lock: &Path) -> Option<Duration> {
        let now_file = self.dir.join(".now");
        std::fs::write(&now_file, b"").ok()?;
        let now = std::fs::metadata(&now_file).ok()?.modified().ok()?;
        let then = std::fs::metadata(lock).ok()?.modified().ok()?;
        now.duration_since(then).ok()
    }

    fn file(&self, kind: &str, name: &str) -> PathBuf {
        self.dir.join(kind).join(format!("{name}.json"))
    }

    /// # Errors
    /// An unreadable or corrupt record.
    pub fn get<T: DeserializeOwned>(
        &self,
        kind: &str,
        name: &str,
    ) -> Result<Option<T>, SandboxError> {
        match std::fs::read(self.file(kind, name)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(backend),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(backend(e)),
        }
    }

    /// Atomic replace.
    ///
    /// # Errors
    /// The record could not be written.
    pub fn put<T: Serialize>(&self, kind: &str, name: &str, value: &T) -> Result<(), SandboxError> {
        let path = self.file(kind, name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(backend)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(value).map_err(backend)?).map_err(backend)?;
        std::fs::rename(&tmp, &path).map_err(backend)
    }

    /// # Errors
    /// The record could not be removed.
    pub fn remove(&self, kind: &str, name: &str) -> Result<(), SandboxError> {
        match std::fs::remove_file(self.file(kind, name)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(backend(e)),
        }
    }

    /// Every record of `kind`.
    ///
    /// # Errors
    /// An unreadable or corrupt record.
    pub fn all<T: DeserializeOwned>(&self, kind: &str) -> Result<Vec<T>, SandboxError> {
        let mut names: Vec<String> = match std::fs::read_dir(self.dir.join(kind)) {
            Ok(rd) => rd
                .filter_map(Result::ok)
                .filter_map(|e| {
                    e.file_name()
                        .to_str()
                        .and_then(|n| n.strip_suffix(".json"))
                        .map(str::to_owned)
                })
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(backend(e)),
        };
        names.sort();
        let mut out = Vec::new();
        for n in names {
            if let Some(v) = self.get(kind, &n)? {
                out.push(v);
            }
        }
        Ok(out)
    }
}
