//! OV4g2 T2/T7 (plan 2026-12-07 D7, D8; threat T12): what a paired machine's move leaves behind.
//! A reserved pairing (`threads.runner_pairing.home_reserved_at`, `home_server`) travels in the
//! bundle, so on the restored Wrapt "Destroy server" and unpair are still refused. The end to end
//! test of the machine's own runner follows in this module too. Every wait is a bounded loop.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_runner_pairing::MachineKey;

use crate::follow::{borrowed, source_settings};
use crate::rig::Rig;
use crate::support::{MAYA, body_json, send};

/// A confirmed pairing "box-1" of the source, a live cloud server that has its profile as a
/// member, and the home reservation on the pairing. Returns the pairing, the profile and the
/// server.
async fn reserved_machine(rig: &Rig) -> (Uuid, String, Uuid) {
    let key = MachineKey::generate().unwrap();
    let pairing =
        crate::paired_home::pair(&rig.w, "box-1", &key, "127.0.0.1:9".parse().unwrap()).await;
    let admin = rig.w.t.test.admin();
    let profile: String =
        sqlx::query_scalar("SELECT profile FROM threads.runner_pairing WHERE id = $1")
            .bind(pairing)
            .fetch_one(admin)
            .await
            .unwrap();
    let server = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.cloud_server
            (id, provider, name, region, size, state, provider_ref, tag, created_at, updated_at)
         VALUES ($1, 'aws', 'home-box', 'fra1', 's-2vcpu-4gb', 'running', '400101', $2,
                 now(), now())",
    )
    .bind(server)
    .bind(format!("wrapt-server-{server}"))
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.cloud_server_member
            (server_id, profile, fingerprint, backend_identity, added_at)
         VALUES ($1, $2, 'SHA256:x', 'docker:x', now())",
    )
    .bind(server)
    .bind(&profile)
    .execute(admin)
    .await
    .unwrap();
    // What the install grant writes under the pairing's lock (D8).
    sqlx::query(
        "UPDATE threads.runner_pairing SET home_reserved_at = now(), home_server = $2
          WHERE id = $1",
    )
    .bind(pairing)
    .bind(Uuid::now_v7())
    .execute(admin)
    .await
    .unwrap();
    (pairing, profile, server)
}

