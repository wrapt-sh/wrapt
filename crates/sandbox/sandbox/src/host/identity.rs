//! The agent account as the operating system knows it: its uid and home,
//! resolved before anything runs as that user. Injectable, so tests never need a real account.

use std::path::{Path, PathBuf};

/// A resolved account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentIdentity {
    pub user: String,
    pub uid: u32,
    pub home: PathBuf,
}

impl AgentIdentity {
    /// The per-user runtime directory systemd and rootless container tools use.
    #[must_use]
    pub fn runtime_dir(&self) -> PathBuf {
        PathBuf::from(format!("/run/user/{}", self.uid))
    }
}

/// Resolves an account name. `None` when the account does not exist or cannot be read.
pub trait IdentityLookup: Send + Sync {
    fn lookup(&self, user: &str) -> Option<AgentIdentity>;
}

/// The entry of `user` in `/etc/passwd` text: `name:x:uid:gid:gecos:home:shell`.
#[must_use]
pub fn parse_passwd_entry(passwd: &str, user: &str) -> Option<AgentIdentity> {
    passwd
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .find_map(|line| {
            let f: Vec<&str> = line.split(':').collect();
            if f.first().copied() != Some(user) {
                return None;
            }
            let uid = f.get(2)?.parse::<u32>().ok()?;
            let home = f.get(5).copied().unwrap_or("").trim();
            Some(AgentIdentity {
                user: user.to_owned(),
                uid,
                home: if home.is_empty() {
                    PathBuf::from("/")
                } else {
                    PathBuf::from(home)
                },
            })
        })
}

/// The real lookup: `/etc/passwd` first, then (macOS keeps accounts in the directory service)
/// `id -u` with the conventional `/Users/<user>` home.
#[derive(Debug, Clone, Default)]
pub struct SystemIdentity {
    passwd: Option<PathBuf>,
}

impl SystemIdentity {
    /// Read `path` instead of `/etc/passwd` (tests).
    #[must_use]
    pub fn with_passwd_file(path: &Path) -> Self {
        Self {
            passwd: Some(path.to_path_buf()),
        }
    }
}

impl IdentityLookup for SystemIdentity {
    fn lookup(&self, user: &str) -> Option<AgentIdentity> {
        let file = self
            .passwd
            .clone()
            .unwrap_or_else(|| PathBuf::from("/etc/passwd"));
        if let Some(found) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| parse_passwd_entry(&t, user))
        {
            return Some(found);
        }
        if self.passwd.is_some() || user.starts_with('-') {
            return None;
        }
        let out = std::process::Command::new("id")
            .args(["-u", "--", user])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        let uid = String::from_utf8(out.stdout).ok()?.trim().parse().ok()?;
        let home = if cfg!(target_os = "macos") {
            format!("/Users/{user}")
        } else {
            format!("/home/{user}")
        };
        Some(AgentIdentity {
            user: user.to_owned(),
            uid,
            home: PathBuf::from(home),
        })
    }
}
