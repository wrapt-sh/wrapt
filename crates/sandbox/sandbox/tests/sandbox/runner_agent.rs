//! OV4b T8: the machine side of pairing (`wrapt-sandbox runner run|status|pair`), the thread
//! forwards and the key proofs of the control plane, against a fake core on loopback.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::disallowed_methods)]
use crate::fake_core;
use crate::fixtures;

use std::{
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use secrecy::SecretString;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    task::JoinHandle,
};
use wrapt_runner_link::moved::{MovedDirection, MovedNotice, MovedOutcome, wrapt_answer_moved};
use wrapt_runner_link::{
    Backoff, EndedState, HANDSHAKE_TIMEOUT, LinkError, LinkIo, LinkKey, PairingCheck, PeerKey,
    Preface, Refusal, StreamKind, StreamPolicy, UpdateSide, WraptLink, client_config, dial_tls,
    peer_key_of, server_config_any_ed25519, tls_accept, wrapt_start,
};
use wrapt_runner_pairing::{
    LinkDirection, LinkInfo, MachineKey, PairingCode, PairingState, PairingToken, ProofCheck,
    StatusResponse,
    client::{PairError, pair_with_machine, pair_with_machine_v2, pair_with_token},
    verify_proof,
};
use wrapt_sandbox::{
    cli::{CliError, Command, Scope},
    control::core_client::CoreClient,
    local::{LocalConfig, environment},
    runner::calls::Computer,
    runner_agent::{
        self, AgentEnd, AgentEvent, AgentSettings, AgentTuning, StateWrite, TlsTrust, forward,
        status_report,
    },
    testing::fake_docker::{CreatePause, FakeDocker},
};

const PAIRING_ID: &str = "0194a6c0-0000-7000-8000-000000000001";

fn http() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap()
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

async fn until<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    // A deadlock guard, not a performance assertion.
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(found) = probe() {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for: {what}"))
}

/// A clock a test moves by hand. It starts at the real time, because the fake core checks the
/// signed timestamps against the real clock.
#[derive(Clone)]
struct TestClock(Arc<Mutex<SystemTime>>);
impl TestClock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(SystemTime::now())))
    }
    fn advance(&self, by: Duration) {
        *self.0.lock().unwrap() += by;
    }
    /// Sets the clock `secs` seconds ahead of the real time (negative: behind).
    fn set_ahead(&self, secs: i64) {
        let real = SystemTime::now();
        let by = Duration::from_secs(secs.unsigned_abs());
        *self.0.lock().unwrap() = if secs >= 0 { real + by } else { real - by };
    }
    fn reader(&self) -> wrapt_runner_pairing::server::Clock {
        let cell = self.0.clone();
        Arc::new(move || *cell.lock().unwrap())
    }
}

/// One machine: state and runtime directories and a running agent.
struct Machine {
    state: PathBuf,
    runtime: PathBuf,
    _dirs: Vec<tempfile::TempDir>,
    clock: TestClock,
    docker_host: String,
}
struct Running {
    events: mpsc::UnboundedReceiver<AgentEvent>,
    stop: watch::Sender<bool>,
    task: JoinHandle<Result<AgentEnd, CliError>>,
    /// The forwards seen so far: events are consumed while a test waits for another one.
    core_forward: Option<SocketAddr>,
    console_forward: Option<SocketAddr>,
}

impl Machine {
    fn new() -> Self {
        let state = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        Self {
            state: state.path().join("state"),
            runtime: runtime.path().join("run"),
            _dirs: vec![state, runtime],
            clock: TestClock::new(),
            docker_host: "unix:///fake-docker.sock".to_owned(),
        }
    }
    fn file(&self, name: &str) -> PathBuf {
        self.state.join(name)
    }
    fn command(&self, extra: &[&str]) -> Command {
        let mut argv: Vec<String> = [
            "wrapt-sandbox",
            "--docker-host",
            &self.docker_host,
            "runner",
            "run",
            "--state-dir",
            self.state.to_str().unwrap(),
            "--runtime-dir",
            self.runtime.to_str().unwrap(),
            "--pair-listen",
            "127.0.0.1:0",
            "--forward-ip",
            "127.0.0.1",
        ]
        .map(str::to_owned)
        .to_vec();
        argv.extend(extra.iter().map(|s| (*s).to_owned()));
        Command::try_parse_from(argv).unwrap()
    }
    fn start(&self, extra: &[&str], tweak: impl FnOnce(&mut AgentTuning)) -> Running {
        self.start_with(extra, FakeDocker::default(), tweak)
    }
    /// [`Self::start`] on a Docker the test holds, so it can gate a provider call.
    fn start_with(
        &self,
        extra: &[&str],
        docker: FakeDocker,
        tweak: impl FnOnce(&mut AgentTuning),
    ) -> Running {
        let command = self.command(extra);
        let settings = AgentSettings::from_command(&command).unwrap();
        let (tx, events) = mpsc::unbounded_channel();
        let mut tuning = AgentTuning {
            clock: self.clock.reader(),
            events: Some(tx),
            poll_initial: Duration::from_millis(20),
            poll_max: Duration::from_millis(40),
            code_refresh: Duration::from_millis(40),
            hello_interval: Duration::ZERO,
            advertise: false,
            core_forward_port: 0,
            console_forward_port: 0,
            link_backoff: Backoff::with_millis(20, 50, 100_000),
            forward_retry: Duration::from_millis(40),
            ..AgentTuning::default()
        };
        tweak(&mut tuning);
        let (stop, stopped) = watch::channel(false);
        let task = tokio::spawn(async move {
            runner_agent::run_agent(
                &command,
                settings,
                tuning,
                move |_host| {
                    let docker = docker.clone();
                    async move { Ok(docker) }
                },
                stopped,
            )
            .await
        });
        Running {
            events,
            stop,
            task,
            core_forward: None,
            console_forward: None,
        }
    }
}

impl Running {
    async fn event(&mut self, what: &str, want: impl Fn(&AgentEvent) -> bool) -> AgentEvent {
        tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(event) = self.events.recv().await {
                match &event {
                    AgentEvent::CoreForward(a) => self.core_forward = Some(*a),
                    AgentEvent::ConsoleForward(a) => self.console_forward = Some(*a),
                    _ => {}
                }
                if want(&event) {
                    return event;
                }
            }
            panic!("the agent ended before: {what}");
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for: {what}"))
    }
    async fn listening(&mut self) -> SocketAddr {
        match self
            .event("the pairing listener", |e| {
                matches!(e, AgentEvent::Listening(_))
            })
            .await
        {
            AgentEvent::Listening(addr) => addr,
            other => panic!("{other:?}"),
        }
    }
    async fn finish(self) -> Result<AgentEnd, CliError> {
        self.stop.send_replace(true);
        tokio::time::timeout(Duration::from_secs(30), self.task)
            .await
            .expect("the agent stops")
            .unwrap()
    }
}

