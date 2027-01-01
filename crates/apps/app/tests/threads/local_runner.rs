//! The managed local runner's supervisor (OV2 items 6, 8, 10 and 11). A fake child and fake
//! seams stand in for the control plane: nothing here starts `wrapt-sandbox`. The real
//! process spawner is exercised with small shell scripts written into temp directories.
//! The lock test needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wrapt_core::Timestamp;
use wrapt_core::time::{Clock, SystemClock};

use async_trait::async_trait;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_app::local_runner::{
    AppLocalRunner, Child, ConsoleLaunch, ConsolePlan, CoreUrl, Deps, EnvSpec, FactsInput, Flavor,
    GATEWAY_TOKEN_VAR, HeldLock, Launch, LaunchPlan, ListenerPlan, Locator, LockSource,
    ManagedConsole, ManagedListener, ManagedSetting, PASS_THROUGH, PROTECTED_VAR, PgLock, Probe,
    ProcessDoctor, ProcessSpawner, RuntimeStatus, SettingSource, SpawnSpec, Spawned, Spawner,
    StatusStore, Supervisor, TOKEN_VAR, Timings, TokenIssuer, WP_BIN_VAR, after_drain,
    bind_managed, child_args, child_env, host_key_path, live_env_spec, plan_listener, redact,
    server_config_file,
};
use wrapt_threads_api::{LocalRunnerHost, LocalRunnerState, LocalRunnerStatus};

const ACCOUNT: Uuid = Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0001);

// ---- Fakes ---------------------------------------------------------------------------------

type Events = Arc<Mutex<Vec<(Instant, String)>>>;

fn events() -> Events {
    Arc::default()
}

fn names(events: &Events) -> Vec<String> {
    events
        .lock()
        .unwrap()
        .iter()
        .map(|(_, n)| n.clone())
        .collect()
}

#[derive(Clone, Default)]
struct Behavior {
    lines: Vec<String>,
    exit_after: Option<Duration>,
    ignore_term: bool,
    /// Names the child's `terminate` and `kill` events (`terminate:<label>`), to tell two
    /// children apart (LC1). Unset: plain `terminate` and `kill`.
    label: Option<&'static str>,
}

struct FakeSpawner {
    behaviors: Mutex<VecDeque<Behavior>>,
    specs: Mutex<Vec<SpawnSpec>>,
    events: Events,
}

impl FakeSpawner {
    fn new(events: &Events, behaviors: Vec<Behavior>) -> Arc<Self> {
        Arc::new(Self {
            behaviors: Mutex::new(behaviors.into()),
            specs: Mutex::default(),
            events: events.clone(),
        })
    }
    fn spawns(&self) -> usize {
        self.specs.lock().unwrap().len()
    }
}

struct FakeChild {
    exit: watch::Receiver<Option<String>>,
    tx: watch::Sender<Option<String>>,
    ignore_term: bool,
    events: Events,
    label: Option<&'static str>,
}

impl FakeChild {
    fn event(&self, what: &str) -> String {
        self.label
            .map_or_else(|| what.to_owned(), |label| format!("{what}:{label}"))
    }
}

#[async_trait]
impl Child for FakeChild {
    async fn wait(&mut self) -> String {
        loop {
            if let Some(d) = self.exit.borrow().clone() {
                return d;
            }
            if self.exit.changed().await.is_err() {
                return "gone".to_owned();
            }
        }
    }
    fn terminate(&mut self) {
        let event = self.event("terminate");
        self.events.lock().unwrap().push((Instant::now(), event));
        if !self.ignore_term {
            let _ = self.tx.send(Some("terminated".into()));
        }
    }
    fn kill(&mut self) {
        let event = self.event("kill");
        self.events.lock().unwrap().push((Instant::now(), event));
        let _ = self.tx.send(Some("killed".into()));
    }
}

#[async_trait]
impl Spawner for FakeSpawner {
    async fn spawn(&self, spec: &SpawnSpec) -> std::io::Result<Spawned> {
        self.specs.lock().unwrap().push(spec.clone());
        self.events
            .lock()
            .unwrap()
            .push((Instant::now(), "spawn".into()));
        let behavior = self
            .behaviors
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_default();
        let (tx, rx) = watch::channel(None);
        let (line_tx, lines) = mpsc::unbounded_channel();
        for line in &behavior.lines {
            // The fake child echoes the token it was given, as a careless controller might.
            let token = spec
                .env
                .iter()
                .find(|(k, _)| k == TOKEN_VAR)
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let _ = line_tx.send(line.replace("{token}", &token));
        }
        if let Some(after) = behavior.exit_after {
            let tx = tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                let _ = tx.send(Some("exit status: 1".into()));
                drop(line_tx);
            });
        } else {
            // Keep the pipe open until the child ends.
            let mut watcher = rx.clone();
            tokio::spawn(async move {
                let _ = watcher.changed().await;
                drop(line_tx);
            });
        }
        Ok(Spawned {
            child: Box::new(FakeChild {
                exit: rx,
                tx,
                ignore_term: behavior.ignore_term,
                events: self.events.clone(),
                label: behavior.label,
            }),
            lines,
        })
    }
}

#[derive(Default)]
struct FakeSetting {
    value: Mutex<ManagedSetting>,
    events: Events,
}

impl FakeSetting {
    fn new(enabled: bool) -> Arc<Self> {
        Self::with_events(enabled, &events())
    }
    fn with_events(enabled: bool, events: &Events) -> Arc<Self> {
        Arc::new(Self {
            value: Mutex::new(ManagedSetting {
                enabled,
                stopping: false,
                service_account_id: Some(ACCOUNT),
                setting_up: false,
            }),
            events: events.clone(),
        })
    }
    fn set(&self, enabled: bool) {
        self.value.lock().unwrap().enabled = enabled;
    }
    /// A disable was requested (from any process): the phase becomes `stopping`.
    fn request_disable(&self) {
        self.value.lock().unwrap().stopping = true;
    }
    fn get(&self) -> ManagedSetting {
        self.value.lock().unwrap().clone()
    }
}

/// The managed console gateway's service account (LC1).
const CONSOLE_ACCOUNT: Uuid = Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0c01);

#[async_trait]
impl SettingSource for FakeSetting {
    async fn read(&self) -> Result<ManagedSetting, String> {
        Ok(self.get())
    }
    async fn ensure_console_account(&self) -> Result<Uuid, String> {
        Ok(CONSOLE_ACCOUNT)
    }
    async fn finish_disable(&self) -> Result<(), String> {
        self.events
            .lock()
            .unwrap()
            .push((Instant::now(), "finish_disable".into()));
        let mut v = self.value.lock().unwrap();
        v.enabled = false;
        v.stopping = false;
        Ok(())
    }
}

#[derive(Default)]
struct FakeTokens {
    issued: Mutex<Vec<(Uuid, String)>>,
    revoked: Mutex<Vec<Uuid>>,
    events: Events,
}

#[async_trait]
impl TokenIssuer for FakeTokens {
    async fn issue(&self, account: Uuid) -> Result<String, String> {
        let mut issued = self.issued.lock().unwrap();
        let token = format!("wpl_sa_secret{}", issued.len() + 1);
        issued.push((account, token.clone()));
        Ok(token)
    }
    async fn revoke(&self, account: Uuid) -> Result<(), String> {
        self.events
            .lock()
            .unwrap()
            .push((Instant::now(), "revoke".into()));
        self.revoked.lock().unwrap().push(account);
        Ok(())
    }
}

#[derive(Default)]
struct FakeProbe {
    active: Arc<AtomicU64>,
    /// When the controller last announced; `None` before any announce.
    announced_at: Mutex<Option<Timestamp>>,
    /// How many times the supervisor asked Threads to stop the sandboxes.
    stops: AtomicU64,
    /// When set, the sandboxes end only because they were asked to stop: this long after the
    /// stop request the active count drops to zero (a workload that never expires by itself).
    release_after_stop: Mutex<Option<Duration>>,
    events: Events,
}

impl FakeProbe {
    fn announce_now(&self) {
        *self.announced_at.lock().unwrap() = Some(SystemClock.now());
    }
    fn announce_at(&self, at: Timestamp) {
        *self.announced_at.lock().unwrap() = Some(at);
    }
}

#[async_trait]
impl Probe for FakeProbe {
    async fn active_sandboxes(&self) -> Result<u64, String> {
        Ok(self.active.load(Ordering::SeqCst))
    }
    async fn stop_sandboxes(&self) -> Result<u64, String> {
        self.events
            .lock()
            .unwrap()
            .push((Instant::now(), "stop_sandboxes".into()));
        self.stops.fetch_add(1, Ordering::SeqCst);
        let active = self.active.load(Ordering::SeqCst);
        let release = *self.release_after_stop.lock().unwrap();
        if let (Some(after), true) = (release, active > 0) {
            // The workload ends after the stop, never before it.
            let active = self.active.clone();
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                active.store(0, Ordering::SeqCst);
            });
        }
        Ok(active)
    }
    async fn announced_since(&self, since: Timestamp) -> bool {
        self.announced_at
            .lock()
            .unwrap()
            .is_some_and(|at| at >= since)
    }
}

/// One lock for every supervisor that shares it.
#[derive(Default)]
struct FakeLock {
    taken: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
}

impl FakeLock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            taken: Arc::default(),
            alive: Arc::new(AtomicBool::new(true)),
        })
    }
}

struct FakeHeld {
    taken: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
}

impl Drop for FakeHeld {
    fn drop(&mut self) {
        self.taken.store(false, Ordering::SeqCst);
    }
}

#[async_trait]
impl HeldLock for FakeHeld {
    async fn alive(&mut self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl LockSource for FakeLock {
    async fn try_acquire(&self) -> Result<Option<Box<dyn HeldLock>>, String> {
        if self.taken.swap(true, Ordering::SeqCst) {
            return Ok(None);
        }
        Ok(Some(Box::new(FakeHeld {
            taken: self.taken.clone(),
            alive: self.alive.clone(),
        })))
    }
}

/// The shared runtime status, one per cluster (the settings row in production).
#[derive(Default)]
struct FakeStatus {
    value: Mutex<(LocalRunnerStatus, Option<Timestamp>)>,
}

impl FakeStatus {
    fn started_at(&self) -> Option<Timestamp> {
        self.value.lock().unwrap().1
    }
}

#[async_trait]
impl StatusStore for FakeStatus {
    async fn write(&self, status: &RuntimeStatus) -> Result<(), String> {
        *self.value.lock().unwrap() = (
            LocalRunnerStatus {
                state: status.state,
                last_error: status.last_error.clone(),
            },
            status.child_started_at,
        );
        Ok(())
    }
    fn read(&self) -> LocalRunnerStatus {
        self.value.lock().unwrap().0.clone()
    }
}

struct FakeCore;

#[async_trait]
impl CoreUrl for FakeCore {
    async fn url(&self) -> Result<String, String> {
        Ok("http://127.0.0.1:4321".to_owned())
    }
}

fn parent_env() -> BTreeMap<String, String> {
    [
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/home/person.example"),
        ("USER", "person"),
        ("LANG", "en_US.UTF-8"),
        ("WRAPT_DATA_DIR", "/data"),
        ("WRAPT_CONFIG_DIR", "/config"),
        // Things the child must never inherit.
        ("WRAPT__DB__URL", "postgres://secret.example/db"),
        ("WRAPT__IDENTITY__SESSION_KEY", "very-secret"),
        ("ANTHROPIC_API_KEY", "sk-secret"),
        ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect()
}

fn env_spec() -> EnvSpec {
    EnvSpec {
        sandbox_program: PathBuf::from("/opt/wrapt/wrapt-sandbox"),
        server_config: PathBuf::from("/config/default.toml"),
        run_root: PathBuf::from("/srv/wrapt/var/runner"),
        toolchain_dir: Some(PathBuf::from("/opt/wrapt/toolchain")),
        parent_env: parent_env(),
        protected_dirs: Vec::new(),
        extra_path: String::new(),
        wp_bin: None,
        rebind_from: "host:laptop.example".to_owned(),
    }
}

fn fast() -> Timings {
    Timings {
        poll: Duration::from_millis(40),
        backoff_min: Duration::from_millis(30),
        backoff_max: Duration::from_millis(120),
        window: Duration::from_secs(30),
        max_failures: 5,
        drain_disable: Duration::from_millis(400),
        drain_shutdown: Duration::from_millis(250),
        drain_poll: Duration::from_millis(10),
        term_grace: Duration::from_millis(120),
        term_grace_shutdown: Duration::from_millis(60),
    }
}

struct Rig {
    supervisor: Arc<Supervisor>,
    spawner: Arc<FakeSpawner>,
    setting: Arc<FakeSetting>,
    tokens: Arc<FakeTokens>,
    probe: Arc<FakeProbe>,
    status: Arc<FakeStatus>,
    events: Events,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

fn rig_with(
    lock: &Arc<FakeLock>,
    events: &Events,
    behaviors: Vec<Behavior>,
    enabled: bool,
    timings: Timings,
) -> Rig {
    rig_shared(
        lock,
        events,
        &FakeSetting::with_events(enabled, events),
        &Arc::default(),
        behaviors,
        timings,
    )
}

/// A supervisor over a setting and a status that other supervisors may share (the settings rows
/// of one database).
fn rig_shared(
    lock: &Arc<FakeLock>,
    events: &Events,
    setting: &Arc<FakeSetting>,
    status: &Arc<FakeStatus>,
    behaviors: Vec<Behavior>,
    timings: Timings,
) -> Rig {
    rig_launch(
        lock,
        events,
        setting,
        status,
        behaviors,
        timings,
        Arc::new(env_spec()),
    )
}

/// As [`rig_shared`] with the command and environment from `launch`.
fn rig_launch(
    lock: &Arc<FakeLock>,
    events: &Events,
    setting: &Arc<FakeSetting>,
    status: &Arc<FakeStatus>,
    behaviors: Vec<Behavior>,
    timings: Timings,
    launch: Arc<dyn Launch>,
) -> Rig {
    let spawner = FakeSpawner::new(events, behaviors);
    let tokens = Arc::new(FakeTokens {
        events: events.clone(),
        ..FakeTokens::default()
    });
    let probe = Arc::new(FakeProbe {
        events: events.clone(),
        ..FakeProbe::default()
    });
    let supervisor = Supervisor::new(
        Deps {
            spawner: spawner.clone(),
            setting: setting.clone(),
            tokens: tokens.clone(),
            probe: probe.clone(),
            lock: lock.clone(),
            core: Arc::new(FakeCore),
            status: status.clone(),
            env: launch,
            clock: Arc::new(SystemClock),
        },
        timings,
    );
    let cancel = CancellationToken::new();
    let task = {
        let (s, c) = (supervisor.clone(), cancel.clone());
        tokio::spawn(async move { s.run(c).await })
    };
    Rig {
        supervisor,
        spawner,
        setting: setting.clone(),
        tokens,
        probe,
        status: status.clone(),
        events: events.clone(),
        cancel,
        task,
    }
}

fn rig(behaviors: Vec<Behavior>, enabled: bool, timings: Timings) -> Rig {
    rig_with(&FakeLock::new(), &events(), behaviors, enabled, timings)
}

impl Rig {
    async fn finish(self) {
        self.cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.task).await;
    }
}

async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// ---- G1: the command, the environment, the token -----------------------------------------------

#[test]
fn the_child_command_is_control_for_the_managed_profile_with_the_servers_own_config() {
    let args = child_args(
        "http://127.0.0.1:4321",
        Path::new("/config/default.toml"),
        Path::new("/srv/wrapt/var/runner/host_key"),
        "host:laptop.example",
    );
    assert_eq!(
        args,
        [
            "control",
            "--runner",
            "managed-local",
            "--core-url",
            "http://127.0.0.1:4321",
            "--server-config",
            "/config/default.toml",
            "--host-key",
            "/srv/wrapt/var/runner/host_key",
            "--rebind-from",
            "host:laptop.example",
        ]
    );
}

#[test]
fn the_child_environment_is_the_allow_list_and_nothing_else() {
    let env = child_env(&env_spec(), "wpl_sa_tok");
    let keys: BTreeSet<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
    let expected: BTreeSet<&str> = [
        "WRAPT__RUNNERS__HOST__ENABLED",
        "WRAPT__RUNNERS__HOST__ACKNOWLEDGE_SERVER_USER",
        "WRAPT__RUNNERS__HOST__ALLOW_HOST_DAEMON",
        "WRAPT__RUNNERS__HOST__ROOT",
        "WRAPT__RUNNERS__HOST__TOOLCHAIN_DIR",
        "WRAPT_SANDBOX_CORE_TOKEN",
        "WRAPT_DATA_DIR",
        "WRAPT_CONFIG_DIR",
        "PATH",
        "HOME",
        "USER",
        "LANG",
    ]
    .into_iter()
    .collect();
    assert_eq!(keys, expected);
    let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    assert_eq!(get("WRAPT__RUNNERS__HOST__ENABLED"), Some("true"));
    assert_eq!(
        get("WRAPT__RUNNERS__HOST__ACKNOWLEDGE_SERVER_USER"),
        Some("true")
    );
    assert_eq!(get("WRAPT__RUNNERS__HOST__ALLOW_HOST_DAEMON"), Some("true"));
    assert_eq!(
        get("WRAPT__RUNNERS__HOST__ROOT"),
        Some("/srv/wrapt/var/runner")
    );
    assert_eq!(get(TOKEN_VAR), Some("wpl_sa_tok"));
    // The server's secrets are not passed on.
    assert!(env.iter().all(|(_, v)| !v.contains("secret")));
}

#[test]
fn pass_through_variables_the_server_does_not_have_are_left_out() {
    let mut spec = env_spec();
    spec.parent_env.clear();
    spec.toolchain_dir = None;
    let env = child_env(&spec, "t");
    let keys: BTreeSet<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
    for name in PASS_THROUGH {
        assert!(!keys.contains(name), "{name}");
    }
    assert!(!keys.contains("WRAPT__RUNNERS__HOST__TOOLCHAIN_DIR"));
    assert!(keys.contains(TOKEN_VAR));
}

#[test]
fn redaction_removes_the_token_and_leaves_other_text() {
    assert_eq!(
        redact("auth wpl_sa_x failed", "wpl_sa_x"),
        "auth [redacted] failed"
    );
    assert_eq!(redact("nothing here", ""), "nothing here");
}

#[tokio::test]
async fn start_spawns_the_control_command_with_the_token_in_the_environment_only() {
    let r = rig(vec![], true, fast());
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    let spec = r.spawner.specs.lock().unwrap()[0].clone();
    let token = r.tokens.issued.lock().unwrap()[0].clone();
    assert_eq!(
        token.0, ACCOUNT,
        "the token is issued for the recorded account"
    );
    assert_eq!(spec.program, PathBuf::from("/opt/wrapt/wrapt-sandbox"));
    // OV3 G1: the key lives under the run root, and the old identity is the hostname's. Then
    // (2026-12-10) the incarnation id the supervisor records and this process as the parent.
    let base = child_args(
        "http://127.0.0.1:4321",
        Path::new("/config/default.toml"),
        &host_key_path(Path::new("/srv/wrapt/var/runner")),
        "host:laptop.example",
    );
    assert_eq!(spec.args[..base.len()], base[..]);
    let rest = &spec.args[base.len()..];
    assert_eq!(rest.len(), 4, "{rest:?}");
    assert_eq!(rest[0], "--owner-id");
    assert!(
        rest[1]
            .strip_prefix("cp-")
            .is_some_and(|id| Uuid::parse_str(id).is_ok()),
        "{rest:?}"
    );
    assert_eq!(
        rest[2..],
        ["--parent-pid".to_owned(), std::process::id().to_string()]
    );
    assert!(
        spec.args
            .windows(2)
            .any(|w| w[0] == "--host-key" && w[1] == "/srv/wrapt/var/runner/host_key")
    );
    assert!(
        spec.args
            .windows(2)
            .any(|w| w[0] == "--rebind-from" && w[1] == "host:laptop.example")
    );
    assert!(
        spec.args.iter().all(|a| !a.contains(&token.1)),
        "no token in argv"
    );
    assert!(!format!("{spec:?}").contains(&token.1), "no token in Debug");
    assert!(
        spec.env
            .iter()
            .any(|(k, v)| k == TOKEN_VAR && *v == token.1)
    );
    r.finish().await;
}

#[test]
fn child_output_is_redacted_before_it_is_logged_and_never_reaches_last_error() {
    // A current-thread runtime keeps the spawned pump on this thread, so the thread-local
    // subscriber sees its lines.
    let captured: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let layer = Capture(captured.clone());
    let subscriber =
        tracing_subscriber::layer::SubscriberExt::with(tracing_subscriber::registry(), layer);
    let _guard = tracing::subscriber::set_default(subscriber);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let r = rig(
            vec![Behavior {
                lines: vec!["hello".into(), "bearer {token} rejected".into()],
                exit_after: Some(Duration::from_millis(60)),
                ..Behavior::default()
            }],
            true,
            fast(),
        );
        r.supervisor.start().await.unwrap();
        until("the failure", || r.supervisor.state().last_error.is_some()).await;
        let token = r.tokens.issued.lock().unwrap()[0].1.clone();
        let error = r.supervisor.state().last_error.unwrap();
        assert!(!error.contains(&token), "{error}");
        assert!(error.contains("[redacted]"), "{error}");
        r.finish().await;
        let lines = captured.lock().unwrap().clone();
        let child_lines: Vec<_> = lines.iter().filter(|(t, _)| t == "local_runner").collect();
        assert!(child_lines.iter().any(|(_, m)| m == "hello"), "{lines:?}");
        assert!(
            lines.iter().all(|(_, m)| !m.contains(&token)),
            "the token reached the log: {lines:?}"
        );
    });
}

struct Capture(Arc<Mutex<Vec<(String, String)>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        self.0
            .lock()
            .unwrap()
            .push((event.metadata().target().to_owned(), message.0));
    }
}

