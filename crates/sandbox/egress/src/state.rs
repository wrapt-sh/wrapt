//! The egress state and its fail-closed rules (AG3 plan D6, ADR-0055 section 1).
//!
//! - Before the first successful directory fetch every connection is refused.
//! - When the core is unreachable the last good snapshot keeps serving established sandboxes.
//! - A sandbox removed from the directory is refused at once, and its tunnels are cancelled.
//! - A cached token is used only until its `expires_at`; a `410` drops it at once.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use tokio::sync::Notify;
use wrapt_egress_api::EffectivePolicy;
use wrapt_egress_api::internal::{DirectoryResponse, Integrations, SessionResponse};

use crate::exchange::Tunnels;
use wrapt_egress_api::internal::Channel;

/// How long the core may stay unreachable before the first `core_unreachable` warning, and the
/// gap between later ones.
const UNREACHABLE_AFTER: Duration = Duration::from_secs(60);

/// One bound sandbox as the last directory fetch described it.
#[derive(Debug)]
pub struct SandboxEntry {
    /// The sandbox id.
    pub sandbox: String,
    /// The subject it acts for.
    pub subject: String,
    /// Its effective policy.
    pub policy: EffectivePolicy,
    /// What it may reach through the injecting routes: the credential ids.
    pub integrations: Integrations,
}

impl SandboxEntry {
    /// Whether the credential `id` is granted to this sandbox.
    #[must_use]
    pub fn grants(&self, id: &str) -> bool {
        self.integrations.grants(id)
    }
}

/// A session as the injecting routes use it. Holds credentials: `Debug` redacts them.
pub struct CachedSession {
    /// The agent token.
    pub token: String,
    /// The credentials by id (OS7d-1), for the named routes.
    pub credentials: BTreeMap<String, String>,
    /// When the token expires.
    pub expires_at: Timestamp,
    /// The grant the token belongs to.
    pub grant_id: String,
}

impl CachedSession {
    /// The credential `id`, when the core sent it.
    #[must_use]
    pub fn credential(&self, id: &str) -> Option<&str> {
        self.credentials.get(id).map(String::as_str)
    }
}

impl fmt::Debug for CachedSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedSession")
            .field("token", &"[redacted]")
            .field("credentials", &self.credentials.keys().collect::<Vec<_>>())
            .field("expires_at", &self.expires_at)
            .field("grant_id", &self.grant_id)
            .finish()
    }
}

/// Why a source address maps to no sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No directory has been fetched yet.
    NotReady,
    /// The address is bound to no sandbox.
    UnknownSource,
}

impl Refusal {
    /// The log and body name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotReady => "egress_not_ready",
            Self::UnknownSource => "unknown_source",
        }
    }
}

#[derive(Debug, Default)]
struct Snapshot {
    by_addr: HashMap<IpAddr, Arc<SandboxEntry>>,
    sandboxes: HashMap<String, Arc<SandboxEntry>>,
}

#[derive(Default)]
struct Slot {
    session: Option<Arc<CachedSession>>,
    last_attempt: Option<Instant>,
    /// The last attempt failed (or found nothing): retry sooner than the poll interval.
    unhealthy: bool,
}

#[derive(Debug, Default)]
struct Health {
    last_ok: Option<Instant>,
    last_warning: Option<Instant>,
}

/// Everything the proxy and the injecting routes consult.
#[derive(Default)]
pub struct State {
    snapshot: RwLock<Option<Arc<Snapshot>>>,
    sessions: Mutex<HashMap<String, Slot>>,
    health: Mutex<Health>,
    wake_sessions: Notify,
    tunnels: Arc<Tunnels>,
    /// Injecting route host to the credential id it injects.
    routes: RwLock<HashMap<String, String>>,
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State").finish_non_exhaustive()
    }
}

impl State {
    /// A state with no directory.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Names the injecting routes' credentials, by host, so a withdrawn grant cuts the right
    /// exchanges.
    pub fn set_routes(&self, routes: impl IntoIterator<Item = (String, String)>) {
        *self
            .routes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = routes.into_iter().collect();
    }

    fn credential_of_host(&self, host: &str) -> Option<String> {
        self.routes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(host)
            .cloned()
    }

    /// The registry of open exchanges.
    #[must_use]
    pub fn tunnels(&self) -> &Arc<Tunnels> {
        &self.tunnels
    }

    /// The sandbox bound to `source`.
    ///
    /// # Errors
    ///
    /// [`Refusal::NotReady`] before the first directory, [`Refusal::UnknownSource`] for an
    /// address no sandbox owns.
    pub fn lookup(&self, source: IpAddr) -> Result<Arc<SandboxEntry>, Refusal> {
        let guard = self
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let snapshot = guard.as_ref().ok_or(Refusal::NotReady)?;
        snapshot
            .by_addr
            .get(&source.to_canonical())
            .cloned()
            .ok_or(Refusal::UnknownSource)
    }

