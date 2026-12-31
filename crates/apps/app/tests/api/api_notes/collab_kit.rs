//! Helpers of the collaboration socket tests: a composed server with a real TCP listener whose
//! collaboration runtime runs with fast timings, test hooks and a switchable authenticator, and a
//! Rust `yrs` client that speaks the wire format of plan D8.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::redundant_closure_for_method_calls,
    clippy::semicolon_if_nothing_returned,
    clippy::unwrap_used,
    clippy::expect_used
)]
#![allow(dead_code)]
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_app::http::{HttpOptions, Readiness};
use wrapt_core::auth::{AuthError, AuthFuture, Authenticated, Authenticator, Credentials};
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, ScopeSet};
use wrapt_notes::NotesDeps;
use wrapt_notes::collab::wire::yrs::updates::decoder::Decode;
use wrapt_notes::collab::wire::yrs::updates::encoder::Encode;
use wrapt_notes::collab::wire::yrs::{
    Doc, GetString, ReadTxn, StateVector, Text, TextRef, Transact, Update,
};
use wrapt_notes::collab::wire::{self, FrameKind};
use wrapt_notes::collab::{
    AwarenessEntry, CollabConfig, CollabHooks, CollabRuntime, CommitFault, CommitSite, Inbound,
    SyncOut,
};
use wrapt_realtime::config::Timings;
use wrapt_realtime::handshake::RecheckTarget;

use crate::api_notes::client::Api;
use crate::support::{APP_ORIGIN, serve_tcp};

/// Test seams of the collaboration runtime.
/// The collaboration tests purge no pages.
struct NoEraser;

impl wrapt_notes::FilesEraser for NoEraser {
    fn erase_owners<'a>(
        &'a self,
        _owner_ids: &'a [uuid::Uuid],
    ) -> futures_core::future::BoxFuture<
        'a,
        Result<wrapt_notes::FilesErasure, wrapt_notes::FilesEraseError>,
    > {
        Box::pin(async { Ok(wrapt_notes::FilesErasure::default()) })
    }
}

pub struct Hooks {
    /// Swallow `notes_access` notifications.
    pub suppress: AtomicBool,
    /// Users whose sockets stop writing their queued messages.
    pub held: Mutex<HashSet<Uuid>>,
    /// Server operations that reached `COMMIT`.
    pub op_commits: AtomicUsize,
    /// Operations wait at the request lock while this is `false`.
    pub gate: watch::Sender<bool>,
    /// What `COMMIT` of an operation does.
    pub op_fault: Mutex<CommitFault>,
    /// Joins wait before loading the document while this is `false`.
    pub join_gate: watch::Sender<bool>,
    /// Joins that reached the gate.
    pub joins_waiting: AtomicUsize,
}

impl Default for Hooks {
    fn default() -> Self {
        Self {
            suppress: AtomicBool::new(false),
            held: Mutex::new(HashSet::new()),
            op_commits: AtomicUsize::new(0),
            gate: watch::channel(true).0,
            op_fault: Mutex::new(CommitFault::None),
            join_gate: watch::channel(true).0,
            joins_waiting: AtomicUsize::new(0),
        }
    }
}

