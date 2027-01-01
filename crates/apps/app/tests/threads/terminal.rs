//! The terminal of an installation (`[console] managed`, ADR-0053): the server runs the console
//! gateway and passes the browsers' WebSockets on. The gateway here is the real one, started in
//! this process from the configuration and the environment its program would get; the machine is
//! the tunnel client below. Needs `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use support::realtime::{free_addr, serving};
use support::*;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{Error, Message, client::IntoClientRequest};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};
use uuid::Uuid;
use wrapt_app::local_runner::{Child, GATEWAY_TOKEN_VAR, Locator, SpawnSpec, Spawned, Spawner};
use wrapt_app::terminal::{Start, gateway::SETTING};
use wrapt_app::{AppBuilder, Overrides, ProcessRole, build_with};
use wrapt_console::LiveGateway;
use wrapt_console_api::{
    ConsoleAccess, ConsoleAccessError, SandboxRef, SandboxRunState, SandboxState, ThreadConsole,
    access::{AclVisibility, ThreadAcl, ThreadRole},
};
use wrapt_core::{Ctx, id::UserId, time::Clock};
use wrapt_testkit::TestDb;
use wrapt_tunnel_api::proto::{
    self, Chunk, ControlMsg, chunk, control_msg, tunnel_client::TunnelClient,
};
use wrapt_tunnel_api::{TunnelCa, TunnelIdentity};

const PATIENCE: Duration = Duration::from_secs(20);

// ---- The thread: Maya's TH-1, which Tom may watch ------------------------------------------------

struct Access;
#[async_trait]
impl ConsoleAccess for Access {
    async fn access(
        &self,
        _: &Ctx,
        key: &str,
        user: UserId,
    ) -> Result<Option<ThreadConsole>, ConsoleAccessError> {
        Ok(
            (key == "TH-1" && [MAYA, TOM].contains(&user)).then(|| ThreadConsole {
                thread_id: Uuid::from_u128(101),
                thread_key: key.into(),
                role: if user == MAYA {
                    ThreadRole::Owner
                } else {
                    ThreadRole::Viewer
                },
                frozen: false,
                sandbox: Some(SandboxRef {
                    sandbox_id: "th-1".into(),
                    machine_id: "machine-1".into(),
                    state: SandboxRunState::Ready,
                }),
                local: false,
                running_since: None,
            }),
        )
    }
    async fn sandbox(&self, _: &Ctx, id: &str) -> Result<Option<SandboxState>, ConsoleAccessError> {
        Ok((id == "th-1").then(|| SandboxState {
            sandbox_id: id.into(),
            thread_id: Uuid::from_u128(101),
            thread_key: "TH-1".into(),
            machine_id: Some("machine-1".into()),
            state: SandboxRunState::Ready,
            acl: ThreadAcl {
                visibility: AclVisibility::Restricted,
                principals: vec![MAYA.as_uuid(), TOM.as_uuid()],
                data_class: None,
                data_classes: Vec::new(),
            },
        }))
    }
}

// ---- The gateway: the real library instead of the program ----------------------------------------

#[derive(Default)]
struct InProcess {
    started: Mutex<Vec<SpawnSpec>>,
    current: Mutex<CancellationToken>,
    door: Arc<Door>,
}

/// The gateway's HTTP address: it lets connections through, or leaves them without an answer as a
/// program that hangs does.
#[derive(Default)]
struct Door {
    shut_for: AtomicUsize,
    answered: AtomicUsize,
}

impl Door {
    /// The next `n` connections get no answer.
    fn shut_for(&self, n: usize) {
        self.shut_for.store(n, Ordering::SeqCst);
    }

    async fn stand(self: Arc<Self>, listener: TcpListener, gateway: SocketAddr) {
        let mut unanswered = Vec::new();
        while let Ok((mut caller, _)) = listener.accept().await {
            let shut = self
                .shut_for
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
            if shut.is_ok() {
                unanswered.push(caller);
                continue;
            }
            self.answered.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                // It can have ended by now, as the program behind a real port can.
                if let Ok(mut gateway) = TcpStream::connect(gateway).await {
                    let _ = tokio::io::copy_bidirectional(&mut caller, &mut gateway).await;
                }
            });
        }
    }
}

