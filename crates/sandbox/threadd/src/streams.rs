//! One Data RPC and one independently cancellable task per gateway-opened stream.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::Channel;
use wrapt_tunnel_api::proto::{self, Chunk, OpenStream, StreamKind, chunk, open_stream};

use crate::{Error, State, cancelled, pty::Viewer, tmux::Tmux};
use proto::tunnel_client::TunnelClient;

#[derive(Clone, Default)]
pub(crate) struct ViewerSettings {
    pub cols: u32,
    pub rows: u32,
    pub window: String,
    /// Bumped for every select of `window` (also of the same one): the viewer is told the window
    /// it then shows. A resize alone selects nothing.
    pub select: u64,
}

pub(crate) struct StreamSlot {
    pub stop: watch::Sender<bool>,
    pub viewer: watch::Sender<ViewerSettings>,
    /// A PTY stream whose viewer may type: only it opens and closes tabs.
    pub interactive: bool,
    /// The window this stream's viewer shows, as its stream last reported.
    pub shown: String,
}

/// What window work reports to the tunnel's control loop.
pub(crate) enum WindowEvent {
    /// Select `window` (`None`: the one the stream shows) for this stream's viewer.
    Show {
        stream_id: u64,
        window: Option<String>,
    },
    /// A window closed: its viewers go to `agent`.
    Closed { name: String },
    /// This stream's viewer now shows `window`: tell that one viewer (`Selected`).
    Selected { stream_id: u64, window: String },
}

impl ViewerSettings {
    /// Asks the stream to select `window` and say so.
    pub fn show(&mut self, window: String) {
        self.window = window;
        self.select = self.select.wrapping_add(1);
    }
}

/// Where `ssh` and `tcp` streams may go.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ports {
    /// The loopback sshd port.
    pub ssh: u16,
    /// Only `pty` streams are served (`--pty-only`, the host runner): `ssh` and `tcp` are refused
    /// before anything is dialled, because loopback there is the person's own computer.
    pub pty_only: bool,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run(
    tmux: Tmux,
    state: State,
    open: OpenStream,
    mut client: TunnelClient<Channel>,
    mut settings: watch::Receiver<ViewerSettings>,
    mut stop: watch::Receiver<bool>,
    ports: Ports,
    windows: mpsc::Sender<WindowEvent>,
) -> i32 {
    let (tx, rx) = mpsc::channel(16);
    let first = proto::Open {
        stream_id: open.stream_id,
        kind: open.kind,
        recording: None,
    };
    if tx
        .send(Chunk {
            msg: Some(chunk::Msg::Open(first)),
        })
        .await
        .is_err()
    {
        return 1;
    }
    let response = tokio::select! {
        () = cancelled(&mut stop) => return 1,
        result = client.data(ReceiverStream::new(rx)) => result,
    };
    let Ok(response) = response else {
        return 1;
    };
    let mut incoming = response.into_inner();
    let result = tokio::select! {
        () = cancelled(&mut stop) => Err(Error::Message("stream cancelled".into())),
        result = bridge(&tmux, &state, &open, &tx, &mut incoming, &mut settings, ports, &windows) => result,
    };
    // A console or SSH session that closed may have left files behind: report them at once.
    if open.kind == i32::from(StreamKind::Pty) || open.kind == i32::from(StreamKind::Ssh) {
        state.poke_git(crate::GitPoke::Now);
    }
    // Only this viewer group is removed, including failures partway through PTY setup.
    if open.kind == i32::from(StreamKind::Pty) {
        tmux.kill_viewer(open.stream_id).await;
    }
    let (code, failed) = match result {
        Ok(code) => (code, false),
        Err(error) => {
            tracing::debug!(stream_id = open.stream_id, %error, "stream ended");
            (1, true)
        }
    };
    if *stop.borrow() {
        // A failed or cancelled stream may abandon queued output, but its control exit
        // must make that loss visible. Never wait for a stalled consumer on cancellation.
        let _ = tx.try_send(Chunk {
            msg: Some(chunk::Msg::End(proto::End { code: code.max(1) })),
        });
        return code.max(1);
    }
    // The gateway answers End only after receive_data has drained our entire request
    // into its output queue. Keeping the response alive until that End also keeps the
    // HTTP/2 request body alive. Neither local enqueueing nor unrelated input is an ack.
    let completion = async {
        tx.send(Chunk {
            msg: Some(chunk::Msg::End(proto::End { code })),
        })
        .await
        .map_err(|_| Error::Message("Data request closed before End".into()))?;
        drop(tx);
        loop {
            match incoming
                .message()
                .await
                .map_err(|error| rpc_error(&error))?
                .and_then(|m| m.msg)
            {
                Some(chunk::Msg::End(end)) => {
                    return Ok(if failed { code.max(1) } else { end.code });
                }
                Some(chunk::Msg::Data(_)) => {}
                _ => {
                    return Err(Error::Message(
                        "Data response closed before End acknowledgement".into(),
                    ));
                }
            }
        }
    };
    tokio::select! {
        () = cancelled(&mut stop) => 1,
        result = completion => result.unwrap_or(1),
    }
}

