//! The collaboration socket with a document behind it (the scenarios of Notes'
//! `api_notes/collab_socket.rs` that need nothing of the composed app): real TCP sockets and a
//! Rust `yrs` client that speaks the wire format of plan D8.
//!
//! A module runs them with [`contract_socket_tests!`](crate::contract_socket_tests) over a
//! [`SocketWrapt`]: a [`Wrapt`] that also supplies the socket's authentication and can change
//! a user's access while a session is open.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::semicolon_if_nothing_returned,
    missing_docs
)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use uuid::Uuid;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{Doc, GetString, ReadTxn, StateVector, Text, TextRef, Transact, TransactionMut, Update};

use super::support::{Collab, fast};
use super::{Rights, Wrapt};
use crate::authority::DocId;
use crate::config::CollabConfig;
use crate::session::{Inbound, SyncOut};
use crate::socket::{SocketDeps, routes};
use crate::wire::{self, FrameKind};

/// What the socket scenarios need beyond a [`Wrapt`].
#[async_trait]
pub trait SocketWrapt: Wrapt {
    /// The socket's authentication and realtime configuration. The scenarios shorten the
    /// realtime timings themselves.
    fn socket_deps(&self) -> SocketDeps;
    /// A bearer token that authenticates a caller with `rights`.
    fn token(&self, rights: Rights) -> String;
    /// Changes what the user of `user` may do on every document to `to` and announces it on the
    /// authority's access channel, as a module's access-changing write does.
    async fn change_access(&self, user: Rights, to: Rights);
}

/// A leader serving the socket over TCP.
pub struct Server {
    pub collab: Collab,
    pub addr: SocketAddr,
    serving: JoinHandle<()>,
}