impl InProcess {
    /// The tokens the gateways got, oldest first.
    fn tokens(&self) -> Vec<String> {
        let started = self.started.lock().unwrap();
        started.iter().map(|spec| token_of(spec).unwrap()).collect()
    }

    /// Ends the running gateway as if its process had ended by itself.
    fn end(&self) {
        self.current.lock().unwrap().cancel();
    }
}

fn token_of(spec: &SpawnSpec) -> Option<String> {
    spec.env
        .iter()
        .find(|(name, _)| name == GATEWAY_TOKEN_VAR)
        .map(|(_, token)| token.clone())
}

struct InProcessChild {
    stop: CancellationToken,
    ended: CancellationToken,
}

#[async_trait]
impl Child for InProcessChild {
    async fn wait(&mut self) -> String {
        self.ended.cancelled().await;
        "exit status: 0".into()
    }
    fn terminate(&mut self) {
        self.stop.cancel();
    }
    fn kill(&mut self) {
        self.stop.cancel();
    }
}

#[async_trait]
impl Spawner for InProcess {
    async fn spawn(&self, spec: &SpawnSpec) -> std::io::Result<Spawned> {
        self.started.lock().unwrap().push(spec.clone());
        let environment: HashMap<String, String> = spec.env.iter().cloned().collect();
        let loader = wrapt_config::Loader::new()
            .dir(&environment["WRAPT_CONFIG_DIR"])
            .environment(environment);
        let mut config = wrapt_gateway::GatewayConfig::load(&loader).unwrap().gateway;
        let (say, lines) = mpsc::unbounded_channel();
        // What the program logs at its start, and a token it would never log.
        say.send(format!(
            "listening on {} and {} with {}",
            config.public_listen,
            config.tunnel_listen,
            token_of(spec).unwrap()
        ))
        .unwrap();
        let listener = TcpListener::bind(config.public_listen).await?;
        config.public_listen.set_port(0);
        let running = wrapt_gateway::start(config, wrapt_gateway::tunnel::Timings::default())
            .await
            .map_err(std::io::Error::other)?;
        self.door.shut_for(0);
        let door = tokio::spawn(self.door.clone().stand(listener, running.public_addr));
        let (stop, ended) = (CancellationToken::new(), CancellationToken::new());
        *self.current.lock().unwrap() = stop.clone();
        tokio::spawn({
            let (stop, ended) = (stop.clone(), ended.clone());
            async move {
                stop.cancelled().await;
                running.shutdown().await;
                door.abort();
                drop(say);
                ended.cancel();
            }
        });
        Ok(Spawned {
            child: Box::new(InProcessChild { stop, ended }),
            lines,
        })
    }
}

// ---- The installation ----------------------------------------------------------------------------

struct World {
    t: TestApp,
    listen: SocketAddr,
    gateways: Arc<InProcess>,
    files: tempfile::TempDir,
    _program: tempfile::TempDir,
}

