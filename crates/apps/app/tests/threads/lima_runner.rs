//! The Lima flavour of the managed runner's supervisor (OV4i group C, part 1): its pre-start, the
//! setup hook, the availability facts and the mapping onto the Lima settings. A fake `limactl`
//! (a shell script in a temp directory) and the fakes of the supervisor stand in for Lima and the
//! control plane: no VM is created, no Docker is needed and nothing here starts `wrapt-sandbox`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_app::host_facts::{Executor, HostFacts, HostFs, Run};
use wrapt_app::lima_runner::{
    LimaFacts, LimaFactsInput, LimaLaunch, LimaParts, lima_supervisor, lock_key, status_patch,
};
use wrapt_app::local_runner::{
    Child, CoreUrl, HeldLock, Launch, LaunchPlan, LaunchRefusal, Liveness, Locator, LockSource,
    ManagedListener, ManagedSetting, Probe, RuntimeStatus, SettingSource, SetupJob, SpawnSpec,
    Spawned, Spawner, StatusStore, Supervisor, TOKEN_VAR, Timings, TokenIssuer,
};
use wrapt_core::Timestamp;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_threads::runner::lima::{
    LimaPhase, LimaRunnerSetting, LimaRunnerStatusSetting, state_of,
};
use wrapt_threads_api::{LimaImageSource, LimaRunnerState, LocalRunnerState, LocalRunnerStatus};

const ACCOUNT: Uuid = Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0002);
const CORE: &str = "http://127.0.0.1:4321";

// ---- A fake limactl and a fake source of the control plane ----------------------------------------

struct FakeLima {
    dir: tempfile::TempDir,
}

impl FakeLima {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let script = format!(
            r#"#!/bin/sh
D='{}'
echo "$*" >> "$D/log"
case "$1" in
--version) echo "limactl version 2.2.1" ;;
list)
  if [ "$2" = "--format" ]; then cat "$D/vms"; exit 0; fi
  cat "$D/status" ;;
create) echo "${{2#--name=}}" >> "$D/vms"; echo Stopped > "$D/status" ;;
start)
  echo Running > "$D/status"
  if [ -f "$D/start_block" ]; then echo "$$" > "$D/start.pid"; sleep 300 & echo "$!" > "$D/sleep.pid"; wait; fi ;;
shell)
  case "$4" in
  sudo) echo "$*" > "$D/guard.args"; cat > "$D/guard.stdin"; echo guard ran ;;
  docker)
    case "$5" in
    network)
      case "$6" in
      inspect) [ -f "$D/net" ] && cat "$D/net" || exit 1 ;;
      create) echo harness-plane0 > "$D/net" ;;
      esac ;;
    volume)
      case "$6" in
      inspect) [ -f "$D/vol" ] || exit 1 ;;
      create) touch "$D/vol" ;;
      esac ;;
    container)
      case "$6" in
      inspect) [ -f "$D/ctr" ] && cat "$D/ctr" || exit 1 ;;
      esac ;;
    run) echo true > "$D/ctr" ;;
    start) echo true > "$D/ctr" ;;
    image)
      case "$6" in
      inspect) [ -f "$D/image" ] || exit 1 ;;
      esac ;;
    *) echo "unexpected docker: $*" >&2; exit 9 ;;
    esac ;;
  *) echo "unexpected shell: $*" >&2; exit 9 ;;
  esac ;;
*) echo "unexpected: $*" >&2; exit 9 ;;
esac
"#,
            root.display()
        );
        std::fs::create_dir(root.join("bin")).unwrap();
        let bin = root.join("bin").join("limactl");
        std::fs::write(&bin, script).unwrap();
        make_executable(&bin);
        let exe = root.join("exe");
        std::fs::create_dir(&exe).unwrap();
        let sandbox = exe.join("wrapt-sandbox");
        std::fs::write(&sandbox, "#!/bin/sh\nexit 0\n").unwrap();
        make_executable(&sandbox);
        let fake = Self { dir };
        fake.set("vms", "wrapt-lima\n");
        fake.set("status", "Running\n");
        fake.set("net", "harness-plane0\n");
        fake.set("vol", "");
        fake.set("ctr", "true\n");
        fake.set("image", "");
        fake
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    fn remove(&self, name: &str) {
        let _ = std::fs::remove_file(self.path(name));
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn count(&self, prefix: &str) -> usize {
        self.log().iter().filter(|l| l.starts_with(prefix)).count()
    }

    /// A locator that finds the fake `limactl` on its path and `wrapt-sandbox` beside "the server".
    fn locator(&self) -> Locator {
        Locator {
            exe_dir: Some(self.path("exe")),
            path_env: self.path("bin").display().to_string(),
        }
    }

    fn launch(&self) -> LimaLaunch {
        LimaLaunch::new(self.locator(), "wrapt-lima", server_env())
    }
}

fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The server's environment, with variables the Lima control plane must never inherit.
fn server_env() -> BTreeMap<String, String> {
    [
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/Users/person.example"),
        ("USER", "person"),
        ("LANG", "en_US.UTF-8"),
        ("WRAPT_HOST_ROOT", "/srv/host"),
        ("WRAPT_PROTECTED_DIRS", "/data"),
        ("WRAPT_DATA_DIR", "/data"),
        ("WRAPT_CONFIG_DIR", "/config"),
        ("WRAPT__DB__URL", "postgres://secret.example/db"),
        ("ANTHROPIC_API_KEY", "sk-secret"),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect()
}

// ---- prepare: the pre-start -------------------------------------------------------------------

#[tokio::test]
async fn prepare_starts_a_stopped_vm() {
    let fake = FakeLima::new();
    fake.set("status", "Stopped\n");
    fake.launch().prepare(CORE).await.unwrap();
    assert_eq!(fake.count("start wrapt-lima"), 1);
    assert_eq!(fake.count("create"), 0);
}

#[tokio::test]
async fn prepare_reuses_a_running_vm() {
    let fake = FakeLima::new();
    fake.launch().prepare(CORE).await.unwrap();
    assert_eq!(fake.count("start "), 0);
    assert_eq!(fake.count("create"), 0);
}

#[tokio::test]
async fn a_missing_vm_is_fatal_and_is_never_created() {
    let fake = FakeLima::new();
    fake.set("vms", "another-vm\n");
    let refusal = fake.launch().prepare(CORE).await.unwrap_err();
    assert_eq!(refusal.code, "vm_missing");
    assert!(refusal.fatal);
    assert_eq!(refusal.message, "The Lima VM is gone. Set it up again.");
    let log = fake.log();
    assert!(
        log.iter().all(|l| !l.starts_with("create")),
        "no create call: {log:?}"
    );
    assert_eq!(fake.count("start "), 0);
    assert_eq!(fake.count("shell"), 0, "nothing else ran after the refusal");
}

#[tokio::test]
async fn the_guard_gets_the_port_of_the_core_url() {
    let fake = FakeLima::new();
    fake.launch()
        .prepare("http://127.0.0.1:50123")
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(fake.path("guard.args"))
            .unwrap()
            .trim(),
        "shell wrapt-lima -- sudo bash -s -- 50123"
    );
    // The port follows the listener: another URL, another guard.
    fake.launch()
        .prepare("http://127.0.0.1:50999")
        .await
        .unwrap();
    assert!(
        std::fs::read_to_string(fake.path("guard.args"))
            .unwrap()
            .trim()
            .ends_with("-- 50999")
    );
    assert_eq!(fake.count("shell wrapt-lima -- sudo"), 2);
}

#[tokio::test]
async fn the_plane_is_ensured_at_every_start() {
    let fake = FakeLima::new();
    fake.remove("ctr");
    fake.remove("vol");
    fake.remove("net");
    fake.launch().prepare(CORE).await.unwrap();
    assert!(fake.path("ctr").exists(), "the mirror was created again");
}

#[tokio::test]
async fn a_gone_thread_image_is_fatal() {
    let fake = FakeLima::new();
    fake.remove("image");
    let refusal = fake.launch().prepare(CORE).await.unwrap_err();
    assert_eq!(refusal.code, "image_missing");
    assert!(refusal.fatal);
    assert_eq!(
        refusal.message,
        "Set it up again to put the thread image back."
    );
}

#[tokio::test]
async fn limactl_missing_is_fatal_and_runs_nothing() {
    let fake = FakeLima::new();
    let launch = LimaLaunch::new(
        Locator {
            exe_dir: Some(fake.path("exe")),
            path_env: fake.path("nowhere").display().to_string(),
        },
        "wrapt-lima",
        server_env(),
    );
    let refusal = launch.prepare(CORE).await.unwrap_err();
    assert_eq!(refusal.code, "lima_missing");
    assert!(refusal.fatal);
    assert!(fake.log().is_empty());
}

#[tokio::test]
async fn a_failing_guard_is_a_refusal_that_may_be_retried() {
    let fake = FakeLima::new();
    // A core URL without a port cannot be guarded; nothing after the VM start runs.
    let refusal = fake.launch().prepare("http://127.0.0.1").await.unwrap_err();
    assert!(!refusal.fatal, "{refusal:?}");
    assert!(!fake.path("guard.args").exists());
}

#[tokio::test]
async fn the_plan_is_the_control_plane_for_managed_lima_with_a_tiny_environment() {
    let fake = FakeLima::new();
    let plan = fake.launch().prepare(CORE).await.unwrap();
    assert_eq!(plan.program, fake.path("exe/wrapt-sandbox"));
    assert_eq!(
        plan.args,
        ["control", "--runner", "managed-lima", "--core-url", CORE]
    );
    let names: BTreeSet<&str> = plan.env.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        names,
        BTreeSet::from(["PATH", "HOME", "USER", "LANG"]),
        "only the four pass-through names, with no host-runner variables"
    );
    let text = format!("{plan:?}");
    assert!(!text.contains("secret"), "Debug prints names, not values");
    assert!(plan.env.iter().all(|(k, _)| k != TOKEN_VAR));
}

#[tokio::test]
async fn only_the_variables_the_server_has_are_passed() {
    let fake = FakeLima::new();
    let mut env = server_env();
    env.remove("LANG");
    env.remove("USER");
    let plan = LimaLaunch::new(fake.locator(), "wrapt-lima", env)
        .prepare(CORE)
        .await
        .unwrap();
    let names: BTreeSet<&str> = plan.env.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(names, BTreeSet::from(["PATH", "HOME"]));
}

#[tokio::test]
async fn a_missing_control_plane_binary_is_a_refusal_not_a_guess() {
    let fake = FakeLima::new();
    let launch = LimaLaunch::new(
        Locator {
            exe_dir: Some(fake.path("empty")),
            path_env: fake.path("bin").display().to_string(),
        },
        "wrapt-lima",
        server_env(),
    );
    let refusal = launch.prepare(CORE).await.unwrap_err();
    assert_eq!(refusal.code, "sandbox_missing");
    assert!(!refusal.fatal, "a binary that appears later is used");
}

#[tokio::test]
async fn a_dropped_prepare_stops_what_it_started_as_a_group() {
    let fake = FakeLima::new();
    fake.set("status", "Stopped\n");
    fake.set("start_block", "");
    let launch = fake.launch();
    let outcome = tokio::time::timeout(Duration::from_millis(600), launch.prepare(CORE)).await;
    assert!(outcome.is_err(), "the blocked start never finished");
    let pid = std::fs::read_to_string(fake.path("start.pid")).unwrap();
    let sleeper = std::fs::read_to_string(fake.path("sleep.pid")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(&pid) || alive(&sleeper) {
        assert!(
            Instant::now() < deadline,
            "the start's group is still alive"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ---- The supervisor with the Lima flavour (fakes as in the OV2 tests) -------------------------------

type Events = Arc<Mutex<Vec<String>>>;

fn push(events: &Events, what: &str) {
    events.lock().unwrap().push(what.to_owned());
}

#[derive(Clone, Default)]
struct Behavior {
    exit_after: Option<Duration>,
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
    events: Events,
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
        push(&self.events, "terminate");
        let _ = self.tx.send(Some("terminated".into()));
    }
    fn kill(&mut self) {
        push(&self.events, "kill");
        let _ = self.tx.send(Some("killed".into()));
    }
}

#[async_trait]
impl Spawner for FakeSpawner {
    async fn spawn(&self, spec: &SpawnSpec) -> io::Result<Spawned> {
        self.specs.lock().unwrap().push(spec.clone());
        push(&self.events, "spawn");
        let behavior = self
            .behaviors
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_default();
        let (tx, rx) = watch::channel(None);
        let (line_tx, lines) = mpsc::unbounded_channel();
        if let Some(after) = behavior.exit_after {
            let tx = tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                let _ = tx.send(Some("exit status: 1".into()));
                drop(line_tx);
            });
        } else {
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
                events: self.events.clone(),
            }),
            lines,
        })
    }
}

struct FakeSetting {
    value: Mutex<ManagedSetting>,
    events: Events,
}

impl FakeSetting {
    fn with(enabled: bool, setting_up: bool, events: &Events) -> Arc<Self> {
        Arc::new(Self {
            value: Mutex::new(ManagedSetting {
                enabled,
                stopping: false,
                service_account_id: Some(ACCOUNT),
                setting_up,
            }),
            events: events.clone(),
        })
    }
    fn update(&self, f: impl FnOnce(&mut ManagedSetting)) {
        f(&mut self.value.lock().unwrap());
    }
    fn get(&self) -> ManagedSetting {
        self.value.lock().unwrap().clone()
    }
}

