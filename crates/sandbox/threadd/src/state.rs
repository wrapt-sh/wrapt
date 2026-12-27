//! Window/driver status and pane changes shared with G5 and AG6c.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{broadcast, watch};

pub use crate::git_status::GitPoke;
use wrapt_tunnel_api::proto::Status;

/// One pane in the persistent thread session, suitable for pipe-pane and recording sizes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pane {
    /// tmux's stable pane target, such as `%0`.
    pub id: String,
    /// Current window name.
    pub window: String,
    /// Window index, used to preserve the window bar's order.
    pub window_index: u32,
    /// Width in character cells.
    pub cols: u32,
    /// Height in character cells.
    pub rows: u32,
}

/// A pane was added, removed, resized or renamed. Lagged subscribers rescan [`State::panes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneChange {
    /// Start observing a newly created pane.
    Added(Pane),
    /// The pane's dimensions or window metadata changed.
    Changed(Pane),
    /// Finish observing a pane that no longer exists.
    Removed(Pane),
}

struct Inner {
    status: watch::Sender<Status>,
    /// A switch to the console waits for the chat's turn to end (the agent window says so).
    console_waiting: std::sync::atomic::AtomicBool,
    panes: Mutex<Vec<Pane>>,
    changes: broadcast::Sender<PaneChange>,
    dropped: AtomicU64,
    generation: AtomicU64,
    reconnects: AtomicU64,
    hooks: AtomicU64,
    git: broadcast::Sender<GitPoke>,
}

/// Observable daemon state. Clones refer to the same state; snapshots never hold locks over I/O.
#[derive(Clone)]
pub struct State(Arc<Inner>);

impl Default for State {
    fn default() -> Self {
        let (status, _) = watch::channel(Status {
            windows: Vec::new(),
            driver: "none".into(),
            // This threadd opens and closes console tabs (OS5c-3).
            tabs: true,
            setup: String::new(),
        });
        let (changes, _) = broadcast::channel(256);
        Self(Arc::new(Inner {
            status,
            console_waiting: std::sync::atomic::AtomicBool::new(false),
            panes: Mutex::new(Vec::new()),
            changes,
            dropped: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            reconnects: AtomicU64::new(0),
            hooks: AtomicU64::new(0),
            git: broadcast::channel(64).0,
        }))
    }
}

impl State {
    /// Number of hook messages received by the agent socket service.
    #[must_use]
    pub fn hook_count(&self) -> u64 {
        self.0.hooks.load(Ordering::Relaxed)
    }

    /// Ask the git status reporter to report (see [`GitPoke`]). Costs nothing without one.
    pub fn poke_git(&self, poke: GitPoke) {
        let _ = self.0.git.send(poke);
    }

    /// Pokes for the git status reporter. A lagged receiver treats the loss as `Now`.
    #[must_use]
    pub fn subscribe_git(&self) -> broadcast::Receiver<GitPoke> {
        self.0.git.subscribe()
    }

    pub(crate) fn count_hook(&self) {
        self.0.hooks.fetch_add(1, Ordering::Relaxed);
    }
    /// Publishes the current driver (AG6c's integration point).
    pub fn set_driver(&self, driver: &str) {
        self.0.status.send_if_modified(|s| {
            if s.driver == driver {
                false
            } else {
                driver.clone_into(&mut s.driver);
                true
            }
        });
    }

    /// The setup tab's state: `running` while a setup run is in progress, `failed` while the
    /// window of a failed run is open, else empty.
    pub fn set_setup(&self, setup: &str) {
        self.0.status.send_if_modified(|s| {
            if s.setup == setup {
                false
            } else {
                setup.clone_into(&mut s.setup);
                true
            }
        });
    }

    /// A switch to the console waits for the chat's turn to end.
    pub fn set_console_waiting(&self, waiting: bool) {
        self.0.console_waiting.store(waiting, Ordering::Relaxed);
    }

    /// Whether a switch to the console waits for the chat's turn to end.
    #[must_use]
    pub fn console_waiting(&self) -> bool {
        self.0.console_waiting.load(Ordering::Relaxed)
    }

    /// Latest window names and driver.
    #[must_use]
    pub fn status(&self) -> Status {
        self.0.status.borrow().clone()
    }

    /// Latest complete pane snapshot. Subscribe before taking the snapshot to avoid gaps.
    #[must_use]
    pub fn panes(&self) -> Vec<Pane> {
        self.0
            .panes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Per-pane notifications for the recorder. On lag, reconcile with [`Self::panes`].
    #[must_use]
    pub fn subscribe_pane_changes(&self) -> broadcast::Receiver<PaneChange> {
        self.0.changes.subscribe()
    }

    /// Input bytes discarded by threadd's read-only enforcement (independent of tmux's -r).
    #[must_use]
    pub fn dropped_readonly_bytes(&self) -> u64 {
        self.0.dropped.load(Ordering::Relaxed)
    }

    /// Number of control-mode attachments, including restarts.
    #[must_use]
    pub fn control_generation(&self) -> u64 {
        self.0.generation.load(Ordering::Relaxed)
    }

    /// Tunnel reconnect attempts after a connection ends.
    #[must_use]
    pub fn reconnects(&self) -> u64 {
        self.0.reconnects.load(Ordering::Relaxed)
    }

    pub(crate) fn subscribe_status(&self) -> watch::Receiver<Status> {
        self.0.status.subscribe()
    }
    pub(crate) fn count_dropped(&self, n: usize) {
        self.0.dropped.fetch_add(n as u64, Ordering::Relaxed);
    }
    pub(crate) fn attached(&self) {
        self.0.generation.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn reconnected(&self) {
        self.0.reconnects.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn update(&self, windows: &[String], panes: Vec<Pane>) {
        self.0.status.send_if_modified(|s| {
            // A failed run's window that someone closed (here or over SSH) is no setup tab.
            let failed_gone = s.setup == "failed" && !windows.iter().any(|w| w == "setup");
            if failed_gone {
                s.setup.clear();
            }
            if s.windows == windows {
                failed_gone
            } else {
                s.windows = windows.to_vec();
                true
            }
        });
        let mut old = self
            .0
            .panes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for pane in &panes {
            match old.iter().find(|p| p.id == pane.id) {
                None => {
                    let _ = self.0.changes.send(PaneChange::Added(pane.clone()));
                }
                Some(previous) if previous != pane => {
                    let _ = self.0.changes.send(PaneChange::Changed(pane.clone()));
                }
                Some(_) => {}
            }
        }
        for pane in old
            .iter()
            .filter(|p| !panes.iter().any(|new| new.id == p.id))
        {
            let _ = self.0.changes.send(PaneChange::Removed(pane.clone()));
        }
        *old = panes;
    }
}