// ---- G1: restarts ------------------------------------------------------------------------------

#[tokio::test]
async fn each_start_issues_a_fresh_token() {
    let crash = Behavior {
        exit_after: Some(Duration::from_millis(20)),
        ..Behavior::default()
    };
    let r = rig(vec![crash.clone(), crash], true, fast());
    r.supervisor.start().await.unwrap();
    until("three spawns", || r.spawner.spawns() >= 3).await;
    let issued = r.tokens.issued.lock().unwrap().clone();
    let distinct: BTreeSet<_> = issued.iter().map(|(_, t)| t.clone()).collect();
    assert_eq!(distinct.len(), issued.len());
    assert!(issued.iter().all(|(a, _)| *a == ACCOUNT));
    r.finish().await;
}

#[tokio::test]
async fn restarts_back_off_and_five_crashes_give_failed_with_the_last_error_line() {
    let crash = Behavior {
        lines: vec!["boom: cannot reach the core".into()],
        exit_after: Some(Duration::from_millis(5)),
        ..Behavior::default()
    };
    let r = rig(vec![crash; 10], true, fast());
    r.supervisor.start().await.unwrap();
    until("failed", || {
        r.supervisor.state().state == LocalRunnerState::Failed
    })
    .await;
    let state = r.supervisor.state();
    assert_eq!(
        state.last_error.as_deref(),
        Some("boom: cannot reach the core")
    );
    assert_eq!(r.spawner.spawns(), 5);
    // The gaps between starts grow (1x, 2x, 4x, then the cap) and never exceed the cap by much.
    let spawns: Vec<Instant> = r
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, n)| n == "spawn")
        .map(|(t, _)| *t)
        .collect();
    let gaps: Vec<Duration> = spawns.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps[0] >= Duration::from_millis(30), "{gaps:?}");
    assert!(gaps[1] >= Duration::from_millis(60), "{gaps:?}");
    assert!(gaps[2] >= Duration::from_millis(120), "{gaps:?}");
    assert!(gaps[3] >= Duration::from_millis(120), "{gaps:?}");
    // No sixth start: it stays failed.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(r.spawner.spawns(), 5);
    assert_eq!(r.supervisor.state().state, LocalRunnerState::Failed);
    r.finish().await;
}

#[tokio::test]
async fn a_new_start_after_failed_tries_again() {
    let crash = Behavior {
        exit_after: Some(Duration::from_millis(5)),
        ..Behavior::default()
    };
    let mut behaviors = vec![crash; 5];
    behaviors.push(Behavior::default());
    let r = rig(behaviors, true, fast());
    r.supervisor.start().await.unwrap();
    until("failed", || {
        r.supervisor.state().state == LocalRunnerState::Failed
    })
    .await;
    r.supervisor.start().await.unwrap();
    until("a sixth spawn", || r.spawner.spawns() == 6).await;
    r.finish().await;
}

#[tokio::test]
async fn a_missing_service_account_is_a_failure_not_a_spawn() {
    let r = rig(vec![], true, fast());
    r.setting.value.lock().unwrap().service_account_id = None;
    r.supervisor.start().await.unwrap();
    until("the error", || r.supervisor.state().last_error.is_some()).await;
    assert_eq!(r.spawner.spawns(), 0);
    r.finish().await;
}

#[tokio::test]
async fn starting_while_the_setting_is_off_spawns_nothing() {
    let r = rig(vec![], false, fast());
    r.supervisor.start().await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(r.spawner.spawns(), 0);
    assert_eq!(r.supervisor.state().state, LocalRunnerState::Off);
    r.finish().await;
}

#[tokio::test]
async fn running_follows_the_announce() {
    let r = rig(vec![], true, fast());
    r.supervisor.start().await.unwrap();
    until("starting", || {
        r.supervisor.state().state == LocalRunnerState::Starting
    })
    .await;
    r.probe.announce_now();
    until("running", || {
        r.supervisor.state().state == LocalRunnerState::Running
    })
    .await;
    r.finish().await;
}

#[tokio::test]
async fn an_announce_older_than_the_restart_does_not_make_it_running() {
    let r = rig(vec![], true, fast());
    r.supervisor.start().await.unwrap();
    until("starting", || {
        r.supervisor.state().state == LocalRunnerState::Starting
    })
    .await;
    r.probe.announce_now();
    until("running", || {
        r.supervisor.state().state == LocalRunnerState::Running
    })
    .await;
    // The announce stays recorded, but the new child has not made it.
    r.setting.request_disable();
    until("the disable is finished", || !r.setting.get().enabled).await;
    until("off", || {
        r.supervisor.state().state == LocalRunnerState::Off
    })
    .await;
    r.setting.set(true);
    r.supervisor.start().await.unwrap();
    until("the second spawn", || r.spawner.spawns() == 2).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.supervisor.state().state, LocalRunnerState::Starting);
    // An announce stamped before the new start does not count either.
    r.probe.announce_at(
        Timestamp::from_microsecond(SystemClock.now().as_microsecond() - 60_000_000).unwrap(),
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.supervisor.state().state, LocalRunnerState::Starting);
    r.probe.announce_now();
    until("running again", || {
        r.supervisor.state().state == LocalRunnerState::Running
    })
    .await;
    r.finish().await;
}

#[tokio::test]
async fn the_supervisor_boots_the_child_when_the_setting_is_already_on() {
    let r = rig(vec![], true, fast());
    until("a boot spawn without a start call", || {
        r.spawner.spawns() == 1
    })
    .await;
    r.finish().await;
}

// ---- G1: the lock ------------------------------------------------------------------------------

#[tokio::test]
async fn only_the_lock_holder_spawns() {
    let lock = FakeLock::new();
    let ev = events();
    let a = rig_with(&lock, &ev, vec![], true, fast());
    let b = rig_with(&lock, &ev, vec![], true, fast());
    until("one spawn", || a.spawner.spawns() + b.spawner.spawns() >= 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(a.spawner.spawns() + b.spawner.spawns(), 1);
    a.supervisor.start().await.unwrap();
    b.supervisor.start().await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(a.spawner.spawns() + b.spawner.spawns(), 1);
    a.finish().await;
    b.finish().await;
}

#[tokio::test]
async fn a_process_without_the_lock_learns_of_the_disable_within_the_poll_interval() {
    let lock = FakeLock::new();
    let ev = events();
    let setting = FakeSetting::with_events(true, &ev);
    let status = Arc::<FakeStatus>::default();
    let holder = rig_shared(&lock, &ev, &setting, &status, vec![], fast());
    until("the holder runs", || holder.spawner.spawns() == 1).await;
    let other = rig_shared(&lock, &ev, &setting, &status, vec![], fast());
    until("the other waits", || {
        other.supervisor.state().state == LocalRunnerState::Starting
    })
    .await;
    assert_eq!(other.spawner.spawns(), 0);
    // The disable arrives through the setting only (each process reads the same one).
    setting.request_disable();
    let before = Instant::now();
    until("the other reports stopping or off", || {
        matches!(
            other.supervisor.state().state,
            LocalRunnerState::Stopping | LocalRunnerState::Off
        )
    })
    .await;
    assert!(
        before.elapsed() < Duration::from_millis(40 * 6),
        "{:?}",
        before.elapsed()
    );
    until("the holder stopped its child and finished", || {
        !setting.get().enabled
    })
    .await;
    until("both are off", || {
        holder.supervisor.state().state == LocalRunnerState::Off
            && other.supervisor.state().state == LocalRunnerState::Off
    })
    .await;
    assert!(names(&ev).contains(&"terminate".to_owned()));
    // The lock is free again: an enable elsewhere takes it over.
    setting.set(true);
    until("a second spawn by whoever got the lock", || {
        holder.spawner.spawns() + other.spawner.spawns() == 2
    })
    .await;
    holder.finish().await;
    other.finish().await;
}

#[tokio::test]
async fn a_lost_lock_stops_the_controller_without_waiting() {
    let lock = FakeLock::new();
    let r = rig_with(&lock, &events(), vec![], true, fast());
    r.probe.active.store(5, Ordering::SeqCst);
    until("the spawn", || r.spawner.spawns() == 1).await;
    let before = Instant::now();
    lock.alive.store(false, Ordering::SeqCst);
    until("the terminate", || {
        names(&r.events).contains(&"terminate".to_owned())
    })
    .await;
    assert!(
        before.elapsed() < Duration::from_millis(300),
        "no drain on a lost lock"
    );
    r.finish().await;
}

// ---- G5: clean stop ----------------------------------------------------------------------------

/// A disable runs the stop in order: the sandboxes are asked to stop, the drain waits for them
/// with the controller and the token untouched, then the controller ends, the account's tokens
/// are revoked, and only then does the setting go off.
#[tokio::test]
async fn a_disable_stops_the_sandboxes_drains_ends_the_controller_revokes_then_writes_off() {
    let r = rig(vec![], true, fast());
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    // Two sandboxes that end only because they are asked to stop, 150 ms after the request.
    r.probe.active.store(2, Ordering::SeqCst);
    *r.probe.release_after_stop.lock().unwrap() = Some(Duration::from_millis(150));
    let began = Instant::now();
    r.setting.request_disable();
    until("stopping", || {
        r.supervisor.state().state == LocalRunnerState::Stopping
    })
    .await;
    // While it drains: the controller has not been touched, no token issued or revoked, the
    // setting is still on (the account stays trusted).
    assert!(!names(&r.events).contains(&"terminate".to_owned()));
    assert!(r.tokens.revoked.lock().unwrap().is_empty());
    assert!(r.setting.get().enabled);
    assert_eq!(r.tokens.issued.lock().unwrap().len(), 1);
    until("the setting is off", || !r.setting.get().enabled).await;
    assert!(
        began.elapsed() >= Duration::from_millis(140),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(r.probe.stops.load(Ordering::SeqCst), 1);
    assert_eq!(
        names(&r.events),
        [
            "spawn",
            "stop_sandboxes",
            "terminate",
            "revoke",
            "finish_disable"
        ]
    );
    assert_eq!(*r.tokens.revoked.lock().unwrap(), [ACCOUNT]);
    assert_eq!(r.supervisor.state().state, LocalRunnerState::Off);
    // Nothing restarts.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(r.spawner.spawns(), 1);
    r.finish().await;
}

#[tokio::test]
async fn the_drain_is_bounded_and_a_child_that_ignores_sigterm_is_killed() {
    let r = rig(
        vec![Behavior {
            ignore_term: true,
            ..Behavior::default()
        }],
        true,
        fast(),
    );
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    r.probe.active.store(1, Ordering::SeqCst); // never drains
    let began = Instant::now();
    r.setting.request_disable();
    until("the setting is off", || !r.setting.get().enabled).await;
    let took = began.elapsed();
    assert!(took >= Duration::from_millis(390), "{took:?}");
    assert!(took < Duration::from_millis(1500), "{took:?}");
    assert_eq!(
        names(&r.events),
        [
            "spawn",
            "stop_sandboxes",
            "terminate",
            "kill",
            "revoke",
            "finish_disable"
        ]
    );
    assert_eq!(r.supervisor.state().state, LocalRunnerState::Off);
    r.finish().await;
}

/// The call that wakes the supervisor never waits for the drain.
#[tokio::test]
async fn stop_wakes_the_loop_and_returns_at_once_while_the_drain_runs() {
    // A poll tick that starts the drain first is fine: the loop serves `stop` during it.
    let r = rig(vec![], true, fast());
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    r.probe.active.store(1, Ordering::SeqCst); // drains for the whole bound
    r.setting.request_disable();
    let began = Instant::now();
    r.supervisor.stop().await.unwrap();
    assert!(
        began.elapsed() < Duration::from_millis(150),
        "{:?}",
        began.elapsed()
    );
    until("stopping", || {
        r.supervisor.state().state == LocalRunnerState::Stopping
    })
    .await;
    r.probe.active.store(0, Ordering::SeqCst);
    until("the setting is off", || !r.setting.get().enabled).await;
    r.finish().await;
}

/// A `stop` sent while the shutdown drain runs is acknowledged by the loop, not dropped with the
/// inbox after the drain.
#[tokio::test]
async fn stop_is_acked_at_once_while_the_shutdown_drain_runs() {
    let r = rig(
        vec![],
        true,
        Timings {
            drain_shutdown: Duration::from_secs(60),
            ..fast()
        },
    );
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    r.probe.active.store(1, Ordering::SeqCst); // drains for the whole bound
    r.cancel.cancel();
    until("stopping", || {
        r.supervisor.state().state == LocalRunnerState::Stopping
    })
    .await;
    let acked = tokio::time::timeout(Duration::from_secs(5), r.supervisor.stop()).await;
    assert!(matches!(acked, Ok(Ok(()))), "{acked:?}");
    r.probe.active.store(0, Ordering::SeqCst);
    let ended = tokio::time::timeout(Duration::from_secs(5), r.task).await;
    assert!(ended.is_ok(), "the loop did not end");
}

/// A shutdown while a disable drain is in flight cuts the drain to the shutdown bound and the
/// stop runs once, not once for the disable and again for the shutdown.
#[tokio::test]
async fn a_shutdown_cuts_a_disable_drain_in_flight_to_the_shutdown_bound_and_stops_once() {
    let r = rig(
        vec![],
        true,
        Timings {
            drain_disable: Duration::from_secs(60),
            ..fast()
        },
    );
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    r.probe.active.store(1, Ordering::SeqCst); // never drains
    r.setting.request_disable();
    r.supervisor.stop().await.unwrap();
    until("the disable drain", || {
        r.supervisor.state().state == LocalRunnerState::Stopping
            && names(&r.events).contains(&"stop_sandboxes".to_owned())
    })
    .await;
    r.cancel.cancel();
    let ended = tokio::time::timeout(Duration::from_secs(10), r.task).await;
    assert!(ended.is_ok(), "the shutdown waited for the disable bound");
    assert_eq!(
        names(&r.events),
        [
            "spawn",
            "stop_sandboxes",
            "terminate",
            "revoke",
            "finish_disable"
        ]
    );
    assert_eq!(r.supervisor.state().state, LocalRunnerState::Off);
}

/// A `start` that waits behind a drain the shutdown then cuts must not be reported as done: once
/// the shutdown began the caller learns the supervisor is not running.
#[tokio::test]
async fn a_start_queued_behind_a_drain_the_shutdown_cuts_is_refused() {
    let r = rig(
        vec![],
        true,
        Timings {
            drain_disable: Duration::from_secs(60),
            ..fast()
        },
    );
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    r.probe.active.store(1, Ordering::SeqCst); // never drains
    r.setting.request_disable();
    r.supervisor.stop().await.unwrap();
    until("the disable drain", || {
        r.supervisor.state().state == LocalRunnerState::Stopping
    })
    .await;
    let supervisor = r.supervisor.clone();
    let handle = tokio::spawn(async move { supervisor.start().await });
    // The loop serves the inbox during the drain, so the start is delivered and queued behind it
    // (this sleep lets the call arrive; it is not a timing assertion).
    tokio::time::sleep(Duration::from_millis(200)).await;
    r.cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(10), handle)
        .await
        .expect("the start ended")
        .expect("the start task did not panic");
    assert_eq!(result.unwrap_err().code, "local_runner_unavailable");
    let ended = tokio::time::timeout(Duration::from_secs(10), r.task).await;
    assert!(ended.is_ok(), "the task ended");
}

/// A poll tick that finds the disable runs the drain; a `stop` that arrives meanwhile is still
/// acknowledged at once, not after the drain's bound.
#[tokio::test]
async fn stop_is_acked_at_once_while_a_poll_triggered_drain_runs() {
    let r = rig(vec![], true, fast());
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    r.probe.active.store(1, Ordering::SeqCst); // drains for the whole bound
    r.setting.request_disable();
    // No `stop` yet: the next poll tick starts the drain by itself.
    until("the poll-triggered drain", || {
        r.supervisor.state().state == LocalRunnerState::Stopping
    })
    .await;
    let began = Instant::now();
    r.supervisor.stop().await.unwrap();
    assert!(
        began.elapsed() < Duration::from_millis(150),
        "{:?}",
        began.elapsed()
    );
    r.probe.active.store(0, Ordering::SeqCst);
    until("the setting is off", || !r.setting.get().enabled).await;
    assert_eq!(
        names(&r.events),
        [
            "spawn",
            "stop_sandboxes",
            "terminate",
            "revoke",
            "finish_disable"
        ]
    );
    r.finish().await;
}

#[tokio::test]
async fn a_stop_with_nothing_running_returns_at_once() {
    let r = rig(vec![], false, fast());
    let began = Instant::now();
    r.supervisor.stop().await.unwrap();
    assert!(began.elapsed() < Duration::from_millis(200));
    r.finish().await;
}

/// Shutdown asks the sandboxes to stop, drains for the shorter bound, ends the controller and
/// revokes the tokens, but does not finish a disable (the setting stays on for the next boot).
#[tokio::test]
async fn shutdown_asks_the_sandboxes_to_stop_drains_for_the_shorter_bound_and_revokes() {
    let r = rig(vec![], true, fast());
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    r.probe.active.store(1, Ordering::SeqCst);
    let began = Instant::now();
    r.cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5), r.task)
        .await
        .unwrap()
        .unwrap();
    let took = began.elapsed();
    assert!(took >= Duration::from_millis(240), "{took:?}");
    assert!(took < Duration::from_millis(800), "{took:?}");
    assert_eq!(
        names(&r.events),
        ["spawn", "stop_sandboxes", "terminate", "revoke"]
    );
    assert!(r.setting.get().enabled, "the setting is left as it was");
}