#[async_trait]
impl SettingSource for FakeSetting {
    async fn read(&self) -> Result<ManagedSetting, String> {
        Ok(self.get())
    }
    async fn finish_disable(&self) -> Result<(), String> {
        push(&self.events, "finish_disable");
        let mut v = self.value.lock().unwrap();
        v.enabled = false;
        v.stopping = false;
        Ok(())
    }
}

#[derive(Default)]
struct FakeTokens {
    issued: Mutex<Vec<String>>,
    revoked: Mutex<Vec<Uuid>>,
    events: Events,
}

#[async_trait]
impl TokenIssuer for FakeTokens {
    async fn issue(&self, _account: Uuid) -> Result<String, String> {
        let mut issued = self.issued.lock().unwrap();
        let token = format!("wpl_sa_lima_secret{}", issued.len() + 1);
        issued.push(token.clone());
        Ok(token)
    }
    async fn revoke(&self, account: Uuid) -> Result<(), String> {
        push(&self.events, "revoke");
        self.revoked.lock().unwrap().push(account);
        Ok(())
    }
}

#[derive(Default)]
struct FakeProbe {
    stops: AtomicUsize,
    events: Events,
    /// When set, `announced_since` answers from the announce time this store holds.
    announces_from: Option<Arc<FakeStatus>>,
}