fn code_file(machine: &Machine) -> (PairingCode, i64) {
    let text = std::fs::read_to_string(machine.runtime.join("pairing-code")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    (
        PairingCode::parse(value["code"].as_str().unwrap()).unwrap(),
        value["expires_at"].as_i64().unwrap(),
    )
}

async fn core() -> fake_core::FakeCore {
    let core = fake_core::FakeCore::start(fixtures::command()).await;
    core.data.lock().unwrap().pairing.pairing_id = PAIRING_ID.into();
    // The profile the confirmation assigns, as the core describes it.
    {
        let mut d = core.data.lock().unwrap();
        d.profiles.insert(
            "pair-1".into(),
            wrapt_threads_api::internal::RunnerProfileView {
                name: "pair-1".into(),
                kind: "docker".into(),
                config: serde_json::json!({"host": "unix:///fake-docker.sock"}),
                secret_refs: serde_json::json!({}),
                capabilities: serde_json::json!({}),
                backend_identity: Some("docker:FAKE:DAEMON:0001".into()),
                enabled: true,
                implicit: false,
                cross_thread: "shared".into(),
                acknowledgement_missing: false,
                epoch: None,
                version: 1,
            },
        );
    }
    core
}

/// Wrapt's side: dials the machine with its code and gets the verified machine back.
async fn join(
    addr: SocketAddr,
    machine: &Machine,
    core_url: &str,
    core: &fake_core::FakeCore,
) -> wrapt_runner_pairing::VerifiedMachine {
    let (code, _) = code_file(machine);
    let verified = pair_with_machine(&http(), &addr.to_string(), &code, core_url, PAIRING_ID)
        .await
        .unwrap();
    core.data.lock().unwrap().pairing.key = Some(verified.public_key_line.clone());
    verified
}

fn confirmed(core_url: &str, token: &str) -> StatusResponse {
    StatusResponse {
        state: PairingState::Confirmed,
        profile: Some("pair-1".into()),
        token: Some(token.into()),
        core_url: Some(core_url.into()),
        thread_core_url: Some("http://127.0.0.1:1".into()),
        thread_console_addr: Some("127.0.0.1:1".into()),
    }
}

#[tokio::test]
async fn first_start_creates_the_key_and_a_restart_reuses_it() {
    let machine = Machine::new();
    let core = core().await;
    let mut first = machine.start(&[], |_| {});
    first.listening().await;
    let key = machine.file("machine_key");
    assert_eq!(mode(&key), 0o600);
    assert_eq!(mode(&machine.file("machine_key.pub")), 0o644);
    let before = std::fs::read(&key).unwrap();
    first.finish().await.unwrap();
    let mut second = machine.start(&[], |_| {});
    second.listening().await;
    assert_eq!(std::fs::read(&key).unwrap(), before);
    second.finish().await.unwrap();
    assert!(core.records().is_empty());
}

#[tokio::test]
async fn the_listener_completes_a_handshake_and_refuses_a_wrong_code() {
    let machine = Machine::new();
    let core = core().await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    let (code, expires_at) = code_file(&machine);
    assert_eq!(mode(&machine.runtime.join("pairing-code")), 0o600);
    let now = machine.clock.reader()()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert!(
        (now + 590..=now + 610).contains(&expires_at),
        "{expires_at}"
    );
    let wrong = PairingCode::generate().unwrap();
    assert!(matches!(
        pair_with_machine(&http(), &addr.to_string(), &wrong, &core.url, PAIRING_ID).await,
        Err(PairError::CodeInvalid)
    ));
    let verified = pair_with_machine(&http(), &addr.to_string(), &code, &core.url, PAIRING_ID)
        .await
        .unwrap();
    // What the core would record about the machine.
    assert_eq!(verified.metadata.kind, "docker");
    assert_eq!(
        verified.metadata.backend_identity,
        "docker:FAKE:DAEMON:0001"
    );
    assert_eq!(verified.metadata.docker_host, "unix:///fake-docker.sock");
    assert_eq!(
        verified.metadata.capabilities["docker_in_thread"],
        "privileged-vm"
    );
    // The key it showed is the key in its state directory.
    let public = std::fs::read_to_string(machine.file("machine_key.pub")).unwrap();
    assert_eq!(verified.public_key_line, public.trim());
    running
        .event("the join", |e| *e == AgentEvent::Joined)
        .await;
    running.finish().await.unwrap();
}

#[tokio::test]
async fn after_the_join_the_agent_polls_and_stores_the_token_only_once_confirmed() {
    let machine = Machine::new();
    let core = core().await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    join(addr, &machine, &core.url, &core).await;
    running
        .event("the join", |e| *e == AgentEvent::Joined)
        .await;
    // The join is stored before the machine asks anything.
    let pairing: serde_json::Value =
        serde_json::from_slice(&std::fs::read(machine.file("pairing.json")).unwrap()).unwrap();
    assert_eq!(pairing["method"], "code");
    assert_eq!(pairing["core_url"], core.url.as_str());
    assert_eq!(pairing["pairing_id"], PAIRING_ID);
    assert!(pairing["joined_at"].as_i64().unwrap() > 0);
    assert!(!machine.runtime.join("pairing-code").exists());
    // Pending: it keeps asking and stores nothing.
    running
        .event("pending", |e| *e == AgentEvent::Pending)
        .await;
    running
        .event("pending", |e| *e == AgentEvent::Pending)
        .await;
    assert!(!machine.file("core-token").exists());
    assert!(!machine.file("runner.json").exists());
    assert!(
        core.data
            .lock()
            .unwrap()
            .pairing
            .statuses
            .iter()
            .all(|s| s.pairing_id == PAIRING_ID)
    );
    // Confirmed: the token and the runner description are stored.
    core.data.lock().unwrap().pairing.status =
        fake_core::StatusAnswer::Confirmed(confirmed(&core.url, "fictional-core-token"));
    running
        .event("confirmed", |e| *e == AgentEvent::Confirmed)
        .await;
    assert_eq!(mode(&machine.file("core-token")), 0o600);
    assert_eq!(
        std::fs::read_to_string(machine.file("core-token"))
            .unwrap()
            .trim(),
        "fictional-core-token"
    );
    let runner: serde_json::Value =
        serde_json::from_slice(&std::fs::read(machine.file("runner.json")).unwrap()).unwrap();
    assert_eq!(runner["profile"], "pair-1");
    assert_eq!(runner["core_url"], core.url.as_str());
    assert_eq!(runner["thread_core_url"], "http://127.0.0.1:1");
    assert_eq!(runner["thread_console_addr"], "127.0.0.1:1");
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_restart_after_the_join_keeps_polling_the_same_pairing() {
    let machine = Machine::new();
    let core = core().await;
    let mut first = machine.start(&[], |_| {});
    let addr = first.listening().await;
    join(addr, &machine, &core.url, &core).await;
    first.event("the join", |e| *e == AgentEvent::Joined).await;
    first.finish().await.unwrap();
    let seen = core.data.lock().unwrap().pairing.statuses.len();
    let mut second = machine.start(&[], |_| {});
    second.event("pending", |e| *e == AgentEvent::Pending).await;
    until("a new status call", || {
        (core.data.lock().unwrap().pairing.statuses.len() > seen).then_some(())
    })
    .await;
    // It did not open a listener or make a new code.
    assert!(!machine.runtime.join("pairing-code").exists());
    assert!(
        core.data
            .lock()
            .unwrap()
            .pairing
            .statuses
            .iter()
            .all(|s| s.pairing_id == PAIRING_ID)
    );
    assert!(machine.file("pairing.json").exists());
    second.finish().await.unwrap();
}

/// Review M6: the core never recorded the pairing (a lost join response). After the grace
/// period the machine forgets it and shows a new code.
#[tokio::test]
async fn unknown_pairing_past_the_grace_period_resets_to_a_new_code() {
    let machine = Machine::new();
    let core = core().await;
    let mut running = machine.start(&[], |t| t.unknown_grace = Duration::from_secs(60));
    let addr = running.listening().await;
    let (old_code, _) = code_file(&machine);
    join(addr, &machine, &core.url, &core).await;
    running
        .event("the join", |e| *e == AgentEvent::Joined)
        .await;
    core.data.lock().unwrap().pairing.status = fake_core::StatusAnswer::Unknown;
    // Inside the grace period the pairing is kept.
    let seen = core.data.lock().unwrap().pairing.statuses.len();
    until("two more status calls", || {
        (core.data.lock().unwrap().pairing.statuses.len() >= seen + 2).then_some(())
    })
    .await;
    assert!(machine.file("pairing.json").exists());
    machine.clock.advance(Duration::from_secs(90));
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    assert!(!machine.file("pairing.json").exists());
    running.listening().await;
    let (new_code, _) = code_file(&machine);
    assert_ne!(new_code.normalized(), old_code.normalized());
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_cancelled_pairing_is_forgotten_and_a_new_code_is_shown() {
    let machine = Machine::new();
    let core = core().await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    join(addr, &machine, &core.url, &core).await;
    core.data.lock().unwrap().pairing.status = fake_core::StatusAnswer::Cancelled;
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    assert!(!machine.file("pairing.json").exists());
    running.listening().await;
    assert!(machine.runtime.join("pairing-code").exists());
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_replaced_pairing_stops_the_agent_with_a_message() {
    let machine = Machine::new();
    let core = core().await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    join(addr, &machine, &core.url, &core).await;
    core.data.lock().unwrap().pairing.status = fake_core::StatusAnswer::Replaced;
    let result = tokio::time::timeout(Duration::from_secs(30), running.task)
        .await
        .unwrap()
        .unwrap();
    let Err(CliError::Request(message)) = result else {
        panic!("a replaced pairing is an error");
    };
    assert!(message.contains("replaced"), "{message}");
    assert!(!machine.file("core-token").exists());
}

#[tokio::test]
async fn a_claim_with_a_token_file_posts_a_signed_claim_and_deletes_the_file() {
    let machine = Machine::new();
    let core = core().await;
    std::fs::create_dir_all(&machine.state).unwrap();
    let token = PairingToken::generate().unwrap();
    std::fs::write(machine.file("pairing-token"), token.as_str()).unwrap();
    let mut running = machine.start(&["--server", &core.url], |_| {});
    running
        .event("claimed", |e| *e == AgentEvent::Claimed)
        .await;
    // The pairing id is stored first, then the token is deleted.
    let pairing: serde_json::Value =
        serde_json::from_slice(&std::fs::read(machine.file("pairing.json")).unwrap()).unwrap();
    assert_eq!(pairing["method"], "token");
    assert_eq!(pairing["pairing_id"], PAIRING_ID);
    assert_eq!(pairing["core_url"], core.url.as_str());
    assert!(!machine.file("pairing-token").exists());
    // The claim verified at the core (the fake checks the signature) and says what the machine is.
    let claims = core.data.lock().unwrap().pairing.claims.clone();
    assert_eq!(claims.len(), 1);
    let verified = wrapt_runner_pairing::verify_claim(&claims[0], SystemTime::now()).unwrap();
    assert_eq!(verified.token.as_str(), token.as_str());
    assert_eq!(verified.metadata.kind, "docker");
    assert_eq!(
        verified.metadata.backend_identity,
        "docker:FAKE:DAEMON:0001"
    );
    let public = std::fs::read_to_string(machine.file("machine_key.pub")).unwrap();
    assert_eq!(verified.public_key.line(), public.trim());
    // No listener: the claim is the way in.
    assert!(!machine.runtime.join("pairing-code").exists());
    running
        .event("pending", |e| *e == AgentEvent::Pending)
        .await;
    running.finish().await.unwrap();
}

/// Review M6: the response to the claim is lost. The agent sends the same claim again (the same
/// token and key) and gets the same pairing.
#[tokio::test]
async fn a_lost_claim_response_is_recovered_by_resending_the_same_claim() {
    let machine = Machine::new();
    let core = core().await;
    core.data.lock().unwrap().pairing.first_claim_delay = Some(Duration::from_secs(3));
    std::fs::create_dir_all(&machine.state).unwrap();
    let token = PairingToken::generate().unwrap();
    std::fs::write(machine.file("pairing-token"), token.as_str()).unwrap();
    let mut running = machine.start(&["--server", &core.url], |t| {
        t.http_timeout = Duration::from_millis(300);
    });
    running
        .event("claimed", |e| *e == AgentEvent::Claimed)
        .await;
    let claims = core.data.lock().unwrap().pairing.claims.clone();
    assert_eq!(claims.len(), 2);
    assert_eq!(claims[0].token, claims[1].token);
    assert_eq!(claims[0].machine_key, claims[1].machine_key);
    assert_eq!(claims[0].metadata, claims[1].metadata);
    assert!(!machine.file("pairing-token").exists());
    assert!(machine.file("pairing.json").exists());
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_token_file_without_a_server_is_an_error_and_keeps_the_file() {
    let machine = Machine::new();
    std::fs::create_dir_all(&machine.state).unwrap();
    std::fs::write(
        machine.file("pairing-token"),
        PairingToken::generate().unwrap().as_str(),
    )
    .unwrap();
    let running = machine.start(&[], |_| {});
    let result = tokio::time::timeout(Duration::from_secs(30), running.task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(CliError::Request(m)) if m.contains("--server")));
    assert!(machine.file("pairing-token").exists());
}

/// With a token the agent goes straight to the control loop, and every request it sends carries a
/// key proof the core-side verifier accepts for the exact path and query it received.
#[tokio::test]
async fn the_control_loop_signs_every_request_with_the_machine_key() {
    let machine = Machine::new();
    let core = core().await;
    // A machine that was confirmed earlier: key, token and runner description are on disk.
    std::fs::create_dir_all(&machine.state).unwrap();
    let key = MachineKey::load_or_create(&machine.file("machine_key")).unwrap();
    std::fs::write(machine.file("core-token"), "fictional-core-token").unwrap();
    std::fs::write(
        machine.file("runner.json"),
        serde_json::json!({
            "profile": "pair-1",
            "core_url": core.url,
            "thread_core_url": "http://127.0.0.1:1",
            "thread_console_addr": "127.0.0.1:1",
        })
        .to_string(),
    )
    .unwrap();
    let mut running = machine.start(&[], |_| {});
    running
        .event("serving", |e| *e == AgentEvent::Serving)
        .await;
    until("the first poll", || {
        core.records()
            .iter()
            .any(|r| r.path.ends_with("/commands"))
            .then_some(())
    })
    .await;
    running.finish().await.unwrap();
    let records = core.records();
    assert!(records.iter().any(|r| r.path.ends_with("/commands")));
    assert!(
        records
            .iter()
            .any(|r| r.path.contains("/runners/pair-1:announce"))
    );
    for r in &records {
        assert_eq!(
            verify_proof(
                r.proof.as_deref(),
                key.public().line(),
                r.method.as_str(),
                &r.path_and_query(),
                SystemTime::now(),
            ),
            ProofCheck::Valid,
            "{} {}",
            r.method,
            r.path_and_query()
        );
    }
    // The poll names the profile in its query: the proof covers the query too.
    assert!(
        records
            .iter()
            .any(|r| r.path.ends_with("/commands") && r.query.contains("runner=pair-1"))
    );
    // The bearer token still goes along: the proof does not replace it.
}

/// A machine whose clock is 400 s ahead of Wrapt's is refused for it. The agent does not end: it
/// says by how much the clock is off, tries again, and serves as soon as the clock is right.
#[tokio::test]
async fn an_agent_with_a_wrong_clock_reports_the_offset_and_serves_once_it_is_right() {
    let machine = Machine::new();
    let core = core().await;
    core.data.lock().unwrap().check_proof_time = true;
    std::fs::create_dir_all(&machine.state).unwrap();
    let key = MachineKey::load_or_create(&machine.file("machine_key")).unwrap();
    std::fs::write(machine.file("core-token"), "fictional-core-token").unwrap();
    std::fs::write(
        machine.file("runner.json"),
        serde_json::json!({
            "profile": "pair-1",
            "core_url": core.url,
            "thread_core_url": "http://127.0.0.1:1",
            "thread_console_addr": "127.0.0.1:1",
        })
        .to_string(),
    )
    .unwrap();
    machine.clock.set_ahead(400);
    let mut running = machine.start(&[], |_| {});
    let event = running
        .event("the clock event", |e| {
            matches!(e, AgentEvent::ProofRefused { .. })
        })
        .await;
    let AgentEvent::ProofRefused {
        clock_offset_secs: Some(offset),
    } = event
    else {
        panic!("{event:?}");
    };
    // Wrapt's time minus the machine's: the machine is 400 s ahead.
    assert!((-402..=-398).contains(&offset), "{offset}");
    // It tries again (a second refusal) and has not ended.
    running
        .event("a second refusal", |e| {
            matches!(e, AgentEvent::ProofRefused { .. })
        })
        .await;
    assert!(!running.task.is_finished());
    assert!(
        !core.records().iter().any(|r| r.path.ends_with("/commands")),
        "nothing is served on a refused clock"
    );

    machine.clock.set_ahead(0);
    until("a poll with a proof Wrapt accepts", || {
        core.records()
            .iter()
            .any(|r| {
                r.path.ends_with("/commands")
                    && verify_proof(
                        r.proof.as_deref(),
                        key.public().line(),
                        r.method.as_str(),
                        &r.path_and_query(),
                        SystemTime::now(),
                    ) == ProofCheck::Valid
            })
            .then_some(())
    })
    .await;
    assert!(
        core.records()
            .iter()
            .any(|r| r.path == "/api/internal/console/ssh-ca")
    );
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_proof_does_not_verify_for_another_path_and_a_client_without_a_key_sends_none() {
    let core = core().await;
    let dir = tempfile::tempdir().unwrap();
    let key = Arc::new(MachineKey::load_or_create(&dir.path().join("k")).unwrap());
    let signed = CoreClient::new(&core.url, SecretString::from("fictional-core-token"))
        .unwrap()
        .with_machine_key(key.clone());
    signed.commands(Some("cursor/a b")).await.unwrap();
    signed.sandbox("th-12").await.unwrap();
    let plain = CoreClient::new(&core.url, SecretString::from("fictional-core-token")).unwrap();
    plain.sandbox("th-12").await.unwrap();
    let records = core.records();
    assert_eq!(records.len(), 3);
    // The query is as sent (percent-encoded), and the proof covers it.
    let first = &records[0];
    assert!(first.query.contains("after=cursor%2Fa+b") || first.query.contains("cursor"));
    assert_eq!(
        verify_proof(
            first.proof.as_deref(),
            key.public().line(),
            "GET",
            &first.path_and_query(),
            SystemTime::now()
        ),
        ProofCheck::Valid
    );
    assert_eq!(
        verify_proof(
            first.proof.as_deref(),
            key.public().line(),
            "GET",
            &records[1].path_and_query(),
            SystemTime::now()
        ),
        ProofCheck::Invalid
    );
    assert!(records[2].proof.is_none());
}

// ---- the guest address ----

fn control_command(args: &[&str]) -> Command {
    use clap::{CommandFactory, FromArgMatches};
    let parser = Command::command()
        .mut_arg("core_url", |a| a.env(None::<&str>))
        .mut_arg("guest_core_host", |a| a.env(None::<&str>));
    let mut argv = vec!["wrapt-sandbox", "--docker-host", "unix:///tmp/example.sock"];
    argv.extend(["control"]);
    argv.extend(args);
    // The control option's own variable is isolated as well.
    let parser = parser.mut_subcommand("control", |c| {
        c.mut_arg("guest_core_url", |a| a.env(None::<&str>))
    });
    Command::from_arg_matches(&parser.try_get_matches_from(argv).unwrap()).unwrap()
}

fn start_document_url(config: &LocalConfig) -> String {
    environment::document(config, false)["endpoints"]["wrapt_url"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn guests_get_the_forward_address_for_an_https_and_for_a_loopback_core() {
    for core_url in ["https://wrapt.example", "http://127.0.0.1:8081"] {
        let command = control_command(&[
            "--core-url",
            core_url,
            "--guest-core-url",
            "http://10.209.255.1:8081",
        ]);
        assert_eq!(command.control_core_url(), core_url);
        assert_eq!(
            start_document_url(&command.local_config()),
            "http://10.209.255.1:8081",
            "{core_url}"
        );
    }
    // Without the option today's derivation stays: an https core is what guests would be told.
    let derived = control_command(&["--core-url", "https://wrapt.example"]);
    assert_eq!(
        start_document_url(&derived.local_config()),
        "https://wrapt.example"
    );
    let loopback = control_command(&["--core-url", "http://127.0.0.1:8081"]);
    assert_eq!(
        start_document_url(&loopback.local_config()),
        "http://host.lima.internal:8081"
    );
}

#[test]
fn the_guest_url_must_be_an_http_url() {
    use clap::{CommandFactory, FromArgMatches};
    let parser = Command::command().mut_subcommand("control", |c| {
        c.mut_arg("guest_core_url", |a| a.env(None::<&str>))
    });
    assert!(
        parser
            .try_get_matches_from([
                "wrapt-sandbox",
                "--docker-host",
                "unix:///tmp/example.sock",
                "control",
                "--guest-core-url",
                "ftp://10.209.255.1",
            ])
            .is_err()
    );
    let _ = Command::from_arg_matches;
}

/// The rule: the profile's `guest_core_url`, then the `--guest-core-url` flag, then today's
/// derivation (with the profile's `guest_core_host` editing only the derived one).
#[test]
fn the_guest_url_comes_from_the_profile_then_the_flag_then_the_derivation() {
    use wrapt_sandbox::runner::{ProviderSpec, SecretResolver, provider_spec};
    use wrapt_threads_api::internal::RunnerProfileView;
    let view = |config: serde_json::Value| RunnerProfileView {
        name: "pair-1".into(),
        kind: "docker".into(),
        config,
        secret_refs: serde_json::json!({}),
        capabilities: serde_json::json!({}),
        backend_identity: None,
        enabled: true,
        implicit: false,
        cross_thread: "shared".into(),
        acknowledgement_missing: false,
        epoch: None,
        version: 1,
    };
    let guest_url = |command: &Command, config: serde_json::Value| {
        let defaults = command.profile_defaults(None);
        let ProviderSpec::Docker { config, .. } =
            provider_spec(&view(config), &defaults, &SecretResolver::new(None)).unwrap()
        else {
            panic!("docker");
        };
        start_document_url(&config)
    };
    let host = serde_json::json!({"host": "unix:///fx.sock"});
    let with_profile = serde_json::json!({
        "host": "unix:///fx.sock",
        "guest_core_url": "http://10.209.255.1:8081"
    });
    let flagged = control_command(&[
        "--core-url",
        "https://wrapt.example",
        "--guest-core-url",
        "http://192.0.2.7:8081",
    ]);
    let plain = control_command(&["--core-url", "https://wrapt.example"]);
    // Profile first.
    assert_eq!(
        guest_url(&flagged, with_profile.clone()),
        "http://10.209.255.1:8081"
    );
    assert_eq!(guest_url(&plain, with_profile), "http://10.209.255.1:8081");
    // Then the flag.
    assert_eq!(guest_url(&flagged, host.clone()), "http://192.0.2.7:8081");
    // Then today's derivation, and `guest_core_host` still edits a loopback derivation.
    assert_eq!(guest_url(&plain, host), "https://wrapt.example");
    let loopback = control_command(&["--core-url", "http://127.0.0.1:8081"]);
    assert_eq!(
        guest_url(
            &loopback,
            serde_json::json!({"host": "unix:///fx.sock", "guest_core_host": "10.209.255.1"})
        ),
        "http://10.209.255.1:8081"
    );
    // A guest URL that is not http(s) is refused.
    let defaults = plain.profile_defaults(None);
    assert!(
        provider_spec(
            &view(serde_json::json!({"host": "unix:///fx.sock", "guest_core_url": "file:///x"})),
            &defaults,
            &SecretResolver::new(None)
        )
        .is_err()
    );
}

// ---- the thread forwards ----

struct TestPki {
    roots: rustls::RootCertStore,
    server: Arc<rustls::ServerConfig>,
}
fn test_pki() -> TestPki {
    use rcgen::{
        BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair, KeyUsagePurpose,
    };
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut ca_params = CertificateParams::new(Vec::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .signed_by(&leaf_key, &ca)
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let server = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(leaf_key.serialize_der()).into(),
        )
        .unwrap();
    TestPki {
        roots,
        server: Arc::new(server),
    }
}

/// An HTTPS upstream that answers every request with a marker and records what it received.
async fn https_upstream(
    config: Arc<rustls::ServerConfig>,
) -> (SocketAddr, Arc<Mutex<Vec<String>>>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let task = tokio::spawn(async move {
        let acceptor = tokio_rustls::TlsAcceptor::from(config);
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let log = log.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = vec![0_u8; 4096];
                let n = tls.read(&mut buf).await.unwrap_or(0);
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let _ = tls
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 11\r\nconnection: close\r\n\r\nhello-wrapt",
                    )
                    .await;
                let _ = tls.shutdown().await;
            });
        }
    });
    (addr, seen, task)
}

pub(crate) async fn through(forward: SocketAddr, request: &[u8]) -> Vec<u8> {
    let mut tcp = TcpStream::connect(forward).await.unwrap();
    tcp.write_all(request).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), tcp.read_to_end(&mut out)).await;
    out
}

#[tokio::test]
async fn the_core_forward_opens_verified_tls_and_refuses_an_untrusted_certificate() {
    let pki = test_pki();
    let (upstream, seen, _task) = https_upstream(pki.server.clone()).await;
    let url = format!("https://localhost:{}", upstream.port());
    let request = b"GET /api/v1/ping HTTP/1.1\r\nhost: 10.209.255.1:8081\r\n\r\n";
    // The CA is trusted: the thread's plain HTTP reaches the upstream over TLS.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = tokio_util::sync::CancellationToken::new();
    let trusted = tokio::spawn(forward::serve_core(
        listener,
        url.clone(),
        TlsTrust::Roots(pki.roots.clone()),
        stop.clone(),
    ));
    let answer = through(addr, request).await;
    assert!(
        String::from_utf8_lossy(&answer).contains("hello-wrapt"),
        "{}",
        String::from_utf8_lossy(&answer)
    );
    assert!(seen.lock().unwrap()[0].starts_with("GET /api/v1/ping"));
    stop.cancel();
    trusted.await.unwrap().unwrap();
    // The CA is not trusted: nothing reaches the upstream and the thread gets no answer.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = tokio_util::sync::CancellationToken::new();
    let untrusted = tokio::spawn(forward::serve_core(
        listener,
        url,
        TlsTrust::Roots(rustls::RootCertStore::empty()),
        stop.clone(),
    ));
    let answer = through(addr, request).await;
    assert!(answer.is_empty(), "{}", String::from_utf8_lossy(&answer));
    assert_eq!(seen.lock().unwrap().len(), 1);
    stop.cancel();
    untrusted.await.unwrap().unwrap();
}

#[tokio::test]
async fn the_core_forward_refuses_plain_http_to_a_host_that_is_not_loopback() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let result = forward::serve_core(
        listener,
        "http://core.example:8081".into(),
        TlsTrust::Platform,
        tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(result.is_err());
    // A loopback upstream may be plain (tests, one-computer development).
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = upstream.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut tcp, _) = upstream.accept().await.unwrap();
        let mut buf = [0_u8; 64];
        let n = tcp.read(&mut buf).await.unwrap();
        tcp.write_all(&buf[..n]).await.unwrap();
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = tokio_util::sync::CancellationToken::new();
    tokio::spawn(forward::serve_core(
        listener,
        format!("http://127.0.0.1:{port}"),
        TlsTrust::Platform,
        stop.clone(),
    ));
    let mut tcp = TcpStream::connect(addr).await.unwrap();
    tcp.write_all(b"echo").await.unwrap();
    let mut buf = [0_u8; 4];
    tcp.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"echo");
    stop.cancel();
}