/// With no sandbox active the shutdown does not wait at all, and a controller that
/// leaves on SIGTERM costs nothing more.
#[tokio::test]
async fn shutdown_with_no_active_sandbox_returns_promptly() {
    let r = rig(vec![], true, fast());
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    let began = Instant::now();
    r.cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5), r.task)
        .await
        .unwrap()
        .unwrap();
    assert!(
        began.elapsed() < Duration::from_millis(150),
        "{:?}",
        began.elapsed()
    );
    assert!(names(&r.events).contains(&"terminate".to_owned()));
}

/// Shutdown's grace is shorter than a disable's, so the whole stop fits the task drain budget.
#[tokio::test]
async fn shutdown_uses_the_shorter_grace_for_a_controller_that_ignores_sigterm() {
    let r = rig(
        vec![Behavior {
            ignore_term: true,
            ..Behavior::default()
        }],
        true,
        Timings {
            term_grace: Duration::from_millis(1500),
            ..fast()
        },
    );
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    let began = Instant::now();
    r.cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5), r.task)
        .await
        .unwrap()
        .unwrap();
    assert!(
        began.elapsed() < Duration::from_millis(600),
        "{:?}",
        began.elapsed()
    );
    assert!(names(&r.events).contains(&"kill".to_owned()));
}

#[tokio::test]
async fn a_controller_that_dies_during_the_drain_ends_the_wait() {
    let r = rig(
        vec![Behavior {
            exit_after: Some(Duration::from_millis(60)),
            ..Behavior::default()
        }],
        true,
        fast(),
    );
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    r.probe.active.store(1, Ordering::SeqCst);
    let began = Instant::now();
    r.setting.request_disable();
    until("the setting is off", || !r.setting.get().enabled).await;
    assert!(
        began.elapsed() < Duration::from_millis(300),
        "{:?}",
        began.elapsed()
    );
    r.finish().await;
}

/// B4: a disable asked of a process that does not hold the lock changes nothing
/// there: no stop requests, no revoke, the setting (the account's trust) stays on until the
/// holder has drained and finished.
#[tokio::test]
async fn a_disable_seen_by_a_process_without_the_lock_waits_for_the_holder() {
    let lock = FakeLock::new();
    let ev = events();
    let setting = FakeSetting::with_events(true, &ev);
    let status = Arc::<FakeStatus>::default();
    let holder = rig_shared(&lock, &ev, &setting, &status, vec![], fast());
    until("the holder runs", || holder.spawner.spawns() == 1).await;
    let other = rig_shared(&lock, &ev, &setting, &status, vec![], fast());
    holder.probe.active.store(1, Ordering::SeqCst);
    other.probe.active.store(1, Ordering::SeqCst);
    setting.request_disable();
    until("the holder is stopping", || {
        holder.supervisor.state().state == LocalRunnerState::Stopping
    })
    .await;
    // The other process sees the same phase and does nothing of its own.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(other.probe.stops.load(Ordering::SeqCst), 0);
    assert!(other.tokens.revoked.lock().unwrap().is_empty());
    assert!(
        setting.get().enabled,
        "the account stays trusted while the holder drains"
    );
    assert!(!names(&ev).contains(&"finish_disable".to_owned()));
    // The holder's drain ends; it finishes the disable.
    holder.probe.active.store(0, Ordering::SeqCst);
    until("the setting is off", || !setting.get().enabled).await;
    assert_eq!(holder.tokens.revoked.lock().unwrap().len(), 1);
    assert_eq!(
        names(&ev).iter().filter(|n| *n == "finish_disable").count(),
        1
    );
    holder.finish().await;
    other.finish().await;
}

/// The phase cannot stick: when no controller runs (the server was down, or it failed), whoever
/// takes the lock finishes the disable.
#[tokio::test]
async fn a_disable_with_no_controller_is_finished_by_whoever_takes_the_lock() {
    let ev = events();
    let setting = FakeSetting::with_events(true, &ev);
    setting.request_disable();
    let r = rig_shared(
        &FakeLock::new(),
        &ev,
        &setting,
        &Arc::default(),
        vec![],
        fast(),
    );
    until("the setting is off", || !setting.get().enabled).await;
    assert_eq!(
        r.spawner.spawns(),
        0,
        "no controller is started for a stopping runner"
    );
    assert_eq!(names(&ev), ["stop_sandboxes", "revoke", "finish_disable"]);
    assert_eq!(r.supervisor.state().state, LocalRunnerState::Off);
    r.finish().await;
}

// ---- The shared runtime status ----------------------------------------------

/// A process that does not hold the lock reports what the holder wrote, so it shows `running`
/// when the controller announced.
#[tokio::test]
async fn a_process_without_the_lock_reports_running_from_the_status_key() {
    let lock = FakeLock::new();
    let ev = events();
    let setting = FakeSetting::with_events(true, &ev);
    let status = Arc::<FakeStatus>::default();
    let holder = rig_shared(&lock, &ev, &setting, &status, vec![], fast());
    until("the holder spawned", || holder.spawner.spawns() == 1).await;
    let other = rig_shared(&lock, &ev, &setting, &status, vec![], fast());
    until("both say starting", || {
        holder.supervisor.state().state == LocalRunnerState::Starting
            && other.supervisor.state().state == LocalRunnerState::Starting
    })
    .await;
    holder.probe.announce_now();
    until("the other reports running", || {
        other.supervisor.state().state == LocalRunnerState::Running
    })
    .await;
    assert_eq!(other.spawner.spawns(), 0);
    holder.finish().await;
    other.finish().await;
}

#[tokio::test]
async fn the_holder_writes_the_child_start_and_the_last_error_to_the_status_key() {
    let r = rig(
        vec![Behavior {
            lines: vec!["fatal: no toolchain".into()],
            exit_after: Some(Duration::from_millis(20)),
            ..Behavior::default()
        }],
        true,
        fast(),
    );
    until("the first failure is on the key", || {
        r.status.read().last_error.as_deref() == Some("fatal: no toolchain")
    })
    .await;
    let started = r.status.started_at().expect("the start is recorded");
    assert!(started <= SystemClock.now());
    r.finish().await;
}

// ---- G1, G5: the real process spawner with fake controllers ------------------------------------

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

async fn read_pid(path: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "no pid in {}", path.display());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn real_rig(
    program: PathBuf,
    probe: Arc<dyn Probe>,
    timings: Timings,
) -> (
    Arc<Supervisor>,
    Arc<FakeSetting>,
    CancellationToken,
    tokio::task::JoinHandle<()>,
) {
    let setting = FakeSetting::new(true);
    let mut env = env_spec();
    env.sandbox_program = program;
    env.parent_env
        .insert("PATH".into(), std::env::var("PATH").unwrap_or_default());
    let supervisor = Supervisor::new(
        Deps {
            spawner: Arc::new(ProcessSpawner),
            setting: setting.clone(),
            tokens: Arc::new(FakeTokens::default()),
            probe,
            lock: FakeLock::new(),
            core: Arc::new(FakeCore),
            status: Arc::new(FakeStatus::default()),
            env: Arc::new(env),
            clock: Arc::new(SystemClock),
        },
        timings,
    );
    let cancel = CancellationToken::new();
    let task = {
        let (s, c) = (supervisor.clone(), cancel.clone());
        tokio::spawn(async move { s.run(c).await })
    };
    (supervisor, setting, cancel, task)
}

#[tokio::test]
async fn the_real_spawner_clears_the_environment_and_puts_the_child_in_its_own_group() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("env.txt");
    let group = dir.path().join("group.txt");
    let controller = script(
        dir.path(),
        "controller",
        &format!(
            "env | sort > {out}\nps -o pid=,pgid= -p $$ > {group}\necho \"args: $*\"\nsleep 300 & wait",
            out = out.display(),
            group = group.display()
        ),
    );
    let (supervisor, _setting, cancel, task) =
        real_rig(controller, Arc::new(FakeProbe::default()), fast());
    supervisor.start().await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !group.exists() || std::fs::read_to_string(&group).unwrap().trim().is_empty() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let text = std::fs::read_to_string(&out).unwrap();
    let keys: BTreeSet<String> = text
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, _)| k.to_owned()))
        // The shell adds PWD, SHLVL and `_` to what it was given.
        .filter(|k| !matches!(k.as_str(), "PWD" | "SHLVL" | "_" | "OLDPWD"))
        .collect();
    let expected: BTreeSet<String> = child_env(&env_spec(), "t")
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(keys, expected, "{text}");
    assert!(!text.contains("very-secret") && !text.contains("sk-secret"));
    let ids: Vec<u32> = std::fs::read_to_string(&group)
        .unwrap()
        .split_whitespace()
        .filter_map(|n| n.parse().ok())
        .collect();
    assert_eq!(
        ids[0], ids[1],
        "the child leads its own process group: {ids:?}"
    );
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

#[tokio::test]
async fn stop_ends_the_controllers_whole_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("grandchild.pid");
    let me = dir.path().join("controller.pid");
    let controller = script(
        dir.path(),
        "controller",
        &format!(
            "echo $$ > {me}\nsleep 300 &\necho $! > {pid}\nwait",
            me = me.display(),
            pid = pid_file.display()
        ),
    );
    let (supervisor, setting, cancel, task) =
        real_rig(controller, Arc::new(FakeProbe::default()), fast());
    supervisor.start().await.unwrap();
    let controller_pid = read_pid(&me).await;
    let grandchild = read_pid(&pid_file).await;
    assert!(alive(controller_pid) && alive(grandchild));
    setting.request_disable();
    until("the group to be gone", || {
        !alive(controller_pid) && !alive(grandchild)
    })
    .await;
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

/// The workload of a sandbox: its own process group, not the controller's.
struct Workload {
    pid: u32,
}

impl Workload {
    fn start(seconds: &str) -> Self {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sleep")
            .arg(seconds)
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Self { pid }
    }
}

struct WorkloadProbe(u32);

#[async_trait]
impl Probe for WorkloadProbe {
    async fn active_sandboxes(&self) -> Result<u64, String> {
        Ok(u64::from(alive(self.0)))
    }
    /// The stop path: the workload ends only because it was asked to (it would run for minutes).
    async fn stop_sandboxes(&self) -> Result<u64, String> {
        let _ = std::process::Command::new("kill")
            .arg(self.0.to_string())
            .status();
        Ok(1)
    }
    async fn announced_since(&self, _since: Timestamp) -> bool {
        true
    }
}

