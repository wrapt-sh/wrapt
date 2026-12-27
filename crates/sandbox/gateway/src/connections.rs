//! D7 authorization leases shared by console, SSH and (G7) preview transports.
//!
//! Each transport owns a `Connection` and reacts to its watch updates. Dropping the lease
//! unregisters it. A single worker checks the whole registry; expiry runs independently of
//! HTTP, so a hung batch cannot extend any lease or block a transport's revocation reaction.

use crate::{core::CoreClient, lock, tunnel::Timings};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::{
    sync::{Notify, watch},
    time::{Instant, MissedTickBehavior},
};
use tokio_util::sync::CancellationToken;
use wrapt_console_api::{
    Mode,
    access::{Denial, SandboxRunState},
    dto::{AccessCheck, AccessCheckRequest, AccessCheckResult, Need},
    frames::ErrorCode,
};
use wrapt_core::id::UserId;

/// The transport's per-entry reaction: adjust access on `Authorized`, abort on `Closed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    /// Current successful answer, with the effective mode capped by this connection's need.
    Authorized(AccessCheckResult),
    /// Access loss, sandbox suspension, authorization expiry or gateway shutdown.
    Closed(ErrorCode),
}
struct Entry {
    check: AccessCheck,
    authorized_until: Instant,
    state: watch::Sender<ConnectionState>,
}
struct Inner {
    core: CoreClient,
    timings: Timings,
    entries: Mutex<HashMap<String, Entry>>,
    preview_cache: Mutex<HashMap<(UserId, String), CachedPreview>>,
    changed: Notify,
    removed: Notify,
    stop: CancellationToken,
}
#[derive(Clone)]
struct CachedPreview {
    result: AccessCheckResult,
    checked_at: Instant,
    authorized_until: Instant,
}
const PREVIEW_CACHE_VALIDITY: std::time::Duration = std::time::Duration::from_secs(30);
/// One live authorized connection of any transport. Its `id`, user, thread and need are
/// carried by the shared `AccessCheck`; the expiry is independent of the browser/tunnel.
pub struct Connection {
    id: String,
    registry: Weak<Inner>,
    updates: watch::Receiver<ConnectionState>,
}
impl Connection {
    /// Opaque connection id, echoed by core access checks.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
    /// Current authorization. Also checks the deadline at the point of use.
    #[must_use]
    pub fn current(&self) -> ConnectionState {
        let Some(registry) = self.registry.upgrade() else {
            return ConnectionState::Closed(ErrorCode::Unavailable);
        };
        let entries = lock(&registry.entries);
        let Some(entry) = entries.get(&self.id) else {
            return ConnectionState::Closed(ErrorCode::Unavailable);
        };
        if matches!(*entry.state.borrow(), ConnectionState::Closed(_)) {
            return entry.state.borrow().clone();
        }
        if Instant::now() >= entry.authorized_until {
            return ConnectionState::Closed(ErrorCode::Unavailable);
        }
        entry.state.borrow().clone()
    }
    /// Deadline established by the last successful check, for diagnostics and preview caches.
    #[must_use]
    pub fn authorized_until(&self) -> Option<Instant> {
        self.registry
            .upgrade()
            .and_then(|r| lock(&r.entries).get(&self.id).map(|e| e.authorized_until))
    }
    /// Waits for a changed answer, loss or expiry. Call `current` after this wakes.
    pub async fn changed(&mut self) {
        let _ = self.updates.changed().await;
    }
    /// Lowers the next batch's required level after a console downgrade. Cannot upgrade a lease.
    pub fn downgrade(&self) {
        if let Some(registry) = self.registry.upgrade()
            && let Some(entry) = lock(&registry.entries).get_mut(&self.id)
            && entry.check.need == Need::Interactive
        {
            entry.check.need = Need::ReadOnly;
        }
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            lock(&registry.entries).remove(&self.id);
            registry.changed.notify_one();
            registry.removed.notify_one();
        }
    }
}
/// Cloneable registry for every live console, SSH, preview request or preview WebSocket.
#[derive(Clone)]
pub struct ConnectionRegistry(Arc<Inner>);
impl ConnectionRegistry {
    /// Creates the registry. Run `run` once alongside the public listener.
    #[must_use]
    pub fn new(core: CoreClient, timings: Timings) -> Self {
        Self(Arc::new(Inner {
            core,
            timings,
            entries: Mutex::new(HashMap::new()),
            preview_cache: Mutex::new(HashMap::new()),
            changed: Notify::new(),
            removed: Notify::new(),
            stop: CancellationToken::new(),
        }))
    }
    /// Checks a new connection before its transport or tunnel stream opens, then registers
    /// a lease. Ids must be unique (normally UUIDv7); duplicates fail closed.
    /// # Errors
    /// Forbidden/suspended access, core unavailability, malformed replies or shutdown.
    pub async fn authorize(&self, check: AccessCheck) -> Result<Connection, ErrorCode> {
        self.authorize_inner(check, false).await
    }
    /// D12 reuses a view answer for at most thirty seconds. Each request still owns its
    /// own live lease, and reuse preserves the last real check's expiry (D7).
    pub(crate) async fn authorize_preview(
        &self,
        check: AccessCheck,
    ) -> Result<Connection, ErrorCode> {
        self.authorize_inner(check, true).await
    }
    fn cache_preview(&self, check: &AccessCheck, result: &AccessCheckResult, now: Instant) {
        let mut cache = lock(&self.0.preview_cache);
        cache.retain(|_, entry| now.duration_since(entry.checked_at) < PREVIEW_CACHE_VALIDITY);
        cache.insert(
            (check.user_id, check.thread_key.clone()),
            CachedPreview {
                result: result.clone(),
                checked_at: now,
                authorized_until: now + self.0.timings.authorization_validity,
            },
        );
    }
    async fn authorize_inner(
        &self,
        check: AccessCheck,
        preview: bool,
    ) -> Result<Connection, ErrorCode> {
        if self.0.stop.is_cancelled() {
            return Err(ErrorCode::GatewayRestart);
        }
        let cached = if preview {
            let now = Instant::now();
            lock(&self.0.preview_cache)
                .get(&(check.user_id, check.thread_key.clone()))
                .filter(|entry| {
                    now.duration_since(entry.checked_at) < PREVIEW_CACHE_VALIDITY
                        && now < entry.authorized_until
                })
                .cloned()
        } else {
            None
        };
        let (mut result, authorized_until) = if let Some(cached) = cached {
            let mut result = cached.result;
            result.id.clone_from(&check.id);
            (result, cached.authorized_until)
        } else {
            let request = AccessCheckRequest {
                checks: vec![check.clone()],
            };
            let answer = tokio::select! {
                ()=self.0.stop.cancelled()=>return Err(ErrorCode::GatewayRestart),
                result=self.0.core.access(&request)=>result.map_err(|_|ErrorCode::Unavailable)?,
            };
            let mut results = answer.results.into_iter();
            let result = results
                .next()
                .filter(|r| r.id == check.id)
                .ok_or(ErrorCode::Unavailable)?;
            if results.next().is_some() {
                return Err(ErrorCode::Unavailable);
            }
            let now = Instant::now();
            if preview {
                self.cache_preview(&check, &result, now);
            }
            (result, now + self.0.timings.authorization_validity)
        };
        validate(&mut result, check.need)?;
        let (state, updates) = watch::channel(ConnectionState::Authorized(result));
        let mut entries = lock(&self.0.entries);
        if self.0.stop.is_cancelled() {
            return Err(ErrorCode::GatewayRestart);
        }
        if entries.contains_key(&check.id) {
            return Err(ErrorCode::Unavailable);
        }
        let id = check.id.clone();
        entries.insert(
            id.clone(),
            Entry {
                check,
                authorized_until,
                state,
            },
        );
        drop(entries);
        self.0.changed.notify_one();
        Ok(Connection {
            id,
            registry: Arc::downgrade(&self.0),
            updates,
        })
    }
    /// Number of owned leases (including closing transports until they drop their lease).
    #[must_use]
    pub fn len(&self) -> usize {
        lock(&self.0.entries).len()
    }
    /// Whether all transports have unregistered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Signals every transport before stopping the HTTP/tunnel listeners.
    pub fn shutdown(&self) {
        self.0.stop.cancel();
        for entry in lock(&self.0.entries).values() {
            entry
                .state
                .send_replace(ConnectionState::Closed(ErrorCode::GatewayRestart));
        }
        self.0.changed.notify_one();
    }
    /// Waits for transport cleanup; the server wraps this in its bounded shutdown grace period.
    pub async fn drained(&self) {
        loop {
            let changed = self.0.removed.notified();
            if self.is_empty() {
                return;
            }
            changed.await;
        }
    }
    /// Runs one batch worker and the independent expiry timer. Stops on `shutdown`.
    pub async fn run(&self) {
        tokio::join!(self.recheck(), self.expire());
    }
    async fn recheck(&self) {
        let every = self.0.timings.recheck_interval;
        let mut tick = tokio::time::interval_at(Instant::now() + every, every);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! { ()=self.0.stop.cancelled()=>return,_=tick.tick()=>{} }
            let checks: Vec<_> = lock(&self.0.entries)
                .values()
                .filter(|e| matches!(*e.state.borrow(), ConnectionState::Authorized(_)))
                .map(|e| e.check.clone())
                .collect();
            if checks.is_empty() {
                continue;
            }
            let request = AccessCheckRequest {
                checks: checks.clone(),
            };
            let answer = tokio::select! {
                ()=self.0.stop.cancelled()=>return,
                result=self.0.core.access(&request)=>result,
            };
            let Ok(answer) = answer else {
                tracing::warn!("connection authorization batch unavailable");
                continue;
            };
            let mut entries = lock(&self.0.entries);
            let now = Instant::now();
            for check in checks {
                let Some(entry) = entries.get_mut(&check.id) else {
                    continue;
                };
                if !matches!(*entry.state.borrow(), ConnectionState::Authorized(_)) {
                    continue;
                }
                // Never resurrect an expired lease, even if its old check completes late.
                if now >= entry.authorized_until {
                    entry
                        .state
                        .send_replace(ConnectionState::Closed(ErrorCode::Unavailable));
                    continue;
                }
                let mut matches = answer.results.iter().filter(|r| r.id == check.id);
                let Some(mut result) = matches.next().cloned() else {
                    continue;
                };
                if matches.next().is_some() {
                    continue;
                }
                if entry.check.need == Need::View {
                    self.cache_preview(&entry.check, &result, now);
                }
                let state = match validate(&mut result, entry.check.need) {
                    Ok(()) => {
                        entry.authorized_until = now + self.0.timings.authorization_validity;
                        ConnectionState::Authorized(result)
                    }
                    Err(code) => ConnectionState::Closed(code),
                };
                entry.state.send_if_modified(|current| {
                    if *current == state {
                        false
                    } else {
                        *current = state;
                        true
                    }
                });
            }
            drop(entries);
            self.0.changed.notify_one();
        }
    }
    async fn expire(&self) {
        loop {
            let changed = self.0.changed.notified();
            let next = {
                let entries = lock(&self.0.entries);
                let now = Instant::now();
                for entry in entries.values() {
                    if now >= entry.authorized_until
                        && matches!(*entry.state.borrow(), ConnectionState::Authorized(_))
                    {
                        entry
                            .state
                            .send_replace(ConnectionState::Closed(ErrorCode::Unavailable));
                    }
                }
                entries
                    .values()
                    .filter(|e| matches!(*e.state.borrow(), ConnectionState::Authorized(_)))
                    .map(|e| e.authorized_until)
                    .min()
            };
            tokio::select! {
                ()=self.0.stop.cancelled()=>return,
                ()=changed=>{},
                ()=async {if let Some(deadline)=next {tokio::time::sleep_until(deadline).await;} else {std::future::pending::<()>().await;}}=>{}
            }
        }
    }
}
fn validate(result: &mut AccessCheckResult, need: Need) -> Result<(), ErrorCode> {
    if result.frozen || result.denial == Some(Denial::Forbidden) {
        return Err(ErrorCode::Forbidden);
    }
    if matches!(
        result.denial,
        Some(Denial::ThreadSuspended | Denial::NotRunning(_))
    ) || result
        .sandbox
        .as_ref()
        .is_some_and(|s| s.state != SandboxRunState::Ready)
    {
        return Err(ErrorCode::ThreadSuspended);
    }
    if !result.allowed {
        return Err(ErrorCode::Forbidden);
    }
    if result.sandbox.is_none() {
        return Err(ErrorCode::ThreadSuspended);
    }
    if need != Need::View && (result.mode.is_none() || result.role.is_none()) {
        return Err(ErrorCode::Unavailable);
    }
    if need == Need::ReadOnly {
        result.mode = Some(Mode::ReadOnly);
    }
    Ok(())
}