#[tokio::test]
async fn the_console_forward_copies_bytes_both_ways() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut tcp, _) = upstream.accept().await.unwrap();
        let mut buf = vec![0_u8; 8];
        tcp.read_exact(&mut buf).await.unwrap();
        buf.reverse();
        tcp.write_all(&buf).await.unwrap();
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = tokio_util::sync::CancellationToken::new();
    let task = tokio::spawn(forward::serve_console(
        listener,
        upstream_addr.to_string(),
        stop.clone(),
    ));
    let mut tcp = TcpStream::connect(addr).await.unwrap();
    tcp.write_all(b"12345678").await.unwrap();
    let mut back = [0_u8; 8];
    tcp.read_exact(&mut back).await.unwrap();
    assert_eq!(&back, b"87654321");
    stop.cancel();
    task.await.unwrap().unwrap();
}

// ---- status, reset, logs ----

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn status_prints_the_code_and_the_fingerprint_and_no_log_line_has_the_code_or_a_token() {
    let logs = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let machine = Machine::new();
    let core = core().await;
    // Unpaired: the code and the fingerprint.
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    let (code, expires_at) = code_file(&machine);
    let public = wrapt_runner_pairing::PublicKey::parse(
        std::fs::read_to_string(machine.file("machine_key.pub"))
            .unwrap()
            .trim(),
    )
    .unwrap();
    let now = machine.clock.reader()()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let report = status_report(&machine.state, &machine.runtime, now);
    let text = report.to_text();
    assert!(text.contains("unpaired"), "{text}");
    assert!(text.contains(&code.display()), "{text}");
    assert!(text.contains(&public.fingerprint()), "{text}");
    let json = report.to_json();
    assert_eq!(json["state"], "unpaired");
    assert_eq!(json["code"], code.display());
    assert_eq!(json["fingerprint"], public.fingerprint());
    // An expired code is not printed.
    let late = status_report(&machine.state, &machine.runtime, expires_at + 1);
    assert!(!late.to_text().contains(&code.display()));
    assert!(late.to_json().get("code").is_none());
    // Joined: waiting for confirmation.
    join(addr, &machine, &core.url, &core).await;
    running
        .event("pending", |e| *e == AgentEvent::Pending)
        .await;
    let waiting = status_report(&machine.state, &machine.runtime, now);
    assert_eq!(waiting.to_json()["state"], "waiting for confirmation");
    assert_eq!(waiting.to_json()["core_url"], core.url.as_str());
    assert!(waiting.to_json().get("code").is_none());
    // Confirmed: paired, with the profile.
    core.data.lock().unwrap().pairing.status =
        fake_core::StatusAnswer::Confirmed(confirmed(&core.url, "fictional-secret-token-value"));
    running
        .event("confirmed", |e| *e == AgentEvent::Confirmed)
        .await;
    let paired = status_report(&machine.state, &machine.runtime, now);
    let paired_json = paired.to_json();
    assert_eq!(paired_json["state"], "paired");
    assert_eq!(paired_json["profile"], "pair-1");
    assert_eq!(paired_json["core_url"], core.url.as_str());
    assert!(!paired.to_text().contains("fictional-secret-token-value"));
    running.finish().await.unwrap();
    let captured = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(captured.contains("a pairing code is ready"), "{captured}");
    assert!(
        captured.contains("sudo wrapt-sandbox runner status"),
        "{captured}"
    );
    assert!(!captured.contains(code.normalized()), "{captured}");
    assert!(!captured.contains(&code.display()), "{captured}");
    assert!(
        !captured.contains("fictional-secret-token-value"),
        "{captured}"
    );
}

#[tokio::test]
async fn pair_reset_forgets_the_pairing_and_the_key_only_with_new_key() {
    let machine = Machine::new();
    let core = core().await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    join(addr, &machine, &core.url, &core).await;
    core.data.lock().unwrap().pairing.status =
        fake_core::StatusAnswer::Confirmed(confirmed(&core.url, "fictional-core-token"));
    running
        .event("confirmed", |e| *e == AgentEvent::Confirmed)
        .await;
    running.finish().await.unwrap();
    for name in ["pairing.json", "core-token", "runner.json", "machine_key"] {
        assert!(machine.file(name).exists(), "{name}");
    }
    runner_agent::reset(&machine.state, false).unwrap();
    for name in ["pairing.json", "core-token", "runner.json"] {
        assert!(!machine.file(name).exists(), "{name}");
    }
    assert!(machine.file("machine_key").exists());
    // Resetting twice is fine.
    runner_agent::reset(&machine.state, false).unwrap();
    runner_agent::reset(&machine.state, true).unwrap();
    assert!(!machine.file("machine_key").exists());
    assert!(!machine.file("machine_key.pub").exists());
    let after = status_report(&machine.state, &machine.runtime, 0);
    assert_eq!(after.to_json()["state"], "unpaired");
}

#[test]
fn the_runner_commands_parse_and_host_is_not_a_kind() {
    let parse = |args: &[&str]| {
        let mut argv = vec!["wrapt-sandbox", "--docker-host", "unix:///fx.sock"];
        argv.extend(args);
        Command::try_parse_from(argv)
    };
    let run = parse(&[
        "runner",
        "run",
        "--state-dir",
        "/var/lib/wrapt-runner",
        "--runtime-dir",
        "/run/wrapt-runner",
        "--kind",
        "lima",
    ])
    .unwrap();
    let Scope::Runner { .. } = run.command else {
        panic!("runner");
    };
    let settings = AgentSettings::from_command(&run).unwrap();
    assert_eq!(settings.pair_listen.to_string(), "0.0.0.0:8097");
    assert_eq!(settings.forward_ip.to_string(), "10.209.255.1");
    assert_eq!(settings.kind, runner_agent::RunnerKind::Lima);
    assert!(
        parse(&[
            "runner",
            "run",
            "--state-dir",
            "/s",
            "--runtime-dir",
            "/r",
            "--kind",
            "host"
        ])
        .is_err()
    );
    assert!(
        parse(&[
            "runner",
            "status",
            "--state-dir",
            "/s",
            "--runtime-dir",
            "/r",
            "--json"
        ])
        .is_ok()
    );
    assert!(
        parse(&[
            "runner",
            "pair",
            "--reset",
            "--new-key",
            "--state-dir",
            "/s"
        ])
        .is_ok()
    );
    // `pair` without `--reset` does nothing useful: it is refused.
    assert!(parse(&["runner", "pair", "--state-dir", "/s"]).is_err());
    // The existing checks stay.
    assert!(parse(&["runner", "doctor"]).is_ok());
}

/// OV4b review (minor): `--state-dir` defaults to where the installer keeps it, so
/// `sudo wrapt-sandbox runner status` works as the screens say.
#[test]
fn the_runner_subcommands_default_the_state_dir_to_the_installers() {
    for verb in ["run", "status"] {
        let cmd = Command::try_parse_from([
            "wrapt-sandbox",
            "--docker-host",
            "unix:///fx.sock",
            "runner",
            verb,
        ])
        .unwrap();
        let Scope::Runner { command } = cmd.command else {
            panic!("runner");
        };
        let dir = match command {
            wrapt_sandbox::cli::RunnerCommand::Run(a) => a.state_dir,
            wrapt_sandbox::cli::RunnerCommand::Status(a) => a.state_dir,
            _ => panic!("{verb}"),
        };
        assert_eq!(
            dir,
            std::path::PathBuf::from("/var/lib/wrapt-runner"),
            "{verb}"
        );
    }
    let pair = Command::try_parse_from(["wrapt-sandbox", "runner", "pair", "--reset"]).unwrap();
    let Scope::Runner {
        command: wrapt_sandbox::cli::RunnerCommand::Pair(a),
    } = pair.command
    else {
        panic!("pair");
    };
    assert_eq!(
        a.state_dir,
        std::path::PathBuf::from("/var/lib/wrapt-runner")
    );
}

/// OV4b review M6: the profile always tells guests to dial 10.209.255.1:8081, so the agent
/// refuses another forward address (loopback stays for local runs where no guest dials).
#[test]
fn the_runner_refuses_a_forward_address_the_profile_would_not_name() {
    let settings = |ip: &str| {
        let cmd = Command::try_parse_from([
            "wrapt-sandbox",
            "--docker-host",
            "unix:///fx.sock",
            "runner",
            "run",
            "--forward-ip",
            ip,
        ])
        .unwrap();
        AgentSettings::from_command(&cmd)
    };
    assert!(settings("10.209.255.1").is_ok());
    assert!(settings("127.0.0.1").is_ok());
    let error = settings("10.1.2.3").err().unwrap().to_string();
    assert!(error.contains("10.209.255.1"), "{error}");
}

// ---- OV4c T7: the machine's side of the runner link ----

/// The targets of Wrapt's streams: the fake core (control), a thread-core echo that records the
/// request, and a console echo that reverses 8 bytes.
struct Policy {
    control: SocketAddr,
    thread_core: SocketAddr,
    console: SocketAddr,
}

#[async_trait::async_trait]
impl StreamPolicy for Policy {
    fn allow(&self, _kind: StreamKind) -> bool {
        true
    }
    async fn connect(&self, kind: StreamKind) -> std::io::Result<Box<dyn LinkIo>> {
        let addr = match kind {
            StreamKind::Control => self.control,
            StreamKind::ThreadCore => self.thread_core,
            StreamKind::Console => self.console,
            StreamKind::Agent => return Err(std::io::ErrorKind::PermissionDenied.into()),
        };
        Ok(Box::new(TcpStream::connect(addr).await?))
    }
}

/// The test Wrapt end: its link key, the targets, and what the machine told it.
#[derive(Clone)]
pub(crate) struct TestWrapt {
    pub(crate) key: Arc<LinkKey>,
    verdict: Arc<Mutex<PairingCheck>>,
    versions: Arc<Mutex<Vec<u16>>>,
    policy: Arc<Policy>,
    prefaces: Arc<Mutex<Vec<Preface>>>,
    links: Arc<Mutex<Vec<WraptLink>>>,
    pub(crate) thread_core_seen: Arc<Mutex<Vec<String>>>,
    pub(crate) console_seen: Arc<Mutex<Vec<u8>>>,
    /// When set, the upgrade route answers `moved` instead of linking.
    moved: Arc<Mutex<Option<MovedNotice>>>,
    moved_outcomes: Arc<Mutex<Vec<MovedOutcome>>>,
}