#[tokio::test]
async fn a_workload_that_only_the_stop_path_ends_is_gone_when_the_disable_is_finished() {
    let dir = tempfile::tempdir().unwrap();
    let me = dir.path().join("controller.pid");
    let term = dir.path().join("term.txt");
    // The controller records when it is told to stop. The workload (300 seconds, never
    // self-expiring) ends only when the supervisor asks Threads to stop the sandboxes.
    let controller = script(
        dir.path(),
        "controller",
        &format!(
            "echo $$ > {me}\ntrap 'date +%s > {term}; exit 0' TERM\nsleep 300 & wait",
            me = me.display(),
            term = term.display()
        ),
    );
    let workload = Workload::start("300");
    assert!(alive(workload.pid));
    let (supervisor, setting, cancel, task) = real_rig(
        controller,
        Arc::new(WorkloadProbe(workload.pid)),
        Timings {
            drain_disable: Duration::from_secs(5),
            ..fast()
        },
    );
    supervisor.start().await.unwrap();
    let controller_pid = read_pid(&me).await;
    assert!(alive(workload.pid));
    setting.request_disable();
    until("the disable to be finished", || !setting.get().enabled).await;
    assert!(
        !alive(workload.pid),
        "the workload is gone, stopped through the stop path"
    );
    until("the controller to be gone", || !alive(controller_pid)).await;
    assert!(
        term.exists(),
        "the controller was told to stop (SIGTERM) after the drain"
    );
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

// ---- G2: the listener ---------------------------------------------------------------------------

#[test]
fn the_listener_plan_reuses_only_a_loopback_configuration() {
    let addr = |s: &str| s.parse::<SocketAddr>().unwrap();
    assert_eq!(plan_listener(None), ListenerPlan::Separate, "unset");
    assert_eq!(
        plan_listener(Some(addr("0.0.0.0:8081"))),
        ListenerPlan::Separate,
        "wildcard"
    );
    assert_eq!(
        plan_listener(Some(addr("[::]:8081"))),
        ListenerPlan::Separate,
        "wildcard v6"
    );
    assert_eq!(
        plan_listener(Some(addr("192.168.1.20:8081"))),
        ListenerPlan::Separate,
        "a LAN address"
    );
    assert_eq!(
        plan_listener(Some(addr("127.0.0.1:8081"))),
        ListenerPlan::Reuse(addr("127.0.0.1:8081")),
        "loopback"
    );
    assert_eq!(
        plan_listener(Some(addr("[::1]:8081"))),
        ListenerPlan::Reuse(addr("[::1]:8081")),
        "loopback v6"
    );
}

/// A reused loopback `sandbox_listen` listener must keep answering while the
/// supervisor drains at shutdown (the controller reaches the core through it), and stop only
/// after the supervisor is done.
#[tokio::test]
async fn a_reused_sandbox_listener_outlives_the_shutdown_drain() {
    let r = rig(vec![], true, fast());
    r.supervisor.start().await.unwrap();
    until("the spawn", || r.spawner.spawns() == 1).await;
    r.probe.active.store(1, Ordering::SeqCst); // the drain runs its whole bound
    let listener = bind_managed().await.unwrap();
    let address = listener.local_addr().unwrap();
    let drained = CancellationToken::new();
    let router = axum::Router::new().route("/ping", axum::routing::get(|| async { "pong" }));
    let served = tokio::spawn(wrapt_app::http::serve_hooks(
        listener,
        router,
        after_drain(r.cancel.clone(), drained.clone()),
    ));
    // A plain HTTP/1.1 request over TCP (no TLS stack in the test).
    let ask = || async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::time::timeout(
            Duration::from_millis(300),
            tokio::net::TcpStream::connect(address),
        )
        .await
        .map_err(|_| "connect timed out".to_owned())?
        .map_err(|e| e.to_string())?;
        stream
            .write_all(b"GET /ping HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .map_err(|e| e.to_string())?;
        let mut reply = String::new();
        tokio::time::timeout(
            Duration::from_millis(300),
            stream.read_to_string(&mut reply),
        )
        .await
        .map_err(|_| "read timed out".to_owned())?
        .map_err(|e| e.to_string())?;
        Ok::<u16, String>(if reply.starts_with("HTTP/1.1 200") {
            200
        } else {
            0
        })
    };
    assert_eq!(ask().await.unwrap(), 200);
    // The server shuts down: the supervisor starts its drain.
    let (task, cancel) = (r.task, r.cancel);
    cancel.cancel();
    let supervisor_done = {
        let drained = drained.clone();
        tokio::spawn(async move {
            let _ = task.await;
            drained.cancel();
        })
    };
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(!drained.is_cancelled(), "the supervisor is still draining");
    assert_eq!(
        ask().await.unwrap(),
        200,
        "the listener answers during the drain"
    );
    supervisor_done.await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), served)
        .await
        .expect("the listener stops after the drain")
        .unwrap()
        .unwrap();
    assert!(ask().await.is_err(), "and then it is closed");
}

#[tokio::test]
async fn the_managed_listener_binds_on_loopback_with_a_port_of_its_own() {
    let listener = bind_managed().await.unwrap();
    let addr = listener.local_addr().unwrap();
    assert!(addr.ip().is_loopback());
    assert_ne!(addr.port(), 0);
}

#[tokio::test]
async fn the_listener_handle_answers_from_the_plan_and_asks_the_service_only_when_separate() {
    let reuse: SocketAddr = "127.0.0.1:8081".parse().unwrap();
    let handle = ManagedListener::new(Some(reuse));
    assert_eq!(handle.address().await.unwrap(), reuse);

    let separate = ManagedListener::new(Some("0.0.0.0:8081".parse().unwrap()));
    assert!(
        separate.address().await.is_err(),
        "no service, no listener: refused, not a wildcard"
    );
    let (tx, mut rx) = mpsc::channel(1);
    separate.bind_service(tx);
    let service = tokio::spawn(async move {
        let request = rx.recv().await.unwrap();
        let listener = bind_managed().await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _ = request.reply.send(Ok(addr));
        (listener, rx)
    });
    let addr = separate.address().await.unwrap();
    assert!(addr.ip().is_loopback());
    // Asked once: the second answer is the first.
    assert_eq!(separate.address().await.unwrap(), addr);
    assert_eq!(separate.url().await.unwrap(), format!("http://{addr}"));
    drop(service.await.unwrap());
}

// ---- The advisory lock -------------------------------------------------------------------------

#[tokio::test]
async fn the_postgres_lock_is_held_by_one_session_and_free_again_when_it_ends() {
    let db = wrapt_testkit::TestDb::empty().await.unwrap();
    let pool = db.db().pool().clone();
    let first = PgLock::new(pool.clone());
    let second = PgLock::new(pool);
    let mut held = first
        .try_acquire()
        .await
        .unwrap()
        .expect("the first gets it");
    assert!(held.alive().await);
    assert!(
        second.try_acquire().await.unwrap().is_none(),
        "a second session is refused"
    );
    drop(held);
    // The guard's connection closes; the server frees the lock a moment later.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if second.try_acquire().await.unwrap().is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "the lock was never released");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    db.close().await.unwrap();
}

// ---- The seam -----------------------------------------------------------------------------------

fn facts_input() -> FactsInput {
    FactsInput {
        public_origin_loopback: true,
        root: "var/runner".to_owned(),
        toolchain_dir: None,
        config_dir: PathBuf::from("/config"),
        ..FactsInput::default()
    }
}

#[tokio::test]
async fn the_seam_refuses_until_a_supervisor_is_bound_then_delegates() {
    use wrapt_app::host_facts::HostFacts;
    let seam = AppLocalRunner::new(Arc::new(HostFacts::system()), facts_input());
    assert_eq!(
        seam.start().await.unwrap_err().code,
        "local_runner_unavailable"
    );
    assert_eq!(
        seam.stop().await.unwrap_err().code,
        "local_runner_unavailable"
    );
    assert_eq!(seam.state().state, LocalRunnerState::Off);
    let facts = seam.facts().await;
    assert!(
        !facts.available,
        "not available before serve binds the supervisor"
    );
    assert!(facts.public_origin_loopback);
    let root = PathBuf::from(facts.run_root.unwrap());
    assert!(root.is_absolute(), "{root:?}");
    assert!(facts.protected_dirs.contains(&"/config".to_owned()));

    let r = rig(vec![], true, fast());
    assert!(seam.bind(r.supervisor.clone()));
    seam.start().await.unwrap();
    until("the spawn through the seam", || r.spawner.spawns() == 1).await;
    // The stop call only wakes the loop; the setting's phase is what stops it.
    r.setting.request_disable();
    seam.stop().await.unwrap();
    until("off through the seam", || {
        seam.state().state == LocalRunnerState::Off
    })
    .await;
    assert!(seam.facts().await.available);
    r.finish().await;
}

// ---- The doctor (OV2 item 4) ---------------------------------------------------------------------

fn doctor_seam(program: &Path, config: &Path) -> AppLocalRunner {
    use wrapt_app::host_facts::HostFacts;
    // The program is looked up beside the "server binary" and the configuration directory is
    // the one the file is in: both are the seam's own live resolution.
    let bundle = program.parent().unwrap().join("toolchain");
    std::fs::create_dir_all(&bundle).unwrap();
    AppLocalRunner::new(
        Arc::new(HostFacts::system()),
        FactsInput {
            config_dir: config.parent().unwrap().to_path_buf(),
            env_name: "selfhost".to_owned(),
            toolchain_dir: Some(bundle.display().to_string()),
            ..facts_input()
        },
    )
    .with_locator(Locator {
        exe_dir: Some(program.parent().unwrap().to_path_buf()),
        path_env: String::new(),
    })
    .with_doctor(Arc::new(ProcessDoctor::new()))
}

const REFUSING: &str = r#"{"ok":false,"checks":[{"id":"git","status":"ok","detail":"fine"},{"id":"tmux","status":"fail","detail":"tmux is missing"},{"id":"node","status":"warn","detail":"old"}],"prohibitions":[{"n":1,"title":"Shared server","status":"would_refuse","reason":"The server user is not acknowledged.","codes":["server_user_not_acknowledged","second_code"],"note":""},{"n":2,"title":"Other","status":"enforced","reason":null,"codes":[],"note":""}]}"#;

#[tokio::test]
async fn the_doctor_refusals_become_one_refusal_per_code_and_failed_check() {
    let dir = tempfile::tempdir().unwrap();
    let program = script(
        dir.path(),
        "wrapt-sandbox",
        &format!("cat <<'EOF'\n{REFUSING}\nEOF\nexit 1"),
    );
    let seam = doctor_seam(&program, &dir.path().join("default.toml"));
    let refusals = seam.doctor().await.unwrap();
    let got: Vec<(&str, &str)> = refusals
        .iter()
        .map(|r| (r.code.as_str(), r.message.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "server_user_not_acknowledged",
                "The server user is not acknowledged."
            ),
            ("second_code", "The server user is not acknowledged."),
            ("doctor_check_tmux", "tmux is missing"),
        ]
    );
}

#[tokio::test]
async fn a_clean_doctor_gives_no_refusals() {
    let dir = tempfile::tempdir().unwrap();
    let program = script(
        dir.path(),
        "wrapt-sandbox",
        r#"echo '{"ok":true,"checks":[],"prohibitions":[]}'"#,
    );
    let seam = doctor_seam(&program, &dir.path().join("default.toml"));
    assert!(seam.doctor().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_doctor_that_cannot_answer_refuses_with_doctor_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("default.toml");
    for body in [
        "echo not json",
        "exit 3",
        "echo '{\"ok\":true}'",
        "echo '[]'",
    ] {
        let program = script(dir.path(), "wrapt-sandbox", body);
        let refusals = doctor_seam(&program, &config).doctor().await.unwrap();
        assert_eq!(refusals.len(), 1, "{body}: {refusals:?}");
        assert_eq!(refusals[0].code, "doctor_unavailable", "{body}");
    }
    let refusals = doctor_seam(&dir.path().join("missing"), &config)
        .doctor()
        .await
        .unwrap();
    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0].code, "doctor_unavailable");
    // Not ok but no named reason is still a refusal.
    let program = script(
        dir.path(),
        "wrapt-sandbox",
        r#"echo '{"ok":false,"checks":[],"prohibitions":[]}'"#,
    );
    let refusals = doctor_seam(&program, &config).doctor().await.unwrap();
    assert_eq!(refusals[0].code, "doctor_unavailable");
}

#[tokio::test]
async fn the_doctor_runs_with_the_childs_arguments_and_token_free_allow_list_environment() {
    let dir = tempfile::tempdir().unwrap();
    let dump = dir.path().join("dump");
    let program = script(
        dir.path(),
        "wrapt-sandbox",
        &format!(
            "for a in \"$@\"; do echo \"ARG:$a\" >> {d}; done\nenv | sort >> {d}\necho '{{\"ok\":true,\"checks\":[],\"prohibitions\":[]}}'",
            d = dump.display()
        ),
    );
    let config = dir.path().join("selfhost.toml");
    std::fs::write(&config, "[runners.host]\nenabled = true\n").unwrap();
    let seam = doctor_seam(&program, &config);
    assert!(seam.doctor().await.unwrap().is_empty());
    let text = std::fs::read_to_string(&dump).unwrap();
    let args: Vec<&str> = text
        .lines()
        .filter_map(|l| l.strip_prefix("ARG:"))
        .collect();
    assert_eq!(
        args,
        vec![
            "host",
            "doctor",
            "--json",
            "--config",
            config.to_str().unwrap()
        ]
    );
    let vars: BTreeSet<String> = text
        .lines()
        .filter(|l| !l.starts_with("ARG:"))
        .filter_map(|l| l.split_once('=').map(|(k, _)| k.to_owned()))
        .collect();
    assert!(!text.contains(TOKEN_VAR), "no token: {vars:?}");
    let mut allowed: BTreeSet<String> = [
        "WRAPT__RUNNERS__HOST__ENABLED",
        "WRAPT__RUNNERS__HOST__ACKNOWLEDGE_SERVER_USER",
        "WRAPT__RUNNERS__HOST__ALLOW_HOST_DAEMON",
        "WRAPT__RUNNERS__HOST__ROOT",
        "WRAPT__RUNNERS__HOST__TOOLCHAIN_DIR",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    allowed.extend(PASS_THROUGH.iter().map(|s| (*s).to_owned()));
    // The shell adds PWD, SHLVL and `_` of its own.
    for own in ["PWD", "SHLVL", "_", "OLDPWD"] {
        allowed.insert(own.to_owned());
    }
    let extra: Vec<_> = vars.difference(&allowed).collect();
    assert!(extra.is_empty(), "outside the allow-list: {extra:?}");
    for host in [
        "WRAPT__RUNNERS__HOST__ENABLED",
        "WRAPT__RUNNERS__HOST__ACKNOWLEDGE_SERVER_USER",
        "WRAPT__RUNNERS__HOST__ALLOW_HOST_DAEMON",
        "WRAPT__RUNNERS__HOST__ROOT",
        "WRAPT__RUNNERS__HOST__TOOLCHAIN_DIR",
    ] {
        assert!(vars.contains(host), "{host}");
    }
    assert!(!text.contains("sk-secret") && !text.contains("very-secret"));
}

#[tokio::test]
async fn a_server_without_a_doctor_wired_refuses_with_doctor_unavailable() {
    use wrapt_app::host_facts::HostFacts;
    let seam = AppLocalRunner::new(Arc::new(HostFacts::system()), facts_input());
    let refusals = seam.doctor().await.unwrap();
    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0].code, "doctor_unavailable");
}

// ---- The toolchain and tool facts (OV2 items 6 and 7) --------------------------------------------

/// A complete bundle in `dir`: the layout of `host::toolchain::verify` and the installed
/// dependencies of the driver (Codex SDK) and of `agent-sdk/` (Claude Agent SDK).
fn write_bundle(dir: &Path) {
    write_bundle_without_deps(dir);
    for d in [
        "agent-driver/node_modules/@openai/codex-sdk",
        "agent-sdk/node_modules/@anthropic-ai/claude-agent-sdk",
    ] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
}

/// The layout only, as `cargo xtask host-toolchain` leaves it without `--with-deps`.
fn write_bundle_without_deps(dir: &Path) {
    for d in [
        "hooks",
        "skills/claude",
        "skills/codex",
        "plugins",
        "bin",
        "agent-driver/src",
    ] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    std::fs::write(dir.join("VERSION"), "0.1.0+test\n").unwrap();
    std::fs::write(dir.join("bin/wrapt"), "#!/bin/sh\n").unwrap();
    std::fs::write(dir.join("agent-driver/src/main.ts"), "").unwrap();
}

/// A directory holding fake `wrapt-sandbox` and `wrapt-threadd` files.
fn write_tools(dir: &Path, sandbox: bool, threadd: bool) {
    std::fs::create_dir_all(dir).unwrap();
    if sandbox {
        std::fs::write(dir.join("wrapt-sandbox"), "").unwrap();
    }
    if threadd {
        std::fs::write(dir.join("wrapt-threadd"), "").unwrap();
    }
}

fn located(exe_dir: &Path, toolchain_dir: Option<&Path>, root: &Path) -> AppLocalRunner {
    use wrapt_app::host_facts::HostFacts;
    let input = FactsInput {
        public_origin_loopback: true,
        root: root.display().to_string(),
        toolchain_dir: toolchain_dir.map(|p| p.display().to_string()),
        config_dir: PathBuf::from("/config"),
        ..FactsInput::default()
    };
    AppLocalRunner::new(Arc::new(HostFacts::system()), input).with_locator(Locator {
        exe_dir: Some(exe_dir.to_path_buf()),
        path_env: String::new(),
    })
}