#[tokio::test]
async fn a_reserved_pairing_in_the_bundle_still_refuses_destroy_and_unpair_on_the_restored_wrapt() {
    let Some(bin) = crate::mv::pg_bin() else {
        return;
    };
    let dst = crate::mv::Dst::new(&bin, &[]).await;
    let settings = source_settings();
    let mut rig = Rig::over(&bin, &borrowed(&settings), dst).await;
    let (pairing, profile, server) = reserved_machine(&rig).await;

    // The move: the bundle carries the `threads` schema, the mark with it.
    let ready = rig.ready().await;
    assert_eq!(ready["attempt"]["state"], "ready", "{ready}");
    rig.switch(true).await;
    rig.dst.restart_after_move().await;
    let admin = rig.dst.t.test.admin();
    let mark: (bool, Option<Uuid>) = sqlx::query_as(
        "SELECT home_reserved_at IS NOT NULL, home_server FROM threads.runner_pairing
          WHERE id = $1",
    )
    .bind(pairing)
    .fetch_one(admin)
    .await
    .unwrap();
    assert!(mark.0 && mark.1.is_some(), "the mark moved with the bundle");
    let sandboxes_before: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.sandbox")
        .fetch_one(admin)
        .await
        .unwrap();

    // Maya signs in at the restored Wrapt with her password (sessions do not move).
    let http = rig.dst.wire.0.lock().unwrap().clone();
    let maya = crate::fx::browser(&rig.dst.t, &http, MAYA).await;
    let call = |path: String, body: Value| {
        let request = maya.req("POST", &path, Some(body));
        let http = http.clone();
        async move {
            let response = send(&http, request, None).await;
            let status = response.status();
            (status, body_json(response).await)
        }
    };
    let refused = |status: axum::http::StatusCode, body: &Value| {
        status == 409
            && body.to_string().contains("runner_server_home")
            && body
                .to_string()
                .contains("This server runs Wrapt. Move Wrapt elsewhere first.")
    };
    for mode in ["manual"] {
        let (status, body) = call(
            format!("/api/v1/admin/runner-servers/{server}:destroy"),
            json!({"mode": mode}),
        )
        .await;
        assert!(refused(status, &body), "destroy {mode}: {status} {body}");
    }
    let (status, body) = call(format!("/api/v1/admin/runners/{profile}:unpair"), json!({})).await;
    assert!(refused(status, &body), "unpair: {status} {body}");

    // Nothing was destroyed, retired or retained.
    let state: String = sqlx::query_scalar("SELECT state FROM threads.cloud_server WHERE id = $1")
        .bind(server)
        .fetch_one(admin)
        .await
        .unwrap();
    assert_eq!(state, "running");
    let (pairing_state, retired): (String, bool) = sqlx::query_as(
        "SELECT p.state, r.retired_at IS NOT NULL
           FROM threads.runner_pairing p JOIN threads.runner_profile r ON r.name = p.profile
          WHERE p.id = $1",
    )
    .bind(pairing)
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(pairing_state, "confirmed");
    assert!(!retired, "the profile is not retired");
    let sandboxes_after: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.sandbox")
        .fetch_one(admin)
        .await
        .unwrap();
    assert_eq!(sandboxes_after, sandboxes_before, "no retained sandbox");
    let still: bool = sqlx::query_scalar(
        "SELECT home_reserved_at IS NOT NULL FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(pairing)
    .fetch_one(admin)
    .await
    .unwrap();
    assert!(still, "the mark stays");
}

// ------------------------------------------------------------------ the machine's own runner

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::http::{Request, header};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use wrapt_relocation::client::{Transport as _, WireRequest};
use wrapt_runner_link::Backoff;
use wrapt_runner_link::agent::InstallState;
use wrapt_runner_pairing::{LinkDirection, LinkInfo};
use wrapt_sandbox::cli::{CliError, Command};
use wrapt_sandbox::home::HomeEnv;
use wrapt_sandbox::home::journal::{InstallRecord, ensure_dirs, write_record};
use wrapt_sandbox::runner_agent::home::HomeTuning;
use wrapt_sandbox::runner_agent::state::{PairingFile, RunnerFile};
use wrapt_sandbox::runner_agent::{self, AgentEnd, AgentEvent, AgentSettings, AgentTuning};
use wrapt_sandbox::testing::fake_docker::{DockerCall, FakeDocker};
use wrapt_threads::runner::link::{LinkHubHandle, LinkOptions, LinkTiming};

use crate::follow::{MachineEnd, acknowledged, follow, serve_checked};
use crate::paired_driver::{DOMAIN, NoHttps, hooks, insert_row};
use crate::paired_home::{HOST, MACHINES, call, wrapt_peer};
use crate::servers::FakeProbe;
use crate::support::realtime::free_addr;
use crate::tgt::AppWire;

const SERVER_REPO: &str = "registry.example/wrapt/server";
const WEB_REPO: &str = "registry.example/wrapt/web";

/// The loopback stand-in for the new Wrapt's address: a TLS listener with a certificate no
/// public authority signed, in front of the sandbox listener the runner link is served on. The
/// URL's real address does not resolve anywhere, so a dial that does not use it fails.
struct TlsFront {
    seen: Arc<Mutex<Vec<Option<String>>>>,
    task: JoinHandle<()>,
}

impl TlsFront {
    fn start(listener: TcpListener, behind: SocketAddr) -> Self {
        use tokio_rustls::TlsAcceptor;
        use tokio_rustls::rustls::ServerConfig;
        use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
        let certified = rcgen::generate_simple_self_signed(vec![HOST.to_owned()]).unwrap();
        let chain = vec![CertificateDer::from(certified.cert.der().to_vec())];
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(
            certified.signing_key.serialize_der(),
        ));
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let log = seen.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let (acceptor, log) = (acceptor.clone(), log.clone());
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    log.lock()
                        .unwrap()
                        .push(tls.get_ref().1.server_name().map(str::to_owned));
                    let Ok(mut inner) = tokio::net::TcpStream::connect(behind).await else {
                        return;
                    };
                    let _ = tokio::io::copy_bidirectional(&mut tls, &mut inner).await;
                });
            }
        });
        Self { seen, task }
    }

    /// Waits (bounded) until a TLS client with this server name arrived.
    async fn wait_for(&self, name: &str) {
        for _ in 0..600 {
            if self
                .seen
                .lock()
                .unwrap()
                .iter()
                .any(|n| n.as_deref() == Some(name))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("nobody dialed the loopback address with the server name {name}");
    }
}