#[async_trait]
impl Probe for FakeProbe {
    async fn active_sandboxes(&self) -> Result<u64, String> {
        Ok(0)
    }
    async fn stop_sandboxes(&self) -> Result<u64, String> {
        push(&self.events, "stop_sandboxes");
        self.stops.fetch_add(1, Ordering::SeqCst);
        Ok(0)
    }
    async fn announced_since(&self, since: Timestamp) -> bool {
        self.announces_from
            .as_ref()
            .and_then(|status| status.stored().announced_at())
            .is_some_and(|announced| announced >= since)
    }
}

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
    fn lose(&self) {
        self.alive.store(false, Ordering::SeqCst);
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

#[derive(Default)]
struct FakeStatus {
    value: Mutex<LocalRunnerStatus>,
    /// The Lima status key as the real mapping (`status_patch`) leaves it, a shallow merge.
    stored: Mutex<serde_json::Map<String, serde_json::Value>>,
    wrote_error: Mutex<bool>,
}

impl FakeStatus {
    fn stored(&self) -> LimaRunnerStatusSetting {
        serde_json::from_value(serde_json::Value::Object(
            self.stored.lock().unwrap().clone(),
        ))
        .unwrap()
    }
    /// The Lima account announces the profile now.
    fn announce(&self) {
        self.stored.lock().unwrap().insert(
            "announced_at".to_owned(),
            serde_json::json!(SystemClock.now().to_string()),
        );
    }
}

#[async_trait]
impl StatusStore for FakeStatus {
    async fn write(&self, status: &RuntimeStatus) -> Result<(), String> {
        let patch = status_patch(status, &mut self.wrote_error.lock().unwrap());
        {
            let mut stored = self.stored.lock().unwrap();
            for (key, value) in patch.as_object().unwrap() {
                if value.is_null() {
                    stored.remove(key);
                } else {
                    stored.insert(key.clone(), value.clone());
                }
            }
        }
        *self.value.lock().unwrap() = LocalRunnerStatus {
            state: status.state,
            last_error: status.last_error.clone(),
        };
        Ok(())
    }
    fn read(&self) -> LocalRunnerStatus {
        self.value.lock().unwrap().clone()
    }
}

struct FakeCore;

#[async_trait]
impl CoreUrl for FakeCore {
    async fn url(&self) -> Result<String, String> {
        Ok(CORE.to_owned())
    }
}

/// A launch that hands out a fixed plan or a refusal.
struct FakeLaunch {
    refusal: Mutex<Option<LaunchRefusal>>,
    prepares: AtomicUsize,
}

impl FakeLaunch {
    fn ok() -> Arc<Self> {
        Arc::new(Self {
            refusal: Mutex::new(None),
            prepares: AtomicUsize::new(0),
        })
    }
    fn refusing(fatal: bool) -> Arc<Self> {
        Arc::new(Self {
            refusal: Mutex::new(Some(LaunchRefusal {
                code: "image_missing",
                message: "Set it up again to put the thread image back.".to_owned(),
                fatal,
            })),
            prepares: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl Launch for FakeLaunch {
    async fn prepare(&self, core_url: &str) -> Result<LaunchPlan, LaunchRefusal> {
        self.prepares.fetch_add(1, Ordering::SeqCst);
        if let Some(refusal) = self.refusal.lock().unwrap().clone() {
            return Err(refusal);
        }
        Ok(LaunchPlan {
            program: PathBuf::from("/opt/wrapt/wrapt-sandbox"),
            args: vec![
                "control".to_owned(),
                "--runner".to_owned(),
                "managed-lima".to_owned(),
                "--core-url".to_owned(),
                core_url.to_owned(),
            ],
            env: vec![("PATH".to_owned(), "/usr/bin".to_owned())],
            run_root: None,
        })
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

/// A poll so long that only an immediate reaction can pass a test inside its deadline.
fn slow_poll() -> Timings {
    Timings {
        poll: Duration::from_secs(30),
        ..fast()
    }
}

struct Rig {
    supervisor: Arc<Supervisor>,
    spawner: Arc<FakeSpawner>,
    setting: Arc<FakeSetting>,
    tokens: Arc<FakeTokens>,
    probe: Arc<FakeProbe>,
    status: Arc<FakeStatus>,
    lock: Arc<FakeLock>,
    events: Events,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

struct RigOptions {
    behaviors: Vec<Behavior>,
    launch: Arc<dyn Launch>,
    setup: Option<Arc<dyn SetupJob>>,
    timings: Timings,
}

fn rig(
    lock: &Arc<FakeLock>,
    events: &Events,
    setting: &Arc<FakeSetting>,
    status: &Arc<FakeStatus>,
    options: RigOptions,
) -> Rig {
    let probe = Arc::new(FakeProbe {
        events: events.clone(),
        ..FakeProbe::default()
    });
    rig_with_probe(lock, events, setting, status, &probe, options)
}

fn rig_with_probe(
    lock: &Arc<FakeLock>,
    events: &Events,
    setting: &Arc<FakeSetting>,
    status: &Arc<FakeStatus>,
    probe: &Arc<FakeProbe>,
    options: RigOptions,
) -> Rig {
    let spawner = FakeSpawner::new(events, options.behaviors);
    let tokens = Arc::new(FakeTokens {
        events: events.clone(),
        ..FakeTokens::default()
    });
    let supervisor = lima_supervisor(
        LimaParts {
            spawner: spawner.clone(),
            setting: setting.clone(),
            tokens: tokens.clone(),
            probe: probe.clone(),
            lock: lock.clone(),
            core: Arc::new(FakeCore),
            status: status.clone(),
            launch: options.launch,
            clock: Arc::new(SystemClock),
            setup: options.setup,
        },
        options.timings,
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
        probe: probe.clone(),
        status: status.clone(),
        lock: lock.clone(),
        events: events.clone(),
        cancel,
        task,
    }
}

fn simple(enabled: bool, launch: Arc<dyn Launch>, behaviors: Vec<Behavior>) -> Rig {
    let events: Events = Arc::default();
    rig(
        &FakeLock::new(),
        &events,
        &FakeSetting::with(enabled, false, &events),
        &Arc::default(),
        RigOptions {
            behaviors,
            launch,
            setup: None,
            timings: fast(),
        },
    )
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

#[tokio::test]
async fn the_spawned_env_has_the_token_and_argv_never_does() {
    let r = simple(true, FakeLaunch::ok(), vec![Behavior::default()]);
    until("the child to spawn", || r.spawner.spawns() == 1).await;
    let spec = r.spawner.specs.lock().unwrap()[0].clone();
    let token = r.tokens.issued.lock().unwrap()[0].clone();
    assert_eq!(
        spec.env
            .iter()
            .find(|(k, _)| k == TOKEN_VAR)
            .map(|(_, v)| v.clone()),
        Some(token.clone())
    );
    assert!(
        spec.args.iter().all(|a| !a.contains(&token)),
        "the token is never in argv"
    );
    assert_eq!(
        spec.args,
        ["control", "--runner", "managed-lima", "--core-url", CORE]
    );
    assert!(!format!("{spec:?}").contains(&token), "Debug hides values");
    r.finish().await;
}

#[tokio::test]
async fn the_real_prepare_and_the_supervisor_spawn_the_lima_control_plane() {
    let fake = FakeLima::new();
    let r = simple(true, Arc::new(fake.launch()), vec![Behavior::default()]);
    until("the child to spawn", || r.spawner.spawns() == 1).await;
    let spec = r.spawner.specs.lock().unwrap()[0].clone();
    assert_eq!(spec.program, fake.path("exe/wrapt-sandbox"));
    let names: BTreeSet<&str> = spec.env.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        names,
        BTreeSet::from(["PATH", "HOME", "USER", "LANG", TOKEN_VAR])
    );
    r.finish().await;
}

#[tokio::test]
async fn a_child_that_exits_is_restarted_with_backoff() {
    let exits = Behavior {
        exit_after: Some(Duration::from_millis(5)),
    };
    let r = simple(
        true,
        FakeLaunch::ok(),
        vec![exits.clone(), exits, Behavior::default()],
    );
    until("three spawns", || r.spawner.spawns() == 3).await;
    until("a running child", || {
        r.status.read().state == LocalRunnerState::Starting
    })
    .await;
    // A new token for every start.
    assert_eq!(r.tokens.issued.lock().unwrap().len(), 3);
    r.finish().await;
}

#[tokio::test]
async fn announce_then_exit_is_starting_until_the_restarted_controller_announces() {
    let status = Arc::new(FakeStatus::default());
    let events: Events = Arc::default();
    let probe = Arc::new(FakeProbe {
        events: events.clone(),
        announces_from: Some(status.clone()),
        ..FakeProbe::default()
    });
    let exits = Behavior {
        exit_after: Some(Duration::from_millis(300)),
    };
    let r = rig_with_probe(
        &FakeLock::new(),
        &events,
        &FakeSetting::with(true, false, &events),
        &status,
        &probe,
        RigOptions {
            behaviors: vec![exits, Behavior::default()],
            launch: FakeLaunch::ok(),
            setup: None,
            timings: Timings {
                backoff_min: Duration::from_millis(1500),
                backoff_max: Duration::from_secs(3),
                ..fast()
            },
        },
    );
    let enabled = LimaRunnerSetting {
        phase: LimaPhase::Enabled,
        ..LimaRunnerSetting::default()
    };
    let state = || state_of(&enabled, &status.stored());
    until("the first child's start", || {
        r.spawner.spawns() == 1 && status.stored().child_started_at().is_some()
    })
    .await;
    status.announce();
    assert_eq!(state(), LimaRunnerState::Running);
    until("the exit to be published", || {
        r.status.read().last_error.is_some()
    })
    .await;
    assert_eq!(
        state(),
        LimaRunnerState::Starting,
        "a controller that exited is not running"
    );
    until("the restart", || {
        r.spawner.spawns() == 2 && status.stored().child_started_at().is_some()
    })
    .await;
    assert_eq!(state(), LimaRunnerState::Starting);
    status.announce();
    assert_eq!(state(), LimaRunnerState::Running);
    r.finish().await;
}

#[tokio::test]
async fn five_failures_give_failed() {
    let exits = Behavior {
        exit_after: Some(Duration::from_millis(1)),
    };
    let r = simple(true, FakeLaunch::ok(), vec![exits; 8]);
    until("failed", || {
        r.status.read().state == LocalRunnerState::Failed
    })
    .await;
    assert_eq!(r.spawner.spawns(), 5);
    assert!(r.status.read().last_error.is_some());
    r.finish().await;
}

#[tokio::test]
async fn a_fatal_refusal_gives_failed_at_once() {
    let launch = FakeLaunch::refusing(true);
    let r = simple(true, launch.clone(), vec![]);
    until("failed", || {
        r.status.read().state == LocalRunnerState::Failed
    })
    .await;
    assert_eq!(r.spawner.spawns(), 0);
    assert_eq!(launch.prepares.load(Ordering::SeqCst), 1, "no retries");
    let error = r.status.read().last_error.unwrap();
    assert!(error.contains("image_missing"), "{error}");
    r.finish().await;
}

#[tokio::test]
async fn a_refusal_that_may_pass_is_retried_with_backoff() {
    let launch = FakeLaunch::refusing(false);
    let r = simple(true, launch.clone(), vec![]);
    until("several tries", || {
        launch.prepares.load(Ordering::SeqCst) >= 2
    })
    .await;
    assert_eq!(r.spawner.spawns(), 0);
    r.finish().await;
}

#[tokio::test]
async fn the_stop_sequence_stops_the_profiles_threads_revokes_and_finishes() {
    let r = simple(true, FakeLaunch::ok(), vec![Behavior::default()]);
    until("the child to spawn", || r.spawner.spawns() == 1).await;
    r.setting.update(|s| s.stopping = true);
    r.supervisor.stop().await.unwrap();
    until("the disable to finish", || {
        !r.setting.get().enabled && !r.setting.get().stopping
    })
    .await;
    let events = r.events.lock().unwrap().clone();
    let at = |name: &str| events.iter().position(|e| e == name).unwrap();
    assert!(at("stop_sandboxes") < at("terminate"), "{events:?}");
    assert!(at("terminate") < at("revoke"), "{events:?}");
    assert!(at("revoke") < at("finish_disable"), "{events:?}");
    assert_eq!(r.tokens.revoked.lock().unwrap().as_slice(), &[ACCOUNT]);
    assert_eq!(r.probe.stops.load(Ordering::SeqCst), 1);
    r.finish().await;
}

#[tokio::test]
async fn two_supervisors_given_one_core_url_bind_it_once() {
    let listener = Arc::new(ManagedListener::new(None));
    let (service, mut requests) = mpsc::channel(4);
    listener.bind_service(service);
    let binds = Arc::new(AtomicUsize::new(0));
    {
        let binds = binds.clone();
        tokio::spawn(async move {
            while let Some(request) = requests.recv().await {
                binds.fetch_add(1, Ordering::SeqCst);
                let _ = request.reply.send(Ok("127.0.0.1:40123".parse().unwrap()));
            }
        });
    }
    let events: Events = Arc::default();
    let make = |launch: Arc<dyn Launch>| {
        let spawner = FakeSpawner::new(&events, vec![Behavior::default()]);
        let supervisor = lima_supervisor(
            LimaParts {
                spawner: spawner.clone(),
                setting: FakeSetting::with(true, false, &events),
                tokens: Arc::new(FakeTokens::default()),
                probe: Arc::new(FakeProbe::default()),
                lock: FakeLock::new(),
                core: listener.clone(),
                status: Arc::new(FakeStatus::default()),
                launch,
                clock: Arc::new(SystemClock),
                setup: None,
            },
            fast(),
        );
        let cancel = CancellationToken::new();
        let task = {
            let (s, c) = (supervisor, cancel.clone());
            tokio::spawn(async move { s.run(c).await })
        };
        (spawner, cancel, task)
    };
    let (a, cancel_a, task_a) = make(FakeLaunch::ok());
    let (b, cancel_b, task_b) = make(FakeLaunch::ok());
    until("both children", || a.spawns() == 1 && b.spawns() == 1).await;
    for spawner in [&a, &b] {
        assert!(
            spawner.specs.lock().unwrap()[0]
                .args
                .contains(&"http://127.0.0.1:40123".to_owned())
        );
    }
    assert_eq!(binds.load(Ordering::SeqCst), 1, "one listener for both");
    cancel_a.cancel();
    cancel_b.cancel();
    let _ = task_a.await;
    let _ = task_b.await;
}

#[test]
fn the_lima_lock_key_is_its_own() {
    let digest = Sha256::digest(b"wrapt-lima-runner");
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    assert_eq!(lock_key(), i64::from_be_bytes(bytes));
    assert_ne!(lock_key(), wrapt_app::local_runner::lock_key());
}

// ---- The setup hook (Review M5) --------------------------------------------------------------------

/// What a fake job does.
#[derive(Clone, Copy)]
enum Job {
    /// Waits for the cancel and records that it saw it.
    UntilCancelled,
    /// Writes phase `enabled` into the setting and returns.
    FinishEnabled,
    /// Returns at once and leaves the phase on `setup`.
    ReturnAtOnce,
    /// Asks for a liveness check, records the answer, then waits for the cancel.
    AskLiveness,
}

struct FakeJob {
    kind: Job,
    setting: Arc<FakeSetting>,
    runs: AtomicUsize,
    tokens: Mutex<Vec<CancellationToken>>,
    answers: Mutex<Vec<bool>>,
    after_cancel: Mutex<Vec<bool>>,
}

impl FakeJob {
    fn new(kind: Job, setting: &Arc<FakeSetting>) -> Arc<Self> {
        Arc::new(Self {
            kind,
            setting: setting.clone(),
            runs: AtomicUsize::new(0),
            tokens: Mutex::default(),
            answers: Mutex::default(),
            after_cancel: Mutex::default(),
        })
    }
    fn cancelled(&self) -> bool {
        self.tokens
            .lock()
            .unwrap()
            .iter()
            .any(CancellationToken::is_cancelled)
    }
}

#[async_trait]
impl SetupJob for FakeJob {
    async fn run(&self, cancel: CancellationToken, liveness: Liveness) {
        self.runs.fetch_add(1, Ordering::SeqCst);
        self.tokens.lock().unwrap().push(cancel.clone());
        match self.kind {
            Job::UntilCancelled => {
                cancel.cancelled().await;
                let answer = liveness.alive().await;
                self.after_cancel.lock().unwrap().push(answer);
            }
            Job::FinishEnabled => {
                tokio::time::sleep(Duration::from_millis(30)).await;
                self.setting.update(|s| {
                    s.setting_up = false;
                    s.enabled = true;
                });
            }
            Job::ReturnAtOnce => {}
            Job::AskLiveness => {
                let answer = liveness.alive().await;
                self.answers.lock().unwrap().push(answer);
                cancel.cancelled().await;
                let answer = liveness.alive().await;
                self.after_cancel.lock().unwrap().push(answer);
            }
        }
    }
}

fn hook_rig(kind: Job, setting_up: bool, timings: Timings) -> (Rig, Arc<FakeJob>) {
    let events: Events = Arc::default();
    let setting = FakeSetting::with(false, setting_up, &events);
    let job = FakeJob::new(kind, &setting);
    let r = rig(
        &FakeLock::new(),
        &events,
        &setting,
        &Arc::default(),
        RigOptions {
            behaviors: vec![Behavior::default()],
            launch: FakeLaunch::ok(),
            setup: Some(job.clone()),
            timings,
        },
    );
    (r, job)
}

#[tokio::test]
async fn the_job_runs_in_the_lock_holder_while_setting_up_and_never_otherwise() {
    // Two supervisors share the lock, the setting and the job: one run.
    let events: Events = Arc::default();
    let lock = FakeLock::new();
    let setting = FakeSetting::with(false, true, &events);
    let status: Arc<FakeStatus> = Arc::default();
    let job = FakeJob::new(Job::UntilCancelled, &setting);
    let options = |job: &Arc<FakeJob>| RigOptions {
        behaviors: vec![],
        launch: FakeLaunch::ok(),
        setup: Some(job.clone()),
        timings: fast(),
    };
    let a = rig(&lock, &events, &setting, &status, options(&job));
    let b = rig(&lock, &events, &setting, &status, options(&job));
    until("the job", || job.runs.load(Ordering::SeqCst) >= 1).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        job.runs.load(Ordering::SeqCst),
        1,
        "only the holder runs it"
    );
    a.finish().await;
    b.finish().await;

    // Not setting up: the job never runs, enabled or not.
    for enabled in [false, true] {
        let events: Events = Arc::default();
        let setting = FakeSetting::with(enabled, false, &events);
        let job = FakeJob::new(Job::UntilCancelled, &setting);
        let r = rig(
            &FakeLock::new(),
            &events,
            &setting,
            &Arc::default(),
            RigOptions {
                behaviors: vec![Behavior::default()],
                launch: FakeLaunch::ok(),
                setup: Some(job.clone()),
                timings: fast(),
            },
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(job.runs.load(Ordering::SeqCst), 0, "enabled={enabled}");
        r.finish().await;
    }
}

#[tokio::test]
async fn the_managed_local_flavour_never_runs_a_job() {
    // The managed local supervisor has no hook: a setting that says `setting_up` changes nothing.
    let events: Events = Arc::default();
    let setting = FakeSetting::with(false, true, &events);
    let spawner = FakeSpawner::new(&events, vec![Behavior::default()]);
    let supervisor = Supervisor::new(
        wrapt_app::local_runner::Deps {
            spawner: spawner.clone(),
            setting: setting.clone(),
            tokens: Arc::new(FakeTokens::default()),
            probe: Arc::new(FakeProbe::default()),
            lock: FakeLock::new(),
            core: Arc::new(FakeCore),
            status: Arc::new(FakeStatus::default()),
            env: FakeLaunch::ok(),
            clock: Arc::new(SystemClock),
        },
        fast(),
    );
    let cancel = CancellationToken::new();
    let task = {
        let (s, c) = (supervisor.clone(), cancel.clone());
        tokio::spawn(async move { s.run(c).await })
    };
    supervisor.start().await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(spawner.spawns(), 0);
    assert_eq!(supervisor.state().state, LocalRunnerState::Off);
    cancel.cancel();
    let _ = task.await;
}

#[tokio::test]
async fn losing_the_lock_cancels_the_job_and_its_fresh_liveness_check_answers_false() {
    let (r, job) = hook_rig(Job::AskLiveness, true, slow_poll());
    r.supervisor.start().await.unwrap();
    until("the first liveness answer", || {
        !job.answers.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        job.answers.lock().unwrap().as_slice(),
        &[true],
        "asked of the held lock, which is alive"
    );
    // The poll is 30 seconds: only a prompt reaction notices. Another ask runs the fresh check.
    r.lock.lose();
    r.supervisor.start().await.unwrap();
    until("the job to be cancelled", || job.cancelled()).await;
    until("the liveness check after the cancel", || {
        !job.after_cancel.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(job.after_cancel.lock().unwrap().as_slice(), &[false]);
    assert_eq!(r.spawner.spawns(), 0, "no controller after a lost lock");
    r.finish().await;
}

#[tokio::test]
async fn a_lost_lock_is_noticed_at_the_poll_interval_while_the_job_runs() {
    let (r, job) = hook_rig(Job::UntilCancelled, true, fast());
    until("the job to run", || job.runs.load(Ordering::SeqCst) == 1).await;
    assert!(!job.cancelled());
    r.lock.lose();
    until("the cancel", || job.cancelled()).await;
    until("the answer after the cancel", || {
        !job.after_cancel.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(job.after_cancel.lock().unwrap().as_slice(), &[false]);
    r.finish().await;
}

#[tokio::test]
async fn shutdown_cancels_the_job() {
    let (r, job) = hook_rig(Job::UntilCancelled, true, fast());
    until("the job to run", || job.runs.load(Ordering::SeqCst) == 1).await;
    assert!(!job.cancelled());
    r.cancel.cancel();
    until("the job's token", || job.cancelled()).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), r.task)
        .await
        .unwrap();
    assert_eq!(job.after_cancel.lock().unwrap().as_slice(), &[false]);
}

#[tokio::test]
async fn the_controller_does_not_start_while_the_job_runs() {
    let (r, job) = hook_rig(Job::UntilCancelled, true, fast());
    until("the job to run", || job.runs.load(Ordering::SeqCst) == 1).await;
    // Even a setting that already says enabled waits for the job (it is still returning).
    r.setting.update(|s| s.enabled = true);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.spawner.spawns(), 0);
    r.finish().await;
}

#[tokio::test]
async fn once_the_job_writes_enabled_the_controller_starts_without_a_kick() {
    // The poll is 30 seconds and nobody kicks again: the end of the job is the trigger.
    let (r, job) = hook_rig(Job::FinishEnabled, true, slow_poll());
    r.supervisor.start().await.unwrap();
    until("the controller", || r.spawner.spawns() == 1).await;
    assert_eq!(job.runs.load(Ordering::SeqCst), 1);
    r.finish().await;
}

#[tokio::test]
async fn a_job_that_ends_with_the_phase_off_leaves_the_runner_idle() {
    let events: Events = Arc::default();
    let setting = FakeSetting::with(false, true, &events);
    struct FailJob(Arc<FakeSetting>);
    #[async_trait]
    impl SetupJob for FailJob {
        async fn run(&self, _cancel: CancellationToken, _liveness: Liveness) {
            self.0.update(|s| s.setting_up = false);
        }
    }
    let r = rig(
        &FakeLock::new(),
        &events,
        &setting,
        &Arc::default(),
        RigOptions {
            behaviors: vec![Behavior::default()],
            launch: FakeLaunch::ok(),
            setup: Some(Arc::new(FailJob(setting.clone()))),
            timings: slow_poll(),
        },
    );
    r.supervisor.start().await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.spawner.spawns(), 0);
    assert_eq!(r.status.read().state, LocalRunnerState::Off);
    // The lock was released: another supervisor can take it.
    assert!(r.lock.try_acquire().await.unwrap().is_some());
    r.finish().await;
}

#[tokio::test]
async fn a_job_that_leaves_the_phase_on_setup_is_not_rerun_in_a_spin() {
    let (r, job) = hook_rig(Job::ReturnAtOnce, true, fast());
    tokio::time::sleep(Duration::from_millis(400)).await;
    let runs = job.runs.load(Ordering::SeqCst);
    assert!(runs >= 1, "it ran");
    assert!(runs <= 20, "reruns follow the poll, not a spin: {runs}");
    r.finish().await;
}

// ---- The mapping onto the Lima settings ----------------------------------------------------------

mod mapping {
    use super::*;
    use wrapt_app::lima_runner::managed_setting;

    fn setting(phase: LimaPhase) -> LimaRunnerSetting {
        LimaRunnerSetting {
            phase,
            service_account_id: Some(ACCOUNT),
            ..LimaRunnerSetting::default()
        }
    }

    #[test]
    fn the_phase_maps_to_enabled_stopping_and_setting_up() {
        for (phase, enabled, stopping, setting_up) in [
            (LimaPhase::Off, false, false, false),
            (LimaPhase::Setup, false, false, true),
            (LimaPhase::Enabled, true, false, false),
            (LimaPhase::Stopping, true, true, false),
        ] {
            let m = managed_setting(&setting(phase));
            assert_eq!(
                (m.enabled, m.stopping, m.setting_up),
                (enabled, stopping, setting_up),
                "{phase:?}"
            );
            assert_eq!(m.service_account_id, Some(ACCOUNT));
        }
    }

    #[test]
    fn the_status_patch_never_touches_the_steps_and_clears_only_its_own_error() {
        let at = SystemClock.now();
        let mut wrote_error = false;
        let status = |state, error: Option<&str>| RuntimeStatus {
            state,
            child_started_at: Some(at),
            live: true,
            last_error: error.map(str::to_owned),
        };
        let patch = status_patch(
            &status(LocalRunnerState::Failed, Some("boom")),
            &mut wrote_error,
        );
        assert!(patch.get("steps").is_none());
        assert_eq!(patch["child_state"], "failed");
        assert_eq!(patch["child_started_at"], at.to_string());
        assert_eq!(patch["last_error"]["message"], "boom");
        assert_eq!(patch["last_error"]["code"], "controller");
        assert!(wrote_error);
        // Recovered: the error it wrote is cleared.
        let patch = status_patch(&status(LocalRunnerState::Starting, None), &mut wrote_error);
        assert!(patch["last_error"].is_null());
        assert!(!wrote_error);
        // A controller that is not live keeps no start.
        let dead = RuntimeStatus {
            live: false,
            ..status(LocalRunnerState::Starting, None)
        };
        let patch = status_patch(&dead, &mut wrote_error);
        assert!(patch["child_started_at"].is_null(), "{patch}");
        // An error of the setup job (not written by this store) is never cleared.
        let patch = status_patch(&status(LocalRunnerState::Off, None), &mut wrote_error);
        assert!(patch.get("last_error").is_none(), "{patch}");
    }
}

// ---- LimaFacts (D6) ------------------------------------------------------------------------------

struct FakeExec {
    answers: HashMap<String, Run>,
    calls: Mutex<Vec<String>>,
}

impl FakeExec {
    fn new(answers: &[(&str, Run)]) -> Arc<Self> {
        Arc::new(Self {
            answers: answers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
            calls: Mutex::default(),
        })
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Executor for FakeExec {
    async fn run(&self, program: &str, args: &[&str]) -> Run {
        let key = std::iter::once(program)
            .chain(args.iter().copied())
            .collect::<Vec<_>>()
            .join(" ");
        self.calls.lock().unwrap().push(key.clone());
        self.answers.get(&key).cloned().unwrap_or(Run::Unavailable)
    }
}

struct FakeFs {
    os: &'static str,
    arch: &'static str,
    files: BTreeSet<String>,
}

impl HostFs for FakeFs {
    fn os(&self) -> String {
        self.os.to_owned()
    }
    fn arch(&self) -> String {
        self.arch.to_owned()
    }
    fn exists(&self, path: &str) -> bool {
        self.files.contains(path)
    }
    fn read_to_string(&self, _path: &str) -> io::Result<String> {
        Err(io::ErrorKind::NotFound.into())
    }
    fn env_var(&self, _name: &str) -> Option<String> {
        None
    }
}

fn done(text: &str) -> Run {
    Run::Done(text.to_owned())
}

/// A healthy Mac with Apple silicon, Lima 2.2.1 and a user that is not root.
fn mac_answers() -> Vec<(&'static str, Run)> {
    vec![
        ("sysctl -n kern.hv_support", done("1\n")),
        ("id -u", done("501\n")),
        ("limactl --version", done("limactl version 2.2.1\n")),
    ]
}

fn facts(
    os: &'static str,
    arch: &'static str,
    files: &[&str],
    answers: &[(&str, Run)],
    input: LimaFactsInput,
) -> (LimaFacts, Arc<FakeExec>) {
    let exec = FakeExec::new(answers);
    let fs = Arc::new(FakeFs {
        os,
        arch,
        files: files.iter().map(|f| (*f).to_owned()).collect(),
    });
    let host = Arc::new(HostFacts::with_ttl(exec.clone(), fs, Duration::ZERO));
    (LimaFacts::new(host, input), exec)
}

fn input(thread_image: Option<&str>, source: Option<&str>, root: Option<&str>) -> LimaFactsInput {
    LimaFactsInput {
        thread_image: thread_image.map(str::to_owned),
        source_dir: source.map(PathBuf::from),
        workspace_root: root.map(PathBuf::from),
    }
}

const PINNED: &str = "registry.example/wrapt/thread@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn codes(facts: &wrapt_threads_api::LimaHostFacts) -> Vec<&str> {
    facts.reasons.iter().map(|r| r.code.as_str()).collect()
}

#[tokio::test]
async fn a_healthy_mac_with_a_published_image_has_no_reason() {
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &[],
        &mac_answers(),
        input(Some(PINNED), None, None),
    );
    let f = lima.facts().await;
    assert!(f.reasons.is_empty(), "{:?}", f.reasons);
    assert_eq!(f.image_source, LimaImageSource::Published);
}

#[tokio::test]
async fn linux_and_windows_run_no_command_at_all() {
    for os in ["linux", "windows"] {
        let (lima, exec) = facts(
            os,
            "aarch64",
            &[],
            &mac_answers(),
            input(Some(PINNED), None, None),
        );
        let f = lima.facts().await;
        assert_eq!(codes(&f), ["unsupported_os"], "{os}");
        assert_eq!(
            f.reasons[0].message,
            "A Lima VM on this computer is for Macs. Add another kind of runner with Add a machine."
        );
        assert!(exec.calls().is_empty(), "{os}: {:?}", exec.calls());
    }
}

#[tokio::test]
async fn an_intel_mac_never_runs_limactl() {
    let (lima, exec) = facts(
        "macos",
        "x86_64",
        &[],
        &mac_answers(),
        input(Some(PINNED), None, None),
    );
    let f = lima.facts().await;
    assert_eq!(codes(&f), ["unsupported_mac"]);
    assert_eq!(
        f.reasons[0].message,
        "The Lima VM needs a Mac with Apple silicon."
    );
    assert!(
        exec.calls().iter().all(|c| !c.starts_with("limactl")),
        "{:?}",
        exec.calls()
    );
}

#[tokio::test]
async fn a_mac_without_virtualization_never_runs_limactl() {
    for answer in [done("0\n"), Run::Unavailable, done("yes\n")] {
        let mut answers = mac_answers();
        answers[0] = ("sysctl -n kern.hv_support", answer);
        let (lima, exec) = facts(
            "macos",
            "aarch64",
            &[],
            &answers,
            input(Some(PINNED), None, None),
        );
        let f = lima.facts().await;
        assert_eq!(codes(&f), ["no_virtualization"]);
        assert_eq!(
            f.reasons[0].message,
            "This Mac cannot run virtual machines. Virtualization is off or not available here."
        );
        assert!(
            exec.calls().iter().all(|c| !c.starts_with("limactl")),
            "{:?}",
            exec.calls()
        );
    }
}

#[tokio::test]
async fn lima_missing_and_a_wrong_version_are_told_apart() {
    let mut answers = mac_answers();
    answers.retain(|(k, _)| *k != "limactl --version");
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &[],
        &answers,
        input(Some(PINNED), None, None),
    );
    let f = lima.facts().await;
    assert_eq!(codes(&f), ["lima_missing"]);
    assert_eq!(
        f.reasons[0].message,
        "Lima is not installed on this Mac. Coming later: the Wrapt installer for Mac sets it up."
    );

    let mut answers = mac_answers();
    answers[2] = ("limactl --version", done("limactl version 2.1.9\n"));
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &[],
        &answers,
        input(Some(PINNED), None, None),
    );
    let f = lima.facts().await;
    assert_eq!(codes(&f), ["lima_version"]);
    assert_eq!(
        f.reasons[0].message,
        "Wrapt needs Lima 2.2 or later (before 3). This Mac has 2.1.9."
    );
    let mut answers = mac_answers();
    answers[2] = ("limactl --version", done("limactl version 3.0.0\n"));
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &[],
        &answers,
        input(Some(PINNED), None, None),
    );
    assert_eq!(codes(&lima.facts().await), ["lima_version"]);
}

#[tokio::test]
async fn a_server_in_a_container_or_as_root_is_refused() {
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &["/.dockerenv"],
        &mac_answers(),
        input(Some(PINNED), None, None),
    );
    let f = lima.facts().await;
    assert_eq!(codes(&f), ["server_in_container"]);
    assert_eq!(
        f.reasons[0].message,
        "Wrapt runs in a container here, so it cannot start a VM on this computer."
    );

    let mut answers = mac_answers();
    answers[1] = ("id -u", done("0\n"));
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &[],
        &answers,
        input(Some(PINNED), None, None),
    );
    let f = lima.facts().await;
    assert_eq!(codes(&f), ["server_is_root"]);
    assert_eq!(
        f.reasons[0].message,
        "Wrapt runs as the system administrator here. Lima refuses to run as root."
    );
    // `id` failing fails closed: root.
    let mut answers = mac_answers();
    answers.retain(|(k, _)| *k != "id -u");
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &[],
        &answers,
        input(Some(PINNED), None, None),
    );
    assert_eq!(codes(&lima.facts().await), ["server_is_root"]);
}

#[tokio::test]
async fn the_image_source_order_is_configured_then_the_source_dir_then_the_build_tree_then_none() {
    let build = "images/thread/build.sh";
    // Configured wins over a source tree.
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &[&format!("/work/wrapt.example/{build}")],
        &mac_answers(),
        input(Some(PINNED), Some("/work/wrapt.example"), None),
    );
    let f = lima.facts().await;
    assert_eq!(f.image_source, LimaImageSource::Published);
    assert!(lima.source_tree().is_none());

    // The source dir, then the workspace root it was built from.
    let both = [
        format!("/work/wrapt.example/{build}"),
        format!("/built/wrapt.example/{build}"),
    ];
    let both: Vec<&str> = both.iter().map(String::as_str).collect();
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &both,
        &docker_answers(),
        input(
            None,
            Some("/work/wrapt.example"),
            Some("/built/wrapt.example"),
        ),
    );
    assert_eq!(lima.facts().await.image_source, LimaImageSource::Source);
    assert_eq!(
        lima.source_tree(),
        Some(PathBuf::from("/work/wrapt.example"))
    );

    let only_built = [format!("/built/wrapt.example/{build}")];
    let only_built: Vec<&str> = only_built.iter().map(String::as_str).collect();
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &only_built,
        &docker_answers(),
        input(
            None,
            Some("/work/wrapt.example"),
            Some("/built/wrapt.example"),
        ),
    );
    assert_eq!(lima.facts().await.image_source, LimaImageSource::Source);
    assert_eq!(
        lima.source_tree(),
        Some(PathBuf::from("/built/wrapt.example"))
    );

    // None.
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &[],
        &mac_answers(),
        input(
            None,
            Some("/work/wrapt.example"),
            Some("/built/wrapt.example"),
        ),
    );
    let f = lima.facts().await;
    assert_eq!(f.image_source, LimaImageSource::None);
    assert_eq!(codes(&f), ["thread_image_unavailable"]);
    assert_eq!(
        f.reasons[0].message,
        "This install has no thread image to put in the VM yet. It comes with a published release."
    );
}

