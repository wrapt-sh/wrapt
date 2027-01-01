//! The record of the provider calls of a paired runner (ADR-0117 section 5, the paired runner
//! after a restart).
//!
//! The core lets a new process take a runner over only when no call of the former one can still be
//! in flight. It cannot see that, so it waits [`MAX_OPERATION`] after the lease ran out. The
//! machine can see it, and this record is what it sees it by:
//!
//! * **The lock.** A process holds a lock on the state folder for as long as it lives. The kernel
//!   gives it back when the process ends, however it ends, so the process that holds it now knows
//!   that every earlier one has ended and begins no more calls.
//! * **The calls.** A call that an ended process began can go on in the Docker daemon. So each
//!   call is written down (and synced) before it begins, and struck out only on a definite answer
//!   of Docker, success or refusal. A call that was given up (a timeout, a lost connection, a
//!   cancelled future) stays for twice [`MAX_OPERATION`]: a provider call makes its last change at
//!   most once that time after its first one, and a later change is written down as a call of its
//!   own ([`Scope::open`]). The assumption is the one of the core's wait: Docker needs at most
//!   [`MAX_OPERATION`] for one request.
//! * **The boot.** The record names the boot it was written in. After a restart of the computer
//!   nothing of before runs, the Docker daemon included, and no container of ours starts by itself
//!   (see `local::bollard`), so the calls of an earlier boot are struck out.
//!
//! [`CallRecord::claim`] is the statement "the earlier owners of this state folder have ended and
//! no call of theirs is in flight". Whatever is missing, unreadable or of an unknown form means no
//! claim, and the long wait stays.

use std::{
    collections::BTreeSet,
    fs::File,
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::MAX_OPERATION;
use crate::home::journal::write_durable;

/// The form of the record; another one is not read.
const VERSION: u32 = 1;
/// How many earlier owners the record keeps.
const OWNERS: usize = 16;
/// How long after its first change an unanswered call still counts (see the module).
const OVER: Duration = MAX_OPERATION.saturating_mul(2);
/// What [`Uptime`] can be behind: Linux tells it in hundredths of a second.
const UPTIME_STEP: Duration = Duration::from_millis(10);

/// Time since this computer started, or `None` when it cannot be told.
pub type Uptime = Arc<dyn Fn() -> Option<Duration> + Send + Sync>;

/// What tells this run of this computer from any other.
#[derive(Clone)]
pub struct Computer {
    boot: String,
    machine: String,
    uptime: Uptime,
}

impl std::fmt::Debug for Computer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Computer").finish_non_exhaustive()
    }
}

impl Computer {
    /// A computer with the given ids. `uptime` must go on while the computer sleeps.
    #[must_use]
    pub fn new(boot: impl Into<String>, machine: impl Into<String>, uptime: Uptime) -> Self {
        Self {
            boot: boot.into(),
            machine: machine.into(),
            uptime,
        }
    }