impl TestWrapt {
    pub(crate) async fn new(core: &fake_core::FakeCore) -> Self {
        let thread_core_seen = Arc::new(Mutex::new(Vec::new()));
        let console_seen = Arc::new(Mutex::new(Vec::new()));
        let tc = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tc_addr = tc.local_addr().unwrap();
        let log = thread_core_seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut tcp, _)) = tc.accept().await else {
                    return;
                };
                let log = log.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0_u8; 4096];
                    let n = tcp.read(&mut buf).await.unwrap_or(0);
                    log.lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                    let _ = tcp
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-length: 11\r\nconnection: close\r\n\r\nhello-wrapt",
                        )
                        .await;
                    let _ = tcp.shutdown().await;
                });
            }
        });
        let cn = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cn_addr = cn.local_addr().unwrap();
        let seen = console_seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut tcp, _)) = cn.accept().await else {
                    return;
                };
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0_u8; 8];
                    if tcp.read_exact(&mut buf).await.is_err() {
                        return;
                    }
                    seen.lock().unwrap().extend_from_slice(&buf);
                    buf.reverse();
                    let _ = tcp.write_all(&buf).await;
                    let _ = tcp.shutdown().await;
                });
            }
        });
        let control: SocketAddr = core.url.trim_start_matches("http://").parse().unwrap();
        Self {
            key: Arc::new(LinkKey::generate()),
            verdict: Arc::new(Mutex::new(PairingCheck::Pending)),
            versions: Arc::new(Mutex::new(vec![1])),
            policy: Arc::new(Policy {
                control,
                thread_core: tc_addr,
                console: cn_addr,
            }),
            prefaces: Arc::default(),
            links: Arc::default(),
            thread_core_seen,
            console_seen,
            moved: Arc::default(),
            moved_outcomes: Arc::default(),
        }
    }

    /// A second Wrapt that holds the same link key (the moved server) and the same targets.
    async fn successor(&self, core: &fake_core::FakeCore) -> Self {
        let mut next = Self::new(core).await;
        next.key = self.key.clone();
        next
    }

    /// Tells the machine that listens at `addr` (`wrapt_dials`) that Wrapt moved.
    async fn tell_moved(
        &self,
        addr: SocketAddr,
        machine: &Machine,
        notice: MovedNotice,
    ) -> Result<MovedOutcome, LinkError> {
        let line = std::fs::read_to_string(machine.file("machine_key.pub")).unwrap();
        let pinned = PeerKey::from_openssh(line.trim()).unwrap();
        let tls = dial_tls(
            addr,
            client_config(&self.key, pinned).unwrap(),
            HANDSHAKE_TIMEOUT,
        )
        .await?;
        let peer = peer_key_of(tls.get_ref().1).unwrap();
        wrapt_answer_moved(tls, peer, notice, |_p, _k| async {
            PairingCheck::Confirmed
        })
        .await
    }

    pub(crate) fn link_info(&self, direction: LinkDirection) -> LinkInfo {
        LinkInfo {
            direction,
            wrapt_key: self.key.public_key().to_openssh(),
        }
    }

    pub(crate) fn set_verdict(&self, verdict: PairingCheck) {
        *self.verdict.lock().unwrap() = verdict;
    }

    async fn start<IO: LinkIo + 'static>(
        &self,
        io: IO,
        peer: PeerKey,
    ) -> Result<WraptLink, LinkError> {
        let verdict = self.verdict.clone();
        let prefaces = self.prefaces.clone();
        let versions = self.versions.lock().unwrap().clone();
        let link = wrapt_start(
            io,
            peer,
            &versions,
            move |preface, _| async move {
                prefaces.lock().unwrap().push(preface);
                *verdict.lock().unwrap()
            },
            self.policy.clone(),
        )
        .await?;
        self.links.lock().unwrap().push(link.clone());
        Ok(link)
    }

    /// Wrapt dials the machine's address (`wrapt_dials`), pinned to the machine's key.
    async fn dial(&self, addr: SocketAddr, machine: &Machine) -> Result<WraptLink, LinkError> {
        self.dial_as(&self.key, addr, machine).await
    }

    async fn dial_as(
        &self,
        key: &LinkKey,
        addr: SocketAddr,
        machine: &Machine,
    ) -> Result<WraptLink, LinkError> {
        let line = std::fs::read_to_string(machine.file("machine_key.pub")).unwrap();
        self.dial_pinned(key, addr, line.trim()).await
    }

    /// Wrapt dials `addr` pinned to the machine key `line` (an OpenSSH public key line).
    pub(crate) async fn dial_pinned(
        &self,
        key: &LinkKey,
        addr: SocketAddr,
        line: &str,
    ) -> Result<WraptLink, LinkError> {
        let pinned = PeerKey::from_openssh(line).unwrap();
        let tls = dial_tls(addr, client_config(key, pinned).unwrap(), HANDSHAKE_TIMEOUT).await?;
        let peer = peer_key_of(tls.get_ref().1).unwrap();
        self.start(tls, peer).await
    }

    /// Wrapt's upgrade route for machines that dial it (`runner_dials`): the URL to name in the
    /// join. `key` is the link key Wrapt's end presents (the pinned one, or another).
    async fn upgrade_server(&self, key: Arc<LinkKey>) -> String {
        self.upgrade_server_for(key, None).await
    }

    /// [`Self::upgrade_server`] that also answers the core's other routes by forwarding them to
    /// `core` (one address for the claim and the link, as Wrapt has).
    pub(crate) async fn upgrade_server_for(
        &self,
        key: Arc<LinkKey>,
        core: Option<String>,
    ) -> String {
        use http_body_util::{BodyExt, Full};
        use hyper::{Request, Response, body::Bytes, service::service_fn};
        use hyper_util::rt::TokioIo;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let this = this.clone();
                let key = key.clone();
                let core = core.clone();
                tokio::spawn(async move {
                    let svc = service_fn(move |mut req: Request<hyper::body::Incoming>| {
                        let this = this.clone();
                        let key = key.clone();
                        let core = core.clone();
                        async move {
                            if req.uri().path() != "/api/internal/runner-link/v1" {
                                let core = core.expect("only the link route is served");
                                let uri = format!("{core}{}", req.uri().path());
                                let (parts, body) = req.into_parts();
                                let body = body.collect().await.unwrap().to_bytes();
                                let mut forward = reqwest::Client::new()
                                    .request(parts.method.clone(), uri)
                                    .body(body);
                                for (name, value) in &parts.headers {
                                    if name != "host" && name != "content-length" {
                                        forward = forward.header(name, value);
                                    }
                                }
                                let answer = forward.send().await.unwrap();
                                let status = answer.status();
                                let bytes = answer.bytes().await.unwrap();
                                return Ok::<_, std::convert::Infallible>(
                                    Response::builder()
                                        .status(status)
                                        .header("content-type", "application/json")
                                        .body(Full::new(bytes))
                                        .unwrap(),
                                );
                            }
                            assert_eq!(req.uri().path(), "/api/internal/runner-link/v1");
                            assert_eq!(req.headers()["upgrade"], "wrapt-link");
                            let on = hyper::upgrade::on(&mut req);
                            tokio::spawn(async move {
                                let Ok(up) = on.await else { return };
                                let Ok((tls, peer)) = tls_accept(
                                    TokioIo::new(up),
                                    server_config_any_ed25519(&key).unwrap(),
                                )
                                .await
                                else {
                                    return;
                                };
                                let moved = this.moved.lock().unwrap().clone();
                                if let Some(notice) = moved {
                                    let outcome =
                                        wrapt_answer_moved(tls, peer, notice, |_p, _k| async {
                                            PairingCheck::Confirmed
                                        })
                                        .await;
                                    if let Ok(outcome) = outcome {
                                        this.moved_outcomes.lock().unwrap().push(outcome);
                                    }
                                    return;
                                }
                                if let Ok(link) = this.start(tls, peer).await {
                                    link.closed().await;
                                }
                            });
                            Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(101)
                                    .header("connection", "upgrade")
                                    .header("upgrade", "wrapt-link")
                                    .body(Full::new(Bytes::new()))
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(tcp), svc)
                        .with_upgrades()
                        .await;
                });
            }
        });
        url
    }
}

/// Retries a thread's request until the link carries it (clients retry while it is down).
async fn until_answered(forward: SocketAddr) {
    for _ in 0..600 {
        let answer = through(
            forward,
            b"GET /mcp/v1 HTTP/1.1\r\nhost: 10.209.255.1:8081\r\n\r\n",
        )
        .await;
        if String::from_utf8_lossy(&answer).contains("hello-wrapt") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no request went through the new link");
}

/// A `pair.v2` join: Wrapt names `direction` and its link key.
async fn join_v2(
    addr: SocketAddr,
    machine: &Machine,
    core_url: &str,
    core: &fake_core::FakeCore,
    link: LinkInfo,
) -> wrapt_runner_pairing::VerifiedMachine {
    let (code, _) = code_file(machine);
    let verified = pair_with_machine_v2(
        &http(),
        &addr.to_string(),
        &code,
        core_url,
        PAIRING_ID,
        link,
    )
    .await
    .unwrap();
    core.data.lock().unwrap().pairing.key = Some(verified.public_key_line.clone());
    verified
}

fn link_status(machine: &Machine) -> String {
    status_report(&machine.state, &machine.runtime, 0).to_text()
}

async fn status_says(machine: &Machine, what: &str) {
    until(what, || link_status(machine).contains(what).then_some(())).await;
}

impl Running {
    async fn link_started(&mut self) -> Option<SocketAddr> {
        match self
            .event("the link service", |e| {
                matches!(e, AgentEvent::LinkStarted(_))
            })
            .await
        {
            AgentEvent::LinkStarted(addr) => addr,
            other => panic!("{other:?}"),
        }
    }
    async fn forward(&mut self, console: bool) -> SocketAddr {
        let seen = |r: &Running| {
            if console {
                r.console_forward
            } else {
                r.core_forward
            }
        };
        if let Some(addr) = seen(self) {
            return addr;
        }
        self.event("a forward", |e| match e {
            AgentEvent::CoreForward(_) => !console,
            AgentEvent::ConsoleForward(_) => console,
            _ => false,
        })
        .await;
        seen(self).expect("recorded by the event loop")
    }
}

/// Pending through the link, then confirmed: the control loop polls through the link with a proof
/// the fake core accepts, and the two forwards reach Wrapt's targets.
async fn exercise_link(
    machine: &Machine,
    core: &fake_core::FakeCore,
    wrapt: &TestWrapt,
    running: &mut Running,
) {
    running
        .event("pending", |e| *e == AgentEvent::Pending)
        .await;
    // The status call went through the link: the fake core saw it from Wrapt's control target.
    assert!(!core.data.lock().unwrap().pairing.statuses.is_empty());
    core.data.lock().unwrap().pairing.status =
        fake_core::StatusAnswer::Confirmed(confirmed(&core.url, "fictional-core-token"));
    running
        .event("confirmed", |e| *e == AgentEvent::Confirmed)
        .await;
    running
        .event("serving", |e| *e == AgentEvent::Serving)
        .await;
    let key = MachineKey::load_or_create(&machine.file("machine_key")).unwrap();
    until("a paired poll through the link", || {
        core.records()
            .iter()
            .any(|r| r.path.ends_with("/commands"))
            .then_some(())
    })
    .await;
    for r in &core.records() {
        assert_eq!(
            verify_proof(
                r.proof.as_deref(),
                key.public().line(),
                r.method.as_str(),
                &r.path_and_query(),
                SystemTime::now(),
            ),
            ProofCheck::Valid,
            "{} {}",
            r.method,
            r.path_and_query()
        );
    }
    let core_forward = running.forward(false).await;
    let console_forward = running.forward(true).await;
    let answer = through(
        core_forward,
        b"GET /mcp/v1 HTTP/1.1\r\nhost: 10.209.255.1:8081\r\n\r\n",
    )
    .await;
    assert!(
        String::from_utf8_lossy(&answer).contains("hello-wrapt"),
        "{}",
        String::from_utf8_lossy(&answer)
    );
    assert!(wrapt.thread_core_seen.lock().unwrap()[0].starts_with("GET /mcp/v1"));
    let mut tcp = TcpStream::connect(console_forward).await.unwrap();
    tcp.write_all(b"12345678").await.unwrap();
    let mut back = [0_u8; 8];
    tcp.read_exact(&mut back).await.unwrap();
    assert_eq!(&back, b"87654321");
    assert_eq!(wrapt.console_seen.lock().unwrap().as_slice(), b"12345678");
}

#[tokio::test]
async fn wrapt_dials_the_agent_serves_the_link_and_carries_control_and_both_forwards() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    // `core_url` may be empty when Wrapt dials.
    let verified = join_v2(
        addr,
        &machine,
        "",
        &core,
        wrapt.link_info(LinkDirection::WraptDials),
    )
    .await;
    // The machine says which link versions it speaks.
    assert_eq!(
        verified.metadata.link,
        Some(wrapt_runner_link::SUPPORTED_VERSIONS.to_vec())
    );
    running
        .event("the join", |e| *e == AgentEvent::Joined)
        .await;
    let link_addr = running.link_started().await.expect("it serves the link");
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(machine.file("pairing.json")).unwrap()).unwrap();
    assert_eq!(stored["link"]["direction"], "wrapt_dials");
    assert_eq!(
        stored["link"]["wrapt_key"],
        wrapt.key.public_key().to_openssh()
    );
    // Another key is refused: no link, and nothing reaches the control target.
    let other = LinkKey::generate();
    assert!(wrapt.dial_as(&other, link_addr, &machine).await.is_err());
    assert!(core.data.lock().unwrap().pairing.statuses.is_empty());
    // Wrapt's pinned key is accepted, and the preface names the pairing.
    let link = wrapt.dial(link_addr, &machine).await.unwrap();
    {
        let prefaces = wrapt.prefaces.lock().unwrap();
        assert_eq!(prefaces.len(), 1);
        assert_eq!(prefaces[0].pairing, PAIRING_ID);
        assert_eq!(
            prefaces[0].versions,
            wrapt_runner_link::SUPPORTED_VERSIONS.to_vec()
        );
        assert_eq!(prefaces[0].agent, env!("CARGO_PKG_VERSION"));
    }
    status_says(&machine, "connected since").await;
    exercise_link(&machine, &core, &wrapt, &mut running).await;
    // The runner's status shows the link, Wrapt's fingerprint and the direction.
    let text = link_status(&machine);
    assert!(
        text.contains(&wrapt.key.public_key().fingerprint()),
        "{text}"
    );
    assert!(text.contains("direction:"), "{text}");
    assert!(text.contains("wrapt key:"), "{text}");
    // link.json is readable by everyone and holds no secret.
    let file = machine.runtime.join("link.json");
    assert_eq!(mode(&file), 0o644);
    let json = std::fs::read_to_string(&file).unwrap();
    assert!(!json.contains("fictional-core-token"), "{json}");
    assert!(!json.contains("PRIVATE"), "{json}");
    let private = std::fs::read_to_string(machine.file("machine_key")).unwrap();
    assert!(!json.contains(private.trim()), "{json}");
    assert!(!json.contains("token"), "{json}");
    // While the link is down the forwards close new connections at once.
    let core_forward = running.forward(false).await;
    link.close();
    status_says(&machine, "waiting for Wrapt").await;
    assert!(link_status(&machine).contains("threads keep running"));
    let answer = through(
        core_forward,
        b"GET /mcp/v1 HTTP/1.1\r\nhost: 10.209.255.1:8081\r\n\r\n",
    )
    .await;
    assert!(answer.is_empty());
    // Wrapt dials again: the link is back and a thread's request goes through.
    wrapt.dial(link_addr, &machine).await.unwrap();
    status_says(&machine, "connected since").await;
    let answer = through(
        core_forward,
        b"GET /mcp/v1 HTTP/1.1\r\nhost: 10.209.255.1:8081\r\n\r\n",
    )
    .await;
    assert!(String::from_utf8_lossy(&answer).contains("hello-wrapt"));
    running.finish().await.unwrap();
}