fn docker_answers() -> Vec<(&'static str, Run)> {
    let mut answers = mac_answers();
    answers.push((
        "docker --version",
        done("Docker version 27.0.1, build abc\n"),
    ));
    answers
}

#[tokio::test]
async fn docker_cli_missing_only_when_the_source_tree_is_the_only_source() {
    let tree = ["/work/wrapt.example/images/thread/build.sh"];
    // The source tree and no docker.
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &tree,
        &mac_answers(),
        input(None, Some("/work/wrapt.example"), None),
    );
    let f = lima.facts().await;
    assert_eq!(codes(&f), ["docker_cli_missing"]);
    assert_eq!(
        f.reasons[0].message,
        "Building the thread image needs the docker command on this Mac."
    );
    assert_eq!(f.image_source, LimaImageSource::Source);
    // With docker, nothing is missing.
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &tree,
        &docker_answers(),
        input(None, Some("/work/wrapt.example"), None),
    );
    assert!(lima.facts().await.reasons.is_empty());
    // A published image never needs the docker command here.
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &tree,
        &mac_answers(),
        input(Some(PINNED), Some("/work/wrapt.example"), None),
    );
    assert!(lima.facts().await.reasons.is_empty());
    // No source tree and no docker: the missing image is the reason, not the command.
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &[],
        &mac_answers(),
        input(None, None, None),
    );
    assert_eq!(codes(&lima.facts().await), ["thread_image_unavailable"]);
}

#[tokio::test]
async fn every_reason_that_can_hold_together_is_given_in_order() {
    let mut answers = mac_answers();
    answers[1] = ("id -u", done("0\n"));
    answers.retain(|(k, _)| *k != "limactl --version");
    let (lima, _) = facts(
        "macos",
        "aarch64",
        &["/.dockerenv"],
        &answers,
        input(None, None, None),
    );
    let f = lima.facts().await;
    assert_eq!(
        codes(&f),
        [
            "server_in_container",
            "server_is_root",
            "lima_missing",
            "thread_image_unavailable"
        ]
    );
}

#[tokio::test]
async fn the_facts_run_only_fixed_commands() {
    let (lima, exec) = facts(
        "macos",
        "aarch64",
        &[],
        &docker_answers(),
        input(Some(PINNED), None, None),
    );
    let _ = lima.facts().await;
    let known: BTreeSet<&str> = [
        "sysctl -n kern.hv_support",
        "id -u",
        "limactl --version",
        "docker --version",
        "git --version",
        "tmux -V",
        "node --version",
        "claude --version",
        "codex --version",
        "opencode --version",
    ]
    .into();
    for call in exec.calls() {
        // The tool probes of the environment check run beside these; none holds a person's input.
        assert!(
            known.contains(call.as_str()) || call.starts_with("docker "),
            "unexpected command: {call}"
        );
    }
}

// ---- The setup job (OV4i group C, part 2): real Threads on the test database, a fake Lima ------------