impl Server {
    pub async fn start(h: &dyn SocketWrapt, config: CollabConfig) -> Self {
        let collab = Collab::leader(h, config).await;
        let mut deps = h.socket_deps();
        deps.realtime.timings.reauth_interval = Duration::from_millis(300);
        deps.realtime.timings.max_auth_age = Duration::from_millis(1500);
        let app = routes(collab.rt.clone(), deps, "/collab")
            .into_make_service_with_connect_info::<SocketAddr>();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let serving = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            collab,
            addr,
            serving,
        }
    }

    pub async fn connect(&self, h: &dyn SocketWrapt, rights: Rights) -> Ws {
        Ws::connect(self.addr, &h.token(rights)).await
    }

    pub async fn peer(&self, h: &dyn SocketWrapt, rights: Rights, doc: DocId) -> Peer {
        Peer::new(self.connect(h, rights).await, doc)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

/// A message from the server.
pub enum Msg {
    Control(Uuid, Value),
    Sync(Uuid, SyncOut),
    Other,
    /// The socket ended; the close code when there was one.
    End(Option<u16>),
}

/// A raw socket speaking the frames of plan D8.
pub struct Ws {
    pub stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
    pub ended: Option<Option<u16>>,
}

impl Ws {
    pub async fn connect(addr: SocketAddr, bearer: &str) -> Self {
        let mut request = format!("ws://{addr}/collab").into_client_request().unwrap();
        request
            .headers_mut()
            .append("Authorization", format!("Bearer {bearer}").parse().unwrap());
        let (stream, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        Self {
            stream,
            ended: None,
        }
    }

    async fn send_raw(&mut self, bytes: Vec<u8>) {
        let _ = self.stream.send(Message::Binary(bytes.into())).await;
    }

    pub async fn control(&mut self, doc: Uuid, value: Value) {
        self.send_raw(wire::control_frame(doc, &value)).await;
    }

    pub async fn sync(&mut self, doc: Uuid, message: &SyncOut) {
        self.send_raw(wire::encode_frame(
            FrameKind::Sync,
            doc,
            &wire::encode_sync(message),
        ))
        .await;
    }

    /// The next message, or `None` when nothing arrives within `wait`.
    pub async fn next(&mut self, wait: Duration) -> Option<Msg> {
        if let Some(end) = self.ended {
            return Some(Msg::End(end));
        }
        let received = tokio::time::timeout(wait, async {
            loop {
                match self.stream.next().await {
                    Some(Ok(Message::Binary(bytes))) => {
                        let frame = wire::parse_frame(&bytes).expect("a well-formed frame");
                        return match frame.kind {
                            FrameKind::Control => Msg::Control(
                                frame.note,
                                serde_json::from_slice(frame.payload).unwrap(),
                            ),
                            FrameKind::Sync => {
                                let message = match wire::decode_sync(frame.payload).unwrap() {
                                    Inbound::Step1(b) => SyncOut::Step1(b),
                                    Inbound::Step2(b) => SyncOut::Step2(b),
                                    Inbound::Update(b) => SyncOut::Update(b),
                                    _ => unreachable!(),
                                };
                                Msg::Sync(frame.note, message)
                            }
                            FrameKind::Awareness => Msg::Other,
                        };
                    }
                    Some(Ok(Message::Close(frame))) => {
                        return Msg::End(frame.map(|f| u16::from(f.code)));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => return Msg::End(None),
                }
            }
        })
        .await
        .ok()?;
        if let Msg::End(code) = received {
            self.ended = Some(code);
        }
        Some(received)
    }

    /// Waits for the socket to end and returns the close code.
    pub async fn closed(&mut self, wait: Duration) -> Option<u16> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match self.next(left).await {
                Some(Msg::End(code)) => return code,
                Some(_) => {}
                None => panic!("the socket did not close in time"),
            }
        }
    }
}

/// One document on one socket, with a local document whose text `t` the scenarios edit.
pub struct Peer {
    pub ws: Ws,
    pub doc_id: Uuid,
    pub doc: Doc,
    text: TextRef,
    local: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Update and SyncStep2 frames sent since `joined`.
    pub sent: u64,
    pub persisted: u64,
    pub controls: Vec<Value>,
    pub synced: bool,
    /// The last `joined` control seen.
    pub joined: Option<Value>,
    /// The `reason` of the last `closed` control for the document.
    pub closed: Option<String>,
    pub read_only_reasons: Vec<String>,
    pub end: Option<Option<u16>>,
}

impl Peer {
    pub fn new(ws: Ws, doc_id: Uuid) -> Self {
        let doc = Doc::new();
        let text = doc.get_or_insert_text("t");
        let local = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&local);
        doc.observe_update_v1("peer", move |_, e| {
            sink.lock().unwrap().push(e.update.clone());
        })
        .unwrap();
        Self {
            ws,
            doc_id,
            doc,
            text,
            local,
            sent: 0,
            persisted: 0,
            controls: Vec::new(),
            synced: false,
            joined: None,
            closed: None,
            read_only_reasons: Vec::new(),
            end: None,
        }
    }

    pub fn text(&self) -> String {
        self.text.get_string(&self.doc.transact())
    }

    pub fn is_read_only(&self) -> bool {
        self.joined
            .as_ref()
            .is_some_and(|j| j["read_only"] == json!(true))
    }

    /// Sends `join` and runs the handshake until the server's SyncStep2 is applied.
    pub async fn join(&mut self) {
        self.sent = 0;
        self.persisted = 0;
        self.closed = None;
        self.synced = false;
        self.joined = None;
        self.ws.control(self.doc_id, json!({"t": "join"})).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !self.synced && self.closed.is_none() && self.end.is_none() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the join did not complete"
            );
            self.step(Duration::from_millis(200)).await;
        }
    }

    /// Reads and handles one message; returns false when nothing arrived.
    pub async fn step(&mut self, wait: Duration) -> bool {
        let Some(msg) = self.ws.next(wait).await else {
            return false;
        };
        match msg {
            Msg::Control(doc, value) if doc == self.doc_id => {
                match value["t"].as_str() {
                    Some("joined") => self.joined = Some(value.clone()),
                    Some("persisted") => {
                        self.persisted = self.persisted.max(value["upto"].as_u64().unwrap());
                    }
                    Some("closed") => self.closed = value["reason"].as_str().map(str::to_owned),
                    Some("read_only") => self
                        .read_only_reasons
                        .push(value["reason"].as_str().unwrap().to_owned()),
                    _ => {}
                }
                self.controls.push(value);
            }
            Msg::Sync(doc, message) if doc == self.doc_id => match message {
                SyncOut::Step1(sv) => {
                    let server = StateVector::decode_v1(&sv).unwrap();
                    let diff = self.doc.transact().encode_diff_v1(&server);
                    self.send_frame(SyncOut::Step2(diff)).await;
                    let own = self.doc.transact().state_vector().encode_v1();
                    self.ws.sync(self.doc_id, &SyncOut::Step1(own)).await;
                }
                SyncOut::Step2(bytes) => {
                    self.apply(&bytes);
                    self.synced = true;
                }
                SyncOut::Update(bytes) => self.apply(&bytes),
            },
            Msg::End(code) => self.end = Some(code),
            Msg::Control(..) | Msg::Sync(..) | Msg::Other => {}
        }
        true
    }

    fn apply(&mut self, bytes: &[u8]) {
        let update = Update::decode_v1(bytes).unwrap();
        self.doc.transact_mut().apply_update(update).unwrap();
        self.local.lock().unwrap().clear();
    }

    async fn send_frame(&mut self, message: SyncOut) {
        if !matches!(message, SyncOut::Step1(_)) {
            self.sent += 1;
        }
        self.ws.sync(self.doc_id, &message).await;
    }

    /// Handles messages until none arrives for `quiet`.
    pub async fn pump(&mut self, quiet: Duration) {
        while self.step(quiet).await {}
    }

    /// Handles messages until `check` holds.
    pub async fn until(&mut self, wait: Duration, mut check: impl FnMut(&Peer) -> bool) {
        let deadline = tokio::time::Instant::now() + wait;
        while !check(self) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the wanted state did not arrive (text length {}, persisted {}/{})",
                self.text().len(),
                self.persisted,
                self.sent
            );
            self.step(Duration::from_millis(20)).await;
        }
    }

    pub async fn await_saved(&mut self) {
        let sent = self.sent;
        self.until(Duration::from_secs(20), |p| p.persisted >= sent)
            .await;
    }

    pub async fn insert(&mut self, at: u32, text: &str) {
        let here = self.text.clone();
        self.edit(|txn| here.insert(txn, at, text)).await;
    }

    /// Changes the document as a module does whose documents have another shape.
    pub async fn edit(&mut self, change: impl FnOnce(&mut TransactionMut<'_>)) {
        change(&mut self.doc.transact_mut());
        let updates: Vec<Vec<u8>> = std::mem::take(&mut *self.local.lock().unwrap());
        assert_eq!(updates.len(), 1, "one local update per edit");
        let update = updates.into_iter().next().unwrap();
        self.send_frame(SyncOut::Update(update)).await;
    }
}