    /// The ids of the sandboxes in the current snapshot.
    #[must_use]
    pub fn sandbox_ids(&self) -> Vec<String> {
        self.snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|s| s.sandboxes.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Replaces the snapshot with a successful directory answer, forgets the sessions of removed
    /// sandboxes, wakes the session poller for new ones, and cancels the exchanges whose sandbox is
    /// gone, whose host the new policy no longer allows, or whose credential grant went.
    pub fn apply_directory(&self, directory: DirectoryResponse) {
        let mut next = Snapshot::default();
        for s in directory.sandboxes {
            let entry = Arc::new(SandboxEntry {
                sandbox: s.sandbox.clone(),
                subject: s.subject,
                policy: s.policy,
                integrations: s.integrations,
            });
            for addr in s.addresses {
                next.by_addr.insert(addr.to_canonical(), entry.clone());
            }
            next.sandboxes.insert(s.sandbox, entry);
        }
        let next = Arc::new(next);
        let mut new_binding = false;
        {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.retain(|id, _| next.sandboxes.contains_key(id));
            for id in next.sandboxes.keys() {
                if !sessions.contains_key(id) {
                    sessions.insert(id.clone(), Slot::default());
                    new_binding = true;
                }
            }
        }
        // Publish first, then cancel: a connection that decided on the old snapshot and registers
        // after this pass is caught by `recheck` in the proxy, which asks the new one.
        *self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(next.clone());
        self.tunnels.cancel_where(|meta| {
            let Some(entry) = next.sandboxes.get(&meta.sandbox) else {
                return true;
            };
            match meta.channel {
                Channel::Connect | Channel::Http => {
                    !entry.policy.connect(&meta.host, meta.port).is_allow()
                }
                // A host that names no route is cut: nothing could have granted it.
                Channel::Credential => self
                    .credential_of_host(&meta.host)
                    .is_none_or(|id| !entry.grants(&id)),
                Channel::Mcp | Channel::Fetch => false,
            }
        });
        let mut health = self
            .health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        health.last_ok = Some(Instant::now());
        health.last_warning = None;
        drop(health);
        if new_binding {
            self.wake_sessions.notify_one();
        }
    }

    /// A directory fetch failed: keep the snapshot; after a minute without success warn once a
    /// minute (`core_unreachable`).
    pub fn directory_failed(&self) {
        let mut health = self
            .health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        let Some(last_ok) = health.last_ok else {
            return;
        };
        let due = now.duration_since(last_ok) >= UNREACHABLE_AFTER
            && health
                .last_warning
                .is_none_or(|w| now.duration_since(w) >= UNREACHABLE_AFTER);
        if due {
            health.last_warning = Some(now);
            tracing::warn!(
                core_unreachable = true,
                seconds = now.duration_since(last_ok).as_secs(),
                "core_unreachable: serving the last directory snapshot"
            );
        }
    }

    /// The grant of the sandbox's cached session, to stamp on its records.
    #[must_use]
    pub fn grant_id(&self, sandbox: &str) -> Option<String> {
        self.session(sandbox).map(|s| s.grant_id.clone())
    }

    /// The session to inject for `sandbox`, if it has one that has not expired.
    #[must_use]
    pub fn session(&self, sandbox: &str) -> Option<Arc<CachedSession>> {
        let slots = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = slots.get(sandbox)?.session.clone()?;
        (crate::now() < session.expires_at).then_some(session)
    }

    /// Stores a fresh session.
    pub fn store_session(&self, sandbox: &str, session: SessionResponse) {
        let mut slots = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = slots.get_mut(sandbox) {
            slot.session = Some(Arc::new(CachedSession {
                token: session.token,
                credentials: session
                    .credentials
                    .into_iter()
                    .map(|(id, c)| (id, c.token))
                    .collect(),
                expires_at: session.expires_at,
                grant_id: session.grant_id,
            }));
            slot.last_attempt = Some(Instant::now());
            slot.unhealthy = false;
        }
    }

    /// `404`: the sandbox has no grant, so no token.
    pub fn session_missing(&self, sandbox: &str) {
        self.drop_session(sandbox, false);
    }

    /// `410 grant_revoked`: the token goes at once and the sandbox's injected exchanges are cut.
    pub fn session_revoked(&self, sandbox: &str) {
        self.drop_session(sandbox, true);
    }

    fn drop_session(&self, sandbox: &str, cancel: bool) {
        {
            let mut slots = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(slot) = slots.get_mut(sandbox) {
                slot.session = None;
                slot.last_attempt = Some(Instant::now());
                slot.unhealthy = true;
            }
        }
        if cancel {
            self.tunnels.cancel_where(|meta| {
                meta.sandbox == sandbox
                    && matches!(meta.channel, Channel::Mcp | Channel::Credential)
            });
        }
    }

    /// A session request failed in transit: keep the cached token until it expires, retry soon.
    pub fn session_failed(&self, sandbox: &str) {
        let mut slots = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = slots.get_mut(sandbox) {
            slot.last_attempt = Some(Instant::now());
            slot.unhealthy = true;
        }
    }

    /// The sandboxes whose session is due: never fetched, unhealthy and past `retry`, or past
    /// `poll`.
    #[must_use]
    pub fn sessions_due(&self, poll: Duration, retry: Duration) -> Vec<String> {
        let now = Instant::now();
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(_, slot)| match slot.last_attempt {
                None => true,
                Some(at) => {
                    let wait = if slot.unhealthy { retry } else { poll };
                    now.duration_since(at) >= wait
                }
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Waits until a new binding asks for an immediate session fetch.
    pub async fn wait_for_wake(&self, at_most: Duration) {
        let _ = tokio::time::timeout(at_most, self.wake_sessions.notified()).await;
    }

    /// Asks the session poller to run now.
    pub fn wake(&self) {
        self.wake_sessions.notify_one();
    }
}

impl State {
    /// The sandbox's current entry, or `None` when it left the directory.
    #[must_use]
    pub fn entry(&self, sandbox: &str) -> Option<Arc<SandboxEntry>> {
        self.snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()?
            .sandboxes
            .get(sandbox)
            .cloned()
    }
}