use wrapt_app::lima_runner::{LimaProbe, LimaSettings, LimaStatus};
use wrapt_app::lima_setup::{
    ImageSource, LimaSetup, SetupParts, SetupStore, ThreadsSetup, template_dir, threads_deps,
};
use wrapt_threads::ThreadsDeps;
use wrapt_threads::runner::lima::{self, FinishError};
use wrapt_threads_api::{LimaStep, LimaStepId, LimaStepState, ThreadsError};

use support::{MAYA, TestApp, build_on, config, grant_platform_roles, load_fixture_people};

/// A fake `limactl` that keeps its state in files, a fake `docker`, and a fake source tree whose
/// `build.sh` and `promote.sh` record how they were run.
struct FakeVm {
    dir: tempfile::TempDir,
}

impl FakeVm {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let script = format!(
            r#"#!/bin/sh
D='{d}'
echo "$*" >> "$D/log"
case "$1" in
--version) echo "limactl version 2.2.1" ;;
list)
  case "$*" in
  "list --format {{{{.Name}}}}") cat "$D/vms" ;;
  *"{{{{.Status}}}}"*) cat "$D/status" ;;
  *"Config.Mounts"*) cat "$D/mounts" ;;
  *"{{{{.Dir}}}}"*) cat "$D/dir" ;;
  *) echo "unexpected list: $*" >&2; exit 9 ;;
  esac ;;
create) echo "${{2#--name=}}" >> "$D/vms"; echo Stopped > "$D/status" ;;
start) echo Running > "$D/status" ;;
shell)
  case "$4" in
  sudo)
    if [ -f "$D/guard_fail" ]; then echo "iptables: boom" >&2; exit 1; fi
    echo "$*" > "$D/guard.args"; cat > "$D/guard.stdin" ;;
  df)
    echo "Filesystem 1024-blocks Used Available Capacity Mounted on"
    echo "/dev/vda 999 1 $(cat "$D/free") 1% /var/lib/docker" ;;
  docker)
    case "$5" in
    network)
      case "$6" in
      inspect) [ -f "$D/net" ] && cat "$D/net" || exit 1 ;;
      create) echo harness-plane0 > "$D/net" ;;
      esac ;;
    volume)
      case "$6" in
      inspect) [ -f "$D/vol" ] || exit 1 ;;
      create) touch "$D/vol" ;;
      esac ;;
    container)
      case "$6" in
      inspect) [ -f "$D/ctr" ] && cat "$D/ctr" || exit 1 ;;
      esac ;;
    run) echo true > "$D/ctr" ;;
    start) echo true > "$D/ctr" ;;
    image)
      case "$6" in
      inspect) [ -f "$D/image" ] || exit 1 ;;
      esac ;;
    pull)
      if [ -f "$D/pull_fail" ]; then echo "pull access denied" >&2; exit 1; fi
      echo "$6" > "$D/pulled" ;;
    tag) case "$7" in *:stable) touch "$D/image" ;; esac ;;
    *) echo "unexpected docker: $*" >&2; exit 9 ;;
    esac ;;
  *) echo "unexpected shell: $*" >&2; exit 9 ;;
  esac ;;
*) echo "unexpected: $*" >&2; exit 9 ;;
esac
"#,
            d = root.display()
        );
        std::fs::create_dir(root.join("bin")).unwrap();
        let bin = root.join("bin").join("limactl");
        std::fs::write(&bin, script).unwrap();
        make_executable(&bin);
        let docker = root.join("bin").join("docker");
        std::fs::write(&docker, "#!/bin/sh\nexit 0\n").unwrap();
        make_executable(&docker);
        let tree = root.join("src").join("images").join("thread");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(
            tree.join("build.sh"),
            format!(
                r#"echo "$DOCKER_HOST" > '{d}/build.host'
if [ -z "${{DOCKER_CONTEXT+x}}" ]; then echo unset > '{d}/build.context'; else echo set > '{d}/build.context'; fi
echo "$WRAPT_THREAD_MIN_FREE_GB" > '{d}/build.min'
pwd > '{d}/build.cwd'
if [ -f '{d}/build_fail' ]; then echo "step 4/9" >&2; echo "error: no space left on device" >&2; exit 1; fi
if [ -f '{d}/build_block' ]; then
  echo $$ > '{d}/build.pid'
  sleep 300 &
  echo $! > '{d}/build.child'
  wait
fi
echo "build.sh: built wrapt-thread:1.2.3 and wrapt-thread:canary"
"#,
                d = root.display()
            ),
        )
        .unwrap();
        std::fs::write(
            tree.join("promote.sh"),
            format!(
                "echo \"$*\" > '{d}/promote.args'\ntouch '{d}/image'\n",
                d = root.display()
            ),
        )
        .unwrap();
        let vm = Self { dir };
        vm.set("vms", "");
        vm.set("status", "Running\n");
        vm.set("mounts", "[]\n");
        vm.set("dir", "/Users/person.example/.lima/wrapt-lima\n");
        vm.set("free", &format!("{}\n", 100 * 1024 * 1024));
        vm
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    fn has(&self, name: &str) -> bool {
        self.path(name).exists()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name))
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn count(&self, needle: &str) -> usize {
        self.log().iter().filter(|l| l.contains(needle)).count()
    }

    /// The calls whose first word is `verb`.
    fn verb(&self, verb: &str) -> usize {
        self.log().iter().filter(|l| l.starts_with(verb)).count()
    }

    fn source(&self) -> PathBuf {
        self.path("src")
    }

    fn locator(&self) -> Locator {
        Locator {
            exe_dir: None,
            path_env: self.path("bin").display().to_string(),
        }
    }
}

const SOCKET: &str = "unix:///Users/person.example/.lima/wrapt-lima/sock/docker.sock";

struct World {
    t: TestApp,
    vm: FakeVm,
    deps: ThreadsDeps,
    templates: tempfile::TempDir,
}

impl World {
    async fn new() -> Self {
        Self::with(false).await
    }

    /// A fixture in the middle of a setup request (phase `setup`, acknowledged).
    async fn with(vm_owned: bool) -> Self {
        let test = wrapt_testkit::TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let cfg = config(&test, &[]);
        let t = build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
        load_fixture_people(&t).await;
        Self::on(t, Some(vm_owned)).await
    }