#[tokio::test]
async fn a_verified_bundle_in_the_configured_directory_is_reported_verified() {
    use wrapt_threads_api::ToolchainFacts;
    let tmp = tempfile::tempdir().unwrap();
    let bundle = tmp.path().join("configured");
    write_bundle(&bundle);
    let seam = located(
        &tmp.path().join("bin"),
        Some(&bundle),
        &tmp.path().join("run"),
    );
    assert_eq!(
        seam.facts().await.toolchain,
        ToolchainFacts::Verified {
            dir: bundle.display().to_string()
        }
    );
}

#[tokio::test]
async fn the_bundle_is_looked_up_configured_then_beside_the_binary_then_under_the_run_root() {
    use wrapt_threads_api::ToolchainFacts;
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("bin");
    let run = tmp.path().join("run");
    write_bundle(&run.join("toolchain"));
    let seam = located(&exe, None, &run);
    assert_eq!(
        seam.facts().await.toolchain,
        ToolchainFacts::Verified {
            dir: run.join("toolchain").display().to_string()
        }
    );
    write_bundle(&exe.join("toolchain"));
    assert_eq!(
        seam.facts().await.toolchain,
        ToolchainFacts::Verified {
            dir: exe.join("toolchain").display().to_string()
        }
    );
    // A configured directory that exists wins even when it is broken.
    let broken = tmp.path().join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    let seam = located(&exe, Some(&broken), &run);
    let ToolchainFacts::Missing { detail } = seam.facts().await.toolchain else {
        panic!("a broken configured bundle must be missing");
    };
    assert!(detail.contains("no toolchain bundle"), "{detail}");
}

#[tokio::test]
async fn no_directory_gives_missing_naming_the_searched_places() {
    use wrapt_threads_api::ToolchainFacts;
    let tmp = tempfile::tempdir().unwrap();
    let configured = tmp.path().join("nope");
    let seam = located(
        &tmp.path().join("bin"),
        Some(&configured),
        &tmp.path().join("run"),
    );
    let ToolchainFacts::Missing { detail } = seam.facts().await.toolchain else {
        panic!("no bundle must be missing");
    };
    assert!(
        detail.contains(&configured.display().to_string()),
        "{detail}"
    );
    assert!(detail.contains("bin/toolchain"), "{detail}");
    assert!(detail.contains("run/toolchain"), "{detail}");
}

#[tokio::test]
async fn a_partial_bundle_is_missing_with_the_problem_messages() {
    use wrapt_threads_api::ToolchainFacts;
    let tmp = tempfile::tempdir().unwrap();
    let bundle = tmp.path().join("b");
    write_bundle(&bundle);
    std::fs::remove_file(bundle.join("bin/wrapt")).unwrap();
    let seam = located(
        &tmp.path().join("bin"),
        Some(&bundle),
        &tmp.path().join("run"),
    );
    let ToolchainFacts::Missing { detail } = seam.facts().await.toolchain else {
        panic!("a partial bundle must be missing");
    };
    assert!(detail.contains("wp wrapper"), "{detail}");
}

#[tokio::test]
async fn a_bundle_without_the_installed_dependencies_is_missing_with_the_hint() {
    use wrapt_threads_api::ToolchainFacts;
    let tmp = tempfile::tempdir().unwrap();
    let bundle = tmp.path().join("b");
    write_bundle_without_deps(&bundle);
    let seam = located(
        &tmp.path().join("bin"),
        Some(&bundle),
        &tmp.path().join("run"),
    );
    let ToolchainFacts::Missing { detail } = seam.facts().await.toolchain else {
        panic!("a bundle without node_modules must be missing");
    };
    assert!(detail.contains("--with-deps"), "{detail}");
    // Only the driver's tree: the Claude SDK is still missing.
    std::fs::create_dir_all(bundle.join("agent-driver/node_modules/@openai/codex-sdk")).unwrap();
    let ToolchainFacts::Missing { detail } = seam.facts().await.toolchain else {
        panic!("the Claude SDK is still missing");
    };
    assert!(detail.contains("agent-sdk"), "{detail}");
    // Both trees: verified.
    std::fs::create_dir_all(bundle.join("agent-sdk/node_modules/@anthropic-ai/claude-agent-sdk"))
        .unwrap();
    assert!(matches!(
        seam.facts().await.toolchain,
        ToolchainFacts::Verified { .. }
    ));
}

#[tokio::test]
async fn sandbox_and_threadd_must_sit_beside_each_other() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("bin");
    let run = tmp.path().join("run");
    write_tools(&exe, true, true);
    let facts = located(&exe, None, &run).facts().await;
    assert!(!facts.tools_missing.iter().any(|t| t.starts_with("wrapt-")));
    assert!(facts.tools_found.contains(&"wrapt-sandbox".to_owned()));
    assert!(facts.tools_found.contains(&"wrapt-threadd".to_owned()));

    write_tools(&tmp.path().join("b2"), true, false);
    let facts = located(&tmp.path().join("b2"), None, &run).facts().await;
    assert!(facts.tools_missing.contains(&"wrapt-threadd".to_owned()));
    assert!(!facts.tools_missing.contains(&"wrapt-sandbox".to_owned()));

    write_tools(&tmp.path().join("b3"), false, true);
    let facts = located(&tmp.path().join("b3"), None, &run).facts().await;
    assert!(facts.tools_missing.contains(&"wrapt-sandbox".to_owned()));
}

// ---- The managed layout against the real path policy (OV2 item 6) --------------------------------

#[tokio::test]
async fn the_default_managed_layout_passes_the_path_policy_and_overlaps_are_refused() {
    use wrapt_app::host_facts::HostFacts;
    use wrapt_sandbox::host::policy::{ProtectedPaths, check_paths};
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let seam_for = |root: &str| {
        AppLocalRunner::new(
            Arc::new(HostFacts::system()),
            FactsInput {
                public_origin_loopback: true,
                root: root.to_owned(),
                toolchain_dir: None,
                config_dir: config.clone(),
                ..FactsInput::default()
            },
        )
    };
    let protected = ProtectedPaths {
        config_dir: Some(config.clone()),
        data_dir: Some(data.clone()),
        env_file: None,
        secrets_dir: None,
        extra: Vec::new(),
    };
    let run_root = |facts: wrapt_threads_api::LocalRunnerFacts| {
        let root = PathBuf::from(facts.run_root.unwrap());
        assert!(root.is_absolute(), "{root:?}");
        root
    };

    // The default `var/runner`, made absolute by the server, sits beside the protected dirs.
    let root = run_root(seam_for("var/runner").facts().await);
    check_paths(&[root], &protected).expect("the default layout is accepted");

    // The run root under the configuration directory.
    let root = run_root(
        seam_for(&config.join("runner").display().to_string())
            .facts()
            .await,
    );
    check_paths(&[root], &protected).expect_err("a root under the config dir is refused");

    // The run root that contains the data directory.
    let root = run_root(seam_for(&tmp.path().display().to_string()).facts().await);
    check_paths(&[root], &protected).expect_err("a root containing the data dir is refused");

    // The configuration directory is one of the facts' protected directories.
    let facts = seam_for("var/runner").facts().await;
    assert!(facts.protected_dirs.contains(&config.display().to_string()));
}

// ---- OV2 fix round: protected dirs, live configuration, re-checked rules -----------------------

struct FixedExec(&'static str);

#[async_trait]
impl wrapt_app::host_facts::Executor for FixedExec {
    async fn run(&self, _program: &str, _args: &[&str]) -> wrapt_app::host_facts::Run {
        wrapt_app::host_facts::Run::Done(self.0.to_owned())
    }
}

struct MacFs {
    container: bool,
}

impl wrapt_app::host_facts::HostFs for MacFs {
    fn os(&self) -> String {
        "macos".to_owned()
    }
    fn arch(&self) -> String {
        "aarch64".to_owned()
    }
    fn exists(&self, path: &str) -> bool {
        self.container && path == "/.dockerenv"
    }
    fn read_to_string(&self, _path: &str) -> std::io::Result<String> {
        Err(std::io::ErrorKind::NotFound.into())
    }
    fn env_var(&self, _name: &str) -> Option<String> {
        None
    }
}

/// A seam over fake host facts (`uid` is what `id -u` prints) that looks for its binary beside
/// `exe_dir`.
fn live_seam(
    input: FactsInput,
    exe_dir: &Path,
    uid: &'static str,
    container: bool,
) -> AppLocalRunner {
    use wrapt_app::host_facts::HostFacts;
    let host = HostFacts::new(Arc::new(FixedExec(uid)), Arc::new(MacFs { container }));
    AppLocalRunner::new(Arc::new(host), input).with_locator(Locator {
        exe_dir: Some(exe_dir.to_path_buf()),
        path_env: String::new(),
    })
}

fn env_value(env: &[(String, String)], name: &str) -> Option<String> {
    env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

#[tokio::test]
async fn the_files_data_and_config_directories_are_protected_and_a_root_under_them_is_refused() {
    use wrapt_sandbox::host::policy::{ProtectedPaths, check_paths};
    let tmp = tempfile::tempdir().unwrap();
    let (config, data, files) = (
        tmp.path().join("config"),
        tmp.path().join("data"),
        tmp.path().join("files"),
    );
    for d in [&config, &data, &files] {
        std::fs::create_dir_all(d).unwrap();
    }
    let seam = |root: PathBuf| {
        live_seam(
            FactsInput {
                public_origin_loopback: true,
                root: root.display().to_string(),
                config_dir: config.clone(),
                files_dir: Some(files.clone()),
                data_dir: Some(data.clone()),
                ..FactsInput::default()
            },
            &tmp.path().join("bin"),
            "501\n",
            false,
        )
    };
    let facts = seam(files.join("runner")).facts().await;
    for dir in [&config, &data, &files] {
        assert!(
            facts.protected_dirs.contains(&dir.display().to_string()),
            "{dir:?} in {:?}",
            facts.protected_dirs
        );
    }
    // The child's claim-time policy reads the same directories: the files directory reaches it
    // through WRAPT_PROTECTED_DIRS, the data directory through WRAPT_DATA_DIR.
    let child = seam(tmp.path().join("run")).env_spec();
    let env = child_env(&child, "t");
    let list = env_value(&env, PROTECTED_VAR).expect("the protected list is in the child env");
    let extra = ProtectedPaths::extra_from(Some(std::ffi::OsStr::new(&list)));
    assert!(extra.contains(&files), "{extra:?}");
    assert_eq!(
        env_value(&env, "WRAPT_DATA_DIR").as_deref(),
        Some(data.to_str().unwrap())
    );
    let protected = ProtectedPaths {
        config_dir: Some(config.clone()),
        data_dir: Some(data.clone()),
        extra,
        ..ProtectedPaths::default()
    };
    check_paths(&[files.join("runner")], &protected)
        .expect_err("a run root under the files dir is refused");
    check_paths(&[tmp.path().join("run")], &protected).expect("a root beside them is fine");
}

#[tokio::test]
async fn the_doctor_environment_carries_the_protected_dirs_too() {
    let dir = tempfile::tempdir().unwrap();
    let dump = dir.path().join("dump");
    script(
        dir.path(),
        "wrapt-sandbox",
        &format!(
            "env | sort > {d}\necho '{{\"ok\":true,\"checks\":[],\"prohibitions\":[]}}'",
            d = dump.display()
        ),
    );
    let files = dir.path().join("files");
    let seam = live_seam(
        FactsInput {
            public_origin_loopback: true,
            config_dir: dir.path().to_path_buf(),
            files_dir: Some(files.clone()),
            ..FactsInput::default()
        },
        dir.path(),
        "501\n",
        false,
    )
    .with_doctor(Arc::new(ProcessDoctor::new()));
    assert!(seam.doctor().await.unwrap().is_empty());
    let text = std::fs::read_to_string(&dump).unwrap();
    assert!(
        text.contains(&format!("{PROTECTED_VAR}={}", files.display())),
        "{text}"
    );
}

#[test]
fn the_server_config_file_follows_the_layering_the_server_loaded() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("default.toml"), "[server]\n").unwrap();
    // No environment file: the default file.
    assert_eq!(
        server_config_file(dir.path(), "development"),
        dir.path().join("default.toml")
    );
    // An environment file without the section changes nothing.
    std::fs::write(dir.path().join("development.toml"), "[server]\n").unwrap();
    assert_eq!(
        server_config_file(dir.path(), "development"),
        dir.path().join("default.toml")
    );
    // The loaded environment's file that sets [runners.host] is the one the child reads, even
    // when it is not called selfhost.
    std::fs::write(
        dir.path().join("development.toml"),
        "[runners.host]\nagent_user = \"agent\"\n",
    )
    .unwrap();
    assert_eq!(
        server_config_file(dir.path(), "development"),
        dir.path().join("development.toml")
    );
    // Another environment's file is not read.
    assert_eq!(
        server_config_file(dir.path(), "production"),
        dir.path().join("default.toml")
    );
}

#[tokio::test]
async fn a_bundle_and_binary_created_after_boot_are_in_the_next_launch_and_doctor_run() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("bin");
    std::fs::create_dir_all(&exe).unwrap();
    let bundle = tmp.path().join("bundle");
    let dump = tmp.path().join("dump");
    let seam = live_seam(
        FactsInput {
            public_origin_loopback: true,
            root: tmp.path().join("run").display().to_string(),
            toolchain_dir: Some(bundle.display().to_string()),
            config_dir: tmp.path().to_path_buf(),
            ..FactsInput::default()
        },
        &exe,
        "501\n",
        false,
    )
    .with_doctor(Arc::new(ProcessDoctor::new()));
    let launch = seam.launch();
    // Nothing to launch with yet.
    let refusal = launch.prepare("http://127.0.0.1:4321").await.unwrap_err();
    assert_eq!(refusal.code, "toolchain_missing");
    // The developer builds the sandbox binary and assembles the bundle while the server runs.
    script(
        &exe,
        "wrapt-sandbox",
        &format!(
            "env | sort > {d}\necho '{{\"ok\":true,\"checks\":[],\"prohibitions\":[]}}'",
            d = dump.display()
        ),
    );
    write_bundle(&bundle);
    let spec = launch
        .prepare("http://127.0.0.1:4321")
        .await
        .expect("the next launch sees the bundle");
    assert_eq!(spec.program, exe.join("wrapt-sandbox"));
    assert_eq!(
        env_value(&spec.env, "WRAPT__RUNNERS__HOST__TOOLCHAIN_DIR").as_deref(),
        Some(bundle.to_str().unwrap())
    );
    // The doctor of the same server sees it too.
    assert!(seam.doctor().await.unwrap().is_empty());
    let text = std::fs::read_to_string(&dump).unwrap();
    assert!(
        text.contains(&format!(
            "WRAPT__RUNNERS__HOST__TOOLCHAIN_DIR={}",
            bundle.display()
        )),
        "{text}"
    );
}

#[tokio::test]
async fn the_supervisor_does_not_spawn_without_a_toolchain_and_spawns_once_it_exists() {
    let tmp = tempfile::tempdir().unwrap();
    let bundle = tmp.path().join("bundle");
    let seam = live_seam(
        FactsInput {
            public_origin_loopback: true,
            root: tmp.path().join("run").display().to_string(),
            toolchain_dir: Some(bundle.display().to_string()),
            config_dir: tmp.path().to_path_buf(),
            ..FactsInput::default()
        },
        &tmp.path().join("bin"),
        "501\n",
        false,
    );
    let r = rig_launch(
        &FakeLock::new(),
        &events(),
        &FakeSetting::new(true),
        &Arc::default(),
        vec![],
        fast(),
        seam.launch(),
    );
    until("failed without a toolchain", || {
        r.supervisor.state().state == LocalRunnerState::Failed
    })
    .await;
    assert_eq!(r.spawner.spawns(), 0);
    let error = r.supervisor.state().last_error.unwrap();
    assert!(error.contains("toolchain_missing"), "{error}");
    // Assembling the bundle and starting again spawns with it.
    write_bundle(&bundle);
    r.supervisor.start().await.unwrap();
    until("a spawn with the bundle", || r.spawner.spawns() == 1).await;
    let spec = r.spawner.specs.lock().unwrap()[0].clone();
    assert_eq!(
        env_value(&spec.env, "WRAPT__RUNNERS__HOST__TOOLCHAIN_DIR").as_deref(),
        Some(bundle.to_str().unwrap())
    );
    r.finish().await;
}

async fn refused_start(tmp: &Path, loopback: bool, uid: &'static str, container: bool, code: &str) {
    let bundle = tmp.join("bundle");
    write_bundle(&bundle);
    let seam = live_seam(
        FactsInput {
            public_origin_loopback: loopback,
            root: tmp.join("run").display().to_string(),
            toolchain_dir: Some(bundle.display().to_string()),
            config_dir: tmp.to_path_buf(),
            ..FactsInput::default()
        },
        &tmp.join("bin"),
        uid,
        container,
    );
    let r = rig_launch(
        &FakeLock::new(),
        &events(),
        &FakeSetting::new(true),
        &Arc::default(),
        vec![],
        fast(),
        seam.launch(),
    );
    until("failed", || {
        r.supervisor.state().state == LocalRunnerState::Failed
    })
    .await;
    assert_eq!(r.spawner.spawns(), 0, "{code}");
    let error = r.supervisor.state().last_error.unwrap();
    assert!(error.contains(code), "{code}: {error}");
    r.finish().await;
}