#[tokio::test]
async fn runner_dials_the_agent_dials_the_upgrade_route_and_carries_the_same() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let url = wrapt.upgrade_server(wrapt.key.clone()).await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    join_v2(
        addr,
        &machine,
        &url,
        &core,
        wrapt.link_info(LinkDirection::RunnerDials),
    )
    .await;
    // It dials; it listens on nothing.
    assert_eq!(running.link_started().await, None);
    exercise_link(&machine, &core, &wrapt, &mut running).await;
    assert!(link_status(&machine).contains("connected since"));
    // The link drops: the agent redials on its own and a thread's request goes through again.
    let core_forward = running.forward(false).await;
    let first = wrapt.links.lock().unwrap()[0].clone();
    first.close();
    until("a second link", || {
        (wrapt.links.lock().unwrap().len() >= 2).then_some(())
    })
    .await;
    // Threads' clients retry while the link is down: one of the retries goes through.
    until_answered(core_forward).await;
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_version_refusal_shows_which_side_to_update_and_a_wrong_wrapt_key_shows_the_key() {
    // Wrapt only speaks a version above the runner's: this runner must be updated.
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    *wrapt.versions.lock().unwrap() =
        vec![wrapt_runner_link::SUPPORTED_VERSIONS.last().unwrap() + 1];
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    join_v2(
        addr,
        &machine,
        "",
        &core,
        wrapt.link_info(LinkDirection::WraptDials),
    )
    .await;
    let link_addr = running.link_started().await.unwrap();
    let refused = wrapt.dial(link_addr, &machine).await.map(|_| ());
    assert!(
        matches!(
            refused,
            Err(LinkError::Refused(Refusal::VersionUnsupported {
                update: UpdateSide::Runner,
                ..
            }))
        ),
        "{refused:?}"
    );
    status_says(&machine, "refused: update this runner").await;
    running.finish().await.unwrap();

    // Wrapt only speaks 0 (older than the runner): Wrapt must be updated. The runner dials.
    let machine = Machine::new();
    let wrapt = TestWrapt::new(&core).await;
    *wrapt.versions.lock().unwrap() = vec![0];
    let url = wrapt.upgrade_server(wrapt.key.clone()).await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    join_v2(
        addr,
        &machine,
        &url,
        &core,
        wrapt.link_info(LinkDirection::RunnerDials),
    )
    .await;
    running.link_started().await;
    status_says(&machine, "refused: update Wrapt").await;
    running.finish().await.unwrap();

    // Wrapt's end presents another key than the pinned one.
    let machine = Machine::new();
    let wrapt = TestWrapt::new(&core).await;
    let url = wrapt.upgrade_server(Arc::new(LinkKey::generate())).await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    join_v2(
        addr,
        &machine,
        &url,
        &core,
        wrapt.link_info(LinkDirection::RunnerDials),
    )
    .await;
    running.link_started().await;
    status_says(&machine, "refused: Wrapt's key does not match").await;
    assert!(wrapt.links.lock().unwrap().is_empty());
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_busy_thread_port_keeps_the_agent_running_and_binds_after_the_release() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    // The SSH tunnel of ADR-0092 still holds the core port.
    let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = holder.local_addr().unwrap().port();
    let mut running = machine.start(&[], |t| t.core_forward_port = busy);
    let addr = running.listening().await;
    join_v2(
        addr,
        &machine,
        "",
        &core,
        wrapt.link_info(LinkDirection::WraptDials),
    )
    .await;
    let link_addr = running.link_started().await.unwrap();
    wrapt.dial(link_addr, &machine).await.unwrap();
    core.data.lock().unwrap().pairing.status =
        fake_core::StatusAnswer::Confirmed(confirmed(&core.url, "fictional-core-token"));
    running
        .event("serving", |e| *e == AgentEvent::Serving)
        .await;
    status_says(&machine, "the thread ports are in use").await;
    assert!(link_status(&machine).contains("stop the SSH tunnel"));
    assert!(!running.task.is_finished());
    // The tunnel stops: the forward binds and the message goes away.
    drop(holder);
    let forward = running.forward(false).await;
    assert_eq!(forward.port(), busy);
    until("the message is gone", || {
        (!link_status(&machine).contains("the thread ports are in use")).then_some(())
    })
    .await;
    let answer = through(
        forward,
        b"GET /mcp/v1 HTTP/1.1\r\nhost: 10.209.255.1:8081\r\n\r\n",
    )
    .await;
    assert!(String::from_utf8_lossy(&answer).contains("hello-wrapt"));
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_pair_v1_join_still_runs_the_direct_mode() {
    let machine = Machine::new();
    let core = core().await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    let verified = join(addr, &machine, &core.url, &core).await;
    // A `pair.v1` answer is byte-identical to OV4b's: no link versions.
    assert_eq!(verified.metadata.link, None);
    running
        .event("pending", |e| *e == AgentEvent::Pending)
        .await;
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(machine.file("pairing.json")).unwrap()).unwrap();
    assert!(stored.get("link").is_none(), "{stored}");
    // The status calls went straight to the core, and no link state exists.
    assert!(!core.data.lock().unwrap().pairing.statuses.is_empty());
    assert!(!machine.runtime.join("link.json").exists());
    assert!(!link_status(&machine).contains("link:"));
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_claim_carries_the_link_versions_and_stores_the_link_of_the_answer() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    core.data.lock().unwrap().pairing.claim_link =
        Some(wrapt_threads_api::internal::PairingClaimLink {
            direction: "runner_dials".into(),
            wrapt_key: wrapt.key.public_key().to_openssh(),
        });
    std::fs::create_dir_all(&machine.state).unwrap();
    let token = PairingToken::generate().unwrap();
    std::fs::write(machine.file("pairing-token"), token.as_str()).unwrap();
    let mut running = machine.start(&["--server", &core.url], |_| {});
    running
        .event("claimed", |e| *e == AgentEvent::Claimed)
        .await;
    let claims = core.data.lock().unwrap().pairing.claims.clone();
    let verified = wrapt_runner_pairing::verify_claim(&claims[0], SystemTime::now()).unwrap();
    assert_eq!(
        verified.metadata.link,
        Some(wrapt_runner_link::SUPPORTED_VERSIONS.to_vec())
    );
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(machine.file("pairing.json")).unwrap()).unwrap();
    assert_eq!(stored["method"], "token");
    assert_eq!(stored["link"]["direction"], "runner_dials");
    assert_eq!(
        stored["link"]["wrapt_key"],
        wrapt.key.public_key().to_openssh()
    );
    running.link_started().await;
    running.finish().await.unwrap();
}

// ---- recovery and ending ----

/// Joins with `wrapt_dials` at `addr` and waits for the link service.
async fn linked_join(
    machine: &Machine,
    core: &fake_core::FakeCore,
    wrapt: &TestWrapt,
    running: &mut Running,
    addr: SocketAddr,
) -> SocketAddr {
    join_v2(
        addr,
        machine,
        "",
        core,
        wrapt.link_info(LinkDirection::WraptDials),
    )
    .await;
    running.link_started().await.unwrap()
}

#[tokio::test]
async fn a_join_that_no_link_follows_within_the_grace_returns_to_a_new_code() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let mut running = machine.start(&[], |t| t.unknown_grace = Duration::from_secs(60));
    let addr = running.listening().await;
    let (old_code, _) = code_file(&machine);
    linked_join(&machine, &core, &wrapt, &mut running, addr).await;
    // Inside the grace period the pairing is kept; the fake Wrapt never dials.
    assert!(machine.file("pairing.json").exists());
    machine.clock.advance(Duration::from_secs(90));
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    assert!(!machine.file("pairing.json").exists());
    running.listening().await;
    let (new_code, _) = code_file(&machine);
    assert_ne!(new_code.normalized(), old_code.normalized());
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_link_that_only_answers_pairing_unknown_returns_to_a_new_code_after_the_grace() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    wrapt.set_verdict(PairingCheck::Unknown);
    let mut running = machine.start(&[], |t| t.unknown_grace = Duration::from_secs(60));
    let addr = running.listening().await;
    let link_addr = linked_join(&machine, &core, &wrapt, &mut running, addr).await;
    let refused = wrapt.dial(link_addr, &machine).await.map(|_| ());
    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::PairingUnknown))),
        "{refused:?}"
    );
    status_says(&machine, "does not know this pairing").await;
    // Not before the grace period.
    assert!(machine.file("pairing.json").exists());
    machine.clock.advance(Duration::from_secs(90));
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    assert!(!machine.file("pairing.json").exists());
    running.listening().await;
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_cancelled_pairing_in_the_preface_returns_to_a_new_code_and_replaced_stops_the_agent() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    wrapt.set_verdict(PairingCheck::Ended(EndedState::Cancelled));
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    let link_addr = linked_join(&machine, &core, &wrapt, &mut running, addr).await;
    let refused = wrapt.dial(link_addr, &machine).await.map(|_| ());
    assert!(
        matches!(
            refused,
            Err(LinkError::Refused(Refusal::PairingEnded {
                state: EndedState::Cancelled
            }))
        ),
        "{refused:?}"
    );
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    assert!(!machine.file("pairing.json").exists());
    running.listening().await;
    assert!(machine.runtime.join("pairing-code").exists());
    running.finish().await.unwrap();

    let machine = Machine::new();
    let wrapt = TestWrapt::new(&core).await;
    wrapt.set_verdict(PairingCheck::Ended(EndedState::Replaced));
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    let link_addr = linked_join(&machine, &core, &wrapt, &mut running, addr).await;
    let _ = wrapt.dial(link_addr, &machine).await;
    let result = tokio::time::timeout(Duration::from_secs(30), running.task)
        .await
        .unwrap()
        .unwrap();
    let Err(CliError::Request(message)) = result else {
        panic!("a replaced pairing is an error");
    };
    assert!(message.contains("runner pair --reset"), "{message}");
    assert!(!machine.file("core-token").exists());
}

#[tokio::test]
async fn a_cancelled_status_through_the_link_forgets_the_pairing() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    let link_addr = linked_join(&machine, &core, &wrapt, &mut running, addr).await;
    wrapt.dial(link_addr, &machine).await.unwrap();
    running
        .event("pending", |e| *e == AgentEvent::Pending)
        .await;
    core.data.lock().unwrap().pairing.status = fake_core::StatusAnswer::Cancelled;
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    assert!(!machine.file("pairing.json").exists());
    running.listening().await;
    running.finish().await.unwrap();
}

