//! The helper's install journal (plan D4a). Per grant two files under `<home>/installs/`:
//!
//! * `<grant>.json` ([`InstallRecord`], 0644): the public status. **Its existence is what makes a
//!   grant spent for the helper**; it never holds the setup hash.
//! * `<grant>.grant` (0600): the verified grant, kept so an interrupted install can resume.
//!
//! The private file is written first, so a crash between the two leaves a grant that is still
//! unspent (its request file is still in the spool). Every write is durable: temporary file,
//! fsync, rename, fsync of the directory.

use std::{
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use wrapt_runner_link::agent::{GrantOp, HomeGrant, HomeReason, InstallState, InstallStatus};

/// The public journal entry of one accepted grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRecord {
    /// The grant id.
    pub grant: String,
    /// `install` or `remove`.
    pub op: GrantOp,
    /// Where it is. `queued` is the plan's `started`: accepted, nothing run yet.
    pub state: InstallState,
    /// For `failed`: the stable code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<HomeReason>,
    /// For `failed`: one line of words, never a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Unix seconds the helper accepted the grant.
    pub accepted_at: i64,
    /// Unix seconds of the last change.
    pub updated_at: i64,
    /// `server up` was started for this install and the stack has not been taken down: this
    /// install owns the stack's containers and volumes.
    #[serde(default)]
    pub stack_started: bool,
    /// The firewall rule `ufw allow 443/tcp` was added by this install and not yet deleted.
    #[serde(default)]
    pub ufw_added: bool,
    /// A `remove` grant took this install's stack down.
    #[serde(default)]
    pub removed: bool,
    /// For `remove`: the install it targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// A newer install claimed this (left) install's stack and is replacing it: it is the left
    /// owner for that install whatever is left of its marker (OV4g4 D1c).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<String>,
    /// A `remove` grant claimed this install's stack and is taking it down (OV4g4 follow-up,
    /// D4): the removal grant that did. Set before anything is taken down, so a removal cut at
    /// any point can be finished by the next run or by a later removal grant of the install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removal_by: Option<String>,
    /// Unix seconds `server down` finished for this install (or was recognised as finished):
    /// journaled before anything of the stack home is deleted, so a stack home left half
    /// deleted never makes the takedown run again (it needs the Compose file and `.env`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_down_at: Option<i64>,
}

impl InstallRecord {
    /// A fresh entry for a verified grant.
    #[must_use]
    pub fn accepted(grant: &HomeGrant, now: i64) -> Self {
        Self {
            grant: grant.grant.clone(),
            op: grant.op,
            state: InstallState::Queued,
            reason: None,
            message: None,
            accepted_at: now,
            updated_at: now,
            stack_started: false,
            ufw_added: false,
            removed: false,
            target: grant.install.clone(),
            replaced_by: None,
            removal_by: None,
            taken_down_at: None,
        }
    }

    /// The entry ended (`ready` or `failed`).
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(self.state, InstallState::Ready | InstallState::Failed)
    }

    /// This entry owns a stack: an install whose `server up` ran and was not taken down.
    #[must_use]
    pub fn owns_stack(&self) -> bool {
        self.op == GrantOp::Install && self.stack_started && !self.removed
    }

    /// What `GET /agent/v1/home/installs/{grant}` answers.
    #[must_use]
    pub fn status(&self) -> InstallStatus {
        InstallStatus {
            grant: self.grant.clone(),
            state: self.state,
            reason: self.reason,
            message: self.message.clone(),
        }
    }
}

/// `<home>/installs`.
#[must_use]
pub fn installs_dir(home: &Path) -> PathBuf {
    home.join("installs")
}

/// A grant id as the grammar of the grant allows it in a file name (a lower-case UUID).
#[must_use]
pub fn valid_grant_id(id: &str) -> bool {
    id.len() == 36
        && id
            .bytes()
            .all(|b| b == b'-' || b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `<home>/installs/<grant>.json`, the public entry; `None` for an id that is not a UUID.
#[must_use]
pub fn record_path(home: &Path, grant: &str) -> Option<PathBuf> {
    valid_grant_id(grant).then(|| installs_dir(home).join(format!("{grant}.json")))
}

/// `<home>/installs/<grant>.grant`, the private grant (0600).
#[must_use]
pub fn private_path(home: &Path, grant: &str) -> Option<PathBuf> {
    valid_grant_id(grant).then(|| installs_dir(home).join(format!("{grant}.grant")))
}

/// Whether the helper's journal holds `grant`: it is spent for the helper.
#[must_use]
pub fn is_spent(home: &Path, grant: &str) -> bool {
    record_path(home, grant).is_some_and(|p| p.exists())
}

/// The entry of `grant`, when there is one.
#[must_use]
pub fn read_record(home: &Path, grant: &str) -> Option<InstallRecord> {
    serde_json::from_slice(&std::fs::read(record_path(home, grant)?).ok()?).ok()
}

/// The status of `grant` as the helper's journal has it (what the agent reports).
#[must_use]
pub fn status_of(home: &Path, grant: &str) -> Option<InstallStatus> {
    read_record(home, grant).map(|r| r.status())
}

/// Every entry, oldest accepted first.
#[must_use]
pub fn list_records(home: &Path) -> Vec<InstallRecord> {
    let Ok(dir) = std::fs::read_dir(installs_dir(home)) else {
        return Vec::new();
    };
    let mut records: Vec<InstallRecord> = dir
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
        .collect();
    records.sort_by(|a, b| (a.accepted_at, &a.grant).cmp(&(b.accepted_at, &b.grant)));
    records
}

/// Whether any entry owns a stack ([`InstallRecord::owns_stack`]).
#[must_use]
pub fn owns_stack(home: &Path) -> bool {
    list_records(home).iter().any(InstallRecord::owns_stack)
}

/// The verified grant of `grant`, from its private file.
#[must_use]
pub fn read_grant(home: &Path, grant: &str) -> Option<HomeGrant> {
    serde_json::from_slice(&std::fs::read(private_path(home, grant)?).ok()?).ok()
}

/// Creates the helper's directories.
///
/// # Errors
/// The I/O error.
pub fn ensure_dirs(home: &Path) -> std::io::Result<()> {
    for dir in [home.to_owned(), installs_dir(home), home.join("bin")] {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(dir)?;
    }
    Ok(())
}

/// Writes `bytes` durably: temporary file in the same directory, fsync, rename, fsync of the
/// directory.
///
/// # Errors
/// The I/O error.
pub fn write_durable(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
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
    drop(file);
    std::fs::rename(&tmp, path)?;
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Writes the private grant (0600), then the public entry: the grant is spent once the second
/// file exists.
///
/// # Errors
/// The I/O error.
pub fn accept(home: &Path, grant: &HomeGrant, record: &InstallRecord) -> std::io::Result<()> {
    let bad = || std::io::Error::other("not a grant id");
    let private = serde_json::to_vec(grant).map_err(std::io::Error::other)?;
    write_durable(
        &private_path(home, &grant.grant).ok_or_else(bad)?,
        &private,
        0o600,
    )?;
    write_record(home, record)
}

/// Rewrites the public entry durably.
///
/// # Errors
/// The I/O error.
pub fn write_record(home: &Path, record: &InstallRecord) -> std::io::Result<()> {
    let path =
        record_path(home, &record.grant).ok_or_else(|| std::io::Error::other("not a grant id"))?;
    let bytes = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    write_durable(&path, &bytes, 0o644)
}
