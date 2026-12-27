//! Browser console and SSH WebSockets using only the shared console/tunnel contracts.
use crate::{
    GatewayState,
    connections::{Connection, ConnectionState},
    output::{Outbox, Outgoing, message},
    tickets::{TicketError, VerifiedTicket},
    tunnel::{StreamControl, StreamError, TunnelStream},
};
use axum::{
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use futures_util::{FutureExt, SinkExt, StreamExt, stream::SplitSink};
use http::{
    HeaderMap, StatusCode,
    header::{ORIGIN, SEC_WEBSOCKET_PROTOCOL},
};
use serde::Deserialize;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{Duration, Instant, MissedTickBehavior},
};
use uuid::Uuid;
use wrapt_console_api::{
    Mode, TicketKind,
    access::{SandboxRef, ThreadRole},
    dto::{AccessCheck, Need, SessionEvent, SessionEventType, SessionKind},
    frames::{ClientFrame, ErrorCode, GatewayFrame, SUBPROTOCOL},
};
use wrapt_tunnel_api::{
    proto::{self, StreamKind, open_stream},
    timing::ACCESS_CHECK_TIMEOUT,
};

/// Aggregate protocol counters; no user input or identifiers are retained in metrics.
#[derive(Default)]
pub struct ProtocolCounters {
    /// Read-only binary input received and dropped at the gateway.
    pub dropped_input_bytes: AtomicU64,
    /// Malformed/unknown JSON, non-binary SSH messages and tab requests (`window_open`,
    /// `window_close`) from viewers that may not type, dropped at the gateway.
    pub dropped_client_frames: AtomicU64,
    /// Viewers detached after exceeding the bounded output queue.
    pub viewer_overflows: AtomicU64,
    /// Terminal/SSH bytes received from tunnel streams (including discarded overflow bytes).
    pub received_output_bytes: AtomicU64,
}
#[derive(Deserialize)]
pub(crate) struct TicketQuery {
    #[serde(default)]
    ticket: String,
}

pub(crate) async fn console(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Query(query): Query<TicketQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    upgrade(state, headers, query, ws, SessionKind::Console).await
}
pub(crate) async fn ssh(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Query(query): Query<TicketQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    upgrade(state, headers, query, ws, SessionKind::Ssh).await
}
async fn upgrade(
    state: Arc<GatewayState>,
    headers: HeaderMap,
    query: TicketQuery,
    ws: WebSocketUpgrade,
    kind: SessionKind,
) -> Response {
    let console = kind == SessionKind::Console;
    if console
        && !headers
            .get_all(SEC_WEBSOCKET_PROTOCOL)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|v| v.trim() == SUBPROTOCOL)
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut origins = headers.get_all(ORIGIN).iter();
    let origin = origins.next();
    if origins.next().is_some()
        || match origin {
            Some(origin) => origin.as_bytes() != state.settings.app_origin.as_bytes(),
            None => console,
        }
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let expected = if console {
        TicketKind::Console
    } else {
        TicketKind::Ssh
    };
    let ticket = match state.tickets.verify(&query.ticket, expected).await {
        Ok(ticket) => ticket,
        Err(TicketError::Core(crate::core::CoreError::Forbidden)) => {
            return StatusCode::FORBIDDEN.into_response();
        }
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    let need = if kind == SessionKind::Ssh || ticket.claims.mode == Mode::Interactive {
        Need::Interactive
    } else {
        Need::ReadOnly
    };
    let connection = state
        .connections
        .authorize(AccessCheck {
            id: Uuid::now_v7().to_string(),
            thread_key: ticket.claims.thr.clone(),
            user_id: ticket.sub,
            need,
        })
        .await;
    let ws = ws.max_message_size(1024 * 1024).max_frame_size(1024 * 1024);
    let ws = if console {
        ws.protocols([SUBPROTOCOL])
    } else {
        ws
    };
    ws.on_upgrade(move |socket| run(socket, state, ticket, kind, connection))
}