fn socket_config() -> CollabConfig {
    let mut config = fast();
    config.request_poll_interval = Duration::from_millis(100);
    config.request_deadline = Duration::from_secs(2);
    config
}

pub async fn two_clients_converge_through_the_leader_and_equal_the_stored_state(
    h: &dyn SocketWrapt,
) {
    let doc = h.create_doc().await;
    let s = Server::start(h, socket_config()).await;
    let mut a = s.peer(h, Rights::Writer, doc).await;
    let mut b = s.peer(h, Rights::Writer, doc).await;
    a.join().await;
    b.join().await;
    assert_eq!(b.joined.as_ref().unwrap()["read_only"], false);
    a.insert(0, "Hello world").await;
    a.await_saved().await;
    b.until(Duration::from_secs(5), |p| p.text() == "Hello world")
        .await;
    b.insert(0, ">> ").await;
    b.await_saved().await;
    a.until(Duration::from_secs(5), |p| p.text() == ">> Hello world")
        .await;
    assert_eq!(super::support::stored_text(h, doc).await, a.text());
}

pub async fn a_viewers_updates_are_dropped_while_it_still_receives_updates(h: &dyn SocketWrapt) {
    let doc = h.create_doc().await;
    let s = Server::start(h, socket_config()).await;
    let mut writer = s.peer(h, Rights::Writer, doc).await;
    let mut viewer = s.peer(h, Rights::Reader, doc).await;
    writer.join().await;
    viewer.join().await;
    assert!(viewer.is_read_only());
    assert_eq!(viewer.joined.as_ref().unwrap()["role"], "viewer");

    writer.insert(0, "from the writer").await;
    viewer
        .until(Duration::from_secs(5), |p| p.text() == "from the writer")
        .await;
    // The viewer's edit never reaches the document, the other editor or the database ...
    viewer.insert(0, "SNEAK ").await;
    viewer.await_saved().await;
    writer.await_saved().await;
    assert_eq!(writer.text(), "from the writer");
    assert_eq!(super::support::stored_text(h, doc).await, "from the writer");
    // ... while updates keep arriving.
    writer.insert(15, "!").await;
    viewer
        .until(Duration::from_secs(5), |p| p.text().ends_with("writer!"))
        .await;
}

pub async fn a_role_downgrade_mid_session_makes_it_read_only_and_losing_access_closes_it(
    h: &dyn SocketWrapt,
) {
    let doc = h.create_doc().await;
    let s = Server::start(h, socket_config()).await;
    let mut editor = s.peer(h, Rights::Writer, doc).await;
    let mut other = s.peer(h, Rights::Reader, doc).await;
    editor.join().await;
    other.join().await;
    assert!(!editor.is_read_only());
    editor.insert(0, "before").await;
    editor.await_saved().await;

    // The editor becomes a viewer while the session is open.
    h.change_access(Rights::Writer, Rights::Reader).await;
    editor
        .until(Duration::from_secs(10), Peer::is_read_only)
        .await;
    assert_eq!(editor.joined.as_ref().unwrap()["role"], "viewer");
    editor.insert(6, " AFTER").await;
    editor.await_saved().await;
    other.pump(Duration::from_millis(300)).await;
    assert_eq!(other.text(), "before", "the dropped edit reached nobody");
    assert_eq!(super::support::stored_text(h, doc).await, "before");

    // Then the access is gone: the session ends with `closed`.
    h.change_access(Rights::Writer, Rights::Stranger).await;
    editor
        .until(Duration::from_secs(10), |p| p.closed.is_some())
        .await;
    assert_eq!(editor.closed.as_deref(), Some("removed"));
}