#[tokio::test]
async fn a_public_origin_a_root_server_or_a_container_stops_the_next_spawn() {
    let tmp = tempfile::tempdir().unwrap();
    refused_start(
        &tmp.path().join("a"),
        false,
        "501\n",
        false,
        "not_local_instance",
    )
    .await;
    refused_start(&tmp.path().join("b"), true, "0\n", false, "server_is_root").await;
    refused_start(
        &tmp.path().join("c"),
        true,
        "501\n",
        true,
        "server_in_container",
    )
    .await;
}

// ---- OV3 G1, T3: the key identity arguments and `[runners.managed] extra_path` ---------------------

/// `hostname`, as the host provider names the machine today.
fn hostname_identity() -> String {
    let out = std::process::Command::new("hostname").output().unwrap();
    format!("host:{}", String::from_utf8(out.stdout).unwrap().trim())
}

#[test]
fn the_supervisor_names_the_hostname_identity_the_host_provider_uses() {
    let input = FactsInput {
        root: "/srv/wrapt/var/runner".to_owned(),
        config_dir: PathBuf::from("/config"),
        ..FactsInput::default()
    };
    let spec = live_env_spec(&input, &Locator::system());
    assert_eq!(spec.rebind_from, hostname_identity());
    assert_eq!(
        wrapt_sandbox::host_key::hostname_identity(),
        hostname_identity()
    );
    assert_eq!(
        host_key_path(&spec.run_root),
        PathBuf::from("/srv/wrapt/var/runner/host_key")
    );
}

/// Executables with these names in `dir`.
fn write_executables(dir: &Path, names: &[&str]) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    for name in names {
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// `id -u` answers, every other program is unavailable: a machine with none of the tools on `PATH`.
struct BareMachine;

#[async_trait]
impl wrapt_app::host_facts::Executor for BareMachine {
    async fn run(&self, program: &str, _args: &[&str]) -> wrapt_app::host_facts::Run {
        if program == "id" {
            wrapt_app::host_facts::Run::Done("501\n".to_owned())
        } else {
            wrapt_app::host_facts::Run::Unavailable
        }
    }
}

fn bare_seam(extra_path: &str, exe_dir: &Path) -> AppLocalRunner {
    use wrapt_app::host_facts::HostFacts;
    let host = HostFacts::new(Arc::new(BareMachine), Arc::new(MacFs { container: false }));
    AppLocalRunner::new(
        Arc::new(host),
        FactsInput {
            public_origin_loopback: true,
            root: exe_dir.join("run").display().to_string(),
            config_dir: PathBuf::from("/config"),
            extra_path: extra_path.to_owned(),
            ..FactsInput::default()
        },
    )
    .with_locator(Locator {
        exe_dir: Some(exe_dir.to_path_buf()),
        path_env: String::new(),
    })
}

#[tokio::test]
async fn tools_found_only_in_extra_path_make_the_facts_ready_and_nothing_found_stays_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("bin");
    write_tools(&exe, true, true);

    // Unset: exactly today's answer, the four tools are missing.
    let facts = bare_seam("", &exe).facts().await;
    for tool in ["git", "tmux", "node", "claude, codex or opencode"] {
        assert!(facts.tools_missing.contains(&tool.to_owned()), "{tool}");
    }

    // Set to a directory that has nothing: still missing.
    let empty = tmp.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let facts = bare_seam(empty.to_str().unwrap(), &exe).facts().await;
    assert!(facts.tools_missing.contains(&"git".to_owned()));
    assert!(
        facts
            .tools_missing
            .contains(&"claude, codex or opencode".to_owned())
    );

    // The tools exist only in extra_path (searched before PATH, which has none here).
    let tc = tmp.path().join("toolchain-bin");
    let agents = tmp.path().join("tools-bin");
    write_executables(&tc, &["node", "git", "tmux"]);
    write_executables(&agents, &["claude"]);
    let extra = format!("{}:{}", tc.display(), agents.display());
    let facts = bare_seam(&extra, &exe).facts().await;
    for tool in ["git", "tmux", "node", "claude"] {
        assert!(facts.tools_found.contains(&tool.to_owned()), "{tool}");
    }
    assert!(
        !facts.tools_missing.iter().any(|t| matches!(
            t.as_str(),
            "git" | "tmux" | "node" | "claude, codex or opencode"
        )),
        "{:?}",
        facts.tools_missing
    );
    // A file that is not executable is not a tool.
    let plain = tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("git"), "").unwrap();
    let facts = bare_seam(plain.to_str().unwrap(), &exe).facts().await;
    assert!(facts.tools_missing.contains(&"git".to_owned()));
}

#[test]
fn extra_path_leads_the_childs_path_and_carries_the_wrapt_binary() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let locator = Locator {
        exe_dir: Some(bin.clone()),
        path_env: String::new(),
    };
    let mut input = FactsInput {
        root: tmp.path().join("run").display().to_string(),
        config_dir: PathBuf::from("/config"),
        vars: [("PATH".to_owned(), "/usr/bin:/bin".to_owned())].into(),
        ..FactsInput::default()
    };
    let path_of = |input: &FactsInput| {
        let spec = live_env_spec(input, &locator);
        let env = child_env(&spec, "t");
        (
            env_value(&env, "PATH"),
            env_value(&env, WP_BIN_VAR),
            env.iter().filter(|(k, _)| k == "PATH").count(),
        )
    };

    // Unset: the server's own PATH and no WRAPT_WP_BIN, even with a `wrapt` beside the server.
    std::fs::write(bin.join("wrapt"), "").unwrap();
    let (path, wp, count) = path_of(&input);
    assert_eq!(path.as_deref(), Some("/usr/bin:/bin"));
    assert_eq!((wp, count), (None, 1));

    // Set: it comes first, once, and the binary is named.
    input.extra_path = "/opt/tc/node/bin:/home/p/tools/bin".to_owned();
    let (path, wp, count) = path_of(&input);
    assert_eq!(
        path.as_deref(),
        Some("/opt/tc/node/bin:/home/p/tools/bin:/usr/bin:/bin")
    );
    assert_eq!(wp, Some(bin.join("wrapt").display().to_string()));
    assert_eq!(count, 1);

    // Set, but no `wrapt` file beside the server: no WRAPT_WP_BIN.
    std::fs::remove_file(bin.join("wrapt")).unwrap();
    let (path, wp, _) = path_of(&input);
    assert!(path.unwrap().starts_with("/opt/tc/node/bin:"));
    assert_eq!(wp, None);

    // Set with no PATH of the server's own: just the list.
    input.vars.clear();
    let spec = live_env_spec(&input, &locator);
    let mut spec = spec;
    spec.parent_env.remove("PATH");
    let env = child_env(&spec, "t");
    assert_eq!(
        env_value(&env, "PATH").as_deref(),
        Some("/opt/tc/node/bin:/home/p/tools/bin")
    );
}

// ---- LC1: the console gateway beside the controller ---------------------------------------------

const GATEWAY: &str = "/opt/wrapt/wrapt-gateway";
const TUNNEL_FLAGS: [&str; 6] = [
    "--tunnel-ca-dir",
    "/srv/wrapt/var/runner/console/tunnel-ca",
    "--tunnel-addr",
    "127.0.0.1:7306",
    "--tunnel-server-name",
    "tunnel.sb.wrapt.example",
];

/// A console launch whose gateway is ready when `ready` says so.
struct FakeConsole {
    ready: AtomicBool,
    prepared: AtomicU64,
}

impl FakeConsole {
    fn new(ready: bool) -> Arc<Self> {
        Arc::new(Self {
            ready: AtomicBool::new(ready),
            prepared: AtomicU64::new(0),
        })
    }
}

#[async_trait]
impl ConsoleLaunch for FakeConsole {
    async fn prepare(&self, core_url: &str) -> Result<ConsolePlan, String> {
        self.prepared.fetch_add(1, Ordering::SeqCst);
        Ok(ConsolePlan {
            gateway: LaunchPlan {
                program: PathBuf::from(GATEWAY),
                args: vec!["serve".into()],
                env: vec![
                    ("WRAPT_ENV".into(), "selfhost".into()),
                    ("WRAPT__GATEWAY__CORE_URL".into(), core_url.to_owned()),
                ],
                run_root: None,
            },
            controller_args: TUNNEL_FLAGS.map(str::to_owned).to_vec(),
        })
    }
    async fn ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }
}

/// A supervisor of the local flavour with a console gateway.
fn console_rig(console: Arc<FakeConsole>, behaviors: Vec<Behavior>) -> Rig {
    console_rig_with(console, behaviors, fast())
}

fn console_rig_with(console: Arc<FakeConsole>, behaviors: Vec<Behavior>, timings: Timings) -> Rig {
    let events = events();
    let lock = FakeLock::new();
    let setting = FakeSetting::with_events(true, &events);
    let status: Arc<FakeStatus> = Arc::default();
    let spawner = FakeSpawner::new(&events, behaviors);
    let tokens = Arc::new(FakeTokens {
        events: events.clone(),
        ..FakeTokens::default()
    });
    let probe = Arc::new(FakeProbe {
        events: events.clone(),
        ..FakeProbe::default()
    });
    let supervisor = Supervisor::with_flavor(
        Deps {
            spawner: spawner.clone(),
            setting: setting.clone(),
            tokens: tokens.clone(),
            probe: probe.clone(),
            lock,
            core: Arc::new(FakeCore),
            status: status.clone(),
            env: Arc::new(env_spec()),
            clock: Arc::new(SystemClock),
        },
        timings,
        Flavor::local().with_console(console),
    );
    let cancel = CancellationToken::new();
    let task = {
        let (s, c) = (supervisor.clone(), cancel.clone());
        tokio::spawn(async move { s.run(c).await })
    };
    Rig {
        supervisor,
        spawner,
        setting,
        tokens,
        probe,
        status,
        events,
        cancel,
        task,
    }
}

fn is_gateway(spec: &SpawnSpec) -> bool {
    spec.program == Path::new(GATEWAY)
}

fn env_of<'a>(spec: &'a SpawnSpec, name: &str) -> Option<&'a str> {
    spec.env
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

fn issued_for(rig: &Rig, account: Uuid) -> Vec<String> {
    rig.tokens
        .issued
        .lock()
        .unwrap()
        .iter()
        .filter(|(a, _)| *a == account)
        .map(|(_, t)| t.clone())
        .collect()
}

/// The gateway starts first, with a token of the console account in its environment only; the
/// controller then gets the tunnel flags and its own token.
#[tokio::test]
async fn the_console_gateway_starts_before_the_controller_with_its_own_token() {
    let rig = console_rig(FakeConsole::new(true), vec![]);
    until("both children", || rig.spawner.spawns() == 2).await;
    let specs = rig.spawner.specs.lock().unwrap().clone();
    assert!(is_gateway(&specs[0]), "{:?}", specs[0]);
    let gateway_token = issued_for(&rig, CONSOLE_ACCOUNT);
    assert_eq!(gateway_token.len(), 1);
    assert_eq!(
        env_of(&specs[0], GATEWAY_TOKEN_VAR),
        Some(gateway_token[0].as_str())
    );
    assert!(env_of(&specs[0], TOKEN_VAR).is_none());
    assert!(!specs[0].args.join(" ").contains(&gateway_token[0]));
    let controller = &specs[1];
    assert!(!is_gateway(controller));
    assert!(controller.args.ends_with(&TUNNEL_FLAGS.map(str::to_owned)));
    assert_eq!(
        env_of(controller, TOKEN_VAR),
        Some(issued_for(&rig, ACCOUNT)[0].as_str())
    );
    assert!(env_of(controller, GATEWAY_TOKEN_VAR).is_none());
    rig.finish().await;
}

/// A gateway that never answers is stopped and its tokens revoked; the controller starts without
/// the tunnel flags (its machines have no console), and the runner does not fail.
#[tokio::test]
async fn a_gateway_that_is_never_ready_is_stopped_and_the_controller_starts_without_a_console() {
    let rig = console_rig(
        FakeConsole::new(false),
        vec![Behavior {
            label: Some("gateway"),
            ..Behavior::default()
        }],
    );
    until("the controller", || rig.spawner.spawns() == 2).await;
    let specs = rig.spawner.specs.lock().unwrap().clone();
    assert!(is_gateway(&specs[0]));
    assert!(!specs[1].args.iter().any(|a| a == "--tunnel-addr"));
    assert!(names(&rig.events).contains(&"terminate:gateway".to_owned()));
    assert!(
        rig.tokens
            .revoked
            .lock()
            .unwrap()
            .contains(&CONSOLE_ACCOUNT)
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_ne!(rig.supervisor.state().state, LocalRunnerState::Failed);
    assert_eq!(
        rig.spawner.spawns(),
        2,
        "no other gateway while the controller runs"
    );
    rig.finish().await;
}

/// A gateway that exits is started again alone, with a fresh token; the controller is untouched.
#[tokio::test]
async fn a_gateway_that_exits_is_started_again_alone() {
    let rig = console_rig(
        FakeConsole::new(true),
        vec![
            Behavior {
                exit_after: Some(Duration::from_millis(60)),
                ..Behavior::default()
            },
            Behavior::default(),
            Behavior::default(),
        ],
    );
    until("the second gateway", || rig.spawner.spawns() == 3).await;
    let specs = rig.spawner.specs.lock().unwrap().clone();
    assert!(is_gateway(&specs[0]) && !is_gateway(&specs[1]) && is_gateway(&specs[2]));
    let tokens = issued_for(&rig, CONSOLE_ACCOUNT);
    assert_eq!(tokens.len(), 2);
    assert_eq!(
        env_of(&specs[2], GATEWAY_TOKEN_VAR),
        Some(tokens[1].as_str())
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        rig.spawner
            .specs
            .lock()
            .unwrap()
            .iter()
            .filter(|s| !is_gateway(s))
            .count(),
        1,
        "the controller was not restarted"
    );
    rig.finish().await;
}

/// Plan review M3: a controller that exits is started again with the one live gateway, which is
/// neither restarted nor given a new token; the new controller gets the tunnel flags again.
#[tokio::test]
async fn a_controller_that_exits_reuses_the_one_live_gateway() {
    let console = FakeConsole::new(true);
    let rig = console_rig(
        console.clone(),
        vec![
            Behavior::default(),
            Behavior {
                exit_after: Some(Duration::from_millis(40)),
                ..Behavior::default()
            },
            Behavior::default(),
        ],
    );
    until("the second controller", || rig.spawner.spawns() == 3).await;
    let specs = rig.spawner.specs.lock().unwrap().clone();
    assert_eq!(specs.iter().filter(|s| is_gateway(s)).count(), 1);
    assert!(specs[2].args.ends_with(&TUNNEL_FLAGS.map(str::to_owned)));
    assert_eq!(issued_for(&rig, CONSOLE_ACCOUNT).len(), 1);
    assert_eq!(console.prepared.load(Ordering::SeqCst), 1);
    assert!(
        !rig.tokens
            .revoked
            .lock()
            .unwrap()
            .contains(&CONSOLE_ACCOUNT)
    );
    rig.finish().await;
}

/// A runner that fails (the controller keeps exiting) stops its gateway and revokes its tokens.
#[tokio::test]
async fn a_failed_runner_stops_its_gateway() {
    let mut behaviors = vec![Behavior {
        label: Some("gateway"),
        ..Behavior::default()
    }];
    behaviors.extend((0..5).map(|_| Behavior {
        exit_after: Some(Duration::from_millis(5)),
        ..Behavior::default()
    }));
    let rig = console_rig(FakeConsole::new(true), behaviors);
    until("failed", || {
        rig.supervisor.state().state == LocalRunnerState::Failed
            || rig.status.read().state == LocalRunnerState::Failed
    })
    .await;
    until("the gateway stopped", || {
        names(&rig.events).contains(&"terminate:gateway".to_owned())
    })
    .await;
    until("its tokens revoked", || {
        rig.tokens
            .revoked
            .lock()
            .unwrap()
            .contains(&CONSOLE_ACCOUNT)
    })
    .await;
    rig.finish().await;
}

/// PR review M3: a gateway that exited is not forgotten. A shutdown before its restart still
/// revokes the console account's tokens (the setting stays on, so the account would still pass).
#[tokio::test]
async fn a_shutdown_after_a_gateway_crash_still_revokes_the_console_tokens() {
    let slow_retry = Timings {
        backoff_min: Duration::from_secs(30),
        backoff_max: Duration::from_secs(60),
        ..fast()
    };
    let rig = console_rig_with(
        FakeConsole::new(true),
        vec![
            Behavior {
                exit_after: Some(Duration::from_millis(40)),
                ..Behavior::default()
            },
            Behavior::default(),
        ],
        slow_retry,
    );
    until("both children", || rig.spawner.spawns() == 2).await;
    // The gateway exits; its restart is 30 seconds away.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !rig.tokens
            .revoked
            .lock()
            .unwrap()
            .contains(&CONSOLE_ACCOUNT)
    );
    let tokens = rig.tokens.clone();
    rig.finish().await;
    assert_eq!(
        tokens
            .revoked
            .lock()
            .unwrap()
            .iter()
            .filter(|a| **a == CONSOLE_ACCOUNT)
            .count(),
        1
    );
}