    /// This computer: Linux only, `None` when one of its ids cannot be read.
    #[must_use]
    pub fn this() -> Option<Self> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let id = |path: &str| {
            std::fs::read_to_string(path)
                .ok()
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
        };
        Some(Self {
            boot: id("/proc/sys/kernel/random/boot_id")?,
            machine: id("/etc/machine-id")?,
            uptime: Arc::new(|| {
                // The first field is the boot time clock, which goes on during a suspend.
                let text = std::fs::read_to_string("/proc/uptime").ok()?;
                let seconds: f64 = text.split_whitespace().next()?.parse().ok()?;
                Duration::try_from_secs_f64(seconds).ok()
            }),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u32,
    machine: String,
    boot: String,
    /// The lease owners that served with this state folder, the newest last.
    owners: Vec<String>,
    calls: Vec<Call>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    id: u64,
    /// Milliseconds after the start of the boot the record names.
    began_ms: u64,
}

struct State {
    saved: Saved,
    next: u64,
    /// The file on the disk names an owner of this process: a later process would speak for it.
    listed: bool,
    /// This process served with something the record says nothing about ([`CallRecord::withdraw`]).
    withdrawn: bool,
}

/// The earlier owners of this state folder have ended, and no call of theirs is in flight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    pub owners: Vec<String>,
    /// When this process took the lock, on the core's clock and never later than it really did.
    /// Each earlier owner had ended by then. `None` before [`CallRecord::core_says`].
    pub locked_at: Option<Timestamp>,
}

/// The record could neither be written nor removed: what it says would be wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the runner cannot write to its state folder")]
pub struct RecordStuck;

/// See the module.
pub struct CallRecord {
    path: PathBuf,
    computer: Computer,
    /// Held until the process ends.
    _lock: File,
    locked_at: Duration,
    /// [`Claim::locked_at`].
    core_locked_at: OnceLock<Timestamp>,
    /// The owners the record named when this process took the lock.
    earlier: Vec<String>,
    state: Mutex<State>,
}

impl CallRecord {
    /// Takes the lock of the state folder `dir` and reads what earlier processes left. `None` when
    /// another process holds the lock, or the folder or the clock cannot be used: there is no
    /// record then, and no claim.
    #[must_use]
    pub fn open(dir: &Path, computer: Computer) -> Option<Arc<Self>> {
        let lock = File::open(dir).and_then(|folder| {
            folder.try_lock()?;
            Ok(folder)
        });
        let lock = match lock {
            Ok(lock) => lock,
            Err(error) => {
                tracing::warn!(%error, "the runner's state folder could not be locked; after a restart this runner waits until its lease has run out");
                return None;
            }
        };
        let locked_at = (computer.uptime)()?;
        let path = dir.join("calls.json");
        let saved = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
            .filter(|saved| saved.version == VERSION && saved.machine == computer.machine);
        let (earlier, calls) = match saved {
            Some(saved) if saved.boot == computer.boot => (saved.owners, saved.calls),
            // The computer restarted: nothing of before runs.
            Some(saved) => (saved.owners, Vec::new()),
            None => (Vec::new(), Vec::new()),
        };
        let next = calls.iter().map(|c| c.id).max().map_or(0, |id| id + 1);
        Some(Arc::new(Self {
            path,
            locked_at,
            core_locked_at: OnceLock::new(),
            state: Mutex::new(State {
                saved: Saved {
                    version: VERSION,
                    machine: computer.machine.clone(),
                    boot: computer.boot.clone(),
                    owners: earlier.clone(),
                    calls,
                },
                next,
                listed: false,
                withdrawn: false,
            }),
            computer,
            _lock: lock,
            earlier,
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self, saved: &Saved) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(saved).map_err(std::io::Error::other)?;
        write_durable(&self.path, &bytes, 0o600)
    }

    /// Adds the lease owner `owner` of this process to the record, before its first poll. When
    /// that fails the record never speaks for it.
    pub fn serve_as(&self, owner: &str) {
        let mut state = self.state();
        if state.withdrawn {
            return;
        }
        state.saved.owners.retain(|o| o != owner);
        state.saved.owners.push(owner.to_owned());
        let extra = state.saved.owners.len().saturating_sub(OWNERS + 1);
        state.saved.owners.drain(..extra);
        match self.write(&state.saved) {
            Ok(()) => state.listed = true,
            Err(error) => {
                state.listed = self.names_this_process();
                tracing::warn!(%error, "the record of this runner's calls could not be written; after a restart it waits until its lease has run out");
            }
        }
    }

    /// This process serves with another backend than the Docker daemon of this computer, which can
    /// go on when the computer restarts. Neither it nor a later process speaks for an earlier one
    /// then.
    ///
    /// # Errors
    /// [`RecordStuck`] when the file names this process's owner and cannot be removed.
    pub fn withdraw(&self) -> Result<(), RecordStuck> {
        let mut state = self.state();
        state.withdrawn = true;
        state.listed = false;
        let _ = std::fs::remove_file(&self.path);
        if self.names_this_process() {
            return Err(RecordStuck);
        }
        Ok(())
    }

    /// Whether a later process would read an owner of this process in the file.
    fn names_this_process(&self) -> bool {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice::<Saved>(&bytes)
                .is_ok_and(|saved| saved.owners.iter().any(|o| !self.earlier.contains(o))),
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        }
    }

    /// Writes down a call that is about to begin.
    ///
    /// # Errors
    /// [`RecordStuck`] when the file names this process's owner and can neither be written nor
    /// removed: a later process would read in it that no call is open. When it can be removed, the
    /// call goes on without a record, and there is no claim after a restart.
    fn begin(&self) -> Result<u64, RecordStuck> {
        let mut state = self.state();
        if state.withdrawn {
            return Ok(state.next);
        }
        let now = (self.computer.uptime)();
        if let Some(now) = now {
            state.saved.calls.retain(|c| !over(c, now));
        }
        let id = state.next;
        state.next += 1;
        state.saved.calls.push(Call {
            id,
            // Without a clock the call never grows old.
            began_ms: now.map_or(u64::MAX, millis),
        });
        let Err(error) = self.write(&state.saved) else {
            state.listed = true;
            return Ok(id);
        };
        if self.names_this_process() {
            let _ = std::fs::remove_file(&self.path);
            if self.names_this_process() {
                state.saved.calls.retain(|c| c.id != id);
                tracing::error!(%error, "the record of this runner's calls can neither be written nor removed");
                return Err(RecordStuck);
            }
        }
        state.listed = false;
        tracing::warn!(%error, "the record of this runner's calls could not be written; the call goes on without it");
        Ok(id)
    }

    /// Strikes out a call that Docker answered. A failed write leaves it on the disk as open.
    fn end(&self, id: u64) {
        let mut state = self.state();
        state.saved.calls.retain(|c| c.id != id);
        if state.listed
            && let Err(error) = self.write(&state.saved)
        {
            tracing::warn!(%error, "the end of a runner's call could not be written down");
        }
    }

    /// What this process can say about the earlier owners now: `None` while a call may still be in
    /// flight, and for as long as the record does not hold.
    #[must_use]
    pub fn claim(&self) -> Option<Claim> {
        let state = self.state();
        let now = (self.computer.uptime)()?;
        if !state.listed || self.earlier.is_empty() {
            return None;
        }
        if state.saved.calls.iter().any(|c| !over(c, now)) {
            return None;
        }
        Some(Claim {
            owners: self.earlier.clone(),
            locked_at: self.core_locked_at.get().copied(),
        })
    }

    /// The core said that its clock shows `now`, in an answer that has just arrived. The clock
    /// showed that before the arrival, so the time from the lock to the arrival, taken off it,
    /// gives a time that is never later than the lock, however long the answer took. The first
    /// answer is the one that counts.
    pub fn core_says(&self, now: Timestamp) {
        let since_lock = (self.computer.uptime)()
            .and_then(|up| up.checked_sub(self.locked_at))
            .and_then(|held| jiff::SignedDuration::try_from(held + UPTIME_STEP).ok());
        if let Some(since_lock) = since_lock
            && let Ok(locked_at) = now.checked_sub(since_lock)
        {
            let _ = self.core_locked_at.set(locked_at);
        }
    }

    /// Whether the call `id` may make another change: it began its first one less than
    /// [`MAX_OPERATION`] ago.
    fn goes_on(&self, id: u64) -> bool {
        let state = self.state();
        let Some(now) = (self.computer.uptime)().filter(|_| !state.withdrawn) else {
            return true;
        };
        let mut calls = state.saved.calls.iter();
        calls.any(|c| c.id == id && age(c, now) < MAX_OPERATION)
    }

    /// Runs one provider call. What it changes in Docker goes through [`Scope::change`] and is one
    /// open call, from its first change to the end of `call`, when Docker answered everything.
    pub(super) async fn scope<T>(self: &Arc<Self>, call: impl Future<Output = T>) -> T {
        let scope = Arc::new(Scope::new(self.clone()));
        let out = SCOPE.scope(scope.clone(), call).await;
        // Not reached when the caller drops this future: the call stays open then.
        scope.close();
        out
    }

    /// The running provider call, or `None` outside of one.
    pub(crate) fn current() -> Option<Arc<Scope>> {
        SCOPE.try_with(Arc::clone).ok()
    }
}

fn age(call: &Call, now: Duration) -> Duration {
    Duration::from_millis(millis(now).saturating_sub(call.began_ms))
}

/// A call that no longer counts.
fn over(call: &Call, now: Duration) -> bool {
    age(call, now) >= OVER
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

tokio::task_local! {
    static SCOPE: Arc<Scope>;
}

/// The changes of one provider call.
pub(crate) struct Scope {
    record: Arc<CallRecord>,
    /// What the record knows this provider call as, the newest last.
    calls: Mutex<Vec<u64>>,
    /// Docker did not answer a change: it may go on.
    unanswered: AtomicBool,
    /// Containers this call started that work on their own until they end.
    running: Mutex<BTreeSet<String>>,
}

impl Scope {
    pub(crate) fn new(record: Arc<CallRecord>) -> Self {
        Self {
            record,
            calls: Mutex::default(),
            unanswered: AtomicBool::new(false),
            running: Mutex::default(),
        }
    }

    /// Writes the call down before its first change, and once more before a change that comes later
    /// than [`MAX_OPERATION`] after it: the computer slept meanwhile, and no timer of this process
    /// ran.
    pub(crate) fn open(&self) -> Result<(), RecordStuck> {
        let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        if !calls.last().is_some_and(|id| self.record.goes_on(*id)) {
            calls.push(self.record.begin()?);
        }
        Ok(())
    }

    /// Runs one change. It counts as unanswered unless `answered` says that the result is an
    /// answer of Docker, also when this future is dropped.
    pub(crate) async fn change<T>(
        &self,
        change: impl Future<Output = T>,
        answered: impl FnOnce(&T) -> bool,
    ) -> T {
        struct Pending<'a>(&'a AtomicBool, bool);
        impl Drop for Pending<'_> {
            fn drop(&mut self) {
                if !self.1 {
                    self.0.store(true, Ordering::SeqCst);
                }
            }
        }
        let mut pending = Pending(&self.unanswered, false);
        let out = change.await;
        pending.1 = answered(&out);
        out
    }

    /// The container `name` works on its own from now on.
    pub(crate) fn started(&self, name: &str) {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned());
    }

    /// The container `name` has ended or is gone.
    pub(crate) fn ended(&self, name: &str) {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
    }

    /// Strikes the call out when nothing of it can still be in flight.
    pub(crate) fn close(&self) {
        let calls = std::mem::take(&mut *self.calls.lock().unwrap_or_else(PoisonError::into_inner));
        let running = !self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty();
        if running || self.unanswered.load(Ordering::SeqCst) {
            return;
        }
        for call in calls {
            self.record.end(call);
        }
    }
}