impl World {
    async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let files = tempfile::tempdir().unwrap();
        let program = tempfile::tempdir().unwrap();
        std::fs::write(program.path().join("wrapt-gateway"), "not run").unwrap();
        let listen = free_addr();
        let mut cfg = config(
            &test,
            &[
                ("WRAPT__SERVER__LISTEN", &listen.to_string()),
                ("WRAPT__SERVER__SANDBOX_LISTEN", &free_addr().to_string()),
                ("WRAPT__FILES__BACKEND", "local"),
                ("WRAPT__FILES__LOCAL__DIR", files.path().to_str().unwrap()),
                ("WRAPT__FILES__LOCAL__BLOB_LISTEN", &free_addr().to_string()),
                ("WRAPT__CONSOLE__MANAGED", "true"),
            ],
        );
        // An installation has no gateway and no previews of its own.
        cfg.console.gateway_url = None;
        cfg.console.preview_domain = None;
        let gateways = Arc::new(InProcess::default());
        // The system's clock: the gateway judges the tickets by it.
        let app = Box::pin(build_with(
            cfg,
            ProcessRole::Server,
            Overrides {
                db: Some(app_pool(&test).await),
                terminal: Some(Start {
                    locator: Locator {
                        exe_dir: Some(program.path().to_path_buf()),
                        path_env: String::new(),
                    },
                    spawner: gateways.clone(),
                    ask_every: Duration::from_millis(100),
                }),
                extra: vec![Box::new(|b: &mut AppBuilder| {
                    b.console_access(Arc::new(Access));
                })],
                ..Overrides::default()
            },
        ))
        .await
        .unwrap();
        let t = TestApp {
            test,
            app,
            clock: wrapt_testkit::manual_clock(),
        };
        let cx = Ctx::system("test", Arc::new(wrapt_core::time::SystemClock));
        t.app
            .jobs
            .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        t.app
            .platform
            .graph
            .sync_registry(t.test.db(), &cx)
            .await
            .unwrap();
        load_fixture_people(&t).await;
        Self {
            t,
            listen,
            gateways,
            files,
            _program: program,
        }
    }

    /// Serves while `check` runs, then asks the server to stop and requires a clean end. The worker
    /// runs in the same process, as in an installation: it publishes that a session ended.
    async fn serve<Fut: Future<Output = ()>>(&self, check: impl FnOnce() -> Fut) {
        serving(
            &self.t,
            self.listen,
            true,
            Duration::from_millis(100),
            |_| check(),
        )
        .await;
    }

    fn console_dir(&self) -> PathBuf {
        self.files.path().join(".console")
    }

    fn live(&self) -> Option<LiveGateway> {
        self.t
            .app
            .platform
            .terminal
            .as_ref()
            .unwrap()
            .gateway
            .live()
    }

    /// Waits for a gateway other than `before`.
    async fn gateway(&self, before: Option<LiveGateway>) -> LiveGateway {
        let found = tokio::time::timeout(PATIENCE, async {
            loop {
                match self.live() {
                    Some(live) if Some(live) != before => return live,
                    _ => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            }
        });
        found.await.expect("the gateway runs")
    }

    async fn person(&self, user: UserId) -> Person<'_> {
        let cookie = sign_in(&http_app(&self.t), user).await;
        let csrf = authenticate(&self.t, &cookie).await.csrf_token.unwrap();
        Person {
            world: self,
            cookie,
            csrf,
        }
    }

    /// Opens the WebSocket as the page does, with these headers and this ticket.
    async fn connect(
        &self,
        ticket: &str,
        headers: &[(&'static str, &str)],
    ) -> Result<Browser, Error> {
        let mut request = format!(
            "ws://{}/api/v1/terminal/console?ticket={ticket}",
            self.listen
        )
        .into_client_request()
        .unwrap();
        let all = [("sec-websocket-protocol", "harness.console.v1")];
        for (name, value) in all.iter().chain(headers) {
            request.headers_mut().insert(*name, value.parse().unwrap());
        }
        let (socket, response) = tokio_tungstenite::connect_async(request).await?;
        assert_eq!(
            response.headers()["sec-websocket-protocol"],
            "harness.console.v1"
        );
        Ok(Browser(socket))
    }

    async fn refused(&self, ticket: &str, headers: &[(&'static str, &str)]) -> u16 {
        match self.connect(ticket, headers).await {
            Err(Error::Http(response)) => {
                let body = response.body().clone().unwrap_or_default();
                let text = String::from_utf8_lossy(&body).into_owned();
                let live = self.live().unwrap();
                for secret in [live.browser.to_string(), live.tunnel.to_string()] {
                    assert!(!text.contains(&secret), "{text}");
                }
                response.status().as_u16()
            }
            Err(error) => panic!("no answer: {error}"),
            Ok(_) => panic!("it opened"),
        }
    }
}

struct Person<'w> {
    world: &'w World,
    cookie: String,
    csrf: String,
}

impl Person<'_> {
    async fn post(&self, path: &str, body: &str) -> support::Raw {
        let key = Uuid::now_v7().to_string();
        let headers = [
            ("cookie", self.cookie.as_str()),
            ("origin", APP_ORIGIN),
            ("x-csrf-token", self.csrf.as_str()),
            ("idempotency-key", key.as_str()),
            ("content-type", "application/json"),
        ];
        raw(self.world.listen, "POST", path, &headers, body).await
    }

    async fn ticket(&self) -> String {
        let answer = self.post("/api/v1/threads/TH-1/console/ticket", "{}").await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        let body: Value = serde_json::from_str(&answer.body).unwrap();
        assert_eq!(
            body["url"],
            format!(
                "{}/api/v1/terminal/console",
                APP_ORIGIN.replacen("http", "ws", 1)
            )
        );
        body["ticket"].as_str().unwrap().to_owned()
    }

    async fn open(&self) -> Browser {
        let ticket = self.ticket().await;
        let headers = [("origin", APP_ORIGIN), ("cookie", self.cookie.as_str())];
        self.world.connect(&ticket, &headers).await.unwrap()
    }
}

struct Browser(WebSocketStream<MaybeTlsStream<TcpStream>>);

impl Browser {
    /// The next message that is neither a ping nor a pong; `None` at the end.
    async fn next(&mut self) -> Option<Message> {
        let next = tokio::time::timeout(PATIENCE, async {
            loop {
                match self.0.next().await {
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
                    Some(Ok(message)) => return Some(message),
                }
            }
        });
        next.await.expect("a message or the end")
    }

    async fn frame(&mut self, kind: &str) -> Value {
        loop {
            match self.next().await {
                Some(Message::Text(text)) => {
                    let frame: Value = serde_json::from_str(&text).unwrap();
                    if frame["t"] == kind {
                        return frame;
                    }
                }
                Some(_) => {}
                None => panic!("it ended before a {kind} frame"),
            }
        }
    }

    async fn output(&mut self) -> Vec<u8> {
        loop {
            match self.next().await {
                Some(Message::Binary(bytes)) => return bytes.to_vec(),
                Some(_) => {}
                None => panic!("it ended before any output"),
            }
        }
    }

    async fn end(&mut self) {
        while self.next().await.is_some() {}
    }
}

// ---- The machine ---------------------------------------------------------------------------------

struct Machine {
    client: TunnelClient<Channel>,
    incoming: tonic::Streaming<ControlMsg>,
    _control: mpsc::Sender<ControlMsg>,
}

struct Pty {
    output: mpsc::Sender<Chunk>,
    input: tonic::Streaming<Chunk>,
}

fn stream_of<T: Send + 'static>(rx: mpsc::Receiver<T>) -> impl futures_util::Stream<Item = T> {
    futures_util::stream::unfold(rx, |mut rx| async move { Some((rx.recv().await?, rx)) })
}