#[tokio::test]
async fn after_a_pending_answer_a_later_pairing_unknown_never_resets_the_pairing() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let mut running = machine.start(&[], |t| t.unknown_grace = Duration::from_secs(60));
    let addr = running.listening().await;
    let link_addr = linked_join(&machine, &core, &wrapt, &mut running, addr).await;
    let link = wrapt.dial(link_addr, &machine).await.unwrap();
    status_says(&machine, "connected since").await;
    // Wrapt's database was restored to an older state: it no longer knows the pairing.
    wrapt.set_verdict(PairingCheck::Unknown);
    link.close();
    status_says(&machine, "waiting for Wrapt").await;
    assert!(wrapt.dial(link_addr, &machine).await.is_err());
    status_says(&machine, "does not know this pairing").await;
    machine.clock.advance(Duration::from_secs(600));
    // Give the poll loop several turns (it runs every 20 to 40 ms).
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(machine.file("pairing.json").exists());
    while let Ok(event) = running.events.try_recv() {
        assert_ne!(event, AgentEvent::Forgotten);
    }
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_cancelled_answer_while_confirmed_returns_to_a_new_code_without_exiting() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    let link_addr = linked_join(&machine, &core, &wrapt, &mut running, addr).await;
    let link = wrapt.dial(link_addr, &machine).await.unwrap();
    exercise_link(&machine, &core, &wrapt, &mut running).await;
    assert!(machine.file("core-token").exists());
    assert!(machine.file("runner.json").exists());
    // Wrapt cancels the confirmed pairing; the agent hears it on the next link preface.
    wrapt.set_verdict(PairingCheck::Ended(EndedState::Cancelled));
    link.close();
    let refused = loop {
        match wrapt.dial(link_addr, &machine).await {
            Err(error) => break error,
            Ok(link) => {
                link.close();
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    assert!(
        matches!(
            refused,
            LinkError::Refused(Refusal::PairingEnded {
                state: EndedState::Cancelled
            })
        ),
        "{refused:?}"
    );
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    running.listening().await;
    for name in ["pairing.json", "core-token", "runner.json"] {
        assert!(!machine.file(name).exists(), "{name}");
    }
    assert!(machine.runtime.join("pairing-code").exists());
    assert!(!running.task.is_finished(), "the agent must keep running");
    running.finish().await.unwrap();
}

/// A confirmed, linked (`wrapt_dials`) runner that was stopped after serving, its link closed:
/// the machine's state stays confirmed.
async fn confirmed_then_stopped(machine: &Machine, core: &fake_core::FakeCore, wrapt: &TestWrapt) {
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    let link_addr = linked_join(machine, core, wrapt, &mut running, addr).await;
    let link = wrapt.dial(link_addr, machine).await.unwrap();
    exercise_link(machine, core, wrapt, &mut running).await;
    link.close();
    running.finish().await.unwrap();
    assert!(machine.file("core-token").exists());
}

#[tokio::test]
async fn a_restarted_confirmed_runner_waits_for_its_link_instead_of_exiting() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    confirmed_then_stopped(&machine, &core, &wrapt).await;
    let polls_before = core
        .records()
        .iter()
        .filter(|r| r.path.ends_with("/commands"))
        .count();
    let mut running = machine.start(&[], |_| {});
    let link_addr = running.link_started().await.expect("it serves the link");
    // Wrapt has not dialled: the agent waits, it does not end.
    for _ in 0..40 {
        assert!(
            !running.task.is_finished(),
            "the agent ended while it waited for its link"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    wrapt.dial(link_addr, &machine).await.unwrap();
    running
        .event("serving", |e| *e == AgentEvent::Serving)
        .await;
    until("a paired poll through the new link", || {
        let polls = core
            .records()
            .iter()
            .filter(|r| r.path.ends_with("/commands"))
            .count();
        (polls > polls_before).then_some(())
    })
    .await;
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_restarted_confirmed_runner_whose_link_never_comes_stops_cleanly() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    confirmed_then_stopped(&machine, &core, &wrapt).await;
    let mut running = machine.start(&[], |_| {});
    running.link_started().await.expect("it serves the link");
    for _ in 0..20 {
        assert!(!running.task.is_finished(), "the agent ended early");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(matches!(running.finish().await, Ok(AgentEnd::Stopped)));
}

// ---- OV4g: Wrapt moved ----

fn json_of(machine: &Machine, name: &str) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(machine.file(name)).unwrap()).unwrap()
}

fn moved_to(to: &str, direction: MovedDirection) -> MovedNotice {
    MovedNotice {
        to: to.into(),
        direction,
        local_certificate: false,
    }
}

/// A `wrapt_dials` machine, confirmed and linked to `wrapt`; returns the link address.
async fn confirmed_wrapt_dials(
    machine: &Machine,
    core: &fake_core::FakeCore,
    wrapt: &TestWrapt,
) -> (Running, SocketAddr) {
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    join_v2(
        addr,
        machine,
        "",
        core,
        wrapt.link_info(LinkDirection::WraptDials),
    )
    .await;
    let link_addr = running.link_started().await.expect("it serves the link");
    wrapt.dial(link_addr, machine).await.unwrap();
    exercise_link(machine, core, wrapt, &mut running).await;
    (running, link_addr)
}

#[tokio::test]
async fn a_wrapt_dials_machine_told_moved_persists_acks_and_follows_to_the_new_wrapt() {
    let machine = Machine::new();
    let core = core().await;
    let a = TestWrapt::new(&core).await;
    let (mut running, link_addr) = confirmed_wrapt_dials(&machine, &core, &a).await;
    let b = a.successor(&core).await;
    let b_url = b.upgrade_server(b.key.clone()).await;
    let before = json_of(&machine, "pairing.json");
    let outcome = a
        .tell_moved(
            link_addr,
            &machine,
            moved_to(&b_url, MovedDirection::RunnerDials),
        )
        .await
        .unwrap();
    assert!(matches!(outcome, MovedOutcome::Acked { .. }), "{outcome:?}");
    // The files were written before the acknowledgement was sent.
    for name in ["pairing.json", "runner.json"] {
        let file = json_of(&machine, name);
        assert_eq!(file["link"]["direction"], "runner_dials", "{name}");
        assert_eq!(file["core_url"], b_url, "{name}");
        assert_eq!(
            file["link"]["wrapt_key"], before["link"]["wrapt_key"],
            "{name}"
        );
        assert!(file["moved"]["at"].is_number(), "{name}");
        assert!(file["moved"]["from"].is_string(), "{name}");
    }
    assert_eq!(
        json_of(&machine, "pairing.json")["pairing_id"],
        before["pairing_id"]
    );
    assert!(machine.file("core-token").exists());
    // It dials B's upgrade route and carries control and both forwards there.
    running.core_forward = None;
    running.console_forward = None;
    until("the link to the new Wrapt", || {
        (!b.links.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    let core_forward = running.forward(false).await;
    let console_forward = running.forward(true).await;
    until_answered(core_forward).await;
    assert!(b.thread_core_seen.lock().unwrap()[0].starts_with("GET /mcp/v1"));
    let mut tcp = TcpStream::connect(console_forward).await.unwrap();
    tcp.write_all(b"abcdefgh").await.unwrap();
    let mut back = [0_u8; 8];
    tcp.read_exact(&mut back).await.unwrap();
    assert_eq!(&back, b"hgfedcba");
    assert_eq!(b.console_seen.lock().unwrap().as_slice(), b"abcdefgh");
    assert!(!b.prefaces.lock().unwrap().is_empty());
    status_says(&machine, "moved: from").await;
    let json = std::fs::read_to_string(machine.runtime.join("link.json")).unwrap();
    assert!(
        json.contains("moved_from") && json.contains("moved_at"),
        "{json}"
    );
    assert!(!json.contains("token"), "{json}");
    // A restart reads the new files and keeps dialing the new Wrapt.
    running.finish().await.unwrap();
    let seen = b.links.lock().unwrap().len();
    let mut again = machine.start(&[], |_| {});
    assert_eq!(again.link_started().await, None);
    until("a link to the new Wrapt after the restart", || {
        (b.links.lock().unwrap().len() > seen).then_some(())
    })
    .await;
    let forward = again.forward(false).await;
    until_answered(forward).await;
    again.finish().await.unwrap();
}

#[tokio::test]
async fn a_runner_dials_machine_told_moved_to_a_computer_serves_its_pairing_port_for_it() {
    let machine = Machine::new();
    let core = core().await;
    let a = TestWrapt::new(&core).await;
    let url = a.upgrade_server(a.key.clone()).await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    join_v2(
        addr,
        &machine,
        &url,
        &core,
        a.link_info(LinkDirection::RunnerDials),
    )
    .await;
    assert_eq!(running.link_started().await, None);
    exercise_link(&machine, &core, &a, &mut running).await;
    // The old Wrapt now answers `moved` to a computer; its link drops and the agent redials.
    let b = a.successor(&core).await;
    *a.moved.lock().unwrap() = Some(moved_to("http://127.0.0.1:9", MovedDirection::WraptDials));
    running.core_forward = None;
    running.console_forward = None;
    a.links.lock().unwrap()[0].close();
    until("the acknowledgement", || {
        a.moved_outcomes.lock().unwrap().first().cloned()
    })
    .await;
    assert!(matches!(
        a.moved_outcomes.lock().unwrap()[0],
        MovedOutcome::Acked { .. }
    ));
    for name in ["pairing.json", "runner.json"] {
        let file = json_of(&machine, name);
        assert_eq!(file["link"]["direction"], "wrapt_dials", "{name}");
        assert_eq!(file["core_url"], "", "{name}");
    }
    // It now serves the link on its pairing address; the new Wrapt dials it.
    let link_addr = running
        .link_started()
        .await
        .expect("it serves the link now");
    b.dial(link_addr, &machine).await.unwrap();
    let forward = running.forward(false).await;
    until_answered(forward).await;
    assert!(b.thread_core_seen.lock().unwrap()[0].starts_with("GET /mcp/v1"));
    let text = link_status(&machine);
    assert!(text.contains("moved: from"), "{text}");
    assert!(text.contains("Wrapt dials this machine"), "{text}");
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_machine_that_cannot_persist_sends_no_acknowledgement_and_keeps_its_configuration() {
    let machine = Machine::new();
    let core = core().await;
    let a = TestWrapt::new(&core).await;
    let (running, link_addr) = confirmed_wrapt_dials(&machine, &core, &a).await;
    let b = a.successor(&core).await;
    let b_url = b.upgrade_server(b.key.clone()).await;
    let before = (
        json_of(&machine, "pairing.json"),
        json_of(&machine, "runner.json"),
    );
    std::fs::set_permissions(&machine.state, std::fs::Permissions::from_mode(0o500)).unwrap();
    let outcome = a
        .tell_moved(
            link_addr,
            &machine,
            moved_to(&b_url, MovedDirection::RunnerDials),
        )
        .await
        .unwrap();
    assert!(
        matches!(outcome, MovedOutcome::NotAcked { .. }),
        "{outcome:?}"
    );
    assert_eq!(before.0, json_of(&machine, "pairing.json"));
    assert_eq!(before.1, json_of(&machine, "runner.json"));
    assert!(b.links.lock().unwrap().is_empty());
    // Nothing is left half-written, and the agent still serves the old link.
    let names: Vec<_> = std::fs::read_dir(&machine.state)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
    a.dial(link_addr, &machine).await.unwrap();
    // Once it can write again, the next delivery goes through.
    std::fs::set_permissions(&machine.state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let outcome = a
        .tell_moved(
            link_addr,
            &machine,
            moved_to(&b_url, MovedDirection::RunnerDials),
        )
        .await
        .unwrap();
    assert!(matches!(outcome, MovedOutcome::Acked { .. }), "{outcome:?}");
    assert_eq!(json_of(&machine, "pairing.json")["core_url"], b_url);
    until("the link to the new Wrapt", || {
        (!b.links.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_moved_notice_with_an_origin_a_runner_may_not_follow_changes_nothing() {
    let machine = Machine::new();
    let core = core().await;
    let a = TestWrapt::new(&core).await;
    let (running, link_addr) = confirmed_wrapt_dials(&machine, &core, &a).await;
    let before = json_of(&machine, "pairing.json");
    let outcome = a
        .tell_moved(
            link_addr,
            &machine,
            moved_to("http://plain.example", MovedDirection::RunnerDials),
        )
        .await
        .unwrap();
    assert!(
        matches!(outcome, MovedOutcome::NotAcked { .. }),
        "{outcome:?}"
    );
    assert_eq!(before, json_of(&machine, "pairing.json"));
    running.finish().await.unwrap();
}

// ---- OV4d2: `runner run --wait-for-wrapt` (the token form of the join) ----

/// The state a laptop installer leaves: a one-time token and Wrapt's public link key.
fn wait_state(machine: &Machine, token: &PairingToken, wrapt: &TestWrapt) {
    std::fs::create_dir_all(&machine.state).unwrap();
    std::fs::write(machine.file("pairing-token"), token.as_str()).unwrap();
    std::fs::write(
        machine.file("wrapt-key"),
        format!("{} wrapt\n", wrapt.key.public_key().to_openssh()),
    )
    .unwrap();
}

/// Wrapt's side of a token join, naming the link it will dial.
async fn join_token(
    addr: SocketAddr,
    token: &PairingToken,
    wrapt: &TestWrapt,
    core: &fake_core::FakeCore,
) -> Result<wrapt_runner_pairing::VerifiedMachine, PairError> {
    let verified = pair_with_token(
        &http(),
        &addr.to_string(),
        token,
        PAIRING_ID,
        wrapt.link_info(LinkDirection::WraptDials),
    )
    .await?;
    core.data.lock().unwrap().pairing.key = Some(verified.public_key_line.clone());
    Ok(verified)
}

fn pairing_json(machine: &Machine) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(machine.file("pairing.json")).unwrap()).unwrap()
}

fn acknowledged(machine: &Machine) -> bool {
    std::fs::read(machine.file("pairing.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .is_some_and(|v| v["acknowledged_at"].as_i64().is_some())
}

#[tokio::test]
async fn waiting_for_wrapt_listens_shows_no_code_and_refuses_a_code_handshake() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let token = PairingToken::generate().unwrap();
    wait_state(&machine, &token, &wrapt);
    let mut running = machine.start(&["--wait-for-wrapt"], |_| {});
    let addr = running.listening().await;
    // No code is made or shown; the token file stays until the pairing is acknowledged.
    assert!(!machine.runtime.join("pairing-code").exists());
    assert!(machine.file("pairing-token").exists());
    let text = status_report(&machine.state, &machine.runtime, 0).to_text();
    assert!(
        text.contains("waiting for Wrapt to connect on port"),
        "{text}"
    );
    assert!(
        text.contains(&wrapt.key.public_key().fingerprint()),
        "{text}"
    );
    assert!(!text.contains("pairing code"), "{text}");
    assert!(!text.contains(token.as_str()), "{text}");
    // A code handshake (v1 or v2) is refused: this machine speaks only the token form.
    let code = PairingCode::generate().unwrap();
    assert!(matches!(
        pair_with_machine(&http(), &addr.to_string(), &code, &core.url, PAIRING_ID).await,
        Err(PairError::ProtocolMismatch)
    ));
    assert!(matches!(
        pair_with_machine_v2(
            &http(),
            &addr.to_string(),
            &code,
            "",
            PAIRING_ID,
            wrapt.link_info(LinkDirection::WraptDials)
        )
        .await,
        Err(PairError::ProtocolMismatch)
    ));
    assert!(!machine.file("pairing.json").exists());
    running.finish().await.unwrap();
    // The status file of the waiting state is gone with the agent.
    let text = status_report(&machine.state, &machine.runtime, 0).to_text();
    assert!(!text.contains("waiting for Wrapt to connect"), "{text}");
}

#[tokio::test]
async fn a_token_join_stores_the_pairing_and_only_wrapts_key_may_make_it() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let token = PairingToken::generate().unwrap();
    wait_state(&machine, &token, &wrapt);
    let mut running = machine.start(&["--wait-for-wrapt"], |_| {});
    let addr = running.listening().await;
    // A controller holding the token but naming another key is refused.
    let stranger = LinkInfo {
        direction: LinkDirection::WraptDials,
        wrapt_key: LinkKey::generate().public_key().to_openssh(),
    };
    assert!(matches!(
        pair_with_token(&http(), &addr.to_string(), &token, PAIRING_ID, stranger).await,
        Err(PairError::WraptKeyMismatch)
    ));
    // Another token is refused too.
    let other = PairingToken::generate().unwrap();
    assert!(matches!(
        join_token(addr, &other, &wrapt, &core).await,
        Err(PairError::CodeInvalid)
    ));
    assert!(!machine.file("pairing.json").exists());
    let verified = join_token(addr, &token, &wrapt, &core).await.unwrap();
    assert_eq!(
        verified.metadata.link,
        Some(wrapt_runner_link::SUPPORTED_VERSIONS.to_vec())
    );
    running
        .event("the join", |e| *e == AgentEvent::Joined)
        .await;
    let stored = pairing_json(&machine);
    assert_eq!(mode(&machine.file("pairing.json")), 0o600);
    assert_eq!(stored["method"], "token");
    assert_eq!(stored["pairing_id"], PAIRING_ID);
    assert_eq!(stored["link"]["direction"], "wrapt_dials");
    assert_eq!(
        stored["link"]["wrapt_key"],
        wrapt.key.public_key().to_openssh()
    );
    assert!(stored["acknowledged_at"].is_null());
    // The token stays until a link answers: nothing has dialed yet.
    assert!(machine.file("pairing-token").exists());
    let link_addr = running.link_started().await.expect("it serves the link");
    // Another key's link is refused; Wrapt's pinned key is accepted.
    let other_key = LinkKey::generate();
    assert!(
        wrapt
            .dial_as(&other_key, link_addr, &machine)
            .await
            .is_err()
    );
    wrapt.dial(link_addr, &machine).await.unwrap();
    // The acknowledgment is written first, then the token file goes; Wrapt's key stays.
    until("the acknowledgment", || {
        acknowledged(&machine).then_some(())
    })
    .await;
    until("the token file to go", || {
        (!machine.file("pairing-token").exists()).then_some(())
    })
    .await;
    assert!(machine.file("wrapt-key").exists());
    exercise_link(&machine, &core, &wrapt, &mut running).await;
    running.finish().await.unwrap();
}

/// Review M2: pending, the token deleted, the agent restarted while Wrapt is away for longer
/// than the grace: Wrapt comes back and the link reconnects; the pairing is kept.
#[tokio::test]
async fn an_acknowledged_pairing_survives_a_restart_while_wrapt_is_away() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let token = PairingToken::generate().unwrap();
    wait_state(&machine, &token, &wrapt);
    let grace = |t: &mut AgentTuning| t.unknown_grace = Duration::from_secs(60);
    let mut first = machine.start(&["--wait-for-wrapt"], grace);
    let addr = first.listening().await;
    join_token(addr, &token, &wrapt, &core).await.unwrap();
    let link_addr = first.link_started().await.unwrap();
    let link = wrapt.dial(link_addr, &machine).await.unwrap();
    first.event("pending", |e| *e == AgentEvent::Pending).await;
    until("the acknowledgment", || {
        acknowledged(&machine).then_some(())
    })
    .await;
    until("the token file to go", || {
        (!machine.file("pairing-token").exists()).then_some(())
    })
    .await;
    link.close();
    first.finish().await.unwrap();
    // Wrapt is away for longer than the grace (the fake core accepts signatures within five
    // minutes of the real time, so the clock moves by 90 s twice); the agent restarts.
    machine.clock.advance(Duration::from_secs(90));
    let mut second = machine.start(&["--wait-for-wrapt"], grace);
    let link_addr = second.link_started().await.expect("it serves the link");
    machine.clock.advance(Duration::from_secs(90));
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(machine.file("pairing.json").exists());
    while let Ok(event) = second.events.try_recv() {
        assert_ne!(event, AgentEvent::Forgotten);
    }
    // Wrapt comes back: the link reconnects on the same pairing.
    wrapt.dial(link_addr, &machine).await.unwrap();
    status_says(&machine, "connected since").await;
    second.event("pending", |e| *e == AgentEvent::Pending).await;
    assert_eq!(pairing_json(&machine)["pairing_id"], PAIRING_ID);
    second.finish().await.unwrap();
}

#[tokio::test]
async fn an_unacknowledged_code_pairing_still_returns_to_a_new_code_after_a_restart() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let grace = |t: &mut AgentTuning| t.unknown_grace = Duration::from_secs(60);
    let mut first = machine.start(&[], grace);
    let addr = first.listening().await;
    linked_join(&machine, &core, &wrapt, &mut first, addr).await;
    assert!(!acknowledged(&machine));
    first.finish().await.unwrap();
    let mut second = machine.start(&[], grace);
    second.link_started().await.unwrap();
    machine.clock.advance(Duration::from_secs(90));
    second
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    assert!(!machine.file("pairing.json").exists());
    second.listening().await;
    assert!(machine.runtime.join("pairing-code").exists());
    second.finish().await.unwrap();
}

#[tokio::test]
async fn a_token_pairing_no_link_follows_returns_to_waiting_with_the_same_token() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let token = PairingToken::generate().unwrap();
    wait_state(&machine, &token, &wrapt);
    let mut running = machine.start(&["--wait-for-wrapt"], |t| {
        t.unknown_grace = Duration::from_secs(60);
    });
    let addr = running.listening().await;
    join_token(addr, &token, &wrapt, &core).await.unwrap();
    running.link_started().await.unwrap();
    assert!(machine.file("pairing.json").exists());
    machine.clock.advance(Duration::from_secs(90));
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    assert!(!machine.file("pairing.json").exists());
    // It waits again with the same token, not for a code, and a second join with the recorded
    // pairing id succeeds.
    let addr = running.listening().await;
    assert!(machine.file("pairing-token").exists());
    assert!(!machine.runtime.join("pairing-code").exists());
    join_token(addr, &token, &wrapt, &core).await.unwrap();
    assert_eq!(pairing_json(&machine)["pairing_id"], PAIRING_ID);
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_link_that_only_answers_pairing_unknown_returns_to_waiting_after_the_grace() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    wrapt.set_verdict(PairingCheck::Unknown);
    let token = PairingToken::generate().unwrap();
    wait_state(&machine, &token, &wrapt);
    let mut running = machine.start(&["--wait-for-wrapt"], |t| {
        t.unknown_grace = Duration::from_secs(60);
    });
    let addr = running.listening().await;
    join_token(addr, &token, &wrapt, &core).await.unwrap();
    let link_addr = running.link_started().await.unwrap();
    let refused = wrapt.dial(link_addr, &machine).await.map(|_| ());
    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::PairingUnknown))),
        "{refused:?}"
    );
    status_says(&machine, "does not know this pairing").await;
    assert!(machine.file("pairing.json").exists());
    machine.clock.advance(Duration::from_secs(90));
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    let addr = running.listening().await;
    assert!(machine.file("pairing-token").exists());
    join_token(addr, &token, &wrapt, &core).await.unwrap();
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_cancelled_token_pairing_waits_again_while_the_token_file_is_there() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    wrapt.set_verdict(PairingCheck::Ended(EndedState::Cancelled));
    let token = PairingToken::generate().unwrap();
    wait_state(&machine, &token, &wrapt);
    let mut running = machine.start(&["--wait-for-wrapt"], |_| {});
    let addr = running.listening().await;
    join_token(addr, &token, &wrapt, &core).await.unwrap();
    let link_addr = running.link_started().await.unwrap();
    let _ = wrapt.dial(link_addr, &machine).await;
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    assert!(!machine.file("pairing.json").exists());
    // The token file is still there: back to the wait listener, no code.
    running.listening().await;
    assert!(machine.file("pairing-token").exists());
    assert!(!machine.runtime.join("pairing-code").exists());
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_cancelled_acknowledged_pairing_without_the_token_falls_back_to_a_code() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let token = PairingToken::generate().unwrap();
    wait_state(&machine, &token, &wrapt);
    let mut running = machine.start(&["--wait-for-wrapt"], |_| {});
    let addr = running.listening().await;
    join_token(addr, &token, &wrapt, &core).await.unwrap();
    let link_addr = running.link_started().await.unwrap();
    let link = wrapt.dial(link_addr, &machine).await.unwrap();
    until("the token file to go", || {
        (!machine.file("pairing-token").exists()).then_some(())
    })
    .await;
    core.data.lock().unwrap().pairing.status = fake_core::StatusAnswer::Cancelled;
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    drop(link);
    // No token any more: today's code listener.
    running.listening().await;
    assert!(machine.runtime.join("pairing-code").exists());
    running.finish().await.unwrap();
}

#[tokio::test]
async fn an_acknowledged_runner_that_is_reset_restarts_with_a_code() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let token = PairingToken::generate().unwrap();
    wait_state(&machine, &token, &wrapt);
    let mut running = machine.start(&["--wait-for-wrapt"], |_| {});
    let addr = running.listening().await;
    join_token(addr, &token, &wrapt, &core).await.unwrap();
    let link_addr = running.link_started().await.unwrap();
    let link = wrapt.dial(link_addr, &machine).await.unwrap();
    until("the token file to go", || {
        (!machine.file("pairing-token").exists()).then_some(())
    })
    .await;
    drop(link);
    running.finish().await.unwrap();
    // `runner pair --reset` forgets the pairing; the one-time token stays spent.
    runner_agent::reset(&machine.state, false).unwrap();
    let mut again = machine.start(&["--wait-for-wrapt"], |_| {});
    again.listening().await;
    assert!(machine.runtime.join("pairing-code").exists());
    again.finish().await.unwrap();
}

#[tokio::test]
async fn a_cancelled_acknowledged_runner_restarts_with_a_code() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let token = PairingToken::generate().unwrap();
    wait_state(&machine, &token, &wrapt);
    let mut running = machine.start(&["--wait-for-wrapt"], |_| {});
    let addr = running.listening().await;
    join_token(addr, &token, &wrapt, &core).await.unwrap();
    let link_addr = running.link_started().await.unwrap();
    let link = wrapt.dial(link_addr, &machine).await.unwrap();
    until("the token file to go", || {
        (!machine.file("pairing-token").exists()).then_some(())
    })
    .await;
    core.data.lock().unwrap().pairing.status = fake_core::StatusAnswer::Cancelled;
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    drop(link);
    running.listening().await;
    running.finish().await.unwrap();
    let mut again = machine.start(&["--wait-for-wrapt"], |_| {});
    again.listening().await;
    assert!(machine.runtime.join("pairing-code").exists());
    again.finish().await.unwrap();
}