#[async_trait::async_trait]
impl CollabHooks for Hooks {
    async fn before_commit(&self, site: CommitSite, _note: Uuid) {
        if site == CommitSite::Operation {
            self.op_commits.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn commit_fault(&self, site: CommitSite, _note: Uuid) -> CommitFault {
        if site == CommitSite::Operation {
            *self.op_fault.lock().unwrap()
        } else {
            CommitFault::None
        }
    }

    async fn before_request_lock(&self, _note: Uuid) {
        let mut open = self.gate.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }

    async fn before_join(&self, _note: Uuid, _user: Uuid) {
        self.joins_waiting.fetch_add(1, Ordering::SeqCst);
        let mut open = self.join_gate.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }

    fn suppress_access_notices(&self) -> bool {
        self.suppress.load(Ordering::SeqCst)
    }

    fn hold_outbound(&self, user: Uuid) -> bool {
        self.held.lock().unwrap().contains(&user)
    }
}

/// What the switchable authenticator does.
#[derive(Clone)]
pub enum Mode {
    /// Delegate to identity.
    Normal,
    /// The authenticator is down.
    Unavailable,
    /// Identity's answer with these scopes and a new access fingerprint.
    Scopes(ScopeSet),
}

/// Identity, with a switch tests flip.
pub struct Switch {
    inner: Arc<dyn Authenticator>,
    pub mode: Mutex<Mode>,
}

impl Authenticator for Switch {
    fn authenticate<'a>(&'a self, credentials: &'a Credentials) -> AuthFuture<'a> {
        Box::pin(async move {
            let mode = self.mode.lock().unwrap().clone();
            match mode {
                Mode::Unavailable => Err(AuthError::Unavailable),
                Mode::Normal => self.inner.authenticate(credentials).await,
                Mode::Scopes(scopes) => {
                    let mut answer: Authenticated = self.inner.authenticate(credentials).await?;
                    let mut principal: Principal = (*answer.principal).clone();
                    principal.scopes = Some(scopes);
                    answer.principal = Arc::new(principal);
                    answer.access_fingerprint = "narrowed".to_owned();
                    Ok(answer)
                }
            }
        })
    }
}

/// A plugin probe the tests flip: Notes is enabled until told otherwise (PL7).
pub struct Probe(std::sync::atomic::AtomicBool);

impl Probe {
    pub fn set(&self, enabled: bool) {
        self.0.store(enabled, Ordering::SeqCst);
    }
}

impl wrapt_plugins_api::ModuleProbe for Probe {
    fn enabled(&self, module_id: &str) -> bool {
        module_id != "notes" || self.0.load(Ordering::SeqCst)
    }
}

/// Intervals short enough for tests, with ADR-0005's shape: re-check 300 ms, 25 s age becomes 1.5 s.
pub fn fast() -> (CollabConfig, Timings) {
    let config = CollabConfig {
        poll_interval: Duration::from_millis(50),
        heartbeat_interval: Duration::from_millis(100),
        heartbeat_timeout: Duration::from_secs(2),
        flush_interval: Duration::from_millis(60),
        retry_initial: Duration::from_millis(20),
        retry_max: Duration::from_millis(100),
        retry_after_secs: 1,
        request_poll_interval: Duration::from_millis(100),
        request_deadline: Duration::from_secs(2),
        ..CollabConfig::default()
    };
    let timings = Timings {
        reauth_interval: Duration::from_millis(300),
        max_auth_age: Duration::from_millis(1500),
        ..Timings::default()
    };
    (config, timings)
}

/// A composed app serving the collaboration socket over TCP.
pub struct Server {
    pub api: Api,
    pub runtime: CollabRuntime,
    pub hooks: Arc<Hooks>,
    pub switch: Arc<Switch>,
    pub probe: Arc<Probe>,
    pub addr: SocketAddr,
    token: CancellationToken,
    stop: CancellationToken,
    run: Option<tokio::task::JoinHandle<()>>,
    serve: Option<tokio::task::JoinHandle<Result<(), String>>>,
}

impl Server {
    pub async fn new() -> Self {
        let (config, timings) = fast();
        Self::with(config, timings).await
    }

    pub async fn with(mut config: CollabConfig, timings: Timings) -> Self {
        let api = Api::new().await;
        let hooks = Arc::new(Hooks::default());
        config.hooks = Some(hooks.clone());
        let p = &api.t.app.platform;
        let switch = Arc::new(Switch {
            inner: Arc::new(p.identity.clone()),
            mode: Mutex::new(Mode::Normal),
        });
        let probe = Arc::new(Probe(std::sync::atomic::AtomicBool::new(true)));
        let deps = NotesDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            people: Arc::new(p.identity.clone()),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            authenticator: switch.clone(),
            recheck: p.user_recheck.clone(),
            realtime: wrapt_realtime::RealtimeConfig {
                app_origin: p.http.app_origin.clone(),
                session_cookie: p.identity.session_cookie_name().to_owned(),
                timings,
                ..wrapt_realtime::RealtimeConfig::default()
            },
            files_eraser: Arc::new(NoEraser),
            jobs: p.late_jobs.clone(),
            gate: wrapt_notes::LateGate::new(),
            directory: Arc::new(p.projects.clone()),
            probe: probe.clone(),
        };
        let runtime = CollabRuntime::with_config(deps, config);
        let stop = CancellationToken::new();
        let run = tokio::spawn({
            let (runtime, stop) = (runtime.clone(), stop.clone());
            async move { runtime.run(stop).await }
        });
        let readiness = Readiness::new();
        readiness.set_ready();
        let app = wrapt_app::http::app_with_extensions(
            &api.t.app,
            HttpOptions {
                readiness,
                ..HttpOptions::default()
            },
            vec![runtime.router()],
        )
        .unwrap();
        let (addr, token, serve) = serve_tcp(app).await;
        let server = Self {
            api,
            runtime,
            hooks,
            switch,
            probe,
            addr,
            token,
            stop,
            run: Some(run),
            serve: Some(serve),
        };
        eventually(Duration::from_secs(10), || server.runtime.is_leader()).await;
        server
    }

    /// A page in a fresh space of `kind` created by Maya; `members` are added with their roles.
    /// Returns `(space id, note id)`.
    pub async fn page(&self, kind: &str, members: &[(UserId, &str)]) -> (Uuid, Uuid) {
        static NEXT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(5000);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let space = self
            .api
            .create(&self.api.maya, &format!("Space {n}"), kind)
            .await
            .body;
        let space_id = Uuid::parse_str(space["id"].as_str().unwrap()).unwrap();
        for (user, role) in members {
            let reply = self
                .api
                .add_member(&self.api.maya, &space_id.to_string(), *user, role)
                .await;
            assert_eq!(reply.status, 201, "{}", reply.body);
        }
        (space_id, self.raw_note(space_id, kind, n).await)
    }

    /// Inserts a page row the way Group D's service will: the visibility follows the space.
    pub async fn raw_note(&self, space: Uuid, kind: &str, number: i64) -> Uuid {
        self.raw_note_ranked(space, kind, number, "a0").await
    }

    /// As [`raw_note`](Self::raw_note), with the sibling rank given.
    pub async fn raw_note_ranked(&self, space: Uuid, kind: &str, number: i64, rank: &str) -> Uuid {
        let id = Uuid::now_v7();
        let (visibility, acl): (&str, Vec<Uuid>) = match kind {
            "workspace" => ("org", vec![]),
            _ => ("restricted", vec![space]),
        };
        let maya = crate::support::MAYA.as_uuid();
        sqlx::query(
            "INSERT INTO notes.note (id, number, space_id, rank, title, owner_id, visibility,
                acl_principals, created_at, created_by, created_via, updated_at, updated_by,
                updated_via)
             VALUES ($1, $2, $3, $7, 'Fictional page', $4, $5, $6, now(), $4,
                '{\"type\":\"user\"}', now(), $4, '{\"type\":\"user\"}')",
        )
        .bind(id)
        .bind(number)
        .bind(space)
        .bind(maya)
        .bind(visibility)
        .bind(&acl)
        .bind(rank)
        .execute(self.api.t.test.admin())
        .await
        .unwrap();
        id
    }