pub async fn joining_an_unreadable_or_trashed_or_missing_document_is_closed_not_found(
    h: &dyn SocketWrapt,
) {
    let hidden = h.create_doc().await;
    let s = Server::start(h, socket_config()).await;
    let mut stranger = s.peer(h, Rights::Stranger, hidden).await;
    stranger.join().await;
    assert_eq!(stranger.closed.as_deref(), Some("not_found"));
    assert!(stranger.joined.is_none());

    let open = h.create_doc().await;
    let mut writer = s.peer(h, Rights::Writer, open).await;
    writer.join().await;
    assert!(writer.joined.is_some());

    let trashed = h.create_doc().await;
    h.trash_doc(trashed).await;
    writer.doc_id = trashed;
    writer.join().await;
    assert_eq!(writer.closed.as_deref(), Some("not_found"));
    writer.doc_id = Uuid::now_v7();
    writer.join().await;
    assert_eq!(writer.closed.as_deref(), Some("not_found"));
}

pub async fn a_client_that_stops_reading_is_closed_with_4008_and_converges_after_reconnecting(
    h: &dyn SocketWrapt,
) {
    let doc = h.create_doc().await;
    let mut config = socket_config();
    config.out_queue_bytes = 256 * 1024;
    let s = Server::start(h, config).await;
    let mut writer = s.peer(h, Rights::Writer, doc).await;
    let mut slow = s.peer(h, Rights::Reader, doc).await;
    writer.join().await;
    slow.join().await;

    // The slow client never reads again while the writer sends about 14 MB.
    let chunk = "x".repeat(1024 * 1024);
    for i in 0..14_u32 {
        writer.insert(i * 1024 * 1024, &chunk).await;
    }
    writer.await_saved().await;
    // When it reads again, everything the kernel buffered arrives, then the close frame.
    assert_eq!(slow.ws.closed(Duration::from_secs(60)).await, Some(4008));

    // It reconnects and resyncs: nothing was lost.
    let mut again = s.peer(h, Rights::Reader, doc).await;
    again.join().await;
    assert_eq!(again.text().len(), 14 * 1024 * 1024);
    assert_eq!(again.text(), writer.text());
}

/// The move's freeze (OV4f, plan D2 step 1 and 5): `close_for_move` flushes and closes every open
/// socket with 1013, a client update admitted after the freeze is refused (the socket closes with
/// 1013 and nothing reaches the store), and an admitted update is held until it was handed over.
pub async fn the_moves_freeze_closes_open_sockets_and_refuses_later_updates(h: &dyn SocketWrapt) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct Held(Arc<AtomicUsize>);
    impl Drop for Held {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    let doc = h.create_doc().await;
    let s = Server::start(h, socket_config()).await;
    let moving = Arc::new(AtomicBool::new(false));
    let held = Arc::new(AtomicUsize::new(0));
    s.collab.rt.set_update_gate({
        let (moving, held) = (Arc::clone(&moving), Arc::clone(&held));
        Arc::new(move || {
            if moving.load(Ordering::SeqCst) {
                return None;
            }
            held.fetch_add(1, Ordering::SeqCst);
            Some(Box::new(Held(Arc::clone(&held))) as crate::UpdateHold)
        })
    });

    let mut a = s.peer(h, Rights::Writer, doc).await;
    let mut b = s.peer(h, Rights::Writer, doc).await;
    a.join().await;
    a.insert(0, "kept").await;
    a.await_saved().await;
    assert_eq!(
        held.load(Ordering::SeqCst),
        0,
        "an admitted update is released"
    );

    // The freeze: the document is flushed, then the socket closes with 1013.
    moving.store(true, Ordering::SeqCst);
    s.collab.rt.registry().close_for_move().await;
    assert_eq!(a.ws.closed(Duration::from_secs(5)).await, Some(1013));
    assert_eq!(super::support::stored_text(h, doc).await, "kept");

    // A socket that was open before the freeze but had joined nothing is not closed by it; the
    // first sync message it sends (a join answers the server's state with its own) is refused and
    // the socket closes with 1013, so no update reaches the store.
    b.join().await;
    assert_eq!(b.end, Some(Some(1013)), "controls {:?}", b.controls);
    assert_eq!(super::support::stored_text(h, doc).await, "kept");
    assert_eq!(held.load(Ordering::SeqCst), 0);
}
