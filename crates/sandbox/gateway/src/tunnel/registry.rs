use std::collections::HashMap;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

use tokio::sync::{Notify, mpsc, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use wrapt_console_api::dto::{Port, PortsReport, TunnelRegisterRequest};
use wrapt_tunnel_api::{
    TunnelCa, TunnelIdentity,
    proto::{self, ControlMsg, StreamKind, control_msg, open_stream},
    timing::{
        ACCESS_RECHECK_INTERVAL, AUTHORIZATION_VALIDITY, HEARTBEAT_INTERVAL,
        TUNNEL_CERT_RENEW_AFTER, TUNNEL_CERT_VALIDITY,
    },
};

use super::streams::{StreamError, StreamSlot, TunnelStream};
use crate::{
    core::{CoreClient, CoreError},
    lock,
};

/// Intervals injected by tests; production uses shared protocol constants.
#[derive(Debug, Clone, Copy)]
pub struct Timings {
    /// Period between gateway heartbeats (three missed client heartbeats close the tunnel).
    pub heartbeat_interval: Duration,
    /// Period between core incarnation checks and retries of failed port reports.
    pub recheck_interval: Duration,
    /// Maximum time since the last successful core validation.
    pub authorization_validity: Duration,
    /// Lifetime of each in-memory gateway server certificate.
    pub server_cert_validity: Duration,
    /// Time after issue at which the gateway replaces its server identity.
    pub server_cert_renew_after: Duration,
}
impl Default for Timings {
    fn default() -> Self {
        Self {
            heartbeat_interval: HEARTBEAT_INTERVAL,
            recheck_interval: ACCESS_RECHECK_INTERVAL,
            authorization_validity: AUTHORIZATION_VALIDITY,
            server_cert_validity: TUNNEL_CERT_VALIDITY,
            server_cert_renew_after: TUNNEL_CERT_RENEW_AFTER,
        }
    }
}

/// The current authenticated identity, tmux status and listening ports.
#[derive(Debug, Clone)]
pub struct TunnelSnapshot {
    /// Identity taken from the peer certificate.
    pub identity: TunnelIdentity,
    /// Last tmux window list and driver (`none` until threadd reports it).
    pub status: proto::Status,
    /// Last listening-port snapshot.
    pub ports: proto::Ports,
}

/// Stream routing failures before a stream can be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    /// No registered tunnel for this sandbox.
    #[error("no_tunnel")]
    NoTunnel,
    /// The registered tunnel is not the machine the core authorized.
    #[error("stale_machine")]
    StaleMachine,
    /// Tunnel shutdown, exhausted ids, invalid kind/parameters or a stalled control channel.
    #[error("tunnel_closed")]
    Closed,
}

pub(super) struct Entry {
    pub identity: TunnelIdentity,
    pub stop: CancellationToken,
    pub control: mpsc::Sender<Result<ControlMsg, tonic::Status>>,
    pub streams: Mutex<HashMap<u64, Arc<StreamSlot>>>,
    pub snapshot: watch::Sender<TunnelSnapshot>,
    pub ports: watch::Sender<Option<proto::Ports>>,
    pub ports_retry: Notify,
    pub authorized: watch::Sender<Instant>,
    pub renew: mpsc::Sender<()>,
}

impl Entry {
    pub fn emit(&self, msg: control_msg::Msg) -> Result<(), StreamError> {
        if self.stop.is_cancelled() {
            return Err(StreamError::TunnelClosed);
        }
        self.control
            .try_send(Ok(ControlMsg { msg: Some(msg) }))
            .map_err(|_| {
                self.shutdown();
                StreamError::TunnelClosed
            })
    }
    pub fn reject(&self, code: &str) {
        let _ = self.emit(control_msg::Msg::Error(proto::Error {
            code: code.into(),
            message: "Tunnel authorization ended".into(),
        }));
        self.shutdown();
    }
    pub fn shutdown(&self) {
        self.stop.cancel();
        for (_, slot) in lock(&self.streams).drain() {
            slot.finish(Err(StreamError::TunnelClosed));
        }
    }
    pub fn finish_stream(&self, id: u64, result: Result<i32, StreamError>) {
        if let Some(slot) = lock(&self.streams).remove(&id) {
            slot.finish(result);
        }
    }
    pub fn close_stream(&self, id: u64) -> Result<(), StreamError> {
        self.finish_stream(id, Err(StreamError::Closed));
        self.emit(control_msg::Msg::CloseStream(proto::CloseStream {
            stream_id: id,
        }))
    }
}