    /// The text `t` of the document as Postgres holds it.
    pub async fn stored(&self, note: Uuid) -> String {
        let loaded = wrapt_notes::collab::load_document(
            &self.api.t.app.platform.db,
            note,
            &wrapt_notes::collab::LoadOptions::default(),
        )
        .await
        .unwrap();
        let t = loaded.doc.get_or_insert_text("t");
        t.get_string(&loaded.doc.transact())
    }

    /// Changes a member's role through the API (Maya administers).
    pub async fn set_role(&self, space: Uuid, user: UserId, role: &str) {
        let uri = format!("/api/v1/notes/spaces/{space}/members/{}", user.as_uuid());
        let reply = self
            .api
            .call(
                &self.api.maya,
                "PATCH",
                crate::api_notes::client::MEMBER,
                &uri,
                &[],
                Some(json!({"role": role})),
            )
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
    }

    /// Removes a member through the API.
    pub async fn remove_member(&self, space: Uuid, user: UserId) {
        let uri = format!("/api/v1/notes/spaces/{space}/members/{}", user.as_uuid());
        let reply = self
            .api
            .call(
                &self.api.maya,
                "DELETE",
                crate::api_notes::client::MEMBER,
                &uri,
                &[],
                None,
            )
            .await;
        assert_eq!(reply.status, 204, "{}", reply.body);
    }