/// A disable stops the controller first (the drain can still reach consoles), then the gateway,
/// and revokes both accounts' tokens.
#[tokio::test]
async fn a_disable_stops_the_controller_then_the_gateway() {
    let rig = console_rig(
        FakeConsole::new(true),
        vec![
            Behavior {
                label: Some("gateway"),
                ..Behavior::default()
            },
            Behavior {
                label: Some("controller"),
                ..Behavior::default()
            },
        ],
    );
    until("both children", || rig.spawner.spawns() == 2).await;
    rig.setting.request_disable();
    rig.supervisor.stop().await.unwrap();
    until("off", || !rig.setting.get().enabled).await;
    let names = names(&rig.events);
    let at = |n: &str| names.iter().position(|e| e == n).unwrap_or(usize::MAX);
    assert!(
        at("terminate:controller") < at("terminate:gateway"),
        "{names:?}"
    );
    let revoked = rig.tokens.revoked.lock().unwrap().clone();
    assert!(revoked.contains(&ACCOUNT) && revoked.contains(&CONSOLE_ACCOUNT));
    rig.finish().await;
}

// ---- LC1: the real console launch (files only; no gateway runs) ----------------------------------

fn managed_console(root: &Path, exe_dir: Option<&Path>) -> ManagedConsole {
    ManagedConsole {
        dir: root.join("console"),
        console_listen: "127.0.0.1:7305".parse().unwrap(),
        tunnel_listen: "127.0.0.1:7306".parse().unwrap(),
        app_origin: "http://127.0.0.1:7300".into(),
        locator: Locator {
            exe_dir: exe_dir.map(Path::to_path_buf),
            path_env: String::new(),
        },
        parent_env: BTreeMap::from([
            ("HOME".to_owned(), "/home/fictional".to_owned()),
            ("LANG".to_owned(), "C.UTF-8".to_owned()),
            (
                "WRAPT__DB__URL".to_owned(),
                "postgres://secret.example".to_owned(),
            ),
        ]),
        ready_timeout: Duration::from_millis(50),
    }
}

#[tokio::test]
async fn the_managed_console_makes_its_ca_once_and_writes_the_gateway_configuration() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    // No gateway binary: no console, nothing written.
    let console = managed_console(root.path(), Some(bin.path()));
    let err = console.prepare("http://127.0.0.1:7302").await.unwrap_err();
    assert!(err.contains("wrapt-gateway"), "{err}");
    assert!(!root.path().join("console").exists());

    std::fs::write(bin.path().join("wrapt-gateway"), "#!/bin/sh\n").unwrap();
    let dir = root.path().join("console");
    // What a start that was cut off left behind is thrown away, not taken for the authority.
    std::fs::create_dir_all(dir.join("tunnel-ca.new")).unwrap();
    std::fs::write(dir.join("tunnel-ca.new/ca.key"), "half").unwrap();
    let plan = console.prepare("http://127.0.0.1:7302").await.unwrap();
    assert!(!dir.join("tunnel-ca.new").exists());
    let ca = dir.join("tunnel-ca");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&ca.join("ca.key")), 0o600);
    let key = std::fs::read(ca.join("ca.key")).unwrap();
    assert_eq!(plan.gateway.program, bin.path().join("wrapt-gateway"));
    assert_eq!(plan.gateway.args, ["serve"]);
    assert_eq!(
        plan.controller_args,
        [
            "--tunnel-ca-dir".to_owned(),
            ca.display().to_string(),
            "--tunnel-addr".to_owned(),
            "127.0.0.1:7306".to_owned(),
            "--tunnel-server-name".to_owned(),
            "tunnel.sb.wrapt.example".to_owned(),
        ]
    );
    let env: BTreeMap<String, String> = plan.gateway.env.iter().cloned().collect();
    let config_dir = PathBuf::from(&env["WRAPT_CONFIG_DIR"]);
    assert_eq!(env["WRAPT_ENV"], "selfhost");
    assert_eq!(env["HOME"], "/home/fictional");
    assert!(
        !env.contains_key("WRAPT__DB__URL"),
        "nothing else of the server"
    );
    assert!(
        !env.contains_key(GATEWAY_TOKEN_VAR),
        "the supervisor adds the token"
    );
    let toml: toml::Table =
        toml::from_str(&std::fs::read_to_string(config_dir.join("default.toml")).unwrap()).unwrap();
    let g = toml["gateway"].as_table().unwrap();
    assert_eq!(g["public_listen"].as_str(), Some("127.0.0.1:7305"));
    assert_eq!(g["tunnel_listen"].as_str(), Some("127.0.0.1:7306"));
    assert_eq!(g["app_origin"].as_str(), Some("http://127.0.0.1:7300"));
    assert_eq!(g["core_url"].as_str(), Some("http://127.0.0.1:7302"));
    assert_eq!(g["environment"].as_str(), Some("selfhost"));
    assert_eq!(g["tunnel_ca_dir"].as_str(), Some(ca.to_str().unwrap()));
    assert!(g.get("core_token").is_none());

    // A second start keeps the CA (running threads hold certificates it signed).
    console.prepare("http://127.0.0.1:7302").await.unwrap();
    assert_eq!(std::fs::read(ca.join("ca.key")).unwrap(), key);
    // A CA that cannot be read is no console, and is not replaced.
    std::fs::write(ca.join("ca.key"), "not a key").unwrap();
    let err = console.prepare("http://127.0.0.1:7302").await.unwrap_err();
    assert!(err.contains("tunnel-ca"), "{err}");
    assert_eq!(std::fs::read(ca.join("ca.key")).unwrap(), b"not a key");
    // Nothing answers on the listener: not ready, within the bound.
    assert!(!console.ready().await);
}

// ---- A restart of the server: the managed runner serves again at once (2026-12-10) -----------
//
// The owner's desktop app: after every restart of the local server the new controller of
// `managed-local` was refused (`runner_owned`) until the previous controller's lease had run out
// plus `MAX_OPERATION`, about 17 minutes. These tests run the real supervisor, the real process
// spawner and the real Threads module on a test database; a shell script stands in for
// `wrapt-sandbox control` and the test makes each child's poll the way the real controller does:
// as the incarnation `--owner-id` names, or as a fresh `cp-` id when it was given none.

/// The managed account's name, as the enable records it.
const MANAGED_ACCOUNT: &str = "local-runner";

/// A real Threads module with the managed local runner on, its profile announced and bound to the
/// managed account, and a directory for the run root and the script's log.
struct Restart {
    t: crate::support::TestApp,
    deps: wrapt_threads::ThreadsDeps,
    dir: tempfile::TempDir,
    /// The owner each spawned child polls as, by its pid (made once per child).
    owners: Mutex<BTreeMap<u32, String>>,
}

/// One running server: its supervisor, its shutdown token and its task.
struct Server {
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Restart {
    async fn new() -> Self {
        use serde_json::json;
        let test = wrapt_testkit::TestDb::new().await.unwrap();
        crate::support::grant_platform_roles(&test).await;
        let cfg = crate::support::config(&test, &[]);
        let t = crate::support::build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
        let deps = wrapt_app::lima_setup::threads_deps(&t.app);
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
             VALUES ('threads.local_runner', $1, 1, $2, now())",
        )
        .bind(json!({
            "enabled": true,
            "profile": wrapt_threads::runner::local::MANAGED_PROFILE,
            "service_account_id": ACCOUNT,
            "acknowledged_by": wrapt_identity::SYSTEM_USER_ID,
            "acknowledged_at": "2026-12-10T00:00:00Z",
        }))
        .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
        .execute(t.test.admin())
        .await
        .unwrap();
        t.app.platform.settings.load().await.unwrap();
        wrapt_threads::runner::announce(
            &deps,
            wrapt_threads::runner::local::MANAGED_PROFILE,
            &wrapt_threads_api::internal::RunnerAnnounce {
                kind: "host".to_owned(),
                capabilities: json!({"docker_in_thread": "none", "isolation": "process"}),
                backend_identity: "host:laptop.example".to_owned(),
            },
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO threads.runner_binding (profile, account, bound_at) \
             VALUES ($1, $2, now())",
        )
        .bind(wrapt_threads::runner::local::MANAGED_PROFILE)
        .bind(MANAGED_ACCOUNT)
        .execute(t.test.admin())
        .await
        .unwrap();
        Self {
            t,
            deps,
            dir: tempfile::tempdir().unwrap(),
            owners: Mutex::default(),
        }
    }

    fn run_root(&self) -> PathBuf {
        self.dir.path().join("runner")
    }

    fn log(&self) -> PathBuf {
        self.dir.path().join("spawns.log")
    }

    /// The stand-in for `wrapt-sandbox control`: it writes its pid and argv, then waits in its
    /// own process group (with a child of its own, like a provider call's helper).
    fn controller(&self) -> PathBuf {
        script(
            self.dir.path(),
            "controller",
            &format!(
                "echo \"$$ $*\" >> {log}\nsleep 300 &\nwait",
                log = self.log().display()
            ),
        )
    }

    /// A server: the real supervisor over the script, the real Threads probe, its own lock.
    fn server(&self) -> Server {
        let mut env = env_spec();
        env.sandbox_program = self.controller();
        env.run_root = self.run_root();
        env.parent_env
            .insert("PATH".into(), std::env::var("PATH").unwrap_or_default());
        let supervisor = Supervisor::new(
            Deps {
                spawner: Arc::new(ProcessSpawner),
                setting: FakeSetting::new(true),
                tokens: Arc::new(FakeTokens::default()),
                probe: Arc::new(wrapt_app::local_runner::ThreadsProbe(self.deps.clone())),
                lock: FakeLock::new(),
                core: Arc::new(FakeCore),
                status: Arc::new(FakeStatus::default()),
                env: Arc::new(env),
                clock: Arc::new(SystemClock),
            },
            fast(),
        );
        let cancel = CancellationToken::new();
        let task = {
            let (s, c) = (supervisor.clone(), cancel.clone());
            tokio::spawn(async move { s.run(c).await })
        };
        Server { cancel, task }
    }

    /// The `n`th child spawned (from 1): its pid and the owner it polls as.
    async fn child(&self, n: usize) -> (u32, String) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let text = std::fs::read_to_string(self.log()).unwrap_or_default();
            if let Some(line) = text.lines().nth(n - 1) {
                let mut words = line.split_whitespace();
                let pid: u32 = words.next().unwrap().parse().unwrap();
                let args: Vec<&str> = words.collect();
                let named = args
                    .windows(2)
                    .find(|w| w[0] == "--owner-id")
                    .map(|w| w[1].to_owned());
                let owner = self
                    .owners
                    .lock()
                    .unwrap()
                    .entry(pid)
                    .or_insert_with(|| {
                        // What `wrapt-sandbox control` does without `--owner-id`.
                        named.unwrap_or_else(wrapt_sandbox::control::new_owner_id)
                    })
                    .clone();
                return (pid, owner);
            }
            assert!(Instant::now() < deadline, "no child number {n} was spawned");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// One poll of the managed profile as `owner`, the way the controller polls (no wait): the
    /// lease's epoch when it holds it now, else the refusal's code.
    async fn poll(&self, owner: &str) -> Result<u64, String> {
        managed_poll(&self.deps, owner).await?;
        let epoch: i64 = sqlx::query_scalar(
            "SELECT epoch FROM threads.runner_lease WHERE profile = $1 AND owner_id = $2",
        )
        .bind(wrapt_threads::runner::local::MANAGED_PROFILE)
        .bind(owner)
        .fetch_one(self.t.test.admin())
        .await
        .unwrap();
        Ok(u64::try_from(epoch).unwrap())
    }

