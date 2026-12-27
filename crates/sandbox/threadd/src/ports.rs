//! Linux procfs LISTEN sockets, attributed to processes rather than guessed from port numbers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use wrapt_tunnel_api::proto::{Port, Ports};

use crate::Error;

/// Procfs scanner with a configurable root for fixture trees. Runtime scanning is Linux-only.
pub struct Detector {
    root: PathBuf,
    previous: Option<BTreeSet<(u32, String)>>,
}

impl Detector {
    /// Starts a scanner; the first successful poll reports even an empty snapshot.
    #[must_use]
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().into(),
            previous: None,
        }
    }

    /// Returns a complete snapshot only when the set of `(port, process)` pairs changes.
    /// Process exit races, inaccessible fd directories and absent tcp6 tables are tolerated.
    ///
    /// # Errors
    /// Returns failures reading the proc root or a socket table other than a missing table.
    pub fn poll(&mut self) -> Result<Option<Ports>, Error> {
        let mut sockets = BTreeMap::<u64, BTreeSet<u32>>::new();
        for name in ["tcp", "tcp6"] {
            let text = match std::fs::read_to_string(self.root.join("net").join(name)) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            for line in text.lines().skip(1) {
                let fields: Vec<_> = line.split_whitespace().collect();
                if fields.get(3) != Some(&"0A") {
                    continue;
                }
                let port = fields
                    .get(1)
                    .and_then(|s| s.rsplit_once(':'))
                    .and_then(|(_, p)| u16::from_str_radix(p, 16).ok())
                    .filter(|p| *p > 1024);
                let inode = fields.get(9).and_then(|s| s.parse::<u64>().ok());
                if let (Some(port), Some(inode)) = (port, inode) {
                    sockets.entry(inode).or_default().insert(u32::from(port));
                }
            }
        }
        let mut found = BTreeSet::new();
        for process in std::fs::read_dir(&self.root)? {
            let Ok(process) = process else {
                continue;
            };
            if process
                .file_name()
                .to_string_lossy()
                .parse::<u32>()
                .is_err()
            {
                continue;
            }
            let path = process.path();
            let Ok(name) = std::fs::read_to_string(path.join("comm")) else {
                continue;
            };
            let name = name.trim();
            if name.is_empty() || excluded(name) {
                continue;
            }
            let Ok(fds) = std::fs::read_dir(path.join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                let Ok(target) = std::fs::read_link(fd.path()) else {
                    continue;
                };
                let target = target.to_string_lossy();
                let inode = target
                    .strip_prefix("socket:[")
                    .and_then(|s| s.strip_suffix(']'))
                    .and_then(|s| s.parse::<u64>().ok());
                if let Some(ports) = inode.and_then(|i| sockets.get(&i)) {
                    for port in ports {
                        found.insert((*port, name.to_owned()));
                    }
                }
            }
        }
        if self.previous.as_ref() == Some(&found) {
            return Ok(None);
        }
        let ports = Ports {
            ports: found
                .iter()
                .map(|(port, process)| Port {
                    port: *port,
                    process: process.clone(),
                })
                .collect(),
        };
        self.previous = Some(found);
        Ok(Some(ports))
    }
}

fn excluded(name: &str) -> bool {
    matches!(
        name,
        "sshd" | "dockerd" | "chronyd" | "wrapt-threadd" | "threadd"
    ) || name.starts_with("systemd")
        || name.starts_with("containerd")
}

pub(crate) async fn run(
    root: PathBuf,
    tunnel: crate::TunnelHandle,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    #[cfg(target_os = "linux")]
    {
        let mut detector = Detector::new(root);
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(2));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = crate::cancelled(&mut stop) => return,
                _ = interval.tick() => {
                    let result = tokio::task::spawn_blocking(move || {
                        let result = detector.poll();
                        (detector, result)
                    }).await;
                    match result {
                        Ok((next, result)) => {
                            detector = next;
                            match result {
                                Ok(Some(ports)) => tunnel.set_ports(ports),
                                Ok(None) => {},
                                Err(error) => tracing::warn!(%error, "cannot detect listening ports"),
                            }
                        }
                        Err(error) => { tracing::warn!(%error, "port detector stopped"); return; }
                    }
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (root, tunnel);
        crate::cancelled(&mut stop).await;
    }
}