    pub fn nudge(&self, user: UserId) {
        self.api
            .t
            .app
            .platform
            .user_recheck
            .notify(RecheckTarget::User(user.as_uuid()));
    }

    /// A browser that signed in just now (token management needs a recent sign-in).
    pub async fn fresh_browser(&self, user: UserId) -> crate::api_notes::client::Browser {
        let app = crate::support::http_app(&self.api.t);
        let cookie = crate::support::sign_in(&app, user).await;
        let csrf = crate::support::authenticate(&self.api.t, &cookie)
            .await
            .csrf_token
            .unwrap();
        crate::api_notes::client::Browser { cookie, csrf }
    }

    /// A PAT of Maya (or another browser's user) with `scopes`; returns `(id, secret)`.
    pub async fn pat(
        &self,
        who: &crate::api_notes::client::Browser,
        scopes: &[&str],
    ) -> (String, String) {
        let reply = self
            .api
            .call(
                who,
                "POST",
                "/api/v1/me/tokens",
                "/api/v1/me/tokens",
                &[],
                Some(json!({"name": "collab", "scopes": scopes})),
            )
            .await;
        assert_eq!(reply.status, 201, "{}", reply.body);
        (
            reply.body["id"].as_str().unwrap().to_owned(),
            reply.body["token"].as_str().unwrap().to_owned(),
        )
    }

    pub async fn revoke_pat(&self, who: &crate::api_notes::client::Browser, id: &str) {
        let template = "/api/v1/me/tokens/{id}";
        let uri = format!("/api/v1/me/tokens/{id}");
        let reply = self
            .api
            .call(who, "DELETE", template, &uri, &[], None)
            .await;
        assert_eq!(reply.status, 204, "{}", reply.body);
    }

    pub async fn connect(&self, who: &crate::api_notes::client::Browser) -> Ws {
        Ws::connect(self.addr, Some(APP_ORIGIN), Some(&who.cookie), None)
            .await
            .unwrap()
    }

    pub async fn peer(
        &self,
        who: &crate::api_notes::client::Browser,
        user: UserId,
        note: Uuid,
    ) -> Peer {
        Peer::new(self.connect(who).await, user, note)
    }
}

impl Drop for Server {
    /// Stops the runtime and the HTTP server and waits for both, so no connection of theirs is
    /// left when the test database is dropped (needs a multi-threaded test runtime).
    fn drop(&mut self) {
        self.stop.cancel();
        self.token.cancel();
        let run = self.run.take();
        let serve = self.serve.take();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread {
            return;
        }
        tokio::task::block_in_place(|| {
            handle.block_on(async {
                if let Some(run) = run {
                    let _ = tokio::time::timeout(Duration::from_secs(20), run).await;
                }
                if let Some(serve) = serve {
                    let _ = tokio::time::timeout(Duration::from_secs(5), serve).await;
                }
            });
        });
    }
}