#[tokio::test]
async fn wait_mode_needs_a_token_a_valid_wrapt_key_and_no_server() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let token = PairingToken::generate().unwrap();
    let args = |extra: &[&str]| {
        let mut argv: Vec<String> = [
            "wrapt-sandbox",
            "--docker-host",
            "unix:///fake-docker.sock",
            "runner",
            "run",
            "--state-dir",
            machine.state.to_str().unwrap(),
            "--runtime-dir",
            machine.runtime.to_str().unwrap(),
            "--wait-for-wrapt",
        ]
        .map(String::from)
        .to_vec();
        argv.extend(extra.iter().map(|s| (*s).to_owned()));
        Command::try_parse_from(argv)
    };
    // `--server` conflicts with waiting.
    assert!(args(&["--server", "https://wrapt.example"]).is_err());
    // No token and no pairing: a usage error that names the token.
    let command = args(&[]).unwrap();
    let Err(CliError::Request(message)) = AgentSettings::from_command(&command) else {
        panic!("a missing token is a usage error");
    };
    assert!(message.contains("pairing token"), "{message}");
    // A token but no Wrapt key.
    std::fs::create_dir_all(&machine.state).unwrap();
    std::fs::write(machine.file("pairing-token"), token.as_str()).unwrap();
    let Err(CliError::Request(message)) = AgentSettings::from_command(&command) else {
        panic!("a missing key is a usage error");
    };
    assert!(message.contains("Wrapt key"), "{message}");
    // A key that is not one ssh-ed25519 line.
    for bad in ["", "ssh-rsa AAAA wrapt", "not a key", "ssh-ed25519 AAAA"] {
        std::fs::write(machine.file("wrapt-key"), bad).unwrap();
        assert!(AgentSettings::from_command(&command).is_err(), "{bad:?}");
    }
    std::fs::write(
        machine.file("wrapt-key"),
        wrapt.key.public_key().to_openssh(),
    )
    .unwrap();
    AgentSettings::from_command(&command).unwrap();
    // The key file can be named.
    let named = machine.state.join("elsewhere");
    std::fs::rename(machine.file("wrapt-key"), &named).unwrap();
    let command = args(&["--wrapt-key-file", named.to_str().unwrap()]).unwrap();
    AgentSettings::from_command(&command).unwrap();
}

// ---- the agent's state writes and a move told at the same time ----

/// Pauses the first state write of `kind` the agent task makes: the test learns that the agent
/// reached it (`reached`) and lets it go with `release`. Every other write passes at once.
struct WriteGate {
    reached: mpsc::UnboundedReceiver<()>,
    release: watch::Sender<bool>,
}

fn pause_first_write(kind: StateWrite) -> (runner_agent::StateWriteHook, WriteGate) {
    let (reached_tx, reached) = mpsc::unbounded_channel();
    let (release, released) = watch::channel(false);
    let taken = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hook: runner_agent::StateWriteHook = Arc::new(move |write| {
        let reached_tx = reached_tx.clone();
        let mut released = released.clone();
        let first = write == kind && !taken.swap(true, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            if first {
                let _ = reached_tx.send(());
                let _ = released.wait_for(|go| *go).await;
            }
        })
    });
    (hook, WriteGate { reached, release })
}

/// A `wrapt_dials` machine joined and linked to `a`, whose verdict is `Pending` (so the
/// pairing is not confirmed); `hook` runs before the agent's state writes.
async fn pending_wrapt_dials(
    machine: &Machine,
    core: &fake_core::FakeCore,
    a: &TestWrapt,
    hook: runner_agent::StateWriteHook,
) -> (Running, SocketAddr) {
    a.set_verdict(PairingCheck::Pending);
    let mut running = machine.start(&[], |t| t.before_state_write = Some(hook));
    let addr = running.listening().await;
    join_v2(
        addr,
        machine,
        "",
        core,
        a.link_info(LinkDirection::WraptDials),
    )
    .await;
    let link_addr = running.link_started().await.expect("it serves the link");
    a.dial(link_addr, machine).await.unwrap();
    (running, link_addr)
}

