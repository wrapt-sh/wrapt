//! Outbound mTLS, control messages, reconnects and recorder integration.

use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinSet;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};
use wrapt_tunnel_api::{
    TunnelIdentity,
    proto::{
        self, Chunk, ControlMsg, RecordingAck, RecordingMeta, StreamKind, chunk, control_msg,
        tunnel_client::TunnelClient,
    },
    timing::{Backoff, HEARTBEAT_INTERVAL, HEARTBEAT_MISSED_LIMIT},
};

use crate::{
    Error, Settings, State, cancelled,
    cert::Credentials,
    jitter,
    streams::{StreamSlot, ViewerSettings, WindowEvent},
    tmux::Tmux,
};

#[derive(Clone)]
struct Connection {
    channel: Channel,
    stop: watch::Receiver<bool>,
}

struct Shared {
    connection: watch::Sender<Option<Connection>>,
    acks: broadcast::Sender<RecordingAck>,
    ports: watch::Sender<proto::Ports>,
    sequence: AtomicU64,
}

/// Recorder/port-detector integration. Recording IDs use the high bit, leaving gateway IDs disjoint.
#[derive(Clone)]
pub struct TunnelHandle(Arc<Shared>);

impl TunnelHandle {
    /// Subscribes to gateway recording acknowledgements (including negative/retry acknowledgements).
    #[must_use]
    pub fn subscribe_recording_acks(&self) -> broadcast::Receiver<RecordingAck> {
        self.0.acks.subscribe()
    }

    /// Publishes the complete listening-port snapshot; the latest snapshot is resent on reconnect.
    pub fn set_ports(&self, ports: proto::Ports) {
        self.0.ports.send_if_modified(|current| {
            if *current == ports {
                false
            } else {
                *current = ports;
                true
            }
        });
    }

    /// Whether the Control RPC has accepted Hello and is currently connected.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.0.connection.borrow().is_some()
    }

    /// Opens one independently flow-controlled RECORDING Data call on the current connection.
    ///
    /// # Errors
    /// Returns an error while disconnected, on shutdown, or if the RPC cannot be opened.
    pub async fn open_recording(&self, recording: RecordingMeta) -> Result<RecordingStream, Error> {
        let connection = self
            .0
            .connection
            .borrow()
            .clone()
            .ok_or_else(|| Error::Message("tunnel disconnected".into()))?;
        let n = self.0.sequence.fetch_add(1, Ordering::Relaxed);
        if n >= (1 << 63) {
            return Err(Error::Message("recording stream ids exhausted".into()));
        }
        let stream_id = (1 << 63) | n;
        let (tx, rx) = mpsc::channel(16);
        tx.send(Chunk {
            msg: Some(chunk::Msg::Open(proto::Open {
                stream_id,
                kind: StreamKind::Recording.into(),
                recording: Some(recording),
            })),
        })
        .await
        .map_err(|_| Error::Message("recording request closed".into()))?;
        let mut client = TunnelClient::new(connection.channel);
        let mut stop = connection.stop;
        let response = tokio::select! {
            () = cancelled(&mut stop) => return Err(Error::Message("tunnel disconnected".into())),
            response = client.data(ReceiverStream::new(rx)) => response.map_err(|error| crate::streams::rpc_error(&error))?,
        };
        Ok(RecordingStream {
            stream_id,
            tx,
            incoming: response.into_inner(),
            stop,
        })
    }
}

/// A recorder-owned Data stream; retain spool data until RecordingAck, not merely until finish.
pub struct RecordingStream {
    stream_id: u64,
    tx: mpsc::Sender<Chunk>,
    incoming: tonic::Streaming<Chunk>,
    stop: watch::Receiver<bool>,
}

impl RecordingStream {
    /// High-bit stream id assigned by threadd.
    #[must_use]
    pub fn stream_id(&self) -> u64 {
        self.stream_id
    }

    /// Sends another independently flow-controlled recording segment.
    ///
    /// # Errors
    /// Returns an error if the tunnel or stream closes.
    pub async fn write(&mut self, bytes: Vec<u8>) -> Result<(), Error> {
        tokio::select! {
            () = cancelled(&mut self.stop) => Err(Error::Message("tunnel disconnected".into())),
            result = crate::streams::send(&self.tx, bytes) => result,
        }
    }