    /// A world over `t`. With `Some(vm_owned)` the setting is in the middle of a setup request;
    /// with `None` nothing is recorded (a request comes through the API).
    async fn on(t: TestApp, setup: Option<bool>) -> Self {
        let deps = threads_deps(&t.app);
        let w = Self {
            t,
            vm: FakeVm::new(),
            deps,
            templates: tempfile::tempdir().unwrap(),
        };
        if let Some(vm_owned) = setup {
            sqlx::query(
                "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
                 VALUES ('threads.lima_runner', $1, 1, $2, now())",
            )
            .bind(serde_json::json!({
                "phase": "setup",
                "acknowledged_by": MAYA.as_uuid(),
                "acknowledged_at": "2026-12-02T10:00:00Z",
                "requested_at": "2026-12-02T10:00:00Z",
                "vm_owned": vm_owned,
            }))
            .bind(serde_json::json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
            .execute(w.t.test.admin())
            .await
            .unwrap();
        }
        w.reload().await;
        w
    }

    async fn reload(&self) {
        self.deps.settings.load().await.unwrap();
    }

    fn parts(&self, store: Arc<dyn SetupStore>, image: ImageSource) -> SetupParts {
        SetupParts {
            store,
            locator: self.vm.locator(),
            template_dir: Some(self.templates.path().join("lima")),
            image: Arc::new(move || image.clone()),
            core: Arc::new(FakeCore),
        }
    }

    fn job(&self) -> Arc<LimaSetup> {
        self.job_over(
            Arc::new(ThreadsSetup(self.deps.clone())),
            ImageSource::Source(self.vm.source()),
        )
    }

    fn job_over(&self, store: Arc<dyn SetupStore>, image: ImageSource) -> Arc<LimaSetup> {
        Arc::new(LimaSetup::new(self.parts(store, image)))
    }

    fn real(&self) -> Arc<dyn SetupStore> {
        Arc::new(ThreadsSetup(self.deps.clone()))
    }

    async fn setting(&self) -> LimaRunnerSetting {
        self.reload().await;
        lima::setting(&self.deps)
    }

    async fn steps(&self) -> Vec<LimaStep> {
        self.reload().await;
        let stored = lima::runtime_status(&self.deps).steps;
        LimaStepId::ALL
            .iter()
            .map(|id| {
                stored
                    .iter()
                    .find(|s| s.id == *id)
                    .cloned()
                    .unwrap_or_else(|| LimaStep::todo(*id))
            })
            .collect()
    }

    async fn step(&self, id: LimaStepId) -> LimaStep {
        self.steps().await.into_iter().find(|s| s.id == id).unwrap()
    }

    async fn error(&self) -> Option<wrapt_threads_api::LimaError> {
        self.reload().await;
        lima::runtime_status(&self.deps).last_error
    }

    async fn accounts(&self) -> usize {
        let cx = Ctx::system("test", self.t.clock.clone());
        self.deps
            .identity
            .service_accounts()
            .list(&cx)
            .await
            .unwrap()
            .iter()
            .filter(|a| a.name == "lima-runner")
            .count()
    }

    async fn profiles(&self) -> Vec<(bool, serde_json::Value)> {
        sqlx::query_as(
            "SELECT enabled, config FROM threads.runner_profile WHERE name = 'managed-lima'",
        )
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    async fn bindings(&self) -> usize {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM threads.runner_binding WHERE profile = 'managed-lima'",
        )
        .fetch_one(self.t.test.admin())
        .await
        .unwrap()
        .try_into()
        .unwrap()
    }

    async fn audits(&self, action: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = $1")
            .bind(action)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }
}

use wrapt_core::Ctx;

/// Runs the job once with a liveness that answers `answer()`.
async fn run_with(
    job: &LimaSetup,
    cancel: CancellationToken,
    answer: Arc<dyn Fn() -> bool + Send + Sync>,
) {
    let liveness = Liveness::scripted(cancel.clone(), answer);
    job.run(cancel, liveness).await;
}

async fn run_once(job: &LimaSetup) {
    run_with(job, CancellationToken::new(), Arc::new(|| true)).await;
}

#[tokio::test]
async fn the_six_steps_run_in_order_and_the_runner_is_on() {
    let w = World::new().await;
    run_once(&w.job()).await;

    let steps = w.steps().await;
    for (step, id) in steps.iter().zip(LimaStepId::ALL) {
        assert_eq!(step.id, id);
        assert_eq!(step.state, LimaStepState::Done, "{id:?}: {:?}", step.detail);
        assert!(step.detail.is_some(), "{id:?}");
        let (start, end) = (step.started_at.unwrap(), step.finished_at.unwrap());
        assert!(start <= end, "{id:?}");
    }
    for pair in steps.windows(2) {
        assert!(pair[0].started_at <= pair[1].started_at);
    }
    // The commands ran in the step order.
    let log = w.vm.log().join("\n");
    let at = |needle: &str| log.find(needle).unwrap_or_else(|| panic!("no {needle}"));
    assert!(at("--version") < at("create"));
    assert!(at("create") < at("sudo bash"));
    assert!(at("sudo bash") < at("docker run"));
    assert!(at("docker run") < at("df -Pk"));
    assert!(w.vm.read("guard.args").ends_with("4321"));

    let setting = w.setting().await;
    assert_eq!(setting.phase, LimaPhase::Enabled);
    assert!(setting.vm_owned && setting.profile_owned);
    assert_eq!(w.accounts().await, 1);
    let profiles = w.profiles().await;
    assert_eq!(profiles.len(), 1);
    assert!(profiles[0].0, "enabled");
    assert_eq!(profiles[0].1["host"], SOCKET);
    assert_eq!(w.bindings().await, 1);
    assert_eq!(w.audits("threads.lima_runner.enabled").await, 1);
    assert!(w.error().await.is_none());
}

#[tokio::test]
async fn a_failing_step_records_its_error_and_turns_the_setup_off() {
    let w = World::new().await;
    w.vm.set("guard_fail", "");
    run_once(&w.job()).await;

    let steps = w.steps().await;
    let states: Vec<_> = steps.iter().map(|s| s.state).collect();
    assert_eq!(
        states,
        [
            LimaStepState::Done,
            LimaStepState::Done,
            LimaStepState::Failed,
            LimaStepState::Todo,
            LimaStepState::Todo,
            LimaStepState::Todo,
        ]
    );
    let error = w.error().await.unwrap();
    assert_eq!(error.step, Some(LimaStepId::Guard));
    assert_eq!(error.code, "guard_failed");
    assert!(error.message.contains("boom") && !error.message.contains('\n'));
    assert!(error.message.chars().count() <= 300);
    assert_eq!(w.setting().await.phase, LimaPhase::Off);
    assert!(w.profiles().await.is_empty());
    assert_eq!(w.accounts().await, 0);
    assert_eq!(w.audits("threads.lima_runner.setup_failed").await, 1);
    assert_eq!(w.audits("threads.lima_runner.enabled").await, 0);
}

#[tokio::test]
async fn the_lima_and_vm_failures_have_their_own_codes() {
    // A version that is too old.
    let w = World::new().await;
    let script = std::fs::read_to_string(w.vm.path("bin/limactl")).unwrap();
    std::fs::write(
        w.vm.path("bin/limactl"),
        script.replace("limactl version 2.2.1", "limactl version 2.1.0"),
    )
    .unwrap();
    run_once(&w.job()).await;
    let error = w.error().await.unwrap();
    assert_eq!(
        (error.step, error.code.as_str()),
        (Some(LimaStepId::Lima), "lima_version")
    );

    // limactl is not on the path.
    let w = World::new().await;
    let mut parts = w.parts(w.real(), ImageSource::None);
    parts.locator.path_env = "/nonexistent.example".to_owned();
    run_once(&LimaSetup::new(parts)).await;
    let error = w.error().await.unwrap();
    assert_eq!(
        (error.step, error.code.as_str()),
        (Some(LimaStepId::Lima), "lima_missing")
    );
    assert_eq!(w.setting().await.phase, LimaPhase::Off);

    // A VM with host mounts.
    let w = World::new().await;
    w.vm.set("mounts", "[{\"location\":\"/Users/person.example\"}]\n");
    run_once(&w.job()).await;
    let error = w.error().await.unwrap();
    assert_eq!(
        (error.step, error.code.as_str()),
        (Some(LimaStepId::Vm), "vm_mounts")
    );
    assert!(w.profiles().await.is_empty());
}

// ---- Review M4: a foreign VM is never adopted ------------------------------------------------

#[tokio::test]
async fn a_foreign_vm_is_refused_before_anything_starts_and_stays_refused() {
    let w = World::new().await;
    w.vm.set("vms", "wrapt-lima\n");
    run_once(&w.job()).await;

    let error = w.error().await.unwrap();
    assert_eq!(error.step, Some(LimaStepId::Vm));
    assert_eq!(error.code, "vm_name_taken");
    assert_eq!(
        error.message,
        "A Lima VM named wrapt-lima already exists that Wrapt did not create. Rename or remove it with Lima, then try again."
    );
    for verb in ["start", "create", "shell"] {
        assert_eq!(
            w.vm.log().iter().filter(|l| l.starts_with(verb)).count(),
            0,
            "{verb} must never run against a foreign VM"
        );
    }
    assert!(w.profiles().await.is_empty());
    assert_eq!(w.accounts().await, 0);
    assert!(
        !w.setting().await.vm_owned,
        "no ownership is recorded for a foreign VM"
    );
    assert_eq!(w.setting().await.phase, LimaPhase::Off);

    // A second request is refused the same way.
    sqlx::query("UPDATE settings.value SET version = version + 1, value = jsonb_set(value, '{phase}', '\"setup\"') WHERE key = 'threads.lima_runner'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    w.reload().await;
    run_once(&w.job()).await;
    assert_eq!(w.error().await.unwrap().code, "vm_name_taken");
    assert!(!w.setting().await.vm_owned);
    assert_eq!(w.vm.verb("start"), 0);
}

#[tokio::test]
async fn a_vm_the_setting_owns_is_reused() {
    let w = World::with(true).await;
    w.vm.set("vms", "wrapt-lima\n");
    run_once(&w.job()).await;
    assert_eq!(w.setting().await.phase, LimaPhase::Enabled);
    assert_eq!(
        w.vm.log()
            .iter()
            .filter(|l| l.starts_with("create"))
            .count(),
        0
    );
    assert!(
        w.step(LimaStepId::Vm)
            .await
            .detail
            .unwrap()
            .contains("sizes kept")
    );
}

#[tokio::test]
async fn the_claim_is_recorded_before_the_vm_is_created() {
    // The create fails, so the claim can only be there because it was written first.
    let w = World::new().await;
    let script = std::fs::read_to_string(w.vm.path("bin/limactl")).unwrap();
    std::fs::write(
        w.vm.path("bin/limactl"),
        script.replace(
            "create) echo",
            "create) echo \"create failed\" >&2; exit 1; echo",
        ),
    )
    .unwrap();
    run_once(&w.job()).await;
    let error = w.error().await.unwrap();
    assert_eq!(
        (error.step, error.code.as_str()),
        (Some(LimaStepId::Vm), "vm_failed")
    );
    assert!(
        w.setting().await.vm_owned,
        "recorded before the create that failed"
    );
}

// ---- Review M3: failures and crashes between the runner step's commits -----------------------

/// Wraps the real store: after sub-step `k` it fails, or hangs (a crash: the test drops the job);
/// before the phase write it can move the setting under the job's feet.
struct Faulty {
    inner: Arc<dyn SetupStore>,
    fail_after: Option<u8>,
    hang_after: Option<u8>,
    hung: Arc<AtomicBool>,
    bump: Option<sqlx::PgPool>,
}

impl Faulty {
    fn new(inner: Arc<dyn SetupStore>) -> Self {
        Self {
            inner,
            fail_after: None,
            hang_after: None,
            hung: Arc::default(),
            bump: None,
        }
    }

    async fn after(&self, k: u8) -> Result<(), ThreadsError> {
        if self.hang_after == Some(k) {
            self.hung.store(true, Ordering::SeqCst);
            std::future::pending::<()>().await;
        }
        if self.fail_after == Some(k) {
            return Err(ThreadsError::Unavailable);
        }
        Ok(())
    }
}

#[async_trait]
impl SetupStore for Faulty {
    async fn setting(&self) -> LimaRunnerSetting {
        self.inner.setting().await
    }
    async fn set_step(&self, id: LimaStepId, state: LimaStepState, detail: Option<&str>) {
        self.inner.set_step(id, state, detail).await;
    }
    async fn record_vm_owned(&self) -> Result<(), ThreadsError> {
        self.inner.record_vm_owned().await
    }
    async fn ensure_account(&self) -> Result<Uuid, ThreadsError> {
        let id = self.inner.ensure_account().await?;
        self.after(1).await?;
        Ok(id)
    }
    async fn ensure_profile(&self, socket: &str, by: Option<Uuid>) -> Result<(), ThreadsError> {
        self.inner.ensure_profile(socket, by).await?;
        self.after(2).await
    }
    async fn bind(&self) -> Result<(), ThreadsError> {
        self.inner.bind().await?;
        self.after(3).await
    }
    async fn enable_profile(&self) -> Result<(), ThreadsError> {
        self.inner.enable_profile().await?;
        self.after(4).await
    }
    async fn setting_version(&self) -> wrapt_core::Version {
        self.inner.setting_version().await
    }
    async fn finish_setup(&self, expected: wrapt_core::Version) -> Result<(), FinishError> {
        if let Some(pool) = &self.bump {
            // Another writer moves the setting between the version read and the phase write.
            sqlx::query("UPDATE settings.value SET version = version + 1, value = jsonb_set(value, '{phase}', '\"off\"') WHERE key = 'threads.lima_runner'")
                .execute(pool)
                .await
                .unwrap();
        }
        self.inner.finish_setup(expected).await
    }
    async fn fail_setup(
        &self,
        step: Option<LimaStepId>,
        code: &str,
        message: &str,
    ) -> Result<(), ThreadsError> {
        self.inner.fail_setup(step, code, message).await
    }
}

#[tokio::test]
async fn a_failure_after_each_runner_sub_step_leaves_the_profile_off_and_the_account_untrusted() {
    for k in 1..=4_u8 {
        let w = World::new().await;
        let mut store = Faulty::new(w.real());
        store.fail_after = Some(k);
        let job = w.job_over(Arc::new(store), ImageSource::Source(w.vm.source()));
        run_once(&job).await;

        let setting = w.setting().await;
        assert_eq!(setting.phase, LimaPhase::Off, "after sub-step {k}");
        for (enabled, _) in w.profiles().await {
            assert!(!enabled, "the profile is off after sub-step {k}");
        }
        if k < 2 {
            assert!(w.profiles().await.is_empty());
        }
        let account = setting.service_account_id.expect("recorded by sub-step 1");
        assert!(
            !lima::accepts_account(&w.deps, account),
            "after sub-step {k}"
        );
        let error = w.error().await.unwrap();
        assert_eq!(
            (error.step, error.code.as_str()),
            (Some(LimaStepId::Runner), "runner_failed")
        );
        assert_eq!(
            w.step(LimaStepId::Runner).await.state,
            LimaStepState::Failed
        );
        assert_eq!(w.audits("threads.lima_runner.enabled").await, 0);
    }
}

#[tokio::test]
async fn a_crash_after_each_runner_sub_step_converges_on_the_next_run() {
    for k in 1..=4_u8 {
        let w = World::new().await;
        let mut store = Faulty::new(w.real());
        store.hang_after = Some(k);
        let hung = store.hung.clone();
        let job = w.job_over(Arc::new(store), ImageSource::Source(w.vm.source()));
        let task = tokio::spawn(async move { run_once(&job).await });
        until(&format!("the crash after sub-step {k}"), || {
            hung.load(Ordering::SeqCst)
        })
        .await;
        task.abort();
        let _ = task.await;
        // The crash leaves the phase on setup, so the next holder runs the job again.
        assert_eq!(
            w.setting().await.phase,
            LimaPhase::Setup,
            "after sub-step {k}"
        );

        run_once(&w.job()).await;
        assert_eq!(
            w.setting().await.phase,
            LimaPhase::Enabled,
            "after sub-step {k}"
        );
        assert_eq!(w.accounts().await, 1, "after sub-step {k}");
        let profiles = w.profiles().await;
        assert_eq!(profiles.len(), 1);
        assert!(profiles[0].0);
        assert_eq!(w.bindings().await, 1);
        assert_eq!(w.audits("threads.lima_runner.enabled").await, 1);
        // Everything before the runner step was reused.
        assert_eq!(w.vm.verb("create"), 1);
        assert_eq!(w.vm.count("docker run"), 1);
        assert_eq!(
            w.step(LimaStepId::Image).await.state,
            LimaStepState::Skipped
        );
        let account = w.setting().await.service_account_id.unwrap();
        assert!(lima::accepts_account(&w.deps, account));
    }
}

#[tokio::test]
async fn a_setting_that_moved_before_the_phase_write_is_not_finalized() {
    let w = World::new().await;
    let mut store = Faulty::new(w.real());
    store.bump = Some(w.t.test.admin().clone());
    let job = w.job_over(Arc::new(store), ImageSource::Source(w.vm.source()));
    run_once(&job).await;

    assert_eq!(w.audits("threads.lima_runner.enabled").await, 0);
    assert_eq!(
        w.setting().await.phase,
        LimaPhase::Off,
        "as the other writer left it"
    );
    assert_eq!(
        w.audits("threads.lima_runner.setup_failed").await,
        0,
        "no compensation either"
    );
    assert!(w.error().await.is_none());
}

// ---- Review M5: liveness and cancellation ------------------------------------------------------

#[tokio::test]
async fn liveness_false_right_before_the_runner_step_gives_no_runner_writes() {
    let w = World::new().await;
    let job = w.job();
    run_with(&job, CancellationToken::new(), Arc::new(|| false)).await;

    assert_eq!(w.accounts().await, 0);
    assert!(w.profiles().await.is_empty());
    assert_eq!(w.bindings().await, 0);
    assert_eq!(
        w.setting().await.phase,
        LimaPhase::Setup,
        "the next holder converges"
    );
    assert_eq!(w.step(LimaStepId::Image).await.state, LimaStepState::Done);
    assert_eq!(w.step(LimaStepId::Runner).await.state, LimaStepState::Todo);
    assert!(w.error().await.is_none());
}

#[tokio::test]
async fn liveness_lost_right_before_the_phase_write_gives_no_finalize() {
    let w = World::new().await;
    let asked = Arc::new(AtomicUsize::new(0));
    let answer = {
        let asked = asked.clone();
        Arc::new(move || asked.fetch_add(1, Ordering::SeqCst) == 0)
    };
    run_with(&w.job(), CancellationToken::new(), answer).await;

    assert_eq!(
        asked.load(Ordering::SeqCst),
        2,
        "once before the runner step, once before the write"
    );
    assert_eq!(w.audits("threads.lima_runner.enabled").await, 0);
    assert_eq!(w.setting().await.phase, LimaPhase::Setup);
    assert_eq!(w.audits("threads.lima_runner.setup_failed").await, 0);
}

/// Cancels the job's token when a step is recorded as finished.
struct CancelAfter {
    inner: Arc<dyn SetupStore>,
    token: CancellationToken,
    step: LimaStepId,
}

#[async_trait]
impl SetupStore for CancelAfter {
    async fn setting(&self) -> LimaRunnerSetting {
        self.inner.setting().await
    }
    async fn set_step(&self, id: LimaStepId, state: LimaStepState, detail: Option<&str>) {
        self.inner.set_step(id, state, detail).await;
        if id == self.step && state == LimaStepState::Done {
            self.token.cancel();
        }
    }
    async fn record_vm_owned(&self) -> Result<(), ThreadsError> {
        self.inner.record_vm_owned().await
    }
    async fn ensure_account(&self) -> Result<Uuid, ThreadsError> {
        self.inner.ensure_account().await
    }
    async fn ensure_profile(&self, socket: &str, by: Option<Uuid>) -> Result<(), ThreadsError> {
        self.inner.ensure_profile(socket, by).await
    }
    async fn bind(&self) -> Result<(), ThreadsError> {
        self.inner.bind().await
    }
    async fn enable_profile(&self) -> Result<(), ThreadsError> {
        self.inner.enable_profile().await
    }
    async fn setting_version(&self) -> wrapt_core::Version {
        self.inner.setting_version().await
    }
    async fn finish_setup(&self, expected: wrapt_core::Version) -> Result<(), FinishError> {
        self.inner.finish_setup(expected).await
    }
    async fn fail_setup(
        &self,
        step: Option<LimaStepId>,
        code: &str,
        message: &str,
    ) -> Result<(), ThreadsError> {
        self.inner.fail_setup(step, code, message).await
    }
}

#[tokio::test]
async fn a_cancel_between_steps_stops_at_once_and_writes_nothing_more() {
    let w = World::new().await;
    let token = CancellationToken::new();
    let store = CancelAfter {
        inner: w.real(),
        token: token.clone(),
        step: LimaStepId::Vm,
    };
    let job = w.job_over(Arc::new(store), ImageSource::Source(w.vm.source()));
    run_with(&job, token, Arc::new(|| true)).await;

    assert_eq!(w.step(LimaStepId::Vm).await.state, LimaStepState::Done);
    assert_eq!(
        w.step(LimaStepId::Guard).await.state,
        LimaStepState::Todo,
        "the next step is not even marked running"
    );
    assert_eq!(w.vm.count("sudo bash"), 0);
    assert_eq!(w.setting().await.phase, LimaPhase::Setup, "no compensation");
    assert!(w.error().await.is_none());
}

/// A supervisor over the real settings and status with fake lock, tokens and spawner, running
/// `job` as its setup hook.
fn lima_rig(
    w: &World,
    lock: &Arc<FakeLock>,
    job: Arc<LimaSetup>,
) -> (
    Arc<Supervisor>,
    CancellationToken,
    tokio::task::JoinHandle<()>,
) {
    let events: Events = Arc::default();
    let supervisor = lima_supervisor(
        LimaParts {
            spawner: FakeSpawner::new(&events, vec![Behavior::default()]),
            setting: Arc::new(LimaSettings(w.deps.clone())),
            tokens: Arc::new(FakeTokens {
                events: events.clone(),
                ..FakeTokens::default()
            }),
            probe: Arc::new(FakeProbe {
                events,
                ..FakeProbe::default()
            }),
            lock: lock.clone(),
            core: Arc::new(FakeCore),
            status: Arc::new(LimaStatus::new(w.deps.clone())),
            launch: FakeLaunch::ok(),
            clock: Arc::new(SystemClock),
            setup: Some(job),
        },
        fast(),
    );
    let cancel = CancellationToken::new();
    let task = {
        let (s, c) = (supervisor.clone(), cancel.clone());
        tokio::spawn(async move { s.run(c).await })
    };
    (supervisor, cancel, task)
}

/// Starts the setup with a build that blocks until killed, and returns the pids it wrote.
async fn blocked_build(
    w: &World,
    lock: &Arc<FakeLock>,
) -> (
    (String, String),
    CancellationToken,
    tokio::task::JoinHandle<()>,
) {
    w.vm.set("build_block", "");
    let (_supervisor, cancel, task) = lima_rig(w, lock, w.job());
    until("the build to block", || w.vm.has("build.child")).await;
    // The status says what the long step is doing.
    let image = w.step(LimaStepId::Image).await;
    assert_eq!(image.state, LimaStepState::Running);
    assert_eq!(
        image.detail.as_deref(),
        Some("Building the thread image from the source on this computer")
    );
    let pids = (w.vm.read("build.pid"), w.vm.read("build.child"));
    assert!(alive(&pids.0) && alive(&pids.1));
    (pids, cancel, task)
}

async fn assert_killed_and_quiet(w: &World, pids: &(String, String)) {
    until("the build's process group to be killed", || {
        !alive(&pids.0) && !alive(&pids.1)
    })
    .await;
    assert_eq!(w.accounts().await, 0, "no runner writes after the cancel");
    assert!(w.profiles().await.is_empty());
    assert_eq!(w.setting().await.phase, LimaPhase::Setup);
    assert!(w.error().await.is_none());
}

#[tokio::test]
async fn losing_the_lock_kills_the_build_and_writes_no_runner_step() {
    let w = World::new().await;
    let lock = FakeLock::new();
    let (pids, cancel, task) = blocked_build(&w, &lock).await;
    lock.lose();
    assert_killed_and_quiet(&w, &pids).await;
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

#[tokio::test]
async fn shutdown_kills_the_build_and_writes_no_runner_step() {
    let w = World::new().await;
    let lock = FakeLock::new();
    let (pids, cancel, task) = blocked_build(&w, &lock).await;
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
    assert_killed_and_quiet(&w, &pids).await;
}

// ---- The image step ----------------------------------------------------------------------------------

#[tokio::test]
async fn a_configured_reference_is_pulled_and_tagged_with_no_build() {
    let w = World::new().await;
    let job = w.job_over(w.real(), ImageSource::Published(PINNED.to_owned()));
    run_once(&job).await;
    assert_eq!(w.setting().await.phase, LimaPhase::Enabled);
    assert_eq!(w.vm.read("pulled"), PINNED);
    assert_eq!(w.vm.count("docker tag"), 2);
    assert!(
        w.vm.log()
            .iter()
            .any(|l| l.ends_with("wrapt-thread:stable"))
    );
    assert!(
        w.vm.log()
            .iter()
            .any(|l| l.ends_with("wrapt-thread:canary"))
    );
    assert!(!w.vm.has("build.host"), "no build");
    assert_eq!(w.vm.count("df -Pk"), 0);
}

#[tokio::test]
async fn a_failing_pull_fails_the_image_step() {
    let w = World::new().await;
    w.vm.set("pull_fail", "");
    run_once(&w.job_over(w.real(), ImageSource::Published(PINNED.to_owned()))).await;
    let error = w.error().await.unwrap();
    assert_eq!(
        (error.step, error.code.as_str()),
        (Some(LimaStepId::Image), "image_pull_failed")
    );
    assert!(error.message.contains("pull access denied"));
    assert_eq!(w.step(LimaStepId::Runner).await.state, LimaStepState::Todo);
}

#[tokio::test]
async fn a_source_tree_with_too_little_space_is_refused_before_the_build() {
    let w = World::new().await;
    w.vm.set("free", &format!("{}\n", 12 * 1024 * 1024));
    run_once(&w.job()).await;
    let error = w.error().await.unwrap();
    assert_eq!(
        (error.step, error.code.as_str()),
        (Some(LimaStepId::Image), "image_no_space")
    );
    assert!(!w.vm.has("build.host"));
    assert_eq!(w.setting().await.phase, LimaPhase::Off);
}

#[tokio::test]
async fn the_build_runs_against_the_vm_then_promotes_the_version_it_printed() {
    let w = World::new().await;
    // Exactly 13 GiB is enough.
    w.vm.set("free", &format!("{}\n", 13 * 1024 * 1024));
    run_once(&w.job()).await;
    assert_eq!(w.setting().await.phase, LimaPhase::Enabled);
    assert_eq!(w.vm.read("build.host"), SOCKET);
    assert_eq!(w.vm.read("build.context"), "unset");
    assert_eq!(w.vm.read("build.min"), "0");
    assert_eq!(
        std::fs::canonicalize(w.vm.read("build.cwd")).unwrap(),
        std::fs::canonicalize(w.vm.source()).unwrap()
    );
    assert_eq!(w.vm.read("promote.args"), "1.2.3");
    let image = w.step(LimaStepId::Image).await;
    assert_eq!(image.state, LimaStepState::Done);
    let detail = image.detail.unwrap();
    assert!(
        detail.contains("1.2.3") && !detail.contains("build.sh"),
        "{detail}"
    );
}

#[tokio::test]
async fn a_failing_build_carries_its_last_stderr_line_and_not_its_output() {
    let w = World::new().await;
    w.vm.set("build_fail", "");
    run_once(&w.job()).await;
    let error = w.error().await.unwrap();
    assert_eq!(
        (error.step, error.code.as_str()),
        (Some(LimaStepId::Image), "image_build_failed")
    );
    assert!(
        error.message.contains("error: no space left on device"),
        "{}",
        error.message
    );
    assert!(!error.message.contains("step 4/9"));
    assert!(!w.vm.has("promote.args"));
    assert_eq!(w.setting().await.phase, LimaPhase::Off);
}

#[tokio::test]
async fn nothing_to_put_in_the_vm_is_a_failure_of_the_image_step() {
    let w = World::new().await;
    run_once(&w.job_over(w.real(), ImageSource::None)).await;
    assert_eq!(w.error().await.unwrap().code, "image_unavailable");
}

#[test]
fn the_template_directory_follows_the_cli_rule() {
    assert_eq!(
        template_dir(Some("/cfg.example"), Some("/home/x")),
        Some(PathBuf::from("/cfg.example/workplace/lima"))
    );
    assert_eq!(
        template_dir(None, Some("/Users/person.example")),
        Some(PathBuf::from(
            "/Users/person.example/.config/workplace/lima"
        ))
    );
    assert_eq!(template_dir(Some("relative"), None), None);
    assert_eq!(template_dir(None, None), None);
}

// ---- Group C, part 3: the app's seam, the wiring and the end to end tests -----------------------------

use wrapt_app::lima_runner::AppLimaRunner;
use wrapt_threads_api::LimaRunnerHost;

/// A healthy Mac with Apple silicon and Lima 2.2.1 behind the facts of the server (the published
/// image the app is configured with needs no `docker`).
fn available_host() -> Arc<HostFacts> {
    let exec = FakeExec::new(&mac_answers());
    let fs = Arc::new(FakeFs {
        os: "macos",
        arch: "aarch64",
        files: BTreeSet::new(),
    });
    Arc::new(HostFacts::with_ttl(exec, fs, Duration::ZERO))
}

fn app_runner(host: Arc<HostFacts>, thread_image: Option<&str>) -> AppLimaRunner {
    AppLimaRunner::new(host, input(thread_image, None, None))
}

#[tokio::test]
async fn the_seam_passes_the_facts_through_and_a_kick_before_the_bind_is_harmless() {
    // A healthy Mac with a published image has no reason.
    let seam = app_runner(available_host(), Some(PINNED));
    let facts = seam.facts().await;
    assert!(facts.reasons.is_empty(), "{:?}", facts.reasons);
    assert_eq!(facts.image_source, LimaImageSource::Published);
    // Another computer gives the reason the facts give, and runs no `limactl`.
    let exec = FakeExec::new(&mac_answers());
    let fs = Arc::new(FakeFs {
        os: "linux",
        arch: "x86_64",
        files: BTreeSet::new(),
    });
    let host = Arc::new(HostFacts::with_ttl(exec.clone(), fs, Duration::ZERO));
    let seam_linux = app_runner(host, Some(PINNED));
    assert_eq!(codes(&seam_linux.facts().await), ["unsupported_os"]);
    assert!(!exec.calls().iter().any(|c| c.starts_with("limactl")));

    // Before a supervisor is bound a wake does nothing, and a stop is quiet too.
    assert_eq!(seam.kicks(), 0);
    seam.kick();
    seam.stop().await;
    assert_eq!(seam.kicks(), 1);
}

#[tokio::test]
async fn a_kick_after_the_bind_wakes_the_supervisor_and_a_stop_is_acknowledged_at_once() {
    let events: Events = Arc::default();
    let setting = FakeSetting::with(false, false, &events);
    let job = FakeJob::new(Job::UntilCancelled, &setting);
    // The poll is so long that only the wake can start the job inside the deadline.
    let rig = rig(
        &FakeLock::new(),
        &events,
        &setting,
        &Arc::default(),
        RigOptions {
            behaviors: vec![],
            launch: FakeLaunch::ok(),
            setup: Some(job.clone()),
            timings: slow_poll(),
        },
    );
    let seam = app_runner(available_host(), Some(PINNED));
    assert!(seam.bind(rig.supervisor.clone()));
    assert!(!seam.bind(rig.supervisor.clone()), "bound once");
    // The first look of the loop (its first tick) passes with the runner off; the wake is what
    // the next look is owed to.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(job.runs.load(Ordering::SeqCst), 0);
    setting.update(|s| s.setting_up = true);
    seam.kick();
    until("the job to run after the kick", || {
        job.runs.load(Ordering::SeqCst) == 1
    })
    .await;
    // A stop is acknowledged without waiting for any drain.
    tokio::time::timeout(Duration::from_secs(2), seam.stop())
        .await
        .expect("the stop is acknowledged at once");
    rig.finish().await;
}

#[tokio::test]
async fn without_a_template_directory_the_vm_step_fails_with_a_sentence() {
    let w = World::new().await;
    let mut parts = w.parts(w.real(), ImageSource::Source(w.vm.source()));
    parts.template_dir = None;
    run_once(&LimaSetup::new(parts)).await;
    let error = w.error().await.unwrap();
    assert_eq!(
        (error.step, error.code.as_str()),
        (Some(LimaStepId::Vm), "vm_failed")
    );
    assert_eq!(
        error.message,
        "Wrapt cannot find this user's home folder for the VM's settings."
    );
    assert_eq!(w.setting().await.phase, LimaPhase::Off);
    assert_eq!(w.vm.count("create"), 0, "no VM was made");
}

// ---- The whole path with fakes -----------------------------------------------------------------------

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::{APP_ORIGIN, authenticate, body_json, http_app, send, sign_in};
use wrapt_app::{Overrides, build_with};
use wrapt_identity::Identity;

const SANDBOX_LISTEN: &str = "127.0.0.1:18084";
const LIMA_URL: &str = "/api/v1/admin/lima-runner";

/// A server-role app with `host` behind the facts, a configured thread image and a sandbox
/// listener.
async fn lima_app(host: Arc<HostFacts>) -> TestApp {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(
        &test,
        &[
            ("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN),
            ("WRAPT__RUNNERS__LIMA__THREAD_IMAGE", PINNED),
        ],
    );
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let app = Box::pin(build_with(
        cfg,
        wrapt_app::ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(dyn_clock),
            host_facts: Some(host),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    let t = TestApp { test, app, clock };
    load_fixture_people(&t).await;
    t
}

struct Browser {
    cookie: String,
    csrf: String,
}

async fn browser(t: &TestApp, http: &wrapt_http::HttpApp) -> Browser {
    let cookie = sign_in(http, MAYA).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

fn admin_call(method: &str, path: &str, who: &Browser, body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &who.cookie);
    if method != "GET" {
        b = b
            .header(header::ORIGIN, APP_ORIGIN)
            .header("x-csrf-token", &who.csrf)
            .header("Idempotency-Key", Uuid::now_v7().to_string());
    }
    match body {
        Some(body) => {
            let bytes = serde_json::to_vec(&body).unwrap();
            b.header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap()
        }
        None => b.body(Body::empty()).unwrap(),
    }
}

fn internal_call(method: &str, path: &str, token: &str, body: Option<Value>) -> Request<Body> {
    let b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    match body {
        Some(v) => b
            .header("Idempotency-Key", Uuid::now_v7().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

/// Tokens from the real identity service, so the fake control plane holds a real credential.
struct RealTokens {
    identity: Identity,
    clock: Arc<dyn Clock>,
}

#[async_trait]
impl TokenIssuer for RealTokens {
    async fn issue(&self, account: Uuid) -> Result<String, String> {
        let cx = wrapt_core::Ctx::system("test", self.clock.clone());
        self.identity
            .service_accounts()
            .issue_replacing(&cx, account)
            .await
            .map(|created| created.token)
            .map_err(|e| e.to_string())
    }
    async fn revoke(&self, account: Uuid) -> Result<(), String> {
        let cx = wrapt_core::Ctx::system("test", self.clock.clone());
        match self
            .identity
            .service_accounts()
            .revoke_tokens(&cx, account)
            .await
        {
            Ok(()) | Err(wrapt_identity::IdentityError::NotFound) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// The real Lima supervisor over the real settings, status and probe, the fake spawner and the
/// fake `limactl`, running the real setup job.
struct Live {
    supervisor: Arc<Supervisor>,
    spawner: Arc<FakeSpawner>,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Live {
    fn start(w: &World, lock: &Arc<FakeLock>, timings: Timings) -> Self {
        let events: Events = Arc::default();
        let spawner = FakeSpawner::new(&events, vec![Behavior::default(), Behavior::default()]);
        let supervisor = lima_supervisor(
            LimaParts {
                spawner: spawner.clone(),
                setting: Arc::new(LimaSettings(w.deps.clone())),
                tokens: Arc::new(RealTokens {
                    identity: w.t.app.platform.identity.clone(),
                    clock: w.t.clock.clone(),
                }),
                probe: Arc::new(LimaProbe(w.deps.clone())),
                lock: lock.clone(),
                core: Arc::new(FakeCore),
                status: Arc::new(LimaStatus::new(w.deps.clone())),
                launch: FakeLaunch::ok(),
                // The app's clock: the announce stamp is written with it, and "announced since
                // the controller started" compares the two.
                clock: w.t.clock.clone(),
                setup: Some(w.job()),
            },
            timings,
        );
        let cancel = CancellationToken::new();
        let task = {
            let (s, c) = (supervisor.clone(), cancel.clone());
            tokio::spawn(async move { s.run(c).await })
        };
        Self {
            supervisor,
            spawner,
            cancel,
            task,
        }
    }

    /// The token the supervisor handed the child at its latest spawn.
    fn token(&self) -> String {
        let specs = self.spawner.specs.lock().unwrap();
        specs
            .last()
            .and_then(|s| s.env.iter().find(|(k, _)| k == TOKEN_VAR))
            .map(|(_, v)| v.clone())
            .expect("a spawned child with a token")
    }

    /// The process dies mid-drain: the task is gone, its lock with it, nothing is cleaned up.
    async fn crash(self) {
        self.task.abort();
        let _ = self.task.await;
    }

    async fn stop(self) {
        self.cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.task).await;
    }
}

/// Polls `cond` until it holds (at most eight seconds).
async fn until_async<F: std::future::Future<Output = bool>>(
    what: &str,
    mut cond: impl FnMut() -> F,
) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !cond().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn lima_state(http: &wrapt_http::HttpApp, who: &Browser) -> Value {
    let res = send(http, admin_call("GET", LIMA_URL, who, None), None).await;
    assert_eq!(res.status(), 200);
    body_json(res).await
}

/// A thread and a sandbox on `managed-lima` that is up and has not finished. Its desired state
/// is `suspended`, so the command feed lists it without the plugin binding a running thread
/// needs (which a hand-made thread row cannot carry).
async fn running_sandbox_on_lima(w: &World) {
    sqlx::query(
        "INSERT INTO threads.thread (id, number, created_by, updated_by, created_via, updated_via, title, owner_id, agent, model, platform_project_id) \
         VALUES ('0193bbbb-0000-7000-8000-0000000000aa', 7001, $1, $1, '{\"kind\":\"test\"}'::jsonb, '{\"kind\":\"test\"}'::jsonb, 'On the VM', $1, 'claude', 'test-model', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(MAYA.as_uuid())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.sandbox (id, thread_id, desired_state, state, generation, runner, desired_changed_at) \
         VALUES ('th-7001', '0193bbbb-0000-7000-8000-0000000000aa', 'suspended', 'ready', 1, 'managed-lima', now())",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
}

/// The ADR test: from `:setup` through the real HTTP router to a running runner.
#[tokio::test]
async fn the_adr_test_setup_through_the_api_to_a_running_runner_the_account_reaches() {
    let t = lima_app(available_host()).await;
    let http = http_app(&t);
    let maya = browser(&t, &http).await;
    let w = World::on(t, None).await;
    let sandbox = wrapt_app::http::sandbox_app(&w.t.app).unwrap();

    // Off, and available on this (fake) Mac.
    let status = lima_state(&http, &maya).await;
    assert_eq!(status["state"], "off");
    assert_eq!(status["available"], true, "{status}");

    // 1. An administrator asks for the setup.
    let live = Live::start(&w, &FakeLock::new(), fast());
    assert!(
        w.t.app
            .platform
            .threads
            .lima_runner
            .bind(live.supervisor.clone())
    );
    let res = send(
        &http,
        admin_call(
            "POST",
            &format!("{LIMA_URL}:setup"),
            &maya,
            Some(json!({"acknowledge": true})),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 202, "{}", support::body_text(res).await);
    assert_eq!(
        w.t.app.platform.threads.lima_runner.kicks(),
        1,
        "the host was woken"
    );

    // 2. The holder runs the job against the fake limactl; the profile is on.
    until_async("the phase to be enabled", || async {
        w.setting().await.phase == LimaPhase::Enabled
    })
    .await;
    let profiles = w.profiles().await;
    assert_eq!(profiles.len(), 1);
    assert!(profiles[0].0, "the profile is enabled");
    assert_eq!(w.bindings().await, 1);
    assert_eq!(w.accounts().await, 1);

    // 3. The supervisor spawns the control plane with a token for the recorded account.
    until("the control plane to be spawned", || {
        live.spawner.spawns() == 1
    })
    .await;
    let token = live.token();
    let lima_account = w.setting().await.service_account_id.unwrap();
    let spec = live.spawner.specs.lock().unwrap()[0].clone();
    assert!(spec.args.iter().any(|a| a == "managed-lima"));
    assert!(
        spec.args.iter().all(|a| !a.contains(&token)),
        "never in argv"
    );

    // Not running yet: nothing has announced.
    assert_ne!(lima_state(&http, &maya).await["state"], "running");

    // 4. The fake control plane announces the profile through the real internal router.
    let res = send(
        &sandbox,
        internal_call(
            "POST",
            "/api/internal/sandbox/runners/managed-lima:announce",
            &token,
            Some(json!({
                "kind": "docker",
                "capabilities": {"docker_in_thread": "none", "isolation": "vm"},
                "backend_identity": "docker:lima.example",
            })),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200, "{}", support::body_text(res).await);

    // 5. The state is running.
    // (The shared state, read from the settings: the admin API rate-limits a tight poll.)
    until_async("the state to be running", || async {
        w.reload().await;
        LimaStatus::new(w.deps.clone()).view() == wrapt_threads_api::LimaRunnerState::Running
    })
    .await;
    assert_eq!(lima_state(&http, &maya).await["state"], "running");
    assert_eq!(w.setting().await.service_account_id, Some(lima_account));

    // 6. A thread on the profile is reached by the account with no claim of its own: the setup
    //    bound the account to the profile, so the poll for `managed-lima` is served.
    running_sandbox_on_lima(&w).await;
    let res = send(
        &sandbox,
        internal_call(
            "GET",
            "/api/internal/sandbox/commands?runner=managed-lima&owner=control-1",
            &token,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    let commands = body_json(res).await;
    assert_eq!(commands["commands"][0]["sandbox"], "th-7001", "{commands}");
    // Another profile is not its to claim.
    let res = send(
        &sandbox,
        internal_call(
            "GET",
            "/api/internal/sandbox/commands?runner=default",
            &token,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 403);

    live.stop().await;
}

/// Review M1, the repair path: a setup while the runner is on is refused; a turn-off keeps the
/// account trusted through the drain, also across a restart, until the phase is `off`; then a
/// setup starts a new run.
#[tokio::test]
async fn m1_repair_is_turn_off_then_set_up_and_the_account_is_trusted_until_off() {
    let t = lima_app(available_host()).await;
    let http = http_app(&t);
    let maya = browser(&t, &http).await;
    let w = World::on(t, None).await;
    let sandbox = wrapt_app::http::sandbox_app(&w.t.app).unwrap();
    let lock = FakeLock::new();
    // A long drain keeps the controller stopping while the checks run.
    let slow_drain = Timings {
        drain_disable: Duration::from_secs(30),
        ..fast()
    };
    let first = Live::start(&w, &lock, slow_drain);
    let seam = w.t.app.platform.threads.lima_runner.clone();
    assert!(seam.bind(first.supervisor.clone()));
    let post = |path: String, body: Value| {
        let (http, maya) = (&http, &maya);
        async move {
            let res = send(http, admin_call("POST", &path, maya, Some(body)), None).await;
            let status = res.status();
            (status, body_json(res).await)
        }
    };
    let (status, _) = post(format!("{LIMA_URL}:setup"), json!({"acknowledge": true})).await;
    assert_eq!(status, 202);
    until_async("the runner to be on", || async {
        w.setting().await.phase == LimaPhase::Enabled
    })
    .await;
    until("the control plane to be spawned", || {
        first.spawner.spawns() == 1
    })
    .await;
    let account = w.setting().await.service_account_id.unwrap();
    let trusted = || {
        let deps = w.deps.clone();
        async move {
            deps.settings.load().await.unwrap();
            lima::accepts_account(&deps, account)
        }
    };
    assert!(trusted().await);

    // 1. A setup while the runner is on is refused.
    let kicks = seam.kicks();
    let (status, body) = post(format!("{LIMA_URL}:setup"), json!({"acknowledge": true})).await;
    assert_eq!(status, 409);
    assert_eq!(body["reason"], "lima_runner_on", "{body}");
    assert_eq!(
        w.setting().await.phase,
        LimaPhase::Enabled,
        "no transition from on to setup"
    );
    assert_eq!(seam.kicks(), kicks, "a refused request wakes nobody");

    // 2. A thread with an active sandbox, then the turn-off.
    running_sandbox_on_lima(&w).await;
    let (status, body) = post(format!("{LIMA_URL}:disable"), json!({})).await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(body["state"], "stopping");

    // 3. The account stays trusted while the controller drains.
    until_async("the drain to start", || async {
        first
            .spawner
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e == "terminate")
            || w.setting().await.phase == LimaPhase::Stopping
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        w.setting().await.phase,
        LimaPhase::Stopping,
        "the drain is not over"
    );
    assert!(trusted().await, "trusted through the drain");
    // ... and across a restart during it: the first process dies mid-drain.
    first.crash().await;
    assert_eq!(
        w.setting().await.phase,
        LimaPhase::Stopping,
        "the stop was not finished"
    );
    assert!(trusted().await, "trusted after the first holder is gone");
    let token = RealTokens {
        identity: w.t.app.platform.identity.clone(),
        clock: w.t.clock.clone(),
    }
    .issue(account)
    .await
    .unwrap();
    let poll = |token: String| {
        let sandbox = &sandbox;
        async move {
            send(
                sandbox,
                internal_call(
                    "GET",
                    "/api/internal/sandbox/commands?runner=managed-lima&owner=control-2",
                    &token,
                    None,
                ),
                None,
            )
            .await
            .status()
        }
    };
    assert_eq!(
        poll(token.clone()).await,
        200,
        "reachable through the HTTP router while stopping"
    );

    // 4. A new instance takes the lock and finishes the stop.
    let second = Live::start(&w, &lock, fast());
    until_async("the phase to be off", || async {
        w.setting().await.phase == LimaPhase::Off
    })
    .await;
    assert!(!trusted().await, "refused once the phase is off");
    let token = RealTokens {
        identity: w.t.app.platform.identity.clone(),
        clock: w.t.clock.clone(),
    }
    .issue(account)
    .await
    .unwrap();
    assert_eq!(
        poll(token).await,
        403,
        "refused by the internal router once off"
    );
    assert_eq!(w.audits("threads.lima_runner.disabled").await, 1);

    // 5. A setup from `off` is a new run: the phase is `setup` and the host is woken.
    let kicks = seam.kicks();
    let (status, body) = post(format!("{LIMA_URL}:setup"), json!({"acknowledge": true})).await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(body["state"], "setting_up");
    assert_eq!(seam.kicks(), kicks + 1);
    until_async("the new run to finish", || async {
        w.setting().await.phase == LimaPhase::Enabled
    })
    .await;
    assert_eq!(w.accounts().await, 1, "one account across both runs");
    assert!(trusted().await);
    second.stop().await;
}