impl Drop for TlsFront {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The move routes of the new Wrapt on a loopback port, the way the machine's own Wrapt answers
/// the agent's forward (the agent forwards over plain HTTP to its local Wrapt).
async fn serve_forward(wire: AppWire) -> SocketAddr {
    let app = axum::Router::new().fallback(move |request: Request<Body>| {
        let wire = wire.clone();
        async move {
            let (parts, body) = request.into_parts();
            let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
            let headers = parts
                .headers
                .iter()
                .map(|(n, v)| {
                    (
                        n.as_str().to_owned(),
                        v.to_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect();
            let path = parts
                .uri
                .path_and_query()
                .map(|p| p.as_str().to_owned())
                .unwrap_or_default();
            let sent = wire
                .send(WireRequest {
                    method: parts.method.to_string(),
                    path,
                    headers,
                    body: bytes,
                })
                .await;
            match sent {
                Ok(answer) => {
                    let mut response = axum::response::Response::builder().status(answer.status);
                    for (name, value) in answer.headers {
                        if !name.eq_ignore_ascii_case("content-length")
                            && !name.eq_ignore_ascii_case("transfer-encoding")
                        {
                            response = response.header(name, value);
                        }
                    }
                    response.body(Body::from(answer.body)).unwrap()
                }
                Err(_) => axum::response::Response::builder()
                    .status(502)
                    .body(Body::empty())
                    .unwrap(),
            }
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

/// The real runner agent of the machine, on a fake root: its state directory, the helper's
/// directories, a fake `docker` and a fake Docker daemon for the agent itself.
struct Machine {
    _root: tempfile::TempDir,
    env: HomeEnv,
    pairing: Uuid,
    profile: String,
    token: String,
    key: MachineKey,
    docker: FakeDocker,
    link: SocketAddr,
    events: mpsc::UnboundedReceiver<AgentEvent>,
    stop: watch::Sender<bool>,
    task: JoinHandle<Result<AgentEnd, CliError>>,
}

fn write_executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn home_env(root: &Path) -> HomeEnv {
    let (state, spool, home, etc, bin) = (
        root.join("state"),
        root.join("state/home-request"),
        root.join("var/wrapt-home"),
        root.join("etc"),
        root.join("fakebin"),
    );
    for dir in [
        &state,
        &spool,
        &etc.join("wrapt"),
        &etc.join("systemd/system"),
        &bin,
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&spool, std::fs::Permissions::from_mode(0o700)).unwrap();
    ensure_dirs(&home).unwrap();
    std::fs::write(
        etc.join("os-release"),
        "NAME=\"Ubuntu\"\nID=ubuntu\nVERSION_ID=\"24.04\"\n",
    )
    .unwrap();
    std::fs::write(
        etc.join("wrapt/home.conf"),
        format!("server_image_repository={SERVER_REPO}\nweb_image_repository={WEB_REPO}\n"),
    )
    .unwrap();
    std::fs::write(etc.join("systemd/system/wrapt-home.path"), "[Path]\n").unwrap();
    std::fs::write(etc.join("systemd/system/wrapt-home.service"), "[Service]\n").unwrap();
    let header = "  sl  local_address rem_address   st tx_queue rx_queue\n";
    std::fs::write(root.join("tcp"), header).unwrap();
    std::fs::write(root.join("tcp6"), header).unwrap();
    // The capability checks only read: the image store, the Compose version, no leftovers.
    write_executable(
        &bin.join("docker"),
        "#!/bin/sh\ncase \"$*\" in\n  \"info -f {{.DriverStatus}}\") echo '[[driver-type io.containerd.snapshotter.v1]]';;\n  \"compose version --short\") echo 2.35.1;;\nesac\nexit 0\n",
    );
    write_executable(&bin.join("ufw"), "#!/bin/sh\nexit 0\n");
    HomeEnv {
        docker: bin.join("docker"),
        ufw: bin.join("ufw"),
        proc_tcp: vec![root.join("tcp"), root.join("tcp6")],
        os_release: etc.join("os-release"),
        home_conf: etc.join("wrapt/home.conf"),
        unit_path: etc.join("systemd/system/wrapt-home.path"),
        unit_service: etc.join("systemd/system/wrapt-home.service"),
        setup_token_file: etc.join("wrapt/setup-token.sha256"),
        state,
        spool,
        home,
        health_url: "http://127.0.0.1:9/".to_owned(),
        health_attempts: 1,
        health_interval: Duration::from_millis(1),
    }
}

/// `POST /api/internal/runner-pairing/v1/status` as the confirmed machine sends it: the account
/// token it gets once the administrator confirmed the fingerprint.
async fn account_token(rig: &Rig, key: &MachineKey, pairing: Uuid) -> String {
    use wrapt_core::time::Clock as _;
    let now = rig.w.t.clock.now().as_jiff().as_second();
    let status = wrapt_runner_pairing::sign_status(key, &pairing.to_string(), now);
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/internal/runner-pairing/v1/status")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&status).unwrap()))
        .unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(SocketAddr::new(
            "198.51.100.7".parse().unwrap(),
            40_000,
        )));
    let sandbox = wrapt_app::http::sandbox_app(&rig.w.t.app).unwrap();
    let response = send(&sandbox, request, None).await;
    assert_eq!(response.status(), 200);
    body_json(response).await["token"]
        .as_str()
        .expect("a confirmed machine gets its token")
        .to_owned()
}

impl Machine {
    /// Pairs the machine with the source through the real routes and starts its agent, which
    /// serves the link on a loopback port (the pairing's address from then on).
    async fn start(rig: &Rig, move_target: SocketAddr, loopback_port: u16) -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = home_env(root.path());
        let key = MachineKey::load_or_create(&env.state.join("machine_key")).unwrap();
        // What the agent's own announce will say about its (fake) Docker daemon.
        let metadata = wrapt_runner_pairing::Metadata {
            backend_identity: "docker:FAKE:DAEMON:0001".to_owned(),
            ..crate::paired_home::metadata()
        };
        let pairing = crate::paired_home::pair_with(
            &rig.w,
            "box-1",
            &key,
            "127.0.0.1:9".parse().unwrap(),
            &metadata,
        )
        .await;
        let profile: String =
            sqlx::query_scalar("SELECT profile FROM threads.runner_pairing WHERE id = $1")
                .bind(pairing)
                .fetch_one(rig.w.t.test.admin())
                .await
                .unwrap();
        let token = account_token(rig, &key, pairing).await;
        let wrapt = wrapt_peer(&rig.w).await;
        let link = LinkInfo {
            direction: LinkDirection::WraptDials,
            wrapt_key: wrapt.to_openssh(),
        };
        let pairing_file = PairingFile {
            method: "token".into(),
            core_url: String::new(),
            pairing_id: pairing.to_string(),
            joined_at: 1,
            link: Some(link.clone()),
            moved: None,
            acknowledged_at: Some(1),
        };
        let runner_file = RunnerFile {
            profile: profile.clone(),
            core_url: String::new(),
            thread_core_url: "http://127.0.0.1:1".into(),
            thread_console_addr: "127.0.0.1:1".into(),
            link: Some(link),
            moved: None,
        };
        std::fs::write(
            env.state.join("pairing.json"),
            serde_json::to_vec(&pairing_file).unwrap(),
        )
        .unwrap();
        std::fs::write(
            env.state.join("runner.json"),
            serde_json::to_vec(&runner_file).unwrap(),
        )
        .unwrap();
        std::fs::write(env.state.join("core-token"), &token).unwrap();

        let runtime = root.path().join("runtime");
        let argv: Vec<String> = [
            "wrapt-sandbox",
            "--docker-host",
            "unix:///fake-docker.sock",
            "runner",
            "run",
            "--state-dir",
            env.state.to_str().unwrap(),
            "--runtime-dir",
            runtime.to_str().unwrap(),
            "--pair-listen",
            "127.0.0.1:0",
            "--forward-ip",
            "127.0.0.1",
        ]
        .map(String::from)
        .to_vec();
        let command = Command::try_parse_from(argv).unwrap();
        let settings = AgentSettings::from_command(&command).unwrap();
        let (tx, mut events) = mpsc::unbounded_channel();
        let clock = rig.w.t.clock.clone();
        let tuning = AgentTuning {
            // The machine's clock is the source's: grants and proofs are checked against it.
            clock: Arc::new(move || {
                use wrapt_core::time::Clock as _;
                SystemTime::UNIX_EPOCH
                    + Duration::from_secs(
                        u64::try_from(clock.now().as_jiff().as_second()).unwrap_or(0),
                    )
            }),
            events: Some(tx),
            poll_initial: Duration::from_millis(20),
            poll_max: Duration::from_millis(40),
            code_refresh: Duration::from_millis(40),
            hello_interval: Duration::ZERO,
            http_timeout: Duration::from_secs(5),
            advertise: false,
            core_forward_port: 0,
            console_forward_port: 0,
            link_backoff: Backoff::with_millis(20, 100, 100_000),
            forward_retry: Duration::from_millis(40),
            home: HomeTuning {
                env: Some(env.clone()),
                move_target,
                loopback_port,
                tick: Duration::from_millis(20),
            },
            ..AgentTuning::default()
        };
        let (stop, stopped) = watch::channel(false);
        let docker = FakeDocker::default();
        let agent_docker = docker.clone();
        let task = tokio::spawn(async move {
            runner_agent::run_agent(
                &command,
                settings,
                tuning,
                move |_host| {
                    let docker = agent_docker.clone();
                    async move { Ok(docker) }
                },
                stopped,
            )
            .await
        });
        let address = tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(event) = events.recv().await {
                if let AgentEvent::LinkStarted(Some(addr)) = event {
                    return addr;
                }
            }
            panic!("the agent ended before it served the link");
        })
        .await
        .expect("the agent serves the link");
        sqlx::query("UPDATE threads.runner_pairing SET link_address = $2 WHERE id = $1")
            .bind(pairing)
            .bind(address.to_string())
            .execute(rig.w.t.test.admin())
            .await
            .unwrap();
        Self {
            _root: root,
            env,
            pairing,
            profile,
            token,
            key,
            docker,
            link: address,
            events,
            stop,
            task,
        }
    }

    /// The helper's own journal says the install is `ready`, as the real helper leaves it after
    /// its last step (there is no helper in a test).
    fn helper_says_ready(&self, grant: &str) {
        write_record(
            &self.env.home,
            &InstallRecord {
                grant: grant.to_owned(),
                op: wrapt_runner_link::agent::GrantOp::Install,
                state: InstallState::Ready,
                reason: None,
                message: None,
                accepted_at: 1,
                updated_at: 1,
                stack_started: true,
                ufw_added: false,
                removed: false,
                target: None,
                replaced_by: None,
                removal_by: None,
                taken_down_at: None,
            },
        )
        .unwrap();
    }

    /// Waits (bounded) for an event the agent reports.
    async fn event(&mut self, what: &str, want: impl Fn(&AgentEvent) -> bool) {
        tokio::time::timeout(Duration::from_secs(60), async {
            while let Some(event) = self.events.recv().await {
                tracing::info!(target: "follow_timing", ?event, "agent event");
                if want(&event) {
                    return;
                }
            }
            panic!("the agent ended before: {what}");
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for: {what}"));
    }

    async fn finish(self) {
        self.stop.send_replace(true);
        let _ = tokio::time::timeout(Duration::from_secs(30), self.task).await;
    }
}

async fn column(rig: &Rig, id: Uuid, column: &str) -> Option<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT {column}::text FROM relocation.server WHERE id = $1"
    )))
    .bind(id)
    .fetch_one(rig.w.t.test.admin())
    .await
    .unwrap()
}

/// Waits (bounded) until the machine's agent wrote the moved address into its state.
async fn wait_moved_record(machine: &Machine) -> RunnerFile {
    for _ in 0..600 {
        if let Some(runner) = std::fs::read(machine.env.state.join("runner.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<RunnerFile>(&b).ok())
            && runner.moved.is_some()
        {
            tracing::info!(target: "follow_timing", "moved saved");
            return runner;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the machine was never told that Wrapt moved");
}

/// The source's link hub, with the source's runner-facing routes served on the address the hub
/// forwards the link's `/control` stream to, so the machine's agent really serves its profile on
/// the source (the plain `start_hub` of the other tests points at a socket nobody answers).
async fn start_source_hub(rig: &Rig) -> (LinkHubHandle, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = wrapt_app::http::sandbox_app_for(&rig.w.t.app, address).unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let options = LinkOptions {
        timing: LinkTiming {
            refresh: Duration::from_millis(50),
            lock_retry: Duration::from_millis(50),
            lock_check: Duration::from_millis(50),
            backoff_millis: Some((10, 100)),
        },
        ..LinkOptions::default()
    };
    let hub = wrapt_app::modules::threads::start_link_hub(&rig.w.t.app, address, options)
        .await
        .expect("the source's link hub starts");
    (hub, server)
}

/// The machine's guest, scripted on the fake Docker daemon: each time a machine container is
/// started, a peer for its streaming exec is queued and says `hello` (the guest's daemon has booted
/// and its relay answers), so the sandbox's bring-up reaches `ready`. The task never ends by
/// itself; the test aborts it.
fn start_guest(docker: FakeDocker) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tasks: Vec<JoinHandle<()>> = Vec::new();
        let mut served = 0usize;
        loop {
            let started: Vec<String> = docker
                .calls()
                .await
                .iter()
                .filter_map(|call| match call {
                    DockerCall::StartContainer(name) if name.starts_with("harness-m-") => {
                        Some(name.clone())
                    }
                    _ => None,
                })
                .collect();
            while served < started.len() {
                let Ok(peer) = docker.exec_peer(&started[served]).await else {
                    break;
                };
                let hello = json!({"t": "hello", "boot_id": "fictional-boot", "version": "1",
                                   "driver": "none"});
                let _ = peer
                    .stdout
                    .send(Ok(format!("{hello}\n").into_bytes()))
                    .await;
                // The guest answers the control plane's shutdown request: it stopped cleanly.
                let stdout = peer.stdout.clone();
                tasks.push(tokio::spawn(async move {
                    // The peer stays whole (its exit side must not drop while the session lives).
                    let mut peer = peer;
                    let mut lines = BufReader::new(&mut peer.stdin);
                    let mut line = String::new();
                    while lines.read_line(&mut line).await.unwrap_or(0) > 0 {
                        if line.contains("\"shutdown\"") {
                            let stopped = json!({"t": "stopped", "dirty": false,
                                                 "write_back_confirmed": true});
                            let _ = stdout.send(Ok(format!("{stopped}\n").into_bytes())).await;
                        }
                        line.clear();
                    }
                }));
                served += 1;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
}

/// The lease of `profile`: its owner, its epoch and when it was last renewed (milliseconds).
async fn lease_row(pool: &sqlx::PgPool, profile: &str) -> Option<(String, i64, i64)> {
    sqlx::query_as(
        "SELECT owner_id, epoch, (extract(epoch FROM renewed_at) * 1000)::bigint
           FROM threads.runner_lease WHERE profile = $1",
    )
    .bind(profile)
    .fetch_optional(pool)
    .await
    .unwrap()
}

/// The thread's sandbox row: the thread's status, the sandbox's desired and observed state.
async fn sandbox_row(pool: &sqlx::PgPool) -> Option<(String, String, String)> {
    sqlx::query_as(
        "SELECT t.status, s.desired_state, s.state FROM threads.thread t
           JOIN threads.sandbox s ON s.thread_id = t.id",
    )
    .fetch_optional(pool)
    .await
    .unwrap()
}

/// The names of the workspace volumes a Docker daemon was asked to create.
fn workspace_volumes(calls: &[DockerCall]) -> Vec<String> {
    calls
        .iter()
        .filter_map(|call| match call {
            DockerCall::CreateVolume { name, labels }
                if labels.get("harness.kind").map(String::as_str) == Some("workspace") =>
            {
                Some(name.clone())
            }
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_promoted_machines_own_runner_dials_the_new_wrapt_on_loopback_and_its_thread_resumes_there()
 {
    let Some(bin) = crate::mv::pg_bin() else {
        return;
    };
    // With `RUST_LOG` set, the agent's and the Wrapt's tracing goes to stderr (for `--no-capture`).
    if std::env::var_os("RUST_LOG").is_some() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_ansi(false)
            .with_writer(std::io::stderr)
            .try_init();
    }
    // The new Wrapt: a server that accepts runner links, named by the machine's own domain, which
    // reaches nothing. Its runner link is served on `sandbox`; the only address the domain can be
    // reached on is the TLS front on loopback, whose port is the URL's port.
    let sandbox = free_addr();
    let listen = free_addr();
    let front_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = front_listener.local_addr().unwrap().port();
    let public = format!("https://{HOST}:{port}");
    let mut target: Vec<(String, String)> = crate::follow::runner_settings(&public);
    for (k, v) in &mut target {
        if k == "WRAPT__SERVER__SANDBOX_LISTEN" {
            *v = sandbox.to_string();
        }
    }
    target.push(("WRAPT__SERVER__LISTEN".to_owned(), listen.to_string()));
    target.push(("WRAPT__IDENTITY__PUBLIC_ORIGIN".to_owned(), public.clone()));
    target.push(("WRAPT__HTTP__APP_ORIGIN".to_owned(), public.clone()));
    let dst = crate::mv::Dst::new(&bin, &crate::follow::borrowed(&target)).await;
    let code = dst.code.clone();
    let probe = Arc::new(FakeProbe::default());
    let https = Arc::new(NoHttps::default());
    let pairs = crate::paired_home::settings(true);
    let mut rig = Rig::hooked(&bin, &borrowed(&pairs), dst, |h| {
        let seams = hooks(&probe, &https);
        h.transports = seams.transports;
        h.servers = seams.servers;
    })
    .await;
    // The source runs on real time too: the agent's control client signs `Wrapt-Runner-Proof` with
    // the real clock (a 300 s window), and the machine's own clock is the source's. Sessions made
    // at the old fixed time are expired, so the user signs in again.
    {
        use wrapt_core::time::Clock as _;
        let behind = wrapt_core::time::SystemClock
            .now()
            .as_jiff()
            .duration_since(rig.w.t.clock.now().as_jiff());
        rig.w.t.clock.advance(behind);
    }
    rig.w.maya = rig.maya_again().await;

    // The machine: its real agent, paired and confirmed, serving the link; its move forward
    // reaches the new Wrapt's move routes; its home directories hold what a machine has.
    let forward = serve_forward(rig.dst.wire.clone()).await;
    let front = TlsFront::start(front_listener, sandbox);
    let mut machine = Machine::start(&rig, forward, port).await;
    let (source_hub, source_server) = start_source_hub(&rig).await;
    let guest = start_guest(machine.docker.clone());
    // A second paired runner, as in OV4g: a machine end Wrapt dials.
    let wrapt = wrapt_peer(&rig.w).await;
    let other_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other_address = other_listener.local_addr().unwrap();
    let other = crate::follow::pair(&rig, "laptop-2", Some(other_address)).await;
    let other_end = MachineEnd::serve(other_listener, &other, wrapt.clone());
    for profile in [&machine.profile, &other.profile] {
        let (status, enabled) = rig
            .post(
                &format!("/api/v1/admin/runners/{profile}:enable"),
                Some(json!({"acknowledge": true})),
            )
            .await;
        assert_eq!(status, 200, "{enabled}");
    }
    // A seat held by Maya, and a thread on the machine's runner (a fictional credential).
    let (status, bucket) = rig
        .post(
            "/api/v1/threads/pool/buckets",
            Some(json!({"label": "claude-seat-maya", "provider": "anthropic",
                        "sharing": "personal", "holder_id": MAYA.to_string(),
                        "plan": "Claude Max"})),
        )
        .await;
    assert_eq!(status, 201, "{bucket}");
    let (status, set) = rig
        .post(
            &format!(
                "/api/v1/threads/pool/buckets/{}/credential",
                bucket["id"].as_str().unwrap()
            ),
            Some(json!({"credential_type": "claude_oauth_token",
                        "secret": "sk-ant-oat01-fictional-secret-HOME0001"})),
        )
        .await;
    assert_eq!(status, 200, "{set}");
    let (status, thread) = rig
        .post(
            "/api/v1/threads",
            Some(json!({"goal": "Fix the build", "project": "default",
                        "runner": machine.profile})),
        )
        .await;
    assert_eq!(status, 201, "{thread}");
    let key = thread["key"].as_str().unwrap().to_owned();

    // The machine answers the picker's question through its real agent.
    let mut listed = Value::Null;
    for _ in 0..400 {
        let (_, list) = call(&rig.w, &rig.w.maya, "GET", MACHINES, None).await;
        listed = list
            .as_array()
            .and_then(|l| l.iter().find(|m| m["pairing"] == json!(machine.pairing)))
            .cloned()
            .unwrap_or(Value::Null);
        if listed["available"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(listed["available"], true, "{listed}");

    // (1) The agent serves its profile on the source: the lease names its control plane `O`.
    let mut served = None;
    for _ in 0..400 {
        served = lease_row(rig.w.t.test.admin(), &machine.profile).await;
        if served.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (owner, epoch, _) = served.expect("the agent never served its profile on the source");
    assert!(
        owner.starts_with("cp-"),
        "a control plane's owner id: {owner}"
    );

    // (2) The thread runs on the source: its sandbox reaches readiness on the machine's (fake)
    // Docker daemon, and the sandbox reports `ready`.
    let mut row = None;
    for _ in 0..600 {
        row = sandbox_row(rig.w.t.test.admin()).await;
        if row.as_ref().is_some_and(|r| r.2 == "ready") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let calls_on_source = machine.docker.calls().await;
    let row = row.unwrap_or_default();
    assert_eq!(row.2, "ready", "{row:?} {calls_on_source:?}");
    // The thread is active (the scripted guest says `hello` but starts no agent, so the thread
    // itself stays `provisioning`: only the sandbox's readiness is reachable here).
    assert_eq!(row.0, "provisioning", "{row:?}");
    assert_eq!(row.1, "running", "{row:?}");
    let workspaces = workspace_volumes(&calls_on_source);
    assert_eq!(workspaces.len(), 1, "one workspace volume: {workspaces:?}");
    let workspace = workspaces[0].clone();

    // The driver: a real grant, accepted by the real agent; the helper's journal says `ready`.
    let row = insert_row(&rig.w, machine.pairing, &code).await;
    probe.up(DOMAIN);
    let platform = &rig.w.t.app.platform;
    let mut state = String::new();
    for _ in 0..800 {
        platform.paired_driver_tick().await.unwrap();
        state = column(&rig, row, "state").await.unwrap();
        if state == "connected" {
            break;
        }
        assert_ne!(state, "failed", "{:?}", column(&rig, row, "error").await);
        if state == "installing"
            && let Some(grant) = column(&rig, row, "grant_id").await
            && machine
                .env
                .state
                .join("home/installs")
                .join(format!("{grant}.json"))
                .exists()
        {
            machine.helper_says_ready(&grant);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(state, "connected", "{:?}", column(&rig, row, "error").await);

    // The machine's pairing is Wrapt's home: the reservation travels with the bundle.
    sqlx::query("UPDATE threads.runner_pairing SET home_reserved_at = now() WHERE id = $1")
        .bind(machine.pairing)
        .execute(rig.w.t.test.admin())
        .await
        .unwrap();
    // The move: the bundle travels over the link and the agent's forward.
    let (status, body) = rig.post("/api/v1/admin/move:start", None).await;
    assert_eq!(status, 200, "{body}");
    let view = rig.until(&["ready", "failed"]).await;
    assert_eq!(view["attempt"]["state"], "ready", "{view}");
    // (3) The freeze suspended the thread and waited for its runner: by the time the attempt is
    // ready the agent has stopped the container and reported it, so nothing is waited for here
    // (a poll interval of the control plane is not a gate the test may depend on).
    let stopped = machine
        .docker
        .calls()
        .await
        .iter()
        .position(|c| matches!(c, DockerCall::StopContainer { .. }))
        .expect("the freeze did not wait for the agent to stop the suspended thread's container");
    let suspended = sandbox_row(rig.w.t.test.admin()).await.unwrap_or_default();
    assert_eq!(
        suspended,
        (
            "suspended".to_owned(),
            "suspended".to_owned(),
            "suspended_hot".to_owned()
        ),
        "the source's sandbox settled before the bundle was taken"
    );
    rig.switch(true).await;
    assert!(
        https.asked.lock().unwrap().is_empty(),
        "the bundle travelled only over the link: {:?}",
        https.asked.lock().unwrap()
    );
    // The old Wrapt's runner routes stay up only until the machine acknowledged `moved` (below);
    // then the source's hub and server stop, as a moved server's closed link does, and the agent
    // follows although its old control plane has reports it can no longer deliver (OV4g5 D5).
    let stop = rig.start_moved_tasks_following(follow());

    // Both runners are told, each acknowledges; the machine's agent keeps the new address.
    let notice = other_end.wait_told().await;
    assert_eq!(notice.to, public);
    let runner = wait_moved_record(&machine).await;
    assert_eq!(runner.core_url, public);
    for id in [machine.pairing, other.id] {
        for _ in 0..200 {
            if acknowledged(&rig, id).await.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            acknowledged(&rig, id).await.as_deref(),
            Some(public.as_str())
        );
    }

    // The moved server's closed link: nothing of the old Wrapt answers any more.
    source_hub.stop().await;
    source_server.abort();

    // (4) The machine saved `moved` and acknowledged it. Everything the machine's Docker daemon is
    // asked from here on belongs to the new Wrapt's work; the stop came before.
    let boundary = machine.docker.calls().await.len();
    assert!(
        stopped < boundary,
        "the stop {stopped} came before {boundary}"
    );

    // The new Wrapt starts and serves.
    rig.dst.restart_after_move().await;
    // The agent signs its requests with the machine's real clock (a fixed `SystemClock` call in
    // the control client), so the new Wrapt's test clock is brought to the real time.
    {
        use wrapt_core::time::Clock as _;
        let behind = wrapt_core::time::SystemClock
            .now()
            .as_jiff()
            .duration_since(rig.dst.t.clock.now().as_jiff());
        rig.dst.t.clock.advance(behind);
    }
    // The new Wrapt's clock stands still from here: a lease renewed there is stamped with it.
    let restarted_ms = {
        use wrapt_core::time::Clock as _;
        rig.dst.t.clock.now().as_jiff().as_millisecond()
    };
    for role in ["harness_fx_widgets", "harness_fx_gadgets"] {
        for statement in [
            format!("GRANT USAGE ON SCHEMA jobs TO {role}"),
            format!("GRANT SELECT, INSERT ON jobs.job TO {role}"),
            format!(
                "GRANT INSERT ON jobs.workflow_run, jobs.workflow_step, jobs.workflow_signal TO {role}"
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .execute(rig.dst.t.test.admin())
                .await
                .unwrap();
        }
    }
    let app = &rig.dst.t.app;
    let http = rig.dst.wire.0.lock().unwrap().clone();
    let session = app
        .platform
        .identity
        .start_session(wrapt_identity::StartSession::new(
            MAYA,
            wrapt_identity::SignInMethod::Password,
        ))
        .await
        .unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = crate::support::authenticate(&rig.dst.t, &cookie)
        .await
        .csrf_token
        .unwrap();
    let resume = |key: &str| {
        Request::builder()
            .method("POST")
            .uri(format!("/api/v1/threads/{key}:resume"))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, &public)
            .header("x-csrf-token", &csrf)
            .header("idempotency-key", Uuid::now_v7().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap()
    };
    let machine_ref = &mut machine;
    Box::pin(serve_checked(app, listen, || async {
        let hub = wrapt_app::modules::threads::start_link_hub(
            app,
            sandbox,
            wrapt_threads::runner::link::LinkOptions::default(),
        )
        .await
        .expect("the new Wrapt's link hub starts");
        // (a) The machine_ref's runner dials the Wrapt it hosts through the loopback address: the
        // TLS server name is the Wrapt's domain, and its link comes up.
        front.wait_for(HOST).await;
        machine_ref
            .event("the link service of the new direction", |e| {
                matches!(e, AgentEvent::LinkStarted(None))
            })
            .await;
        machine_ref
            .event("the link to the new Wrapt", |e| {
                matches!(e, AgentEvent::LinkUp)
            })
            .await;
        // (5) The agent serves its profile on the new Wrapt as the same control plane: the lease
        // that travelled in the bundle names `O` with epoch `E`, and was renewed there.
        let mut lease = None;
        for _ in 0..400 {
            lease = lease_row(rig.dst.t.test.admin(), &machine_ref.profile).await;
            if lease.as_ref().is_some_and(|l| l.2 >= restarted_ms) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let lease = lease.expect("the lease travelled in the bundle");
        assert!(
            lease.2 >= restarted_ms,
            "the lease was not renewed on the new Wrapt (the agent's control plane was refused \
             with runner_owned): the lease is {lease:?}, the agent's owner was {owner} at \
             epoch {epoch}, the new Wrapt restarted at {restarted_ms}"
        );
        assert_eq!(
            (lease.0.as_str(), lease.1),
            (owner.as_str(), epoch),
            "{lease:?}"
        );
        // (b) The owner resumes the suspended thread on the new Wrapt.
        let response = crate::support::send(&http, resume(&key), None).await;
        let resumed = response.status();
        let body = body_json(response).await;
        assert!(resumed.is_success(), "{resumed} {body}");
        // (6) The thread resumes on the machine's own daemon: after the boundary its container
        // starts on the same workspace volume as on the source, and the sandbox reports ready.
        let mut state = None;
        let mut after: Vec<DockerCall> = Vec::new();
        for _ in 0..300 {
            after = machine_ref.docker.calls().await.split_off(boundary);
            state = sandbox_row(rig.dst.t.test.admin()).await;
            let started = after
                .iter()
                .any(|c| matches!(c, DockerCall::StartContainer(n) if n.starts_with("harness-m-")));
            if started && state.as_ref().is_some_and(|s| s.2 == "ready") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let state = state.unwrap_or_default();
        assert_eq!(state.2, "ready", "{state:?} {after:?}");
        assert_eq!(state.1, "running", "{state:?}");
        assert_eq!(state.0, "resuming", "{state:?}");
        assert!(
            workspace_volumes(&after).is_empty(),
            "no new workspace volume after the follow: {after:?}"
        );
        let mounted = after.iter().any(|c| match c {
            DockerCall::CreateContainer(spec) => spec.mounts.iter().any(|m| m.volume == workspace),
            _ => false,
        });
        assert!(
            mounted,
            "a container on the source's workspace {workspace}: {after:?}"
        );
        // What the arrived page's `this_machine` reads: only the machine's pairing carries the
        // reservation on the new Wrapt (the page itself needs a received-move record, which this
        // rig does not write).
        let reserved: Vec<(String, bool)> = sqlx::query_as(
            "SELECT profile, home_reserved_at IS NOT NULL FROM threads.runner_pairing
              ORDER BY profile",
        )
        .fetch_all(rig.dst.t.test.admin())
        .await
        .unwrap();
        for (profile, is_home) in &reserved {
            assert_eq!(*is_home, *profile == machine_ref.profile, "{reserved:?}");
        }
        hub.stop().await;
    }))
    .await;
    stop.cancel();
    guest.abort();
    drop(front);
    machine.finish().await;
    drop(other_end);
}