    /// Ends the request and waits for the gateway's End. RecordingAck remains a separate signal.
    ///
    /// # Errors
    /// Returns an error on disconnect, a nonzero End, or an RPC failure.
    pub async fn finish(mut self, code: i32) -> Result<(), Error> {
        tokio::select! {
            () = cancelled(&mut self.stop) => return Err(Error::Message("tunnel disconnected".into())),
            result = self.tx.send(Chunk { msg: Some(chunk::Msg::End(proto::End { code })) }) => {
                result.map_err(|_| Error::Message("recording request closed".into()))?;
            }
        }
        drop(self.tx);
        loop {
            let message = tokio::select! {
                () = cancelled(&mut self.stop) => return Err(Error::Message("tunnel disconnected".into())),
                message = self.incoming.message() => message.map_err(|error| crate::streams::rpc_error(&error))?,
            };
            match message.and_then(|m| m.msg) {
                None | Some(chunk::Msg::End(proto::End { code: 0 })) => return Ok(()),
                Some(chunk::Msg::End(_)) => {
                    return Err(Error::Message("recording rejected".into()));
                }
                Some(_) => {}
            }
        }
    }
}

pub(crate) enum IdentityScope {
    Certificate(TunnelIdentity),
    Binding { sandbox: String, thread: String },
}

impl IdentityScope {
    pub fn thread(&self) -> &str {
        match self {
            Self::Certificate(i) => &i.thread_key,
            Self::Binding { thread, .. } => thread,
        }
    }

    fn accept(&mut self, identity: &TunnelIdentity) -> bool {
        match self {
            Self::Certificate(expected) => identity == expected,
            Self::Binding { sandbox, thread } => {
                if &identity.sandbox_id != sandbox || &identity.thread_key != thread {
                    return false;
                }
                // Certificates are delivered after boot. Pin the first matching machine
                // incarnation exactly as AG4 does on its certificate-first startup path.
                *self = Self::Certificate(identity.clone());
                true
            }
        }
    }
}

pub(crate) fn spawn(
    settings: Settings,
    identity: IdentityScope,
    tmux: Tmux,
    state: State,
    stop: watch::Receiver<bool>,
) -> (TunnelHandle, tokio::task::JoinHandle<()>) {
    let (connection, _) = watch::channel(None);
    let (acks, _) = broadcast::channel(256);
    let (ports, _) = watch::channel(proto::Ports::default());
    let handle = TunnelHandle(Arc::new(Shared {
        connection,
        acks,
        ports,
        sequence: AtomicU64::new(1),
    }));
    let task = tokio::spawn(run(settings, identity, tmux, state, stop, handle.clone()));
    (handle, task)
}