impl Machine {
    /// Dials the gateway with a certificate of the installation's authority, as the runner link
    /// does for the machine.
    async fn dial(world: &World) -> Self {
        let ca = TunnelCa::load_dir(world.console_dir().join("tunnel-ca")).unwrap();
        let identity = TunnelIdentity::new("th-1", "TH-1", "machine-1").unwrap();
        let now = wrapt_core::time::SystemClock.now().as_jiff();
        let cert = ca.issue_client(&identity, now).unwrap();
        let tls = ClientTlsConfig::new()
            .domain_name("tunnel.sb.wrapt.example")
            .ca_certificate(Certificate::from_pem(ca.cert_pem()))
            .identity(Identity::from_pem(&cert.cert_pem, &cert.key_pem));
        let tunnel = world.live().unwrap().tunnel;
        let channel = Endpoint::from_shared(format!("https://{tunnel}"))
            .unwrap()
            .tls_config(tls)
            .unwrap()
            .connect()
            .await
            .unwrap();
        let mut client = TunnelClient::new(channel);
        let (control, rx) = mpsc::channel(8);
        control
            .send(ControlMsg {
                msg: Some(control_msg::Msg::Hello(proto::Hello {
                    sandbox_id: "th-1".into(),
                    thread_key: "TH-1".into(),
                    machine_id: "machine-1".into(),
                    version: "test".into(),
                    boot_id: "test".into(),
                })),
            })
            .await
            .unwrap();
        let incoming = client.control(stream_of(rx)).await.unwrap().into_inner();
        Self {
            client,
            incoming,
            _control: control,
        }
    }