/// Polls `check` until it is true.
pub async fn eventually(wait: Duration, mut check: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + wait;
    while !check() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the condition did not become true"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Polls an async check until it is true.
pub async fn eventually_async<F, Fut>(wait: Duration, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + wait;
    while !check().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the condition did not become true"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// What arrived on the socket.
#[derive(Debug, Clone)]
pub enum Msg {
    Control(Uuid, Value),
    Sync(Uuid, SyncOut),
    Awareness(Uuid, Vec<AwarenessEntry>),
    /// The socket ended; the close code when there was one.
    End(Option<u16>),
}

/// A raw socket speaking the frames of plan D8.
pub struct Ws {
    pub stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
    pub ended: Option<Option<u16>>,
}

impl Ws {
    pub async fn connect(
        addr: SocketAddr,
        origin: Option<&str>,
        cookie: Option<&str>,
        bearer: Option<&str>,
    ) -> Result<Self, tokio_tungstenite::tungstenite::Error> {
        let mut request = format!("ws://{addr}/api/v1/collab").into_client_request()?;
        if let Some(origin) = origin {
            request
                .headers_mut()
                .append("Origin", origin.parse().unwrap());
        }
        if let Some(cookie) = cookie {
            request
                .headers_mut()
                .append("Cookie", cookie.parse().unwrap());
        }
        if let Some(bearer) = bearer {
            request
                .headers_mut()
                .append("Authorization", format!("Bearer {bearer}").parse().unwrap());
        }
        let (stream, _) = tokio_tungstenite::connect_async(request).await?;
        Ok(Self {
            stream,
            ended: None,
        })
    }

    pub async fn send_raw(&mut self, bytes: Vec<u8>) {
        let _ = self.stream.send(Message::Binary(bytes.into())).await;
    }

    pub async fn send_text(&mut self, text: &str) {
        let _ = self.stream.send(Message::Text(text.into())).await;
    }

    pub async fn control(&mut self, note: Uuid, value: Value) {
        self.send_raw(wire::control_frame(note, &value)).await;
    }

    pub async fn sync(&mut self, note: Uuid, message: &SyncOut) {
        self.send_raw(wire::encode_frame(
            FrameKind::Sync,
            note,
            &wire::encode_sync(message),
        ))
        .await;
    }

    pub async fn awareness(&mut self, note: Uuid, entries: &[AwarenessEntry]) {
        self.send_raw(wire::encode_frame(
            FrameKind::Awareness,
            note,
            &wire::encode_awareness(entries),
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
                            FrameKind::Awareness => Msg::Awareness(
                                frame.note,
                                wire::decode_awareness(frame.payload).unwrap(),
                            ),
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

/// One note on one socket, with a local document whose text `t` the tests edit.
pub struct Peer {
    pub ws: Ws,
    pub user: UserId,
    pub note: Uuid,
    pub doc: Doc,
    text: TextRef,
    local: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Update/SyncStep2 frames sent since `joined`.
    pub sent: u64,
    pub persisted: u64,
    pub controls: Vec<Value>,
    pub awareness: Vec<AwarenessEntry>,
    pub synced: bool,
    /// The last `joined` control seen.
    pub joined: Option<Value>,
    /// The `reason` of the last `closed` control for the note.
    pub closed: Option<String>,
    pub read_only_reasons: Vec<String>,
    pub updates_received: usize,
    pub end: Option<Option<u16>>,
}

impl Peer {
    pub fn new(ws: Ws, user: UserId, note: Uuid) -> Self {
        let doc = Doc::new();
        let text = doc.get_or_insert_text("t");
        let local = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&local);
        doc.observe_update_v1("peer", move |_, e| {
            sink.lock().unwrap().push(e.update.clone())
        })
        .unwrap();
        Self {
            ws,
            user,
            note,
            doc,
            text,
            local,
            sent: 0,
            persisted: 0,
            controls: Vec::new(),
            awareness: Vec::new(),
            synced: false,
            joined: None,
            closed: None,
            read_only_reasons: Vec::new(),
            updates_received: 0,
            end: None,
        }
    }

    pub fn text(&self) -> String {
        self.text.get_string(&self.doc.transact())
    }

    /// The text with its formatting, for convergence checks.
    pub fn delta(&self) -> String {
        let txn = self.doc.transact();
        format!(
            "{:?}",
            self.text
                .diff(&txn, |_| ())
                .into_iter()
                .map(|d| format!("{:?}|{:?}", d.insert, d.attributes))
                .collect::<Vec<_>>()
        )
    }

    pub fn is_read_only(&self) -> bool {
        self.joined
            .as_ref()
            .is_some_and(|j| j["read_only"] == json!(true))
    }

    /// Sends `join` and runs the handshake of D8 until the server's SyncStep2 is applied.
    pub async fn join(&mut self) {
        self.sent = 0;
        self.persisted = 0;
        self.closed = None;
        self.synced = false;
        self.joined = None;
        self.ws.control(self.note, json!({"t": "join"})).await;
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
            Msg::Control(note, value) if note == self.note => {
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
            Msg::Control(..) => {}
            Msg::Sync(note, message) if note == self.note => match message {
                SyncOut::Step1(sv) => {
                    // The server asks for what it lacks; we also ask for what we lack.
                    let server = StateVector::decode_v1(&sv).unwrap();
                    let diff = self.doc.transact().encode_diff_v1(&server);
                    self.send_frame(SyncOut::Step2(diff)).await;
                    let own = self.doc.transact().state_vector().encode_v1();
                    self.ws.sync(self.note, &SyncOut::Step1(own)).await;
                }
                SyncOut::Step2(bytes) => {
                    self.apply(&bytes);
                    self.synced = true;
                }
                SyncOut::Update(bytes) => {
                    self.apply(&bytes);
                    self.updates_received += 1;
                }
            },
            Msg::Awareness(note, entries) if note == self.note => {
                self.awareness.extend(entries);
            }
            Msg::Sync(..) | Msg::Awareness(..) => {}
            Msg::End(code) => self.end = Some(code),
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
        self.ws.sync(self.note, &message).await;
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
                "the wanted state did not arrive (text `{}`, persisted {}/{})",
                self.text(),
                self.persisted,
                self.sent
            );
            self.step(Duration::from_millis(20)).await;
        }
    }

    pub async fn await_saved(&mut self) {
        let sent = self.sent;
        self.until(Duration::from_secs(10), |p| p.persisted >= sent)
            .await;
    }

    /// Edits the local text; returns the one update the edit produced and sends it as a frame.
    pub async fn edit(&mut self, change: impl FnOnce(&mut yrs_txn::TransactionMut, &TextRef)) {
        {
            let mut txn = self.doc.transact_mut();
            change(&mut txn, &self.text);
        }
        let updates: Vec<Vec<u8>> = std::mem::take(&mut *self.local.lock().unwrap());
        assert_eq!(updates.len(), 1, "one local update per edit");
        let update = updates.into_iter().next().unwrap();
        self.send_frame(SyncOut::Update(update)).await;
    }

    /// As [`edit`](Self::edit), but sends `replacement` bytes instead of the update.
    pub async fn edit_sending(
        &mut self,
        change: impl FnOnce(&mut yrs_txn::TransactionMut, &TextRef),
        replacement: Vec<u8>,
    ) {
        {
            let mut txn = self.doc.transact_mut();
            change(&mut txn, &self.text);
        }
        self.local.lock().unwrap().clear();
        self.send_frame(SyncOut::Update(replacement)).await;
    }

    pub async fn insert(&mut self, at: u32, text: &str) {
        let text = text.to_owned();
        self.edit(move |txn, t| t.insert(txn, at, &text)).await;
    }

    pub async fn delete(&mut self, at: u32, len: u32) {
        self.edit(move |txn, t| t.remove_range(txn, at, len)).await;
    }

    pub async fn leave(&mut self) {
        self.ws.control(self.note, json!({"t": "leave"})).await;
    }

    /// Every `closed` reason seen for the note, in order.
    pub fn closed_reasons(&self) -> Vec<String> {
        self.controls
            .iter()
            .filter(|c| c["t"] == "closed")
            .map(|c| c["reason"].as_str().unwrap().to_owned())
            .collect()
    }

    pub fn saw(&self, kind: &str) -> bool {
        self.controls.iter().any(|c| c["t"] == kind)
    }
}

/// `yrs` types the tests name.
pub mod yrs_txn {
    pub use wrapt_notes::collab::wire::yrs::TransactionMut;
}

/// The awareness entry of `user` for `client`, with a fictional name.
pub fn aware(client: u64, clock: u32, user: Uuid) -> AwarenessEntry {
    AwarenessEntry {
        client,
        clock,
        json: json!({"user": {"id": user, "name": "Fictional editor"}, "cursor": 1}).to_string(),
    }
}