async fn run(
    settings: Settings,
    mut identity: IdentityScope,
    tmux: Tmux,
    state: State,
    mut stop: watch::Receiver<bool>,
    handle: TunnelHandle,
) {
    let mut backoff = Backoff::new(jitter as fn(Duration) -> Duration);
    let boot_id = boot_id();
    let mut last_error = None;
    loop {
        if *stop.borrow() {
            return;
        }
        let result = connect(
            &settings,
            &mut identity,
            &tmux,
            &state,
            &boot_id,
            &handle,
            &mut backoff,
            &mut stop,
            &mut last_error,
        )
        .await;
        handle.0.connection.send_replace(None);
        if *stop.borrow() {
            return;
        }
        if let Err(error) = result {
            let error = error.to_string();
            if last_error.as_ref() != Some(&error) {
                tracing::warn!(%error, "tunnel disconnected");
                last_error = Some(error);
            }
        } else {
            last_error = None;
        }
        state.reconnected();
        tokio::select! {
            () = cancelled(&mut stop) => return,
            () = tokio::time::sleep(backoff.next().unwrap_or_default()) => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn connect(
    settings: &Settings,
    scope: &mut IdentityScope,
    tmux: &Tmux,
    state: &State,
    boot_id: &str,
    handle: &TunnelHandle,
    backoff: &mut Backoff<fn(Duration) -> Duration>,
    stop: &mut watch::Receiver<bool>,
    last_error: &mut Option<String>,
) -> Result<(), Error> {
    let settings = settings.resolve_tunnel()?;
    let dir = settings.cert_dir.clone();
    let credentials = tokio::task::spawn_blocking(move || Credentials::load(&dir)).await??;
    if !scope.accept(&credentials.identity) {
        return Err(Error::Message(
            "client certificate changed thread identity".into(),
        ));
    }
    let expected = &credentials.identity;
    let renew_after = credentials.renew_after(crate::now());
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(credentials.ca))
        .identity(Identity::from_pem(credentials.cert, credentials.key))
        .domain_name(settings.server_name()?);
    let endpoint = Endpoint::from_shared(format!("https://{}", settings.tunnel_addr))?
        .tls_config(tls)?
        .connect_timeout(Duration::from_secs(10));
    let channel = tokio::select! {
        () = cancelled(stop) => return Ok(()),
        channel = endpoint.connect() => channel?,
    };
    let mut client = TunnelClient::new(channel.clone());
    let (tx, rx) = mpsc::channel(64);
    tx.try_send(ControlMsg {
        msg: Some(control_msg::Msg::Hello(proto::Hello {
            sandbox_id: expected.sandbox_id.clone(),
            thread_key: expected.thread_key.clone(),
            machine_id: expected.machine_id.clone(),
            version: env!("CARGO_PKG_VERSION").into(),
            boot_id: boot_id.into(),
        })),
    })
    .map_err(|_| Error::Message("Control request closed".into()))?;
    let response = tokio::select! {
        () = cancelled(stop) => return Ok(()),
        response = tokio::time::timeout(Duration::from_secs(10), client.control(ReceiverStream::new(rx))) => {
            response.map_err(|_| Error::Message("Control handshake timed out".into()))?.map_err(|error| crate::streams::rpc_error(&error))?
        }
    };
    backoff.reset();
    *last_error = None;
    tracing::info!("tunnel connected");
    let (connection_stop, connection_stopped) = watch::channel(false);
    handle.0.connection.send_replace(Some(Connection {
        channel,
        stop: connection_stopped,
    }));
    let mut incoming = response.into_inner();
    let mut status = state.subscribe_status();
    let mut ports = handle.0.ports.subscribe();
    let mut heartbeat = tokio::time::interval_at(
        tokio::time::Instant::now() + HEARTBEAT_INTERVAL,
        HEARTBEAT_INTERVAL,
    );
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let heartbeat_timeout = tokio::time::sleep(HEARTBEAT_INTERVAL * HEARTBEAT_MISSED_LIMIT);
    tokio::pin!(heartbeat_timeout);
    let renewal = tokio::time::sleep(renew_after);
    tokio::pin!(renewal);
    let mut renewal_sent = false;
    let mut seq = 0;
    let mut streams = HashMap::<u64, StreamSlot>::new();
    let mut tasks = JoinSet::new();
    // Opening and closing tabs runs beside the loop; results come back as window events.
    let (windows, mut window_events) = mpsc::channel::<WindowEvent>(64);
    let mut window_work = JoinSet::new();
    // The windows of the last status sent: a window missing from the next one went away.
    let mut windows_shown = Vec::new();
    let result = async {
        let first = status.borrow_and_update().clone();
        windows_shown.clone_from(&first.windows);
        emit(&tx, control_msg::Msg::Status(first))?;
        emit(&tx, control_msg::Msg::Ports(ports.borrow_and_update().clone()))?;
        loop {
            tokio::select! {
                () = cancelled(stop) => return Ok(()),
                () = &mut heartbeat_timeout => {
                    return Err(Error::Message("three tunnel heartbeats missed".into()));
                }
                _ = heartbeat.tick() => {
                    seq += 1;
                    emit(&tx, control_msg::Msg::Heartbeat(proto::Heartbeat { seq }))?;
                }
                () = &mut renewal, if !renewal_sent => {
                    renewal_sent = true;
                    emit(&tx, control_msg::Msg::RenewCert(proto::RenewCert {}))?;
                }
                changed = status.changed() => {
                    if changed.is_ok() {
                        let now = status.borrow_and_update().clone();
                        // A window that went away by itself (setup removed after a success, a
                        // shell that exited, one killed over SSH): its viewers go to `agent`, as
                        // after a close. tmux alone would show them some other window.
                        for gone in windows_shown.iter().filter(|w| !now.windows.contains(w)) {
                            to_agent(&streams, gone);
                        }
                        windows_shown.clone_from(&now.windows);
                        emit(&tx, control_msg::Msg::Status(now))?;
                    }
                }
                changed = ports.changed() => {
                    if changed.is_ok() { emit(&tx, control_msg::Msg::Ports(ports.borrow_and_update().clone()))?; }
                }
                Some(event) = window_events.recv() => match event {
                    WindowEvent::Show { stream_id, window } => {
                        if let Some(slot) = streams.get(&stream_id) {
                            let window = window.unwrap_or_else(|| slot.shown.clone());
                            slot.viewer.send_modify(|v| v.show(window));
                        }
                    }
                    WindowEvent::Closed { name } => to_agent(&streams, &name),
                    WindowEvent::Selected { stream_id, window } => {
                        if let Some(slot) = streams.get_mut(&stream_id) {
                            slot.shown.clone_from(&window);
                            emit(&tx, control_msg::Msg::Selected(proto::Selected { stream_id, window }))?;
                        }
                    }
                },
                Some(_) = window_work.join_next() => {}
                Some(done) = tasks.join_next() => {
                    if let Ok((id, code)) = done {
                        streams.remove(&id);
                        emit(&tx, control_msg::Msg::StreamExit(proto::StreamExit { stream_id: id, code }))?;
                    }
                }
                message = incoming.message() => {
                    let Some(message) = message.map_err(|error| crate::streams::rpc_error(&error))? else { return Err(Error::Message("Control EOF".into())); };
                    match message.msg {
                        Some(control_msg::Msg::Heartbeat(_)) => heartbeat_timeout.as_mut().reset(
                            tokio::time::Instant::now() + HEARTBEAT_INTERVAL * HEARTBEAT_MISSED_LIMIT),
                        Some(control_msg::Msg::OpenStream(open)) => {
                            if open.stream_id & (1 << 63) != 0 || streams.contains_key(&open.stream_id) {
                                emit(&tx, control_msg::Msg::Error(proto::Error { code: "invalid_stream".into(), message: "reserved or duplicate stream id".into() }))?;
                                continue;
                            }
                            let (initial, interactive) = match &open.params {
                                Some(proto::open_stream::Params::Pty(p)) if open.kind == i32::from(StreamKind::Pty) => (
                                    ViewerSettings { cols: p.cols, rows: p.rows, window: p.window.clone(), select: 0 },
                                    !p.read_only,
                                ),
                                _ => (ViewerSettings::default(), false),
                            };
                            let shown = initial.window.clone();
                            let (viewer, updates) = watch::channel(initial);
                            let (cancel, cancelled) = watch::channel(false);
                            let id = open.stream_id;
                            streams.insert(id, StreamSlot { stop: cancel, viewer, interactive, shown });
                            let tmux = tmux.clone(); let state = state.clone(); let client = client.clone();
                            let ports = crate::streams::Ports { ssh: settings.ssh_port, pty_only: settings.pty_only };
                            let windows = windows.clone();
                            tasks.spawn(async move { (id, crate::streams::run(tmux, state, open, client, updates, cancelled, ports, windows).await) });
                        }
                        Some(control_msg::Msg::CloseStream(close)) => {
                            if let Some(slot) = streams.get(&close.stream_id) { let _ = slot.stop.send(true); }
                        }
                        Some(control_msg::Msg::Resize(resize)) => {
                            if let Some(slot) = streams.get(&resize.stream_id) {
                                slot.viewer.send_modify(|v| { v.cols = resize.cols; v.rows = resize.rows; });
                            }
                        }
                        Some(control_msg::Msg::SelectWindow(select)) => {
                            if let Some(slot) = streams.get(&select.stream_id) { slot.viewer.send_modify(|v| v.show(select.name)); }
                        }
                        // Tabs (OS5c-3): only a viewer that may type opens or closes one; the
                        // gateway checked that too. threadd names every new window itself.
                        Some(control_msg::Msg::OpenWindow(open)) => {
                            if streams.get(&open.stream_id).is_some_and(|s| s.interactive) {
                                let tmux = tmux.clone(); let windows = windows.clone();
                                window_work.spawn(async move {
                                    let window = match tmux.open_shell().await {
                                        Ok(window) => window,
                                        Err(error) => { tracing::warn!(%error, "cannot open a shell window"); None }
                                    };
                                    // At the limit (or on a failure) the viewer stays where it is, and is told so.
                                    let _ = windows.send(WindowEvent::Show { stream_id: open.stream_id, window }).await;
                                });
                            }
                        }
                        Some(control_msg::Msg::CloseWindow(close)) => {
                            if streams.get(&close.stream_id).is_some_and(|s| s.interactive) {
                                let tmux = tmux.clone(); let state = state.clone(); let windows = windows.clone();
                                window_work.spawn(async move {
                                    match tmux.close_window(&close.name, &state).await {
                                        Ok(true) => { let _ = windows.send(WindowEvent::Closed { name: close.name }).await; }
                                        Ok(false) => {}
                                        Err(error) => tracing::warn!(%error, "cannot close a window"),
                                    }
                                });
                            }
                        }
                        Some(control_msg::Msg::RecordingAck(ack)) => { let _ = handle.0.acks.send(ack); }
                        Some(control_msg::Msg::CertIssued(issued)) => {
                            let dir = settings.cert_dir.clone(); let expected = expected.clone();
                            tokio::task::spawn_blocking(move || crate::cert::save(&dir, &issued.cert_pem, &issued.key_pem, &expected)).await??;
                            // Schedule the new certificate's next renewal even on long-lived tunnels.
                            let dir = settings.cert_dir.clone();
                            let renewed = tokio::task::spawn_blocking(move || Credentials::load(&dir)).await??;
                            renewal.as_mut().reset(tokio::time::Instant::now() + renewed.renew_after(crate::now()));
                            renewal_sent = false;
                        }
                        Some(control_msg::Msg::Error(error)) => return Err(Error::Message(format!("gateway {}: {}", error.code, error.message))),
                        _ => {}
                    }
                }
            }
        }
    }.await;
    let _ = connection_stop.send(true);
    handle.0.connection.send_replace(None);
    for slot in streams.values() {
        let _ = slot.stop.send(true);
    }
    window_work.abort_all();
    drop(window_events);
    while tasks.join_next().await.is_some() {}
    drop(tx);
    result
}

/// Viewers that show `name` (or are moving to it) after it closed go to `agent`, once: one
/// already moving to `agent` is left alone, so a close seen twice (the close itself, then the
/// window list without it) tells each viewer once.
fn to_agent(streams: &HashMap<u64, StreamSlot>, name: &str) {
    for slot in streams.values() {
        let requested = slot.viewer.borrow().window.clone();
        if requested != "agent" && (slot.shown == name || requested == name) {
            slot.viewer.send_modify(|v| v.show("agent".into()));
        }
    }
}

fn emit(tx: &mpsc::Sender<ControlMsg>, msg: control_msg::Msg) -> Result<(), Error> {
    tx.try_send(ControlMsg { msg: Some(msg) })
        .map_err(|_| Error::Message("Control request stalled or closed".into()))
}

fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .and_then(|s| uuid::Uuid::parse_str(s.trim()).ok())
        .unwrap_or_else(uuid::Uuid::new_v4)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listening_port_snapshots_publish_only_when_the_set_changes() {
        let (connection, _) = watch::channel(None);
        let (acks, _) = broadcast::channel(16);
        let (ports, mut received) = watch::channel(proto::Ports::default());
        let tunnel = TunnelHandle(Arc::new(Shared {
            connection,
            acks,
            ports,
            sequence: AtomicU64::new(1),
        }));
        tunnel.set_ports(proto::Ports::default());
        assert!(
            !received.has_changed().unwrap(),
            "the tunnel already holds the initial empty set"
        );
        let snapshot = proto::Ports {
            ports: vec![proto::Port {
                port: 3000,
                process: "node".into(),
            }],
        };
        tunnel.set_ports(snapshot.clone());
        assert!(received.has_changed().unwrap());
        assert_eq!(*received.borrow_and_update(), snapshot);
        tunnel.set_ports(snapshot);
        assert!(!received.has_changed().unwrap());
    }
}