    /// Takes the next terminal the gateway opens.
    async fn pty(&mut self) -> Pty {
        let id = tokio::time::timeout(PATIENCE, async {
            loop {
                let message = self.incoming.message().await.unwrap().unwrap();
                if let Some(control_msg::Msg::OpenStream(open)) = message.msg {
                    return open.stream_id;
                }
            }
        })
        .await
        .expect("a terminal is opened");
        let (output, rx) = mpsc::channel(16);
        output
            .send(Chunk {
                msg: Some(chunk::Msg::Open(proto::Open {
                    stream_id: id,
                    kind: proto::StreamKind::Pty.into(),
                    recording: None,
                })),
            })
            .await
            .unwrap();
        let input = self.client.data(stream_of(rx)).await.unwrap().into_inner();
        Pty { output, input }
    }
}

impl Pty {
    async fn print(&self, bytes: &[u8]) {
        let chunk = Chunk {
            msg: Some(chunk::Msg::Data(bytes.to_vec())),
        };
        self.output.send(chunk).await.unwrap();
    }

    async fn typed(&mut self) -> Vec<u8> {
        loop {
            let message = tokio::time::timeout(PATIENCE, self.input.message()).await;
            if let Some(chunk::Msg::Data(bytes)) = message.unwrap().unwrap().unwrap().msg {
                return bytes;
            }
        }
    }
}

// ---- The tests -----------------------------------------------------------------------------------

/// The whole way: a ticket names Wrapt's own address, what a person types reaches the machine and
/// its answer comes back, and a sign-out ends the terminal at once.
#[tokio::test]
async fn a_person_types_in_a_terminal_until_the_sign_out() {
    let w = Box::pin(World::new()).await;
    w.serve(|| async {
        w.gateway(None).await;
        let mut machine = Machine::dial(&w).await;
        let maya = w.person(MAYA).await;
        let mut terminal = maya.open().await;
        let mut pty = machine.pty().await;
        assert_eq!(terminal.frame("mode").await["readOnly"], false);
        let typed = Message::Binary(b"echo hello\r".to_vec().into());
        terminal.0.send(typed).await.unwrap();
        assert_eq!(pty.typed().await, b"echo hello\r");
        pty.print(b"hello\r\n").await;
        assert_eq!(terminal.output().await, b"hello\r\n");

        // Tom may only watch, and Maya's sign-out is nothing to him.
        let tom = w.person(TOM).await;
        let mut watching = tom.open().await;
        let tom_pty = machine.pty().await;
        assert_eq!(watching.frame("mode").await["readOnly"], true);

        let signed_out = tokio::time::Instant::now();
        let form = format!("csrf={}", maya.csrf);
        let headers = [
            ("cookie", maya.cookie.as_str()),
            ("origin", APP_ORIGIN),
            ("content-type", "application/x-www-form-urlencoded"),
        ];
        let answer = raw(w.listen, "POST", "/auth/logout", &headers, &form).await;
        assert!(answer.status < 400, "{} {}", answer.status, answer.body);
        terminal.end().await;
        // At once, and not only at the next regular check: the server's comes every 10 seconds, the
        // gateway's every 20.
        let took = signed_out.elapsed();
        assert!(took < Duration::from_secs(5), "{took:?}");
        tom_pty.print(b"still here").await;
        assert_eq!(watching.output().await, b"still here");
    })
    .await;
}