struct Inner {
    core: CoreClient,
    ca: Arc<TunnelCa>,
    timings: Timings,
    entries: Mutex<HashMap<String, Arc<Entry>>>,
    registrations: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    sequence: AtomicU64,
    changes: watch::Sender<u64>,
    stop: CancellationToken,
}

/// Shared in-memory registry. Only a core-validated tunnel may replace a registered entry.
#[derive(Clone)]
pub struct TunnelRegistry(Arc<Inner>);

impl TunnelRegistry {
    /// Constructs the registry without starting listeners. TLS trust is enforced by the
    /// `ServerTlsConfig` used with `TunnelService`; use `crate::start` for the complete server.
    #[must_use]
    pub fn new(core: CoreClient, ca: Arc<TunnelCa>, timings: Timings) -> Self {
        let (changes, _) = watch::channel(0);
        Self(Arc::new(Inner {
            core,
            ca,
            timings,
            entries: Mutex::new(HashMap::new()),
            registrations: Mutex::new(HashMap::new()),
            sequence: AtomicU64::new(1),
            changes,
            stop: CancellationToken::new(),
        }))
    }
    /// Number of live registered tunnels.
    #[must_use]
    pub fn len(&self) -> usize {
        lock(&self.0.entries)
            .values()
            .filter(|e| !e.stop.is_cancelled())
            .count()
    }
    /// Whether there are no live tunnels.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Subscribes to joins, departures, status and port changes; values are opaque revisions.
    #[must_use]
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.0.changes.subscribe()
    }
    /// Reads the last snapshot and follows status/port changes for one authorized machine.
    /// A replacement closes this receiver after the old entry's users release it; follow
    /// `changes` to observe departures/replacements immediately.
    /// # Errors
    /// Missing, stale or closed tunnel.
    pub fn subscribe(
        &self,
        sandbox_id: &str,
        machine_id: &str,
    ) -> Result<watch::Receiver<TunnelSnapshot>, OpenError> {
        Ok(self.entry(sandbox_id, machine_id)?.snapshot.subscribe())
    }
    /// Current snapshots for diagnostics and connection status publication.
    #[must_use]
    pub fn snapshots(&self) -> Vec<TunnelSnapshot> {
        lock(&self.0.entries)
            .values()
            .filter(|e| !e.stop.is_cancelled())
            .map(|e| e.snapshot.borrow().clone())
            .collect()
    }
    /// Opens a stream on exactly the sandbox and machine returned by the core access check.
    /// `params` is the shared proto PTY/TCP parameter union; SSH has no parameters. The returned
    /// byte halves are bounded independently (16 × 16 KiB each). No Data RPC is awaited here.
    /// # Errors
    /// No tunnel, mismatched incarnation, closed/stalled tunnel or invalid stream kind/params.
    pub async fn open_stream(
        &self,
        sandbox_id: &str,
        machine_id: &str,
        kind: StreamKind,
        params: Option<open_stream::Params>,
    ) -> Result<TunnelStream, OpenError> {
        let valid = matches!(
            (kind, &params),
            (StreamKind::Pty, Some(open_stream::Params::Pty(_)))
                | (StreamKind::Ssh, None)
                | (StreamKind::Tcp, Some(open_stream::Params::Tcp(_)))
        );
        if !valid {
            return Err(OpenError::Closed);
        }
        let entry = self.entry(sandbox_id, machine_id)?;
        let id = self
            .0
            .sequence
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < (1 << 63)).then_some(n + 1)
            })
            .map_err(|_| OpenError::Closed)?;
        let (slot, stream) = TunnelStream::new(id, &entry, kind);
        lock(&entry.streams).insert(id, slot);
        if entry
            .emit(control_msg::Msg::OpenStream(proto::OpenStream {
                stream_id: id,
                kind: kind.into(),
                params,
            }))
            .is_err()
        {
            entry.finish_stream(id, Err(StreamError::TunnelClosed));
            return Err(OpenError::Closed);
        }
        Ok(stream)
    }
    /// Cancels all tunnels, including pending and attached streams. Idempotent.
    pub fn shutdown(&self) {
        self.0.stop.cancel();
        for (_, entry) in lock(&self.0.entries).drain() {
            entry.shutdown();
        }
        self.changed();
    }
    pub(super) fn core(&self) -> &CoreClient {
        &self.0.core
    }
    pub(super) fn ca(&self) -> &TunnelCa {
        &self.0.ca
    }
    pub(super) fn timings(&self) -> Timings {
        self.0.timings
    }
    pub(super) fn stopped(&self) -> bool {
        self.0.stop.is_cancelled()
    }
    pub(super) async fn registration(&self, sandbox: &str) -> tokio::sync::OwnedMutexGuard<()> {
        // A core answer describes the incarnation when the core checked it, not when its
        // response reaches us. Serialize validation through installation for each sandbox so
        // a delayed old answer cannot roll a newer registered incarnation back. Other
        // sandboxes and every established control/data stream remain independent.
        let gate = {
            let mut registrations = lock(&self.0.registrations);
            registrations.retain(|_, gate| gate.strong_count() > 0);
            if let Some(gate) = registrations.get(sandbox).and_then(Weak::upgrade) {
                gate
            } else {
                let gate = Arc::new(tokio::sync::Mutex::new(()));
                registrations.insert(sandbox.to_owned(), Arc::downgrade(&gate));
                gate
            }
        };
        gate.lock_owned().await
    }
    pub(super) fn changed(&self) {
        self.0.changes.send_modify(|n| *n = n.wrapping_add(1));
    }
    fn entry(&self, sandbox: &str, machine: &str) -> Result<Arc<Entry>, OpenError> {
        let entries = lock(&self.0.entries);
        let entry = entries.get(sandbox).ok_or(OpenError::NoTunnel)?;
        if entry.identity.machine_id != machine {
            return Err(OpenError::StaleMachine);
        }
        if entry.stop.is_cancelled() {
            return Err(OpenError::Closed);
        }
        Ok(entry.clone())
    }
    pub(super) fn peer_entry(
        &self,
        identity: &TunnelIdentity,
    ) -> Result<Arc<Entry>, tonic::Status> {
        let entry = self
            .entry(&identity.sandbox_id, &identity.machine_id)
            .map_err(|_| tonic::Status::permission_denied("unregistered tunnel identity"))?;
        if entry.identity != *identity {
            return Err(tonic::Status::permission_denied(
                "unregistered tunnel identity",
            ));
        }
        Ok(entry)
    }
    pub(super) async fn validate(&self, identity: &TunnelIdentity) -> Result<(), CoreError> {
        let result = self
            .core()
            .register_tunnel(&TunnelRegisterRequest {
                sandbox_id: identity.sandbox_id.clone(),
                thread_key: identity.thread_key.clone(),
                machine_id: identity.machine_id.clone(),
            })
            .await?;
        if result.current {
            Ok(())
        } else {
            Err(CoreError::Conflict)
        }
    }
    pub(super) fn register(
        &self,
        identity: TunnelIdentity,
        control: mpsc::Sender<Result<ControlMsg, tonic::Status>>,
    ) -> (Arc<Entry>, mpsc::Receiver<()>) {
        let (snapshot, _) = watch::channel(TunnelSnapshot {
            identity: identity.clone(),
            status: proto::Status {
                windows: vec![],
                driver: "none".into(),
                ..Default::default()
            },
            ports: proto::Ports::default(),
        });
        let (ports, _) = watch::channel(None);
        let (authorized, _) =
            watch::channel(Instant::now() + self.timings().authorization_validity);
        let (renew, rx) = mpsc::channel(1);
        let entry = Arc::new(Entry {
            identity,
            stop: self.0.stop.child_token(),
            control,
            streams: Mutex::new(HashMap::new()),
            snapshot,
            ports,
            ports_retry: Notify::new(),
            authorized,
            renew,
        });
        if let Some(old) =
            lock(&self.0.entries).insert(entry.identity.sandbox_id.clone(), entry.clone())
        {
            old.shutdown();
        }
        self.changed();
        (entry, rx)
    }
    pub(super) fn remove(&self, entry: &Arc<Entry>) {
        entry.shutdown();
        let mut entries = lock(&self.0.entries);
        if entries
            .get(&entry.identity.sandbox_id)
            .is_some_and(|current| Arc::ptr_eq(current, entry))
        {
            entries.remove(&entry.identity.sandbox_id);
        }
        drop(entries);
        self.changed();
    }
    pub(super) async fn maintain(&self, entry: Arc<Entry>, mut renew: mpsc::Receiver<()>) {
        let every = self.timings().recheck_interval;
        let mut tick = tokio::time::interval_at(Instant::now() + every, every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let renewal = tokio::select! {
                ()=entry.stop.cancelled()=>return,
                _=tick.tick()=>false,
                Some(())=renew.recv()=>true,
            };
            let result = tokio::select! {
                ()=entry.stop.cancelled()=>return,
                result=self.validate(&entry.identity)=>result,
            };
            match result {
                Ok(()) => {
                    if entry.stop.is_cancelled() {
                        return;
                    }
                    let now = Instant::now();
                    if now >= *entry.authorized.borrow() {
                        entry.reject("unavailable");
                        return;
                    }
                    entry
                        .authorized
                        .send_replace(now + self.timings().authorization_validity);
                    entry.ports_retry.notify_one();
                    if renewal {
                        match self.ca().issue_client(&entry.identity, crate::now()) {
                            Ok(cert) => {
                                let _ =
                                    entry.emit(control_msg::Msg::CertIssued(proto::CertIssued {
                                        cert_pem: cert.cert_pem,
                                        key_pem: cert.key_pem,
                                        not_after_unix: cert.not_after.as_second(),
                                    }));
                            }
                            Err(_) => {
                                entry.reject("certificate_unavailable");
                                return;
                            }
                        }
                    }
                }
                Err(
                    CoreError::Conflict
                    | CoreError::NotFound
                    | CoreError::Forbidden
                    | CoreError::Expired
                    | CoreError::Other(400..=499),
                ) => {
                    entry.reject("stale_machine");
                    return;
                }
                Err(_) => {
                    tracing::warn!(sandbox=%entry.identity.sandbox_id,"tunnel revalidation unavailable");
                    if renewal {
                        entry.reject("unavailable");
                        return;
                    }
                }
            }
        }
    }
    pub(super) async fn forward_ports(&self, entry: Arc<Entry>) {
        let mut ports = entry.ports.subscribe();
        // Control can receive the initial snapshot before this independent task is polled.
        // Treat the current watch value as an update as well as following future changes.
        ports.mark_changed();
        let mut dirty = false;
        loop {
            tokio::select! {
                ()=entry.stop.cancelled()=>return,
                result=ports.changed()=>{ if result.is_err(){return;} dirty=true; }
                ()=entry.ports_retry.notified()=>{}
            }
            if !dirty {
                continue;
            }
            let Some(snapshot) = ports.borrow_and_update().clone() else {
                continue;
            };
            let converted: Result<Vec<_>, _> = snapshot
                .ports
                .into_iter()
                .map(|port| {
                    u16::try_from(port.port).map(|number| Port {
                        port: number,
                        process: port.process,
                    })
                })
                .collect();
            let Ok(ports) = converted else {
                tracing::warn!("invalid port snapshot");
                dirty = false;
                continue;
            };
            let report = PortsReport {
                thread_key: entry.identity.thread_key.clone(),
                sandbox_id: entry.identity.sandbox_id.clone(),
                machine_id: entry.identity.machine_id.clone(),
                ports,
            };
            let result = tokio::select! { ()=entry.stop.cancelled()=>return,result=self.core().report_ports(&report)=>result };
            dirty = result.is_err();
            if dirty {
                tracing::warn!(sandbox=%entry.identity.sandbox_id,"port report failed; retrying at next change or validation");
            }
        }
    }
}