#[allow(clippy::too_many_arguments)]
async fn bridge(
    tmux: &Tmux,
    state: &State,
    open: &OpenStream,
    tx: &mpsc::Sender<Chunk>,
    incoming: &mut tonic::Streaming<Chunk>,
    settings: &mut watch::Receiver<ViewerSettings>,
    ports: Ports,
    windows: &mpsc::Sender<WindowEvent>,
) -> Result<i32, Error> {
    match StreamKind::try_from(open.kind).ok() {
        Some(StreamKind::Ssh | StreamKind::Tcp) if ports.pty_only => {
            Err(Error::Message("this runner serves terminals only".into()))
        }
        Some(StreamKind::Pty) => {
            let Some(open_stream::Params::Pty(params)) = &open.params else {
                return Err(Error::Message("missing PTY parameters".into()));
            };
            let selected = |window: String| {
                // The control loop drains this at once; a full queue only loses a repeat.
                let _ = windows.try_send(WindowEvent::Selected {
                    stream_id: open.stream_id,
                    window,
                });
            };
            let (session, shown) = tmux.create_viewer(open.stream_id, &params.window).await?;
            if shown != params.window {
                selected(shown);
            }
            let mut viewer =
                Viewer::spawn(tmux, &session, params.cols, params.rows, params.read_only).await?;
            // Every stream starts at select 0 (see tunnel.rs): a select that arrived while the
            // viewer was being created is applied by the first pass of the loop.
            let mut select = 0;
            loop {
                tokio::select! {
                    bytes = viewer.output.recv() => {
                        let Some(bytes) = bytes else {
                            // Drain terminal output before reporting its exit. Reaping may
                            // finish before or after the blocking PTY reader sees EOF.
                            return Ok(viewer.exit.wait_for(Option::is_some).await
                                .ok().and_then(|code| *code).unwrap_or(1));
                        };
                        send(tx, bytes).await?;
                    }
                    message = incoming.message() => {
                        match message.map_err(|error| rpc_error(&error))?.and_then(|m| m.msg) {
                            Some(chunk::Msg::Data(bytes)) if params.read_only => state.count_dropped(bytes.len()),
                            Some(chunk::Msg::Data(bytes)) => { viewer.input.send(bytes).await.map_err(|_| Error::Message("PTY input closed".into()))?; }
                            Some(chunk::Msg::End(_)) => return Err(Error::Message("Data peer ended during PTY output".into())),
                            None => return Err(Error::Message("Data response closed during PTY output".into())),
                            Some(chunk::Msg::Open(_)) => return Err(Error::Message("unexpected second Open".into())),
                        }
                    }
                    changed = settings.changed() => {
                        if changed.is_err() { return Err(Error::Message("PTY settings channel closed".into())); }
                        let current = settings.borrow_and_update().clone();
                        viewer.resize(current.cols, current.rows).await?;
                        if current.select != select {
                            select = current.select;
                            // A window that closed meanwhile leaves the viewer on `agent`.
                            let shown = match tmux.select_window(&session, &current.window).await {
                                Ok(()) => current.window,
                                Err(_) => {
                                    tmux.select_window(&session, "agent").await?;
                                    "agent".to_owned()
                                }
                            };
                            selected(shown);
                        }
                    }
                }
            }
        }
        Some(StreamKind::Ssh | StreamKind::Tcp) => {
            let port = if open.kind == i32::from(StreamKind::Ssh) {
                ports.ssh
            } else {
                let Some(open_stream::Params::Tcp(params)) = &open.params else {
                    return Err(Error::Message("missing TCP port".into()));
                };
                if !(1025..=65535).contains(&params.port) {
                    return Err(Error::Message(
                        "preview port must be in 1025..=65535".into(),
                    ));
                }
                u16::try_from(params.port).map_err(|_| Error::Message("invalid TCP port".into()))?
            };
            let stream =
                tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await?;
            let (mut read, mut write) = stream.into_split();
            let upload = async {
                let mut buffer = vec![0_u8; 16384];
                loop {
                    let n = read.read(&mut buffer).await?;
                    if n == 0 {
                        return Ok(0);
                    }
                    send(tx, buffer[..n].to_vec()).await?;
                }
            };
            let download = async {
                loop {
                    match incoming
                        .message()
                        .await
                        .map_err(|error| rpc_error(&error))?
                        .and_then(|m| m.msg)
                    {
                        Some(chunk::Msg::Data(bytes)) => write.write_all(&bytes).await?,
                        Some(chunk::Msg::End(_)) => {
                            return Err(Error::Message("Data peer ended during TCP output".into()));
                        }
                        None => {
                            return Err(Error::Message(
                                "Data response closed during TCP output".into(),
                            ));
                        }
                        Some(chunk::Msg::Open(_)) => {
                            return Err(Error::Message("unexpected second Open".into()));
                        }
                    }
                }
            };
            tokio::select! { result = upload => result, result = download => result }
        }
        _ => Err(Error::Message("unsupported gateway stream kind".into())),
    }
}

pub(crate) fn rpc_error(error: &tonic::Status) -> Error {
    Error::Message(format!("tunnel RPC: {error}"))
}

pub(crate) async fn send(tx: &mpsc::Sender<Chunk>, bytes: Vec<u8>) -> Result<(), Error> {
    tx.send(Chunk {
        msg: Some(chunk::Msg::Data(bytes)),
    })
    .await
    .map_err(|_| Error::Message("Data request closed".into()))
}