/// Each of the three keys is needed by itself: Wrapt's own page, the person's session, and a
/// ticket of that person that nobody has used.
#[tokio::test]
async fn origin_session_and_ticket_are_each_needed() {
    let w = Box::pin(World::new()).await;
    w.serve(|| async {
        w.gateway(None).await;
        let mut machine = Machine::dial(&w).await;
        let maya = w.person(MAYA).await;
        let tom = w.person(TOM).await;
        let cookie = ("cookie", maya.cookie.as_str());
        let origin = ("origin", APP_ORIGIN);

        // A foreign page, with the person's cookie and a good ticket.
        let ticket = maya.ticket().await;
        let foreign = [("origin", "https://elsewhere.example"), cookie];
        assert_eq!(w.refused(&ticket, &foreign).await, 403);
        assert_eq!(w.refused(&ticket, &[cookie]).await, 403);
        // Wrapt's page and the good ticket, without a session.
        assert_eq!(w.refused(&ticket, &[origin]).await, 401);
        // Wrapt's page and a session, without a ticket, with a made-up one and with somebody
        // else's.
        assert_eq!(w.refused("", &[origin, cookie]).await, 403);
        assert_eq!(w.refused("a.b.c", &[origin, cookie]).await, 403);
        let toms = tom.ticket().await;
        assert_eq!(w.refused(&toms, &[origin, cookie]).await, 403);
        // A ticket that names Maya, and that Wrapt never signed.
        let mut forged: Vec<&str> = ticket.split('.').collect();
        let signature = toms.rsplit('.').next().unwrap();
        forged[2] = signature;
        assert_eq!(w.refused(&forged.join("."), &[origin, cookie]).await, 401);

        // None of it used the ticket up. It opens one terminal, and no second one.
        let mut terminal = w.connect(&ticket, &[origin, cookie]).await.unwrap();
        let _pty = machine.pty().await;
        terminal.frame("mode").await;
        assert_eq!(w.refused(&ticket, &[origin, cookie]).await, 401);

        // A token of a program is no session, also with the ticket of its person.
        let pat =
            w.t.app
                .platform
                .identity
                .tokens()
                .create(
                    &Ctx::builder(
                        wrapt_core::actor::Actor::User { user_id: MAYA },
                        authenticate(&w.t, &maya.cookie).await.principal,
                        Arc::new(wrapt_core::time::SystemClock),
                    )
                    .build()
                    .unwrap(),
                    wrapt_identity::CreatePat {
                        name: "a program".into(),
                        scopes: Some(vec!["threads:write".parse().unwrap()]),
                        expires_in_days: Some(1),
                    },
                )
                .await
                .unwrap();
        let bearer = format!("Bearer {}", pat.token);
        let ticket = maya.ticket().await;
        let program = [origin, ("authorization", bearer.as_str())];
        assert_eq!(w.refused(&ticket, &program).await, 403);
    })
    .await;
}