struct Attachment {
    control: StreamControl,
    input: mpsc::Sender<Bytes>,
    reader: JoinHandle<OutputEnd>,
    writer: JoinHandle<()>,
    /// The window threadd says this viewer shows (`Selected`).
    selected: tokio::sync::watch::Receiver<Option<String>>,
}
enum OutputEnd {
    Overflow,
    Ended(Result<i32, StreamError>),
}
impl Attachment {
    fn new(
        stream: TunnelStream,
        outbox: Arc<Outbox>,
        console: bool,
        counters: Arc<ProtocolCounters>,
    ) -> Self {
        let control = stream.control();
        let selected = control.selected();
        let terminal = control.clone();
        let mut receiver = stream.receiver;
        let reader = tokio::spawn(async move {
            loop {
                match receiver.recv().await {
                    Ok(Some(bytes)) => {
                        counters
                            .received_output_bytes
                            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        let accepted = if console {
                            outbox.push(bytes)
                        } else {
                            outbox.push_lossless(bytes).await
                        };
                        if !accepted {
                            return OutputEnd::Overflow;
                        }
                    }
                    Ok(None) => return OutputEnd::Ended(terminal.exit_code().unwrap_or(Ok(0))),
                    Err(error) => return OutputEnd::Ended(Err(error)),
                }
            }
        });
        let sender = stream.sender;
        let (input, mut rx) = mpsc::channel::<Bytes>(16);
        let writer = tokio::spawn(async move {
            while let Some(bytes) = rx.recv().await {
                if sender.send(bytes).await.is_err() {
                    return;
                }
            }
        });
        Self {
            control,
            input,
            reader,
            writer,
            selected,
        }
    }
}
impl Drop for Attachment {
    fn drop(&mut self) {
        // Abort the old sender before reopening read-only: buffered input must not survive a downgrade.
        self.writer.abort();
        self.reader.abort();
        let _ = self.control.close();
    }
}
struct Session {
    state: Arc<GatewayState>,
    ticket: VerifiedTicket,
    kind: SessionKind,
    connection: Connection,
    sandbox: SandboxRef,
    mode: Mode,
    window: String,
    cols: u16,
    rows: u16,
    started_at: jiff::Timestamp,
    bytes_in: u64,
    bytes_out: Arc<AtomicU64>,
}
impl Session {
    fn is_console(&self) -> bool {
        self.kind == SessionKind::Console
    }
    fn frame(&self, code: ErrorCode) -> Option<GatewayFrame> {
        self.is_console().then_some(GatewayFrame::Error { code })
    }
    fn audit(&self, event: SessionEventType) {
        let closed = event == SessionEventType::Closed;
        self.state.audit.record(SessionEvent {
            event,
            kind: self.kind,
            thread_key: self.ticket.claims.thr.clone(),
            user_id: self.ticket.sub,
            mode: Some(self.mode),
            window: self.is_console().then(|| {
                self.ticket
                    .claims
                    .win
                    .clone()
                    .unwrap_or_else(|| "agent".into())
            }),
            started_at: self.started_at,
            ended_at: closed.then(crate::now),
            bytes_in: closed.then_some(self.bytes_in),
            bytes_out: closed.then(|| self.bytes_out.load(Ordering::Relaxed)),
        });
    }
    async fn attach(&self, outbox: Arc<Outbox>) -> Result<Attachment, ErrorCode> {
        // Re-check at the point of opening, including expiry during a slow handshake.
        if let ConnectionState::Closed(code) = self.connection.current() {
            return Err(code);
        }
        let (kind, params) = if self.is_console() {
            (
                StreamKind::Pty,
                Some(open_stream::Params::Pty(proto::PtyParams {
                    window: self.window.clone(),
                    read_only: self.mode == Mode::ReadOnly,
                    cols: u32::from(self.cols),
                    rows: u32::from(self.rows),
                    viewer: self.ticket.claims.hdl.clone(),
                })),
            )
        } else {
            (StreamKind::Ssh, None)
        };
        let stream = self
            .state
            .tunnels
            .open_stream(
                &self.sandbox.sandbox_id,
                &self.sandbox.machine_id,
                kind,
                params,
            )
            .await
            .map_err(|_| ErrorCode::Unavailable)?;
        Ok(Attachment::new(
            stream,
            outbox,
            self.is_console(),
            self.state.protocol.clone(),
        ))
    }
    fn status(&self, outbox: &Outbox, status: &proto::Status) {
        if self.is_console() {
            outbox.status(&self.state.presence.status(&self.ticket.claims.thr, status));
        }
    }
    fn can_input(&self) -> bool {
        self.mode == Mode::Interactive
            && matches!(self.connection.current(),ConnectionState::Authorized(a) if a.mode==Some(Mode::Interactive) && a.role==Some(ThreadRole::Owner))
    }
    async fn refresh(
        &mut self,
        attachment: &mut Attachment,
        outbox: &Arc<Outbox>,
    ) -> Result<(), ErrorCode> {
        let access = match self.connection.current() {
            ConnectionState::Closed(code) => return Err(code),
            ConnectionState::Authorized(access) => access,
        };
        if access.sandbox.as_ref() != Some(&self.sandbox) {
            return Err(ErrorCode::Unavailable);
        }
        let interactive =
            access.mode == Some(Mode::Interactive) && access.role == Some(ThreadRole::Owner);
        if !interactive {
            if !self.is_console() {
                return Err(ErrorCode::Forbidden);
            }
            if self.mode == Mode::Interactive {
                self.mode = Mode::ReadOnly;
                self.connection.downgrade();
                // Revoke queued input and the old PTY before opening its replacement.
                let _ = attachment.control.close();
                attachment.writer.abort();
                attachment.reader.abort();
                outbox.reattach(false);
                outbox.frame(&GatewayFrame::Mode { read_only: true });
                self.state
                    .presence
                    .downgrade(&self.ticket.claims.thr, self.connection.id());
                self.audit(SessionEventType::ModeChanged);
                *attachment = self.attach(outbox.clone()).await?;
            }
        }
        Ok(())
    }
    fn sized(&self) {
        if self.is_console() && self.can_input() {
            self.state
                .presence
                .sized(&self.ticket.claims.thr, self.connection.id());
        }
    }
    fn client(
        &mut self,
        message: Message,
        attachment: &Attachment,
        outbox: &Outbox,
    ) -> Result<(), ErrorCode> {
        match message {
            Message::Binary(bytes) => {
                self.bytes_in = self.bytes_in.saturating_add(bytes.len() as u64);
                if !self.can_input() {
                    self.state
                        .protocol
                        .dropped_input_bytes
                        .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                } else if !bytes.is_empty() {
                    attachment
                        .input
                        .try_send(bytes)
                        .map_err(|_| ErrorCode::Unavailable)?;
                    self.sized();
                }
            }
            Message::Text(text) if self.is_console() => match ClientFrame::parse(&text) {
                Ok(ClientFrame::Resize { cols, rows }) => {
                    attachment
                        .control
                        .resize(u32::from(cols), u32::from(rows))
                        .map_err(|_| ErrorCode::Unavailable)?;
                    self.cols = cols;
                    self.rows = rows;
                    self.sized();
                }
                Ok(ClientFrame::Window { name }) => {
                    attachment
                        .control
                        .select_window(&name)
                        .map_err(|_| ErrorCode::Unavailable)?;
                    self.window = name;
                }
                Ok(ClientFrame::Ping) => outbox.frame(&GatewayFrame::Pong),
                // Only the owner opens or closes a tab, checked again at the moment of the frame,
                // as terminal input is (threadd checks the stream once more).
                Ok(ClientFrame::WindowOpen) if self.can_input() => attachment
                    .control
                    .open_window()
                    .map_err(|_| ErrorCode::Unavailable)?,
                Ok(ClientFrame::WindowClose { name }) if self.can_input() => attachment
                    .control
                    .close_window(&name)
                    .map_err(|_| ErrorCode::Unavailable)?,
                Ok(ClientFrame::WindowOpen | ClientFrame::WindowClose { .. }) | Err(_) => {
                    self.state
                        .protocol
                        .dropped_client_frames
                        .fetch_add(1, Ordering::Relaxed);
                }
            },
            Message::Text(_) => {
                self.state
                    .protocol
                    .dropped_client_frames
                    .fetch_add(1, Ordering::Relaxed);
            }
            Message::Ping(bytes) => outbox.control(Message::Pong(bytes)),
            Message::Pong(_) | Message::Close(_) => {}
        }
        Ok(())
    }
}
async fn run(
    socket: WebSocket,
    state: Arc<GatewayState>,
    ticket: VerifiedTicket,
    kind: SessionKind,
    connection: Result<Connection, ErrorCode>,
) {
    let connection = match connection {
        Ok(c) => c,
        Err(code) => {
            refuse(socket, kind, code).await;
            return;
        }
    };
    let access = match connection.current() {
        ConnectionState::Authorized(a) => a,
        ConnectionState::Closed(code) => {
            refuse(socket, kind, code).await;
            return;
        }
    };
    let mode = if ticket.claims.mode == Mode::ReadOnly
        || access.mode != Some(Mode::Interactive)
        || access.role == Some(ThreadRole::Viewer)
    {
        Mode::ReadOnly
    } else {
        Mode::Interactive
    };
    if kind == SessionKind::Ssh && mode != Mode::Interactive {
        refuse(socket, kind, ErrorCode::Forbidden).await;
        return;
    }
    let Some(sandbox) = access.sandbox else {
        refuse(socket, kind, ErrorCode::ThreadSuspended).await;
        return;
    };
    if mode == Mode::ReadOnly {
        connection.downgrade();
    }
    let window = ticket.claims.win.clone().unwrap_or_else(|| "agent".into());
    let mut session = Session {
        state,
        ticket,
        kind,
        connection,
        sandbox,
        mode,
        window,
        cols: 80,
        rows: 24,
        started_at: crate::now(),
        bytes_in: 0,
        bytes_out: Arc::new(AtomicU64::new(0)),
    };
    let outbox = Arc::new(Outbox::default());
    let mut attachment = match session.attach(outbox.clone()).await {
        Ok(a) => a,
        Err(code) => {
            refuse(socket, kind, code).await;
            return;
        }
    };
    let Ok(mut snapshot) = session
        .state
        .tunnels
        .subscribe(&session.sandbox.sandbox_id, &session.sandbox.machine_id)
    else {
        refuse(socket, kind, ErrorCode::Unavailable).await;
        return;
    };
    let mut presence = session.state.presence.changes();
    if session.is_console() {
        outbox.frame(&GatewayFrame::Mode {
            read_only: mode == Mode::ReadOnly,
        });
        session.state.presence.join(
            &session.ticket.claims.thr,
            session.connection.id(),
            &session.ticket.claims.hdl,
            mode,
        );
        session.status(&outbox, &snapshot.borrow().status);
        presence.borrow_and_update();
    }
    session.audit(SessionEventType::Opened);
    let (sink, mut input) = socket.split();
    let mut writer = tokio::spawn(write_socket(
        sink,
        outbox.clone(),
        session.bytes_out.clone(),
    ));
    let mut writer_done = false;
    let stop = session.state.stop.clone();
    loop {
        tokio::select! {biased;
            ()=stop.cancelled()=>{outbox.finish(session.frame(ErrorCode::GatewayRestart),false);break;}
            ()=session.connection.changed()=>{
                if let Err(code)=session.refresh(&mut attachment,&outbox).await {
                    outbox.finish(session.frame(code),false);break;
                }
            }
            _=&mut writer=>{writer_done=true;break;}
            result=&mut attachment.reader=>{
                match result {
                    Ok(OutputEnd::Overflow) if session.is_console()=>{
                        session.state.protocol.viewer_overflows.fetch_add(1,Ordering::Relaxed);
                        let _=attachment.control.close();attachment.writer.abort();
                        outbox.reattach(true);
                        match session.attach(outbox.clone()).await {
                            Ok(new)=>attachment=new,
                            Err(code)=>{outbox.finish(session.frame(code),false);break;}
                        }
                    }
                    Ok(OutputEnd::Ended(Ok(code)))=>{outbox.finish(session.is_console().then_some(GatewayFrame::Exit{code}),true);break;}
                    Ok(OutputEnd::Ended(Err(StreamError::Closed|StreamError::Protocol)))=>{outbox.finish(session.frame(ErrorCode::SessionEnded),true);break;}
                    _=>{outbox.finish(session.frame(ErrorCode::Unavailable),false);break;}
                }
            }
            _=&mut attachment.writer=>{outbox.finish(session.frame(ErrorCode::Unavailable),false);break;}
            changed=snapshot.changed()=>{
                if changed.is_err(){outbox.finish(session.frame(ErrorCode::Unavailable),false);break;}
                session.status(&outbox,&snapshot.borrow_and_update().status);
            }
            _=presence.changed(),if session.is_console()=>{session.status(&outbox,&snapshot.borrow().status);}
            changed=attachment.selected.changed(),if session.is_console()=>{
                if changed.is_err(){outbox.finish(session.frame(ErrorCode::Unavailable),false);break;}
                let selected=attachment.selected.borrow_and_update().clone();
                if let Some(window)=selected {
                    // A reattachment (overflow, downgrade) reopens the window threadd selected.
                    session.window.clone_from(&window);
                    outbox.frame(&GatewayFrame::Selected{window});
                }
            }
            _=attachment.input.clone().reserve_owned(),if attachment.input.capacity()==0=>{}
            ()=outbox.wait_control_space(),if !outbox.has_control_space()=>{}
            message=input.next(),if (session.mode==Mode::ReadOnly || attachment.input.capacity()>0) && outbox.has_control_space()=>{
                match message {
                    Some(Ok(Message::Close(_)) | Err(_)) | None=>{outbox.finish(None,false);break;}
                    Some(Ok(message))=>{
                        if let Err(code)=session.refresh(&mut attachment,&outbox).await {outbox.finish(session.frame(code),false);break;}
                        if let Err(code)=session.client(message,&attachment,&outbox){outbox.finish(session.frame(code),false);break;}
                    }
                }
            }
        }
    }
    drop(attachment);
    if session.is_console() {
        session
            .state
            .presence
            .leave(&session.ticket.claims.thr, session.connection.id());
    }
    if !writer_done {
        drain_writer(&mut session, &mut writer, &outbox).await;
    }
    session.audit(SessionEventType::Closed);
}
async fn drain_writer(session: &mut Session, writer: &mut JoinHandle<()>, outbox: &Arc<Outbox>) {
    // A PTY/SSH EOF can leave buffered output. Authorization and shutdown still apply
    // while that output drains; ending a stream must not grant extra lease lifetime.
    let deadline = Instant::now() + ACCESS_CHECK_TIMEOUT;
    let stop = session.state.stop.clone();
    loop {
        let until = session
            .connection
            .authorized_until()
            .unwrap_or_else(Instant::now);
        let urgent = outbox.urgent.is_cancelled();
        tokio::select! {biased;
            ()=stop.cancelled(),if !urgent=>{outbox.finish(session.frame(ErrorCode::GatewayRestart),false);}
            ()=tokio::time::sleep_until(until),if !urgent=>{outbox.finish(session.frame(ErrorCode::Unavailable),false);}
            ()=session.connection.changed(),if !urgent=>{
                match session.connection.current() {
                    ConnectionState::Closed(code)=>outbox.finish(session.frame(code),false),
                    ConnectionState::Authorized(access) if access.mode!=Some(Mode::Interactive)||access.role==Some(ThreadRole::Viewer)=>{
                        if !session.is_console(){outbox.finish(None,false);}
                        else if session.mode==Mode::Interactive {
                            session.mode=Mode::ReadOnly;session.connection.downgrade();
                            outbox.frame(&GatewayFrame::Mode{read_only:true});
                            session.audit(SessionEventType::ModeChanged);
                        }
                    }
                    ConnectionState::Authorized(_)=>{}
                }
            }
            _=&mut *writer=>return,
            ()=tokio::time::sleep_until(deadline)=>{writer.abort();let _=writer.await;return;}
        }
    }
}
async fn refuse(mut socket: WebSocket, kind: SessionKind, code: ErrorCode) {
    let _ = tokio::time::timeout(ACCESS_CHECK_TIMEOUT, async {
        if kind == SessionKind::Console {
            let _ = socket.send(message(&GatewayFrame::Error { code })).await;
        }
        let _ = socket.send(Message::Close(None)).await;
    })
    .await;
}
async fn write_socket(
    mut sink: SplitSink<WebSocket, Message>,
    outbox: Arc<Outbox>,
    bytes: Arc<AtomicU64>,
) {
    let every = Duration::from_secs(30);
    let mut ping = tokio::time::interval_at(Instant::now() + every, every);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let outgoing = tokio::select! {biased;
            ()=outbox.urgent.cancelled()=>Outgoing::End(outbox.take_end()),
            outgoing=outbox.next()=>outgoing,
            _=ping.tick()=>Outgoing::Message(Message::Ping(Bytes::new())),
        };
        let message = match outgoing {
            Outgoing::Message(message) => message,
            Outgoing::End(frame) => {
                end_socket(&mut sink, frame, &outbox).await;
                return;
            }
        };
        let count = if let Message::Binary(bytes) = &message {
            bytes.len() as u64
        } else {
            0
        };
        let result = tokio::select! {biased;
            ()=outbox.urgent.cancelled()=>{end_socket(&mut sink,outbox.take_end(),&outbox).await;return;}
            result=sink.send(message)=>result,
        };
        if result.is_err() {
            return;
        }
        bytes.fetch_add(count, Ordering::Relaxed);
    }
}
async fn end_socket(
    sink: &mut SplitSink<WebSocket, Message>,
    frame: Option<GatewayFrame>,
    outbox: &Outbox,
) {
    if outbox.urgent.is_cancelled() {
        end_now(sink, frame);
        return;
    }
    tokio::select! {biased;
        ()=outbox.urgent.cancelled()=>end_now(sink,outbox.take_end()),
        _=tokio::time::timeout(Duration::from_secs(5),async {
            if let Some(frame)=frame {let _=sink.send(message(&frame)).await;}
            let _=sink.send(Message::Close(None)).await;
        })=>{}
    }
}
fn end_now(sink: &mut SplitSink<WebSocket, Message>, frame: Option<GatewayFrame>) {
    // Try the error and close immediately. An unwritable peer must not extend revoked or
    // expired authorization while we wait for its TCP receive window to reopen.
    if let Some(frame) = frame {
        let _ = sink.send(message(&frame)).now_or_never();
    }
    let _ = sink.send(Message::Close(None)).now_or_never();
}
