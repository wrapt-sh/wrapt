//! Open connections and exchanges (AG3 plan D11): each CONNECT tunnel, forwarded HTTP
//! request and injected exchange is registered with a cancellation token, so a withdrawn
//! permission or a revoked grant closes it. Byte counts and the final access record live here, so
//! one record is written when the last holder lets go, however the exchange ended.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use jiff::Timestamp;
use tokio_util::sync::CancellationToken;
use wrapt_egress_api::internal::{Channel, EgressRecord, Verdict};

use crate::records::{AccessExtras, POLICY_WITHDRAWN, Recorder};

/// Who an exchange belongs to and where it goes.
#[derive(Debug, Clone)]
pub struct Meta {
    /// The sandbox id.
    pub sandbox: String,
    /// The subject the sandbox acts for.
    pub subject: String,
    /// Which path.
    pub channel: Channel,
    /// The target host.
    pub host: String,
    /// The target port.
    pub port: u16,
    /// The grant of the cached session when the exchange was authorized.
    pub grant_id: Option<String>,
}

#[derive(Debug)]
struct Entry {
    meta: Meta,
    token: CancellationToken,
}

/// The registry of open exchanges.
#[derive(Debug, Default)]
pub struct Tunnels {
    next: AtomicU64,
    open: Mutex<HashMap<u64, Entry>>,
}

impl Tunnels {
    /// How many exchanges are open.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether none is open.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Entry>> {
        self.open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Cancels every open exchange for which `withdrawn` returns true; returns how many.
    pub fn cancel_where(&self, mut withdrawn: impl FnMut(&Meta) -> bool) -> usize {
        let open = self.lock();
        let mut n = 0;
        for entry in open.values() {
            if !entry.token.is_cancelled() && withdrawn(&entry.meta) {
                entry.token.cancel();
                n += 1;
            }
        }
        n
    }
}

/// One open exchange. Dropping the last `Arc` closes it: it leaves the registry and its access
/// record is logged and queued.
#[derive(Debug)]
pub struct Exchange {
    tunnels: Arc<Tunnels>,
    id: u64,
    recorder: Arc<Recorder>,
    meta: Meta,
    token: CancellationToken,
    started: Instant,
    started_at: Timestamp,
    up: AtomicU64,
    down: AtomicU64,
    upstream: Mutex<Option<SocketAddr>>,
    failure: Mutex<Option<&'static str>>,
    suppressed: std::sync::atomic::AtomicBool,
}

impl Exchange {
    /// Opens and registers an exchange.
    pub fn open(tunnels: &Arc<Tunnels>, recorder: &Arc<Recorder>, meta: Meta) -> Arc<Self> {
        let token = CancellationToken::new();
        let id = tunnels.next.fetch_add(1, Ordering::Relaxed);
        tunnels.lock().insert(
            id,
            Entry {
                meta: meta.clone(),
                token: token.clone(),
            },
        );
        Arc::new(Self {
            tunnels: tunnels.clone(),
            id,
            recorder: recorder.clone(),
            meta,
            token,
            started: Instant::now(),
            started_at: crate::now(),
            up: AtomicU64::new(0),
            down: AtomicU64::new(0),
            upstream: Mutex::new(None),
            failure: Mutex::new(None),
            suppressed: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Fires when the exchange's permission is withdrawn.
    pub fn token(&self) -> &CancellationToken {
        &self.token
    }

    /// Counts bytes sent upstream.
    pub fn add_up(&self, n: usize) {
        self.up.fetch_add(n as u64, Ordering::Relaxed);
    }

    /// Counts bytes received from upstream.
    pub fn add_down(&self, n: usize) {
        self.down.fetch_add(n as u64, Ordering::Relaxed);
    }

    /// Notes the dialled address for the access log.
    pub fn set_upstream(&self, addr: SocketAddr) {
        *self
            .upstream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(addr);
    }

    /// Writes no access record when the exchange closes (the caller records a denial instead).
    pub fn suppress_record(&self) {
        self.suppressed.store(true, Ordering::Relaxed);
    }

    /// Notes that the exchange failed after it was allowed (the upstream was unreachable).
    pub fn fail(&self, reason: &'static str) {
        *self
            .failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reason);
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        self.tunnels.lock().remove(&self.id);
        if self.suppressed.load(Ordering::Relaxed) {
            return;
        }
        let failure = *self
            .failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reason = if self.token.is_cancelled() {
            Some(POLICY_WITHDRAWN.to_owned())
        } else {
            failure.map(str::to_owned)
        };
        let duration_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let upstream = *self
            .upstream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.recorder.record(
            EgressRecord {
                id: uuid::Uuid::now_v7().to_string(),
                grant_id: self.meta.grant_id.clone(),
                sandbox: self.meta.sandbox.clone(),
                subject: self.meta.subject.clone(),
                channel: self.meta.channel,
                host: self.meta.host.clone(),
                port: self.meta.port,
                decision: Verdict::Allow,
                reason,
                bytes_up: self.up.load(Ordering::Relaxed),
                bytes_down: self.down.load(Ordering::Relaxed),
                duration_ms,
                at: self.started_at,
            },
            AccessExtras { upstream },
        );
    }
}