/// A person cannot fill the server with terminals, and a closed one makes room.
#[tokio::test]
async fn a_person_has_a_limited_number_of_terminals() {
    let w = Box::pin(World::new()).await;
    w.serve(|| async {
        w.gateway(None).await;
        let _machine = Machine::dial(&w).await;
        let maya = w.person(MAYA).await;
        let ticket = maya.ticket().await;
        let gateway = w.t.app.platform.terminal.as_ref().unwrap().gateway.clone();
        let mut places = Vec::new();
        while let Ok(place) = gateway.enter(MAYA) {
            places.push(place);
        }
        assert_eq!(places.len(), 16);
        let headers = [("origin", APP_ORIGIN), ("cookie", maya.cookie.as_str())];
        assert_eq!(w.refused(&ticket, &headers).await, 429);
        let answer = maya.post("/api/v1/threads/TH-1/console/ticket", "{}").await;
        assert_eq!(answer.status, 409);
        assert!(
            answer.body.contains("too_many_terminals"),
            "{}",
            answer.body
        );

        places.pop();
        let mut terminal = w.connect(&ticket, &headers).await.unwrap();
        terminal.frame("mode").await;
        assert!(gateway.room(MAYA).is_err());
        terminal.0.close(None).await.unwrap();
        tokio::time::timeout(PATIENCE, async {
            while gateway.room(MAYA).is_err() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the closed terminal freed its place");
    })
    .await;
}

/// A program that prints without end for a page that does not read takes neither the server nor
/// another person's terminal along, and closing the page frees its place.
#[tokio::test]
async fn output_without_end_harms_nobody_else() {
    let w = Box::pin(World::new()).await;
    w.serve(|| async {
        w.gateway(None).await;
        let mut machine = Machine::dial(&w).await;
        let (maya, tom) = (w.person(MAYA).await, w.person(TOM).await);
        let mut watching = tom.open().await;
        let tom_pty = machine.pty().await;
        watching.frame("mode").await;
        let mut flooded = maya.open().await;
        let mut pty = machine.pty().await;
        flooded.frame("mode").await;
        // The gateway gives a page that falls too far behind a new terminal; that one prints too.
        let printed = Arc::new(AtomicUsize::new(0));
        let printing = tokio::spawn({
            let printed = printed.clone();
            async move {
                let chunk = Chunk {
                    msg: Some(chunk::Msg::Data(vec![b'y'; 64 * 1024])),
                };
                loop {
                    while pty.output.send(chunk.clone()).await.is_ok() {
                        printed.fetch_add(64 * 1024, Ordering::Relaxed);
                    }
                    pty = machine.pty().await;
                }
            }
        });
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let asked = tokio::time::Instant::now();
            tom_pty.print(b"still quick").await;
            assert_eq!(watching.output().await, b"still quick");
            assert!(asked.elapsed() < Duration::from_secs(2));
        }
        assert!(printed.load(Ordering::Relaxed) > 1024 * 1024);

        let gateway = w.t.app.platform.terminal.as_ref().unwrap().gateway.clone();
        drop(flooded);
        tokio::time::timeout(PATIENCE, async {
            // Every place is free again when one person can take the most one may have.
            loop {
                let places: Vec<_> = (0..16).map_while(|_| gateway.enter(MAYA).ok()).collect();
                if places.len() == 16 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the closed terminal freed its place");
        printing.abort();
    })
    .await;
}

/// The gateway ends by itself: the page is told, and its next ticket opens a terminal on the next
/// gateway. The account and the authority stay; the token is a new one and the old one is dead.
#[tokio::test]
async fn a_terminal_comes_back_after_the_gateway_ended() {
    let w = Box::pin(World::new()).await;
    let authority = || std::fs::read(w.console_dir().join("tunnel-ca/ca.key")).unwrap();
    let account = || w.t.app.platform.settings.get(&SETTING).service_account_id;
    w.serve(|| async {
        let first = w.gateway(None).await;
        let (key, made) = (authority(), account());
        assert!(made.is_some());
        let mut machine = Machine::dial(&w).await;
        let maya = w.person(MAYA).await;
        let mut terminal = maya.open().await;
        let _pty = machine.pty().await;
        terminal.frame("mode").await;

        w.gateways.end();
        assert_eq!(terminal.frame("error").await["code"], "gateway_restart");
        terminal.end().await;
        w.gateway(Some(first)).await;
        let mut machine = Machine::dial(&w).await;
        let mut again = maya.open().await;
        let pty = machine.pty().await;
        pty.print(b"back").await;
        assert_eq!(again.output().await, b"back");

        assert_eq!(authority(), key);
        assert_eq!(account(), made);
        let tokens = w.gateways.tokens();
        assert_eq!(tokens.len(), 2);
        assert_ne!(tokens[0], tokens[1]);
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM identity.service_account WHERE name = 'terminal'",
        )
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        assert_eq!(live, 1);
    })
    .await;
    // The server has stopped: the account stays, and none of its tokens works any more.
    let cx = Ctx::system("test", Arc::new(wrapt_core::time::SystemClock));
    let accounts = w.t.app.platform.identity.service_accounts();
    assert_eq!(accounts.list(&cx).await.unwrap().len(), 1);
    for token in w.gateways.tokens() {
        let credentials = wrapt_core::auth::Credentials {
            listener: wrapt_core::auth::Listener::Sandbox,
            sandbox: None,
            session: None,
            authorization: Some(wrapt_core::auth::Authorization::Bearer(token)),
            client_ip: None,
        };
        let known = w.t.app.platform.identity.resolve(&credentials).await;
        assert!(known.is_err());
    }
}

/// A gateway that hangs is not taken for one that runs: the server ends it and starts the next,
/// where the page gets its terminal again.
#[tokio::test]
async fn a_gateway_that_stops_answering_is_replaced() {
    let w = Box::pin(World::new()).await;
    w.serve(|| async {
        let first = w.gateway(None).await;
        w.gateways.door.shut_for(usize::MAX);
        w.gateway(Some(first)).await;
        assert_eq!(w.gateways.tokens().len(), 2);

        let mut machine = Machine::dial(&w).await;
        let maya = w.person(MAYA).await;
        let mut terminal = maya.open().await;
        let pty = machine.pty().await;
        pty.print(b"back").await;
        assert_eq!(terminal.output().await, b"back");
    })
    .await;
}

/// Ending a gateway ends everybody's terminals, so a slow answer or two on a busy computer, or
/// after its sleep, is no reason for it.
#[tokio::test]
async fn a_gateway_that_misses_an_answer_keeps_its_terminals() {
    let w = Box::pin(World::new()).await;
    w.serve(|| async {
        let first = w.gateway(None).await;
        let mut machine = Machine::dial(&w).await;
        let maya = w.person(MAYA).await;
        let mut terminal = maya.open().await;
        let pty = machine.pty().await;
        terminal.frame("mode").await;

        let door = &w.gateways.door;
        for missed in [1, 2] {
            let before = door.answered.load(Ordering::SeqCst);
            door.shut_for(missed);
            tokio::time::timeout(PATIENCE, async {
                while door.answered.load(Ordering::SeqCst) < before + 3 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the server asks again");
            assert!(w.live() == Some(first), "{missed} missed");
        }
        assert_eq!(w.gateways.tokens().len(), 1);
        pty.print(b"still here").await;
        assert_eq!(terminal.output().await, b"still here");
    })
    .await;
}

/// The token is in the gateway's environment only. Neither it nor the gateway's addresses are in
/// the log, in its arguments, in its configuration file or in what the server prints about itself,
/// and a person's ticket is not in the log either.
#[tokio::test]
async fn nothing_names_the_gateways_token_or_its_addresses() {
    let log = Arc::new(Mutex::new(Vec::<u8>::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer({
            let log = log.clone();
            move || LogWriter(log.clone())
        })
        .finish();
    // With a single dispatcher, tracing asks the thread that reaches a log line first, which may be
    // another test's without one, and the line then stays off everywhere. So there are two.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new());
    let _guard = tracing::subscriber::set_default(subscriber);
    let w = Box::pin(World::new()).await;
    let mut live = None;
    let mut ticket = String::new();
    w.serve(|| async {
        live = Some(w.gateway(None).await);
        let mut machine = Machine::dial(&w).await;
        let maya = w.person(MAYA).await;
        ticket = maya.ticket().await;
        let headers = [("origin", APP_ORIGIN), ("cookie", maya.cookie.as_str())];
        let mut terminal = w.connect(&ticket, &headers).await.unwrap();
        let _pty = machine.pty().await;
        terminal.frame("mode").await;
    })
    .await;
    let live = live.unwrap();
    let specs = w.gateways.started.lock().unwrap().clone();
    let token = token_of(&specs[0]).unwrap();
    assert!(specs[0].hold_stdin);
    assert_eq!(specs[0].args, ["serve", "--with-parent"]);

    let config = std::fs::read_to_string(w.console_dir().join("config/default.toml")).unwrap();
    assert!(!config.contains(&token));

    let log = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    assert!(log.contains("listening on [redacted]"), "{log}");
    assert!(!log.contains(&ticket), "the log has the ticket");
    for secret in [token, live.browser.to_string(), live.tunnel.to_string()] {
        // The client of this test's machine says where it connects to; the server has none.
        let named: Vec<&str> = log
            .lines()
            .filter(|line| line.contains(&secret) && !line.contains(" hyper_util::client::"))
            .collect();
        assert!(named.is_empty(), "the log names {secret}: {named:#?}");
        assert!(!format!("{:?}", w.t.app.platform.terminal).contains(&secret));
    }
}

struct LogWriter(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The files of the terminal are the server user's alone.
#[tokio::test]
async fn the_folder_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let w = Box::pin(World::new()).await;
    w.serve(|| async {
        w.gateway(None).await;
    })
    .await;
    let mode = |path: &str| {
        let path = w.files.path().join(path);
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    };
    for folder in [".console", ".console/tunnel-ca", ".console/config"] {
        assert_eq!(mode(folder), 0o700, "{folder}");
    }
    assert_eq!(mode(".console/tunnel-ca/ca.key"), 0o600);
}