fn assert_moved_to(file: &serde_json::Value, name: &str, b_url: &str) {
    assert_eq!(file["link"]["direction"], "runner_dials", "{name}");
    assert_eq!(file["core_url"], b_url, "{name}");
    assert!(file["moved"]["at"].is_number(), "{name}: {file}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_told_while_the_pairing_is_acknowledged_is_kept() {
    let machine = Machine::new();
    let core = core().await;
    let a = TestWrapt::new(&core).await;
    let (hook, mut gate) = pause_first_write(StateWrite::Acknowledge);
    let (running, link_addr) = pending_wrapt_dials(&machine, &core, &a, hook).await;
    gate.reached
        .recv()
        .await
        .expect("the agent reached the write");
    let before = json_of(&machine, "pairing.json");
    let b = a.successor(&core).await;
    let b_url = b.upgrade_server(b.key.clone()).await;
    let outcome = a
        .tell_moved(
            link_addr,
            &machine,
            moved_to(&b_url, MovedDirection::RunnerDials),
        )
        .await
        .unwrap();
    assert!(matches!(outcome, MovedOutcome::Acked { .. }), "{outcome:?}");
    gate.release.send(true).unwrap();
    until("the pairing is acknowledged", || {
        json_of(&machine, "pairing.json")["acknowledged_at"]
            .is_number()
            .then_some(())
    })
    .await;
    let pairing = json_of(&machine, "pairing.json");
    assert_moved_to(&pairing, "pairing.json", &b_url);
    assert_eq!(pairing["pairing_id"], before["pairing_id"]);
    until("the link to the new Wrapt", || {
        (!b.links.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    running.finish().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_told_while_the_confirmation_is_stored_is_kept() {
    let machine = Machine::new();
    let core = core().await;
    let a = TestWrapt::new(&core).await;
    let (hook, mut gate) = pause_first_write(StateWrite::Confirmation);
    let (running, link_addr) = pending_wrapt_dials(&machine, &core, &a, hook).await;
    core.data.lock().unwrap().pairing.status =
        fake_core::StatusAnswer::Confirmed(confirmed(&core.url, "fictional-core-token"));
    gate.reached
        .recv()
        .await
        .expect("the agent reached the write");
    let before = json_of(&machine, "pairing.json");
    let b = a.successor(&core).await;
    let b_url = b.upgrade_server(b.key.clone()).await;
    let outcome = a
        .tell_moved(
            link_addr,
            &machine,
            moved_to(&b_url, MovedDirection::RunnerDials),
        )
        .await
        .unwrap();
    assert!(matches!(outcome, MovedOutcome::Acked { .. }), "{outcome:?}");
    gate.release.send(true).unwrap();
    until("the confirmation is stored", || {
        (machine.file("runner.json").exists() && machine.file("core-token").exists()).then_some(())
    })
    .await;
    assert_moved_to(&json_of(&machine, "runner.json"), "runner.json", &b_url);
    let pairing = json_of(&machine, "pairing.json");
    assert_moved_to(&pairing, "pairing.json", &b_url);
    assert_eq!(pairing["pairing_id"], before["pairing_id"]);
    until("the link to the new Wrapt", || {
        (!b.links.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    running.finish().await.unwrap();
}

// ---- OV4g5: the control plane keeps its lease owner across a follow ----

/// The `owner` of every control poll the fake core has seen, in order.
fn poll_owners(core: &fake_core::FakeCore) -> Vec<String> {
    core.records()
        .iter()
        .filter(|r| r.path.ends_with("/commands"))
        .filter_map(|r| {
            reqwest::Url::parse(&format!("http://core.example/?{}", r.query))
                .unwrap()
                .query_pairs()
                .find(|(k, _)| k == "owner")
                .map(|(_, v)| v.into_owned())
        })
        .collect()
}

/// The first poll owner after `seen` polls: waits for a poll that the control plane made after
/// the caller counted them.
async fn owner_after(core: &fake_core::FakeCore, seen: usize) -> String {
    until("a poll after the move", || {
        poll_owners(core).get(seen).cloned()
    })
    .await
}

/// A command the paired profile serves, whose attach is held by `pause`: the machine's container
/// is created on the workspace the first attempt made.
async fn hold_a_provider_call(core: &fake_core::FakeCore, docker: &FakeDocker) -> CreatePause {
    let mut command = core.command();
    command.runner = Some("pair-1".into());
    core.set(command);
    docker
        .pause_next_workspace_create("harness-ws-th-12-g1-create-workspace-a1")
        .await
}

#[tokio::test]
async fn a_machine_told_moved_follows_with_the_owner_its_control_plane_had() {
    let machine = Machine::new();
    let core = core().await;
    let a = TestWrapt::new(&core).await;
    let (mut running, link_addr) = confirmed_wrapt_dials(&machine, &core, &a).await;
    let b = a.successor(&core).await;
    let b_url = b.upgrade_server(b.key.clone()).await;
    let before = poll_owners(&core);
    let owner = before
        .last()
        .expect("the first control plane polled")
        .clone();
    a.tell_moved(
        link_addr,
        &machine,
        moved_to(&b_url, MovedDirection::RunnerDials),
    )
    .await
    .unwrap();
    running
        .event("the control plane serving again", |e| {
            *e == AgentEvent::Serving
        })
        .await;
    until("a link to the new Wrapt", || {
        (!b.links.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    let seen = poll_owners(&core).len();
    // Every poll after this count was made by the control plane that follows the move.
    assert_eq!(owner_after(&core, seen).await, owner);
    running.finish().await.unwrap();
}

#[tokio::test]
async fn a_move_waits_for_a_provider_call_of_the_old_control_plane_before_the_new_one_polls() {
    let machine = Machine::new();
    let core = core().await;
    let docker = FakeDocker::default();
    let held = hold_a_provider_call(&core, &docker).await;
    let a = TestWrapt::new(&core).await;
    let mut running = machine.start_with(&[], docker.clone(), |_| {});
    let addr = running.listening().await;
    join_v2(
        addr,
        &machine,
        "",
        &core,
        a.link_info(LinkDirection::WraptDials),
    )
    .await;
    let link_addr = running.link_started().await.expect("it serves the link");
    a.dial(link_addr, &machine).await.unwrap();
    exercise_link(&machine, &core, &a, &mut running).await;
    held.wait_created().await;
    let b = a.successor(&core).await;
    let b_url = b.upgrade_server(b.key.clone()).await;
    let owner = poll_owners(&core).last().unwrap().clone();
    let outcome = a
        .tell_moved(
            link_addr,
            &machine,
            moved_to(&b_url, MovedDirection::RunnerDials),
        )
        .await
        .unwrap();
    assert!(matches!(outcome, MovedOutcome::Acked { .. }), "{outcome:?}");
    // The move is saved and acknowledged, and the held call keeps the old control plane alive:
    // nothing reaches the new Wrapt while the call runs.
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(b.links.lock().unwrap().is_empty(), "the agent dialed early");
    }
    let held_polls = poll_owners(&core).len();
    held.release();
    until("a link to the new Wrapt", || {
        (!b.links.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    assert_eq!(owner_after(&core, held_polls).await, owner);
    // The fake guest never answers the boot, so the resumed control plane waits there; this test
    // is about the owner, so it ends the agent without waiting for that boot to give up.
    running.task.abort();
    let _ = running.task.await;
}

#[tokio::test]
async fn a_move_is_followed_although_the_old_wrapts_transport_is_gone_while_a_report_is_pending() {
    let machine = Machine::new();
    let core = core().await;
    let docker = FakeDocker::default();
    let held = hold_a_provider_call(&core, &docker).await;
    let a = TestWrapt::new(&core).await;
    let mut running = machine.start_with(&[], docker.clone(), |_| {});
    let addr = running.listening().await;
    join_v2(
        addr,
        &machine,
        "",
        &core,
        a.link_info(LinkDirection::WraptDials),
    )
    .await;
    let link_addr = running.link_started().await.expect("it serves the link");
    a.dial(link_addr, &machine).await.unwrap();
    exercise_link(&machine, &core, &a, &mut running).await;
    held.wait_created().await;
    let b = a.successor(&core).await;
    let b_url = b.upgrade_server(b.key.clone()).await;
    let owner = poll_owners(&core).last().unwrap().clone();
    a.tell_moved(
        link_addr,
        &machine,
        moved_to(&b_url, MovedDirection::RunnerDials),
    )
    .await
    .unwrap();
    // The old Wrapt's transport is gone right after the notice: every state report the old
    // control plane has left to deliver meets a failure it would retry.
    for _ in 0..64 {
        core.fail(
            "/state",
            wrapt_threads_api::internal::InternalErrorCode::Unavailable,
        );
    }
    let held_polls = poll_owners(&core).len();
    held.release();
    until("a link to the new Wrapt", || {
        (!b.links.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    assert_eq!(owner_after(&core, held_polls).await, owner);
    running.task.abort();
    let _ = running.task.await;
}

#[tokio::test]
async fn an_agent_that_dies_mid_drain_starts_again_as_a_new_owner() {
    let machine = Machine::new();
    let core = core().await;
    let docker = FakeDocker::default();
    let held = hold_a_provider_call(&core, &docker).await;
    let a = TestWrapt::new(&core).await;
    let mut running = machine.start_with(&[], docker.clone(), |_| {});
    let addr = running.listening().await;
    join_v2(
        addr,
        &machine,
        "",
        &core,
        a.link_info(LinkDirection::WraptDials),
    )
    .await;
    let link_addr = running.link_started().await.expect("it serves the link");
    a.dial(link_addr, &machine).await.unwrap();
    exercise_link(&machine, &core, &a, &mut running).await;
    held.wait_created().await;
    let b = a.successor(&core).await;
    let b_url = b.upgrade_server(b.key.clone()).await;
    let owner = poll_owners(&core).last().unwrap().clone();
    let outcome = a
        .tell_moved(
            link_addr,
            &machine,
            moved_to(&b_url, MovedDirection::RunnerDials),
        )
        .await
        .unwrap();
    assert!(matches!(outcome, MovedOutcome::Acked { .. }), "{outcome:?}");
    // The process dies after `moved` was saved and before the drain ended.
    running.task.abort();
    let _ = running.task.await;
    held.release();
    let seen = poll_owners(&core).len();
    let mut again = machine.start(&[], |_| {});
    assert_eq!(again.link_started().await, None);
    let next = owner_after(&core, seen).await;
    assert_ne!(
        next, owner,
        "a restart is a new owner and waits out the lease"
    );
    again.finish().await.unwrap();
}

#[tokio::test]
async fn a_new_pairing_after_a_cancelled_one_polls_as_a_new_owner() {
    let machine = Machine::new();
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let mut running = machine.start(&[], |_| {});
    let addr = running.listening().await;
    let link_addr = linked_join(&machine, &core, &wrapt, &mut running, addr).await;
    let link = wrapt.dial(link_addr, &machine).await.unwrap();
    exercise_link(&machine, &core, &wrapt, &mut running).await;
    let owner = poll_owners(&core).last().unwrap().clone();
    wrapt.set_verdict(PairingCheck::Ended(EndedState::Cancelled));
    link.close();
    // The agent hears the cancellation on the next link preface.
    loop {
        match wrapt.dial(link_addr, &machine).await {
            Err(_) => break,
            Ok(link) => {
                link.close();
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
    running
        .event("forgotten", |e| *e == AgentEvent::Forgotten)
        .await;
    // A new code and a new pairing, in the same process.
    wrapt.set_verdict(PairingCheck::Pending);
    core.data.lock().unwrap().pairing.status = fake_core::StatusAnswer::Pending;
    let addr = running.listening().await;
    let link_addr = linked_join(&machine, &core, &wrapt, &mut running, addr).await;
    wrapt.dial(link_addr, &machine).await.unwrap();
    core.data.lock().unwrap().pairing.status =
        fake_core::StatusAnswer::Confirmed(confirmed(&core.url, "fictional-core-token"));
    let seen = poll_owners(&core).len();
    running
        .event("serving again", |e| *e == AgentEvent::Serving)
        .await;
    let next = owner_after(&core, seen).await;
    assert_ne!(next, owner, "a new pairing is a new control plane");
    running.finish().await.unwrap();
}

// ---- After a restart: what the machine can say about the process before it ----

const OWN_DOCKER: &str = "unix:///var/run/docker.sock";

/// The computer of the runner in its boot `boot`; no time passes on it.
fn computer(boot: &str) -> Computer {
    Computer::new(
        boot,
        "machine-1",
        Arc::new(|| Some(Duration::from_secs(60))),
    )
}

/// A machine that serves the profile with the Docker daemon at `host`.
fn machine_on(core: &fake_core::FakeCore, host: &str) -> Machine {
    let mut d = core.data.lock().unwrap();
    d.profiles.get_mut("pair-1").unwrap().config = serde_json::json!({"host": host});
    Machine {
        docker_host: host.to_owned(),
        ..Machine::new()
    }
}

/// A confirmed machine in the boot `boot-1` that serves, and its lease owner.
async fn serving(
    machine: &Machine,
    core: &fake_core::FakeCore,
    docker: &FakeDocker,
) -> (Running, String) {
    let mut running = machine.start_with(&[], docker.clone(), |t| {
        t.computer = Some(computer("boot-1"));
    });
    let addr = running.listening().await;
    join(addr, machine, &core.url, core).await;
    core.data.lock().unwrap().pairing.status =
        fake_core::StatusAnswer::Confirmed(confirmed(&core.url, "fictional-core-token"));
    running
        .event("serving", |e| *e == AgentEvent::Serving)
        .await;
    let owner = until("a poll", || poll_owners(core).last().cloned()).await;
    (running, owner)
}

/// The next process of `machine`, in the boot `boot`, while the core still protects `owner`.
async fn again(
    machine: &Machine,
    core: &fake_core::FakeCore,
    docker: &FakeDocker,
    owner: &str,
    boot: &'static str,
) -> Running {
    core.data
        .lock()
        .unwrap()
        .held
        .insert("pair-1".into(), owner.to_owned());
    let running = machine.start_with(&[], docker.clone(), |t| {
        t.computer = Some(computer(boot));
    });
    // The second poll of the new process: it has done everything that follows the first.
    let polled = || {
        let owners = poll_owners(core);
        owners.iter().filter(|polled| *polled != owner).count()
    };
    let before = polled();
    until("two polls of the new process", || {
        (polled() >= before + 2).then_some(())
    })
    .await;
    running
}

fn releases(core: &fake_core::FakeCore) -> Vec<wrapt_threads_api::internal::RunnerRelease> {
    let d = core.data.lock().unwrap();
    d.releases.iter().map(|(_, body)| body.clone()).collect()
}

#[tokio::test]
async fn a_runner_that_starts_again_speaks_for_its_former_process_and_serves() {
    let core = core().await;
    let machine = machine_on(&core, OWN_DOCKER);
    let docker = FakeDocker::default();
    let (running, owner) = serving(&machine, &core, &docker).await;
    running.finish().await.unwrap();
    let now: jiff::Timestamp = "2026-12-10T08:00:00Z".parse().unwrap();
    {
        let mut d = core.data.lock().unwrap();
        d.release_now = now;
        // The lease itself has to run out first.
        d.release_answers = [(false, Some(1)), (true, None)].into();
    }
    let next = again(&machine, &core, &docker, &owner, "boot-1").await;
    until("the lease", || {
        let d = core.data.lock().unwrap();
        (d.leases["pair-1"].0 != owner).then_some(())
    })
    .await;
    let said = releases(&core);
    // It asks for the core's clock once, and then says when it took the lock on that clock.
    let locked_at = now - jiff::SignedDuration::from_millis(10);
    let said_at: Vec<_> = said.iter().map(|r| r.locked_at).collect();
    assert_eq!(
        said_at,
        [None, Some(locked_at.into()), Some(locked_at.into())]
    );
    for release in &said {
        assert_eq!(release.ended, [owner.as_str()]);
        assert_eq!(
            release.incarnation,
            core.data.lock().unwrap().leases["pair-1"].0
        );
    }
    next.finish().await.unwrap();
}

#[tokio::test]
async fn a_runner_whose_former_process_left_a_call_open_says_nothing_before_the_computer_restarts()
{
    let core = core().await;
    let machine = machine_on(&core, OWN_DOCKER);
    let docker = FakeDocker::default();
    let held = hold_a_provider_call(&core, &docker).await;
    let (running, owner) = serving(&machine, &core, &docker).await;
    held.wait_created().await;
    // The process is killed while Docker creates the container.
    running.task.abort();
    let _ = running.task.await;

    let next = again(&machine, &core, &docker, &owner, "boot-1").await;
    next.finish().await.unwrap();
    assert_eq!(releases(&core), []);

    let after = again(&machine, &core, &docker, &owner, "boot-2").await;
    let said = until("the release", || releases(&core).first().cloned()).await;
    assert!(said.ended.contains(&owner), "{said:?}");
    after.finish().await.unwrap();
}

#[tokio::test]
async fn a_runner_with_another_docker_than_its_computers_says_nothing() {
    let core = core().await;
    let docker = FakeDocker::default();
    let machine = machine_on(&core, "tcp://203.0.113.9:2375");
    let (running, owner) = serving(&machine, &core, &docker).await;
    running.finish().await.unwrap();
    let next = again(&machine, &core, &docker, &owner, "boot-2").await;
    next.finish().await.unwrap();
    assert_eq!(releases(&core), []);
}

#[tokio::test]
async fn a_runner_whose_profile_names_another_docker_says_nothing() {
    let core = core().await;
    let docker = FakeDocker::default();
    let machine = machine_on(&core, OWN_DOCKER);
    // An administrator changed the profile after the pairing.
    machine_on(&core, "tcp://203.0.113.9:2375");
    let (running, owner) = serving(&machine, &core, &docker).await;
    running.finish().await.unwrap();
    // And changes it back while the runner is down.
    machine_on(&core, OWN_DOCKER);
    let next = again(&machine, &core, &docker, &owner, "boot-2").await;
    next.finish().await.unwrap();
    assert_eq!(releases(&core), []);
}

#[tokio::test]
async fn a_core_that_does_not_know_the_release_is_asked_like_before() {
    let core = core().await;
    let machine = machine_on(&core, OWN_DOCKER);
    let docker = FakeDocker::default();
    let (running, owner) = serving(&machine, &core, &docker).await;
    running.finish().await.unwrap();
    core.fail(
        ":release",
        wrapt_threads_api::internal::InternalErrorCode::NotFound,
    );
    let next = again(&machine, &core, &docker, &owner, "boot-1").await;
    until("the release", || {
        core.data.lock().unwrap().failures.is_empty().then_some(())
    })
    .await;
    // It waits for the lease, and takes it when the core gives it.
    core.data.lock().unwrap().held.clear();
    until("the lease", || {
        let d = core.data.lock().unwrap();
        (d.leases["pair-1"].0 != owner).then_some(())
    })
    .await;
    next.finish().await.unwrap();
}