    /// Writes the run root's record of controllers as a server that started `owner` in the
    /// process group `pgid` would have left it (the format of plan D2).
    fn record(&self, owner: &str, pgid: u32) {
        let root = self.run_root();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("controllers.json"),
            serde_json::json!({
                "version": 1,
                "controllers": [{"owner": owner, "pgid": pgid}],
            })
            .to_string(),
        )
        .unwrap();
    }

    /// Whether the managed lease has been released: it lapsed for the whole grace.
    async fn released(&self) -> bool {
        let expires: Timestamp =
            sqlx::query_scalar("SELECT expires_at FROM threads.runner_lease WHERE profile = $1")
                .bind(wrapt_threads::runner::local::MANAGED_PROFILE)
                .fetch_one(self.t.test.admin())
                .await
                .unwrap();
        let grace = i64::try_from(wrapt_threads::runner::MAX_OPERATION.as_micros()).unwrap();
        expires.as_microsecond() + grace <= self.t.clock.now().as_microsecond()
    }

    /// Polls as `owner` until it holds the lease (bounded): the epoch, or the last refusal.
    async fn serving_within(&self, owner: &str, bound: Duration) -> Result<u64, String> {
        let deadline = Instant::now() + bound;
        loop {
            let polled = self.poll(owner).await;
            if polled.is_ok() || Instant::now() >= deadline {
                return polled;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// The managed account's poll of the managed profile as `owner`, without a wait.
async fn managed_poll(deps: &wrapt_threads::ThreadsDeps, owner: &str) -> Result<(), String> {
    let query = wrapt_threads_api::internal::CommandsQuery {
        runner: Some(wrapt_threads::runner::local::MANAGED_PROFILE.to_owned()),
        owner: Some(owner.to_owned()),
        ..wrapt_threads_api::internal::CommandsQuery::default()
    };
    wrapt_threads::sandbox::commands_as(deps, &query, MANAGED_ACCOUNT)
        .await
        .map(|_| ())
        .map_err(|error| format!("{:?}", error.code))
}

impl Server {
    /// A clean stop, as SIGTERM to the server gives.
    async fn shut_down(self) {
        self.cancel.cancel();
        tokio::time::timeout(Duration::from_secs(10), self.task)
            .await
            .expect("the shutdown ends")
            .unwrap();
    }

    /// The supervisor ends without its stop path: nothing is stopped or released on the way out.
    /// Its child's group is killed as the child's handle drops (`ProcessChild::drop`), so the
    /// controller dies with it; the orphan that outlives its server is the sandbox crate's
    /// `control_parent` test.
    async fn die(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

/// The bug as the owner saw it: a clean restart of the server locked the managed runner out.
#[tokio::test]
async fn a_restarted_server_serves_the_managed_runner_at_once() {
    let w = Restart::new().await;
    let first = w.server();
    let (pid, owner) = w.child(1).await;
    assert_eq!(
        w.serving_within(&owner, Duration::from_secs(10)).await,
        Ok(1),
        "the first controller takes the lease"
    );
    first.shut_down().await;
    until("the first controller to be gone", || !alive(pid)).await;

    let second = w.server();
    let (_, owner) = w.child(2).await;
    assert_eq!(
        w.serving_within(&owner, Duration::from_secs(10)).await,
        Ok(2),
        "the restarted server's controller must serve within seconds, not after the previous \
         controller's lease plus MAX_OPERATION"
    );
    second.shut_down().await;
}

/// The same when the first server's supervisor ended without its stop path (its controller died
/// with it): nothing was stopped or released on the way out.
#[tokio::test]
async fn a_supervisor_that_died_without_its_stop_path_does_not_lock_the_runner_out() {
    let w = Restart::new().await;
    let first = w.server();
    let (pid, owner) = w.child(1).await;
    assert_eq!(
        w.serving_within(&owner, Duration::from_secs(10)).await,
        Ok(1)
    );
    first.die().await;
    until("the first controller to be gone", || !alive(pid)).await;

    let second = w.server();
    let (_, owner) = w.child(2).await;
    assert_eq!(
        w.serving_within(&owner, Duration::from_secs(10)).await,
        Ok(2),
        "the next server's controller must serve within seconds"
    );
    second.shut_down().await;
}

/// A previous controller that is still alive keeps its lease, whatever the record says: the next
/// controller is refused while it lives (it may be mid-call). Once its process group has ended
/// the lease is released and the next controller serves.
#[tokio::test]
async fn a_previous_controller_that_is_still_alive_keeps_its_lease() {
    use std::os::unix::process::CommandExt;
    let w = Restart::new().await;
    let mut previous = std::process::Command::new("sleep")
        .arg("300")
        .process_group(0)
        .spawn()
        .unwrap();
    let owner = wrapt_sandbox::control::new_owner_id();
    assert_eq!(w.poll(&owner).await, Ok(1));
    w.record(&owner, previous.id());

    let server = w.server();
    let (_, next) = w.child(1).await;
    let watch = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < watch {
        assert_eq!(
            w.poll(&next).await,
            Err("RunnerOwned".to_owned()),
            "a live previous controller keeps its lease"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        w.poll(&owner).await,
        Ok(1),
        "the live previous controller still renews"
    );

    previous.kill().unwrap();
    previous.wait().unwrap();
    assert_eq!(
        w.serving_within(&next, Duration::from_secs(10)).await,
        Ok(2),
        "once its group has ended, the next controller serves within seconds"
    );
    server.shut_down().await;
}

/// A helper the previous controller started in its process group outlives it (a provider call
/// still running): the group is not empty, so the lease is kept until the helper ends.
#[tokio::test]
async fn a_helper_left_in_the_previous_controllers_group_keeps_the_lease() {
    use std::os::unix::process::CommandExt;
    let w = Restart::new().await;
    let helper_file = w.dir.path().join("helper.pid");
    let mut leader = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            &format!("sleep 300 & echo $! > {}", helper_file.display()),
        ])
        .process_group(0)
        .spawn()
        .unwrap();
    let group = leader.id();
    leader.wait().unwrap();
    let helper = read_pid(&helper_file).await;
    assert!(
        !alive(group) && alive(helper),
        "the leader ended, its helper did not"
    );
    let owner = wrapt_sandbox::control::new_owner_id();
    assert_eq!(w.poll(&owner).await, Ok(1));
    w.record(&owner, group);

    let server = w.server();
    let (_, next) = w.child(1).await;
    let watch = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < watch {
        assert_eq!(
            w.poll(&next).await,
            Err("RunnerOwned".to_owned()),
            "a helper alive in the previous controller's group keeps the lease"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    std::process::Command::new("kill")
        .args(["-KILL", &helper.to_string()])
        .status()
        .unwrap();
    assert_eq!(
        w.serving_within(&next, Duration::from_secs(10)).await,
        Ok(2),
        "once the helper has ended, the next controller serves within seconds"
    );
    server.shut_down().await;
}

/// A poll the dead controller sent before it died, admitted by the server and waiting on the
/// claim lock, renews the dead owner's lease after the release. The next controller
/// must still serve within seconds.
#[tokio::test]
async fn a_renewal_the_dead_controller_sent_before_it_died_does_not_lock_the_runner_out() {
    use std::os::unix::process::CommandExt;
    let w = Restart::new().await;
    let owner = wrapt_sandbox::control::new_owner_id();
    assert_eq!(w.poll(&owner).await, Ok(1));
    // The dead controller's process group has ended.
    let mut dead = std::process::Command::new("true")
        .process_group(0)
        .spawn()
        .unwrap();
    let group = dead.id();
    dead.wait().unwrap();
    w.record(&owner, group);

    // Its last poll waits on the claim lock that every poll takes before it renews.
    let mut held = w.t.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!(
            "threads.runner_binding:{}",
            wrapt_threads::runner::local::MANAGED_PROFILE
        ))
        .execute(&mut *held)
        .await
        .unwrap();
    let stale = {
        let (deps, owner) = (w.deps.clone(), owner.clone());
        tokio::spawn(async move { managed_poll(&deps, &owner).await })
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted",
        )
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        assert!(Instant::now() < deadline, "the stale poll never waited");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let server = w.server();
    let (_, next) = w.child(1).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !w.released().await {
        assert!(
            Instant::now() < deadline,
            "the dead controller's lease was never released"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The paused poll goes on now and renews the dead owner's lease: it is answered, not refused
    // (a poll of another owner would get `runner_owned` here).
    held.commit().await.unwrap();
    assert_eq!(stale.await.unwrap(), Ok(()));

    assert_eq!(
        w.serving_within(&next, Duration::from_secs(10)).await,
        Ok(2),
        "the next controller serves within seconds even after the stale renewal"
    );
    server.shut_down().await;
}

// ---- The release step with fakes: a proof, a holder, a run root (2026-12-10) ----------------

/// A process table the test sets: `None` cannot be read.
#[derive(Default)]
struct FakeTable(Mutex<Option<BTreeSet<u32>>>);

impl FakeTable {
    fn set(&self, groups: Option<&[u32]>) {
        *self.0.lock().unwrap() = groups.map(|g| g.iter().copied().collect());
    }
}

#[async_trait]
impl wrapt_app::local_runner::ProcessTable for FakeTable {
    async fn groups(&self) -> Option<BTreeSet<u32>> {
        self.0.lock().unwrap().clone()
    }
}

/// A probe with a lease: who holds it, and the releases asked for.
#[derive(Default)]
struct LeaseProbe {
    holder: Mutex<Option<String>>,
    asked: AtomicU64,
    released: Mutex<Vec<String>>,
}

impl LeaseProbe {
    fn hold(&self, owner: &str) {
        *self.holder.lock().unwrap() = Some(owner.to_owned());
    }
    fn released(&self) -> Vec<String> {
        self.released.lock().unwrap().clone()
    }
}

#[async_trait]
impl Probe for LeaseProbe {
    async fn active_sandboxes(&self) -> Result<u64, String> {
        Ok(0)
    }
    async fn stop_sandboxes(&self) -> Result<u64, String> {
        Ok(0)
    }
    async fn announced_since(&self, _since: Timestamp) -> bool {
        false
    }
    async fn lease_holder(&self) -> Result<Option<String>, String> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Ok(self.holder.lock().unwrap().clone())
    }
    async fn release_lease(&self, owner: &str) -> Result<bool, String> {
        let held = self.holder.lock().unwrap().as_deref() == Some(owner);
        if held {
            self.released.lock().unwrap().push(owner.to_owned());
        }
        Ok(held)
    }
}

/// A supervisor over fakes, the fake table and the lease probe, launching `launch`.
fn lease_rig(
    lock: &Arc<FakeLock>,
    probe: &Arc<LeaseProbe>,
    table: &Arc<FakeTable>,
    launch: Arc<dyn Launch>,
) -> (
    Arc<FakeSpawner>,
    CancellationToken,
    tokio::task::JoinHandle<()>,
) {
    let events = events();
    let spawner = FakeSpawner::new(&events, vec![]);
    let supervisor = Supervisor::with_table(
        Deps {
            spawner: spawner.clone(),
            setting: FakeSetting::new(true),
            tokens: Arc::new(FakeTokens::default()),
            probe: probe.clone(),
            lock: lock.clone(),
            core: Arc::new(FakeCore),
            status: Arc::new(FakeStatus::default()),
            env: launch,
            clock: Arc::new(SystemClock),
        },
        fast(),
        wrapt_app::local_runner::Flavor::local(),
        table.clone(),
    );
    let cancel = CancellationToken::new();
    let task = {
        let (s, c) = (supervisor, cancel.clone());
        tokio::spawn(async move { s.run(c).await })
    };
    (spawner, cancel, task)
}

fn env_in(root: &Path) -> Arc<dyn Launch> {
    let mut env = env_spec();
    env.run_root = root.to_path_buf();
    Arc::new(env)
}

fn owners(root: &Path) -> Vec<(String, bool)> {
    wrapt_app::local_runner::read_record(root)
        .unwrap()
        .into_iter()
        .map(|e| (e.owner, e.gone))
        .collect()
}

fn spawned_owner(spawner: &FakeSpawner, n: usize) -> String {
    let args = spawner.specs.lock().unwrap()[n].args.clone();
    let at = args.iter().position(|a| a == "--owner-id").unwrap();
    args[at + 1].clone()
}

/// Nothing is released without a proof: an unreadable table, then a table that shows the group,
/// keep the lease. Once the group is gone the lease is released, and the entry stays (released
/// again while the dead owner holds the lease) until a successor holds it.
#[tokio::test]
async fn the_release_step_needs_the_whole_group_gone_and_keeps_the_entry_until_a_successor_holds() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("runner");
    wrapt_app::local_runner::write_record(
        &root,
        &[wrapt_app::local_runner::RecordedController {
            owner: "cp-previous".to_owned(),
            pgid: Some(4242),
            gone: false,
        }],
    )
    .unwrap();
    let probe = Arc::new(LeaseProbe::default());
    probe.hold("cp-previous");
    let table = Arc::new(FakeTable::default());
    let (spawner, cancel, task) = lease_rig(&FakeLock::new(), &probe, &table, env_in(&root));
    until("the spawn", || spawner.spawns() == 1).await;
    let next = spawned_owner(&spawner, 0);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        probe.released().is_empty(),
        "an unreadable table proves nothing"
    );
    assert_eq!(
        owners(&root),
        [("cp-previous".to_owned(), false), (next.clone(), false)]
    );

    table.set(Some(&[1, 4242]));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(probe.released().is_empty(), "a live group keeps the lease");

    table.set(Some(&[1]));
    until("the release", || !probe.released().is_empty()).await;
    assert_eq!(probe.released()[0], "cp-previous");
    assert_eq!(
        owners(&root),
        [("cp-previous".to_owned(), true), (next.clone(), false)],
        "kept, proven gone, while it holds the lease"
    );
    // A stale renewal of the dead owner: released again on a tick, without a new proof.
    table.set(None);
    let before = probe.released().len();
    until("the release again", || probe.released().len() > before).await;

    // A successor holds the lease now: the entry leaves the record.
    probe.hold(&next);
    let deadline = Instant::now() + Duration::from_secs(5);
    while owners(&root) != [(next.clone(), false)] {
        assert!(Instant::now() < deadline, "{:?}", owners(&root));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

/// An entry whose owner does not hold the lease is never released, and it stays (a poll it sent
/// before it died may still take the lease) until the live child holds the
/// lease; then it leaves the record. The record keeps at most 16 entries besides the live one.
#[tokio::test]
async fn an_entry_that_does_not_hold_the_lease_stays_until_the_live_child_holds_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("runner");
    let mut previous: Vec<wrapt_app::local_runner::RecordedController> = (0..20)
        .map(|n| wrapt_app::local_runner::RecordedController {
            owner: format!("cp-old-{n:02}"),
            pgid: Some(5000 + n),
            gone: true,
        })
        .collect();
    previous.push(wrapt_app::local_runner::RecordedController {
        owner: "cp-previous".to_owned(),
        pgid: Some(4242),
        gone: true,
    });
    wrapt_app::local_runner::write_record(&root, &previous).unwrap();
    let probe = Arc::new(LeaseProbe::default());
    probe.hold("cp-someone-else");
    let table = Arc::new(FakeTable::default());
    table.set(Some(&[1]));
    let (spawner, cancel, task) = lease_rig(&FakeLock::new(), &probe, &table, env_in(&root));
    until("the spawn", || spawner.spawns() == 1).await;
    let next = spawned_owner(&spawner, 0);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        probe.released().is_empty(),
        "nothing it does not hold is released"
    );
    let kept = owners(&root);
    assert_eq!(kept.len(), 17, "16 kept besides the live child: {kept:?}");
    assert_eq!(kept[0].0, "cp-old-05", "the oldest went first: {kept:?}");
    assert!(kept.iter().any(|(o, _)| o == "cp-previous"));
    assert_eq!(kept.last().unwrap().0, next);

    // The live child holds the lease now: the others leave the record, unreleased.
    probe.hold(&next);
    let deadline = Instant::now() + Duration::from_secs(5);
    while owners(&root) != [(next.clone(), false)] {
        assert!(Instant::now() < deadline, "{:?}", owners(&root));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(probe.released().is_empty());
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

/// The Lima flavour's launch names no run root: no flags, no record, no lease questions.
#[tokio::test]
async fn a_launch_without_a_run_root_passes_no_flags_keeps_no_record_and_asks_nothing() {
    struct NoRoot(EnvSpec);
    #[async_trait]
    impl Launch for NoRoot {
        async fn prepare(
            &self,
            core_url: &str,
        ) -> Result<wrapt_app::local_runner::LaunchPlan, wrapt_app::local_runner::LaunchRefusal>
        {
            let mut plan = self.0.plan(core_url);
            plan.run_root = None;
            Ok(plan)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("runner");
    let mut env = env_spec();
    env.run_root = root.clone();
    let probe = Arc::new(LeaseProbe::default());
    let table = Arc::new(FakeTable::default());
    table.set(Some(&[1]));
    let (spawner, cancel, task) =
        lease_rig(&FakeLock::new(), &probe, &table, Arc::new(NoRoot(env)));
    until("the spawn", || spawner.spawns() == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let args = spawner.specs.lock().unwrap()[0].args.clone();
    assert!(
        !args
            .iter()
            .any(|a| a == "--owner-id" || a == "--parent-pid"),
        "{args:?}"
    );
    assert!(!root.join("controllers.json").exists());
    assert_eq!(probe.asked.load(Ordering::SeqCst), 0);
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

/// Only the lock holder touches the record or the lease: a server without the lock asks nothing,
/// though the record names a controller proven gone that holds the lease.
#[tokio::test]
async fn a_server_without_the_lock_neither_reads_the_record_nor_releases() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("runner");
    wrapt_app::local_runner::write_record(
        &root,
        &[wrapt_app::local_runner::RecordedController {
            owner: "cp-previous".to_owned(),
            pgid: Some(4242),
            gone: true,
        }],
    )
    .unwrap();
    let lock = FakeLock::new();
    let _taken = lock.try_acquire().await.unwrap().unwrap();
    let probe = Arc::new(LeaseProbe::default());
    probe.hold("cp-previous");
    let table = Arc::new(FakeTable::default());
    table.set(Some(&[1]));
    let (spawner, cancel, task) = lease_rig(&lock, &probe, &table, env_in(&root));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(spawner.spawns(), 0);
    assert_eq!(probe.asked.load(Ordering::SeqCst), 0);
    assert!(probe.released().is_empty());
    assert_eq!(owners(&root), [("cp-previous".to_owned(), true)]);
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

/// The real spawner and the real Threads module: the record names the child's `--owner-id` and
/// its process group, and a clean shutdown releases its lease once the group has ended; the entry
/// stays until a successor holds the lease.
#[tokio::test]
async fn the_record_names_the_child_and_a_shutdown_releases_its_lease() {
    let w = Restart::new().await;
    let server = w.server();
    let (pid, owner) = w.child(1).await;
    let recorded = wrapt_app::local_runner::read_record(&w.run_root()).unwrap();
    assert_eq!(
        recorded,
        [wrapt_app::local_runner::RecordedController {
            owner: owner.clone(),
            pgid: Some(pid),
            gone: false,
        }]
    );
    assert_eq!(
        w.serving_within(&owner, Duration::from_secs(10)).await,
        Ok(1)
    );
    assert!(!w.released().await);
    server.shut_down().await;
    assert!(w.released().await, "released at the shutdown");
    assert_eq!(
        wrapt_app::local_runner::read_record(&w.run_root()).unwrap(),
        [wrapt_app::local_runner::RecordedController {
            owner,
            pgid: Some(pid),
            gone: true,
        }]
    );
}

#[test]
fn the_process_table_reads_groups_and_leaves_zombies_out() {
    use wrapt_app::local_runner::parse_groups;
    let groups = parse_groups("    1 Ss  \n 4242 S+\n 4243 Z\n  77 R\n").unwrap();
    assert_eq!(groups.into_iter().collect::<Vec<_>>(), [1, 77, 4242]);
    assert_eq!(parse_groups(""), None, "an empty table proves nothing");
    assert_eq!(parse_groups("x S\n"), None, "nor does one it cannot read");
}

/// PR review M1: a controller that died before its first poll took the lease, while that poll was
/// already admitted and waiting on the claim lock. The supervisor must not forget it while it
/// holds nothing: the poll goes on later and takes the free lease for the dead owner, and the next
/// controller must still serve within seconds.
#[tokio::test]
async fn a_first_poll_the_dead_controller_sent_before_it_died_does_not_lock_the_runner_out() {
    use std::os::unix::process::CommandExt;
    let w = Restart::new().await;
    let owner = wrapt_sandbox::control::new_owner_id();
    // The dead controller never held the lease, and its process group has ended.
    let mut dead = std::process::Command::new("true")
        .process_group(0)
        .spawn()
        .unwrap();
    let group = dead.id();
    dead.wait().unwrap();
    w.record(&owner, group);

    // Its first poll waits on the claim lock.
    let mut held = w.t.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!(
            "threads.runner_binding:{}",
            wrapt_threads::runner::local::MANAGED_PROFILE
        ))
        .execute(&mut *held)
        .await
        .unwrap();
    let stale = {
        let (deps, owner) = (w.deps.clone(), owner.clone());
        tokio::spawn(async move { managed_poll(&deps, &owner).await })
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted",
        )
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        assert!(Instant::now() < deadline, "the first poll never waited");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // The next server starts its controller while nobody holds the lease, and keeps going.
    let server = w.server();
    let (_, next) = w.child(1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The paused poll goes on now and takes the free lease for the dead owner.
    held.commit().await.unwrap();
    assert_eq!(stale.await.unwrap(), Ok(()));
    assert_eq!(
        w.serving_within(&next, Duration::from_secs(10)).await,
        Ok(2),
        "the next controller serves within seconds even after the dead one's first poll"
    );
    server.shut_down().await;
}
