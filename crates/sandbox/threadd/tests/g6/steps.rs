use crate::{common::*, fake};
use serde_json::{Value, json};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};
use wrapt_threadd::{
    Error, Settings, State, agent, driver,
    steps::{self, SetupRun, SetupRunner},
};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(["-c", "safe.directory=*"])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn accessible(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    #[cfg(target_os = "linux")]
    if let Some((uid, gid)) = dev_owner() {
        fn own(path: &Path, uid: u32, gid: u32) {
            std::os::unix::fs::chown(path, Some(uid), Some(gid)).unwrap();
            if path.is_dir() {
                for child in std::fs::read_dir(path).unwrap() {
                    own(&child.unwrap().path(), uid, gid);
                }
            }
        }
        own(path, uid, gid);
    }
}

#[cfg(target_os = "linux")]
fn dev_owner() -> Option<(u32, u32)> {
    wrapt_threadd::cli::user_from_status(&std::fs::read_to_string("/proc/self/status").unwrap())?;
    std::fs::read_to_string("/etc/passwd")
        .unwrap()
        .lines()
        .find_map(|line| {
            let fields: Vec<_> = line.split(':').collect();
            (fields[0] == "dev").then(|| (fields[2].parse().unwrap(), fields[3].parse().unwrap()))
        })
        .or_else(|| panic!("Linux root tests need the image's dev user"))
}

struct Repo {
    _dir: tempfile::TempDir,
    bare: PathBuf,
    source: PathBuf,
}
impl Repo {
    fn new(config: Option<(&str, &str)>) -> Self {
        let dir = temp();
        let bare = dir.path().join("remote.git");
        let source = dir.path().join("source");
        std::fs::create_dir(&source).unwrap();
        git(
            dir.path(),
            &[
                "init",
                "--bare",
                "--initial-branch=main",
                bare.to_str().unwrap(),
            ],
        );
        git(&source, &["init", "--initial-branch=main"]);
        git(&source, &["config", "user.name", "Example Builder"]);
        git(&source, &["config", "user.email", "builder@wrapt.example"]);
        std::fs::write(source.join("README"), "fictional fixture\n").unwrap();
        if let Some((path, contents)) = config {
            let path = source.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        git(&source, &["add", "."]);
        git(&source, &["commit", "-m", "fixture"]);
        git(
            &source,
            &["remote", "add", "origin", bare.to_str().unwrap()],
        );
        git(&source, &["push", "origin", "main"]);
        accessible(dir.path());
        Self {
            _dir: dir,
            bare,
            source,
        }
    }
    fn url(&self) -> String {
        format!("file://{}", self.bare.display())
    }
    fn work_branch(&self, config: &str) {
        git(&self.source, &["checkout", "-b", "work"]);
        std::fs::create_dir_all(self.source.join(".workplace")).unwrap();
        std::fs::write(self.source.join(".workplace/thread.yaml"), config).unwrap();
        git(&self.source, &["add", "."]);
        git(&self.source, &["commit", "-m", "work config"]);
        git(&self.source, &["push", "origin", "work"]);
        accessible(self._dir.path());
    }
}

struct DirectRunner;
impl SetupRunner for DirectRunner {
    fn run(&self, run: SetupRun) -> Pin<Box<dyn Future<Output = Result<i32, Error>> + Send + '_>> {
        Box::pin(async move { Ok(run.command()?.status().await?.code().unwrap_or(1)) })
    }
}

struct StatusRunner;
impl SetupRunner for StatusRunner {
    fn run(&self, run: SetupRun) -> Pin<Box<dyn Future<Output = Result<i32, Error>> + Send + '_>> {
        Box::pin(async move {
            std::fs::write(&run.status, "older-run 0\n").unwrap();
            assert_eq!(run.exit_code().await?, None);
            let code = run.command()?.status().await?.code().unwrap_or(1);
            // A completion from a canceled generation must not hide this run's result.
            use std::io::Write;
            writeln!(
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&run.status)
                    .unwrap(),
                "older-run 99"
            )
            .unwrap();
            assert_eq!(run.exit_code().await?, Some(code));
            Ok(code)
        })
    }
}

#[tokio::test]
async fn setup_status_identifies_its_run_and_ignores_late_canceled_completions() {
    let repo = Repo::new(Some((
        ".workplace/thread.yaml",
        "version: 1\nsetup: exit 17\n",
    )));
    let mut h = Wrapt::new(Arc::new(StatusRunner), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.complete(3).await;
    assert_eq!(
        h.final_step(3, "run_repo_setup").await["detail"],
        "setup exited with 17"
    );
    h.close().await;
}

#[derive(Default)]
struct GatedRunner {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl SetupRunner for GatedRunner {
    fn run(&self, run: SetupRun) -> Pin<Box<dyn Future<Output = Result<i32, Error>> + Send + '_>> {
        Box::pin(async move {
            self.entered.notify_one();
            self.release.notified().await;
            DirectRunner.run(run).await
        })
    }
}

struct Wrapt {
    _dir: tempfile::TempDir,
    cfg: Settings,
    agent: agent::Service,
    driver: driver::Service,
    steps: steps::Service,
    peer: Peer,
    history: Vec<Value>,
    /// The answer to `need_credentials`; the plain agent token without GitHub when `None`.
    credentials: Option<Value>,
    /// How long the answer to `need_credentials` is held back.
    credentials_delay: Duration,
    /// The answers to `need_skill`, by skill name; no answer (a silent core) when absent.
    skill_replies: std::collections::BTreeMap<String, Value>,
    /// The guest's first `hello`.
    hello: Value,
    agent_name: String,
    _console: tokio::sync::watch::Sender<Option<wrapt_threadd::ConsoleHandles>>,
}
impl Wrapt {
    async fn new(runner: Arc<dyn SetupRunner>, mirror: Option<PathBuf>) -> Self {
        Self::with_behavior(runner, mirror, json!({})).await
    }
    async fn with_behavior(
        runner: Arc<dyn SetupRunner>,
        mirror: Option<PathBuf>,
        behavior: Value,
    ) -> Self {
        Self::with_options(runner, mirror, behavior, false).await
    }
    /// `present`: the daemon runs with `--repositories-present`.
    async fn with_options(
        runner: Arc<dyn SetupRunner>,
        mirror: Option<PathBuf>,
        behavior: Value,
        present: bool,
    ) -> Self {
        let dir = temp();
        let mut cfg = settings(dir.path());
        cfg.repositories_present = present;
        accessible(dir.path());
        #[cfg(target_os = "linux")]
        if let Some((_, gid)) = dev_owner() {
            cfg.socket_group = gid.to_string();
        }
        cfg.driver_command = fake::child_command(&super::fake_driver_entry());
        cfg.workdir = cfg.data_root.join("workspace");
        cfg.claude_skills_dir = dir.path().join("skills/claude");
        cfg.claude_plugins_dir = dir.path().join("skills/plugins");
        cfg.codex_skills_dir = dir.path().join("skills/codex");
        for skills in [
            &cfg.claude_skills_dir,
            &cfg.claude_plugins_dir,
            &cfg.codex_skills_dir,
        ] {
            std::fs::create_dir_all(skills).unwrap();
        }
        std::fs::create_dir_all(cfg.workdir.join(".wrapt")).unwrap();
        std::fs::write(cfg.workdir.join(".wrapt/fake.json"), behavior.to_string()).unwrap();
        let agent = agent::Service::start(cfg.clone(), State::default())
            .await
            .unwrap();
        let mut peer = Peer::connect(&cfg).await;
        let hello = peer.kind("hello").await;
        let (console_tx, console) = tokio::sync::watch::channel(None);
        let driver = driver::Service::start_with_config(
            cfg.clone(),
            agent.handle.clone(),
            console,
            Arc::new(driver::UnavailableTui),
            driver::Config {
                seat_timeout: Duration::from_secs(3),
                credentials_timeout: Duration::from_secs(3),
                restore_timeout: Duration::from_secs(3),
                skill_timeout: Duration::from_millis(600),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let steps = steps::Service::start_with_runner(
            cfg.clone(),
            agent.handle.clone(),
            driver.handle.clone(),
            runner,
            steps::Config {
                mirrors_root: mirror.unwrap_or_else(|| dir.path().join("no-mirrors")),
            },
        );
        Self {
            _dir: dir,
            cfg,
            agent,
            driver,
            steps,
            peer,
            history: vec![],
            credentials: None,
            credentials_delay: Duration::ZERO,
            skill_replies: std::collections::BTreeMap::new(),
            hello,
            agent_name: "claude".into(),
            _console: console_tx,
        }
    }
    fn repo(&self) -> PathBuf {
        self.cfg.workdir.join("shop")
    }
    async fn bind(&mut self, url: &str, generation: u64, branch: &str, enabled: bool) {
        let mut binding = fixture("thread_binding");
        binding["generation"] = generation.into();
        binding["resume"] = true.into();
        binding["session_id"] = Value::Null;
        binding["repos"][0]["branch"] = branch.into();
        binding["data_sources"] = json!([{"source":"tasks","enabled":enabled}]);
        self.bind_full(binding, url).await;
    }
    async fn bind_full(&mut self, binding: Value, url: &str) {
        self.agent_name = binding["agent"].as_str().unwrap_or("claude").into();
        self.peer
            .send(json!({"t":"binding","binding":binding,"repo_urls":{"wrapt-example/shop":url}}))
            .await;
        self.peer.send(json!({"t":"ping"})).await;
        loop {
            if self.next().await["t"] == "pong" {
                break;
            }
        }
    }
    async fn next(&mut self) -> Value {
        self.next_within(Duration::from_secs(3)).await
    }
    /// As `next`, for steps whose work (a network clone) can be silent for longer.
    async fn next_within(&mut self, limit: Duration) -> Value {
        let bytes = tokio::time::timeout(limit, self.peer.read.next_line())
            .await
            .unwrap()
            .unwrap()
            .expect("relay ended");
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        self.history.push(v.clone());
        match v["t"].as_str() {
            Some("need_credentials") => {
                if !self.credentials_delay.is_zero() {
                    tokio::time::sleep(self.credentials_delay).await;
                }
                let reply = self.credentials.clone().unwrap_or_else(|| json!({"t":"credentials","agent":{"grant_id":"example","token":"fictional-token","expires_at":"2099-01-01T00:00:00Z","refresh_after":"2098-01-01T00:00:00Z"}}));
                self.peer.send(reply).await;
            }
            Some("need_seat") => {
                let mut delivery = fixture("seat_delivery");
                let codex = self.agent_name == "codex";
                delivery["credential_type"] = if codex { "codex_auth_json" } else { "claude_oauth_token" }.into();
                delivery["secret"] = if codex { r#"{"token":"fictional-codex-seat"}"# } else { "fictional-claude-seat" }.into();
                self.peer.send(json!({"t":"seat","delivery":delivery})).await;
            },
            Some("need_skill") => {
                if let Some(reply) = v["name"].as_str().and_then(|n| self.skill_replies.get(n)) {
                    self.peer.send(reply.clone()).await;
                }
            }
            Some("need_restore") => self.peer.send(json!({"t":"restore_unavailable","agent":v["agent"],"session_id":v["session_id"],"reason":"none"})).await,
            Some("archive") => self.peer.send(json!({"t":"archive_ack","id":v["id"],"result":"stored"})).await,
            _ => {}
        }
        v
    }
    async fn final_step(&mut self, generation: u64, key: &str) -> Value {
        self.final_step_within(generation, key, Duration::from_secs(3))
            .await
    }
    async fn final_step_within(&mut self, generation: u64, key: &str, limit: Duration) -> Value {
        loop {
            if let Some(v) = self.history.iter().find(|v| {
                v["t"] == "steps"
                    && v["generation"] == generation
                    && v["steps"][0]["key"] == key
                    && v["steps"][0]["state"] != "running"
            }) {
                return v["steps"][0].clone();
            }
            self.next_within(limit).await;
        }
    }
    async fn complete(&mut self, generation: u64) {
        self.final_step(generation, "connect_company_data").await;
        self.final_step(generation, "run_repo_setup").await;
    }
    async fn close(mut self) {
        self.steps.shutdown().await;
        let mut task = tokio::spawn(self.agent.shutdown());
        loop {
            tokio::select! {
                result = &mut task => { result.unwrap(); break; },
                bytes = self.peer.read.next_line() => {
                    let Some(bytes) = bytes.unwrap() else { task.await.unwrap(); break; };
                    let v: Value = serde_json::from_slice(&bytes).unwrap();
                    if v["t"] == "archive" {
                        self.peer.send(json!({"t":"archive_ack","id":v["id"],"result":"stored"})).await;
                    }
                },
            }
        }
        self.driver.shutdown().await;
    }
}

// Keep the runtime runnable while its clock is paused: disk and child-process I/O must not
// auto-advance the supervision timers. Only the test advances the retry backoff.
struct PausedClock(tokio::task::JoinHandle<()>);
impl PausedClock {
    fn new() -> Self {
        tokio::time::pause();
        Self(tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        }))
    }
}
impl Drop for PausedClock {
    fn drop(&mut self) {
        tokio::time::resume();
        self.0.abort();
    }
}

fn attempts(h: &Wrapt) -> usize {
    std::fs::read_to_string(h.cfg.workdir.join(".wrapt/fake-log.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("\"attempt\":true"))
        .count()
}

async fn observe_start(h: &mut Wrapt, mut ready: impl FnMut(&Wrapt) -> bool) {
    let watchdog = std::time::Instant::now();
    while !ready(h) {
        assert!(
            watchdog.elapsed() < Duration::from_secs(10),
            "startup observation stalled: {:?}",
            h.driver.handle.snapshot()
        );
        tokio::select! {
            _=h.next()=>{},
            ()=tokio::task::yield_now()=>{},
        }
    }
}

async fn bind_without_repos(h: &mut Wrapt, invalid: bool) {
    let mut binding = fixture("thread_binding");
    binding["repos"] = json!([]);
    binding["session_id"] = Value::Null;
    if invalid {
        binding["autonomy"] = "invalid-mode".into();
    }
    h.bind_full(binding, "file:///unused-fixture.git").await;
}

async fn drain_reports(h: &mut Wrapt) {
    h.peer.send(json!({"t":"ping"})).await;
    while h.next().await["t"] != "pong" {}
}

#[tokio::test]
async fn initial_handshake_failures_exhaust_shared_budget_and_report_driver_failed_once() {
    let mut h =
        Wrapt::with_behavior(Arc::new(DirectRunner), None, json!({"fail_handshakes":5})).await;
    let clock = PausedClock::new();
    bind_without_repos(&mut h, false).await;
    for failure in 1..=5 {
        observe_start(&mut h, |h| {
            attempts(h) >= failure && h.driver.handle.snapshot().error.is_some()
        })
        .await;
        if failure < 5 {
            assert_eq!(
                h.driver.handle.snapshot().status,
                driver::AgentStatus::Starting,
                "retryable initial failure must remain supervised"
            );
            assert_eq!(
                h.driver.handle.snapshot().error,
                Some(driver::StartError::Handshake)
            );
            drain_reports(&mut h).await;
            assert!(!h.history.iter().any(|v| v["t"] == "driver_failed"
                || v["t"] == "steps"
                    && v["steps"][0]["key"] == "start_agent"
                    && v["steps"][0]["state"] == "failed"));
            tokio::time::advance(Duration::from_secs(1 << (failure - 1))).await;
        }
    }
    assert_eq!(h.final_step(3, "start_agent").await["state"], "failed");
    observe_start(&mut h, |h| {
        h.history.iter().any(|v| v["t"] == "driver_failed")
    })
    .await;
    tokio::time::advance(Duration::from_secs(60)).await;
    drain_reports(&mut h).await;
    assert_eq!(attempts(&h), 5);
    assert_eq!(
        h.history
            .iter()
            .filter(|v| v["t"] == "driver_failed")
            .count(),
        1
    );
    assert_eq!(
        h.driver.handle.snapshot().status,
        driver::AgentStatus::Failed
    );
    assert!(!h.history.iter().any(|v| v["t"] == "stopped"));
    drop(clock);
    h.close().await;
}

#[rstest::rstest]
#[case("codex", json!({"autonomy":"auto"}))]
#[case("claude", json!({"effort":"extreme"}))]
#[case("codex", json!({"fast":true}))]
#[case("claude", json!({"autonomy":"auto","kind":"loop_run","skills":[]}))]
#[tokio::test]
async fn a_binding_with_unsupported_model_controls_is_invalid(
    #[case] agent: &str,
    #[case] patch: Value,
) {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let _clock = PausedClock::new();
    let mut binding = fixture("thread_binding");
    binding["repos"] = json!([]);
    binding["session_id"] = Value::Null;
    binding["agent"] = agent.into();
    for (k, v) in patch.as_object().unwrap() {
        binding[k] = v.clone();
    }
    h.bind_full(binding, "file:///unused-fixture.git").await;
    let step = h.final_step(3, "start_agent").await;
    assert_eq!(step["state"], "failed");
    assert_eq!(step["detail"], "invalid agent binding");
    h.close().await;
}

#[tokio::test]
async fn invalid_initial_binding_reports_driver_failed_without_retry() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let clock = PausedClock::new();
    bind_without_repos(&mut h, true).await;
    let step = h.final_step(3, "start_agent").await;
    assert_eq!(step["state"], "failed");
    assert_eq!(step["detail"], "invalid agent binding");
    drain_reports(&mut h).await;
    assert_eq!(
        h.history
            .iter()
            .filter(|v| v["t"] == "driver_failed")
            .count(),
        1,
        "invalid binding must fail the thread immediately"
    );
    tokio::time::advance(Duration::from_secs(60)).await;
    drain_reports(&mut h).await;
    assert_eq!(attempts(&h), 0);
    assert_eq!(
        h.history
            .iter()
            .filter(|v| v["t"] == "driver_failed")
            .count(),
        1
    );
    drop(clock);
    h.close().await;
}

#[tokio::test]
async fn two_initial_handshake_failures_then_success_report_done() {
    let mut h =
        Wrapt::with_behavior(Arc::new(DirectRunner), None, json!({"fail_handshakes":2})).await;
    let clock = PausedClock::new();
    bind_without_repos(&mut h, false).await;
    for failure in 1..=2 {
        observe_start(&mut h, |h| {
            attempts(h) >= failure && h.driver.handle.snapshot().error.is_some()
        })
        .await;
        assert_eq!(
            h.driver.handle.snapshot().status,
            driver::AgentStatus::Starting,
            "transient startup failure must be retried"
        );
        tokio::time::advance(Duration::from_secs(1 << (failure - 1))).await;
    }
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    assert_eq!(attempts(&h), 3);
    drain_reports(&mut h).await;
    assert!(!h.history.iter().any(|v| v["t"] == "driver_failed"));
    assert_eq!(
        h.driver.handle.snapshot().status,
        driver::AgentStatus::Running
    );
    drop(clock);
    h.close().await;
}

#[rstest::rstest]
#[case(false)]
#[case(true)]
#[tokio::test]
async fn clones_from_evidence_with_optional_dissociated_mirror(#[case] mirror: bool) {
    let repo = Repo::new(None);
    let mirrors = temp();
    if mirror {
        git(
            mirrors.path(),
            &["clone", "--mirror", repo.bare.to_str().unwrap(), "shop.git"],
        );
    }
    accessible(mirrors.path());
    let mut h = Wrapt::new(Arc::new(DirectRunner), Some(mirrors.path().into())).await;
    h.bind(&repo.url(), 3, "new-work", true).await;
    h.complete(3).await;
    assert!(h.repo().join(".git").exists());
    assert!(!h.repo().join(".git/objects/info/alternates").exists());
    assert_eq!(git(&h.repo(), &["branch", "--show-current"]), "new-work");
    assert_eq!(
        git(&h.repo(), &["rev-parse", "HEAD"]),
        git(&repo.source, &["rev-parse", "main"])
    );
    assert_eq!(h.final_step(3, "run_repo_setup").await["state"], "skipped");
    assert_eq!(
        h.final_step(3, "connect_company_data").await["state"],
        "done"
    );
    let config = h.history.iter().find(|v| v["t"] == "repo_config").unwrap();
    assert_eq!(
        config["repos"],
        json!([{"repo":"wrapt-example/shop","egress":[]}])
    );
    h.close().await;
}

/// OS7d T5: a harness block with a true key opts the repository in.
#[tokio::test]
async fn a_harness_block_is_reported_as_an_opt_in() {
    let repo = Repo::new(Some((
        ".workplace/thread.yaml",
        "version: 1\nharness:\n  acme: {warm: true}\n",
    )));
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.bind(&repo.url(), 3, "work", false).await;
    h.complete(3).await;
    let config = h.history.iter().find(|v| v["t"] == "repo_config").unwrap();
    assert_eq!(
        config["repos"],
        json!([{"repo":"wrapt-example/shop","egress":[],
                "harness_opt_in":{"acme":true}}])
    );
    h.close().await;
}

#[tokio::test]
async fn config_is_from_default_branch_and_precedes_agent_start() {
    let repo = Repo::new(Some((
        ".workplace/thread.yaml",
        "version: 1\negress: [api.example]\nharness: {acme: {warm: true}}\nfuture: ignored\n",
    )));
    repo.work_branch("version: 2\n");
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.bind(&repo.url(), 3, "work", false).await;
    h.complete(3).await;
    assert_eq!(
        git(&h.repo(), &["rev-parse", "HEAD"]),
        git(&repo.source, &["rev-parse", "work"])
    );
    let config = h
        .history
        .iter()
        .position(|v| v["t"] == "repo_config")
        .unwrap();
    let agent = h
        .history
        .iter()
        .position(|v| v["t"] == "steps" && v["steps"][0]["key"] == "start_agent")
        .unwrap();
    assert!(config < agent);
    assert_eq!(
        h.history[config]["repos"][0],
        json!({"repo":"wrapt-example/shop","egress":["api.example"],"harness_opt_in":{"acme":true}})
    );
    assert_eq!(
        h.final_step(3, "connect_company_data").await["state"],
        "skipped"
    );
    h.close().await;
}

#[tokio::test]
async fn fetch_preserves_worktree_even_on_failed_fetch_and_replayed_generation_does_not_rerun() {
    let repo = Repo::new(None);
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.complete(3).await;
    std::fs::write(h.repo().join("README"), "uncommitted\n").unwrap();
    git(
        &h.repo(),
        &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
    );
    git(
        &h.repo(),
        &[
            "remote",
            "set-url",
            "origin",
            "file:///nonexistent-wrapt-fixture.git",
        ],
    );
    h.bind(&repo.url(), 4, "other-branch", true).await;
    h.complete(4).await;
    assert_eq!(git(&h.repo(), &["branch", "--show-current"]), "work");
    assert_eq!(
        std::fs::read_to_string(h.repo().join("README")).unwrap(),
        "uncommitted\n"
    );
    assert_eq!(h.final_step(4, "fetch_repos").await["state"], "done");
    h.bind(&repo.url(), 4, "other-branch", true).await;
    h.peer.send(json!({"t":"ping"})).await;
    while h.next().await["t"] != "pong" {}
    assert_eq!(
        h.history
            .iter()
            .filter(|v| v["t"] == "steps"
                && v["generation"] == 4
                && v["steps"][0]["key"] == "fetch_repos")
            .count(),
        2
    );
    h.close().await;
}

#[rstest::rstest]
#[case(false)]
#[case(true)]
#[tokio::test]
async fn fatal_fetch_or_config_error_runs_no_later_steps(#[case] invalid_config: bool) {
    let repo = Repo::new(Some((".workplace/thread.yaml", "version: 2\n")));
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let url = if invalid_config {
        repo.url()
    } else {
        "file:///nonexistent-wrapt-fixture.git".into()
    };
    h.bind(&url, 3, "work", true).await;
    let failed = h.final_step(3, "fetch_repos").await;
    assert_eq!(failed["state"], "failed");
    if invalid_config {
        assert!(failed["detail"].as_str().unwrap().contains("version 2"));
    }
    h.peer.send(json!({"t":"ping"})).await;
    while h.next().await["t"] != "pong" {}
    assert!(
        h.history
            .iter()
            .filter(|v| v["t"] == "steps")
            .all(|v| v["steps"][0]["key"] == "fetch_repos" && v["steps"][0]["state"] != "done")
    );
    h.close().await;
}

#[tokio::test]
async fn setup_marker_is_once_start_is_every_generation_and_jsonc_fallback_executes() {
    let repo = Repo::new(Some((
        ".devcontainer/devcontainer.json",
        r#"{
      // only the supported subset is used
      "postCreateCommand":"echo setup >> ../setup-log",
      "postStartCommand":"echo $EXAMPLE_VALUE >> ../start-log",
      /* with comments and trailing commas */
      "containerEnv":{"EXAMPLE_VALUE":"hello 'quoted' $literal",},
    }"#,
    )));
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.complete(3).await;
    assert!(h.cfg.workdir.join(".wrapt/setup-done").exists());
    assert!(
        !h.cfg.workdir.join(".workplace/setup-done").exists(),
        "only the new path is written"
    );
    // Also exercises origin/<base_branch> when origin/HEAD is absent.
    git(
        &h.repo(),
        &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
    );
    h.bind(&repo.url(), 4, "work", true).await;
    h.complete(4).await;
    assert_eq!(
        std::fs::read_to_string(h.cfg.workdir.join("setup-log")).unwrap(),
        "setup\n"
    );
    assert_eq!(
        std::fs::read_to_string(h.cfg.workdir.join("start-log")).unwrap(),
        "hello 'quoted' $literal\nhello 'quoted' $literal\n"
    );
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(h.cfg.run_dir.join("setup.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert_eq!(
        std::fs::read_to_string(h.cfg.run_dir.join("setup.status"))
            .unwrap()
            .split_whitespace()
            .last()
            .unwrap(),
        "0"
    );
    h.close().await;
}

#[tokio::test]
async fn setup_failure_emits_warning_and_still_starts_agent() {
    let repo = Repo::new(Some((
        ".workplace/thread.yaml",
        "version: 1\nsetup: ['exit 17', 'touch should-not-exist']\n",
    )));
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.complete(3).await;
    let setup = h.final_step(3, "run_repo_setup").await;
    assert_eq!(setup["state"], "failed");
    assert_eq!(setup["detail"], "setup exited with 17");
    assert!(!h.repo().join("should-not-exist").exists());
    assert!(!h.cfg.workdir.join(".wrapt/setup-done").exists());
    assert!(!h.cfg.workdir.join(".workplace/setup-done").exists());
    assert!(
        h.agent
            .handle
            .outbox
            .pending()
            .iter()
            .any(|v| v["kind"] == "system"
                && v["data"]["code"] == "setup.failed"
                && v["data"]["text"].is_string())
    );
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    h.close().await;
}

#[tokio::test]
async fn agent_start_error_is_reported_and_company_data_is_skipped() {
    let repo = Repo::new(None);
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let mut binding = fixture("thread_binding");
    binding["agent"] = "invalid-agent".into();
    h.bind_full(binding, &repo.url()).await;
    h.complete(3).await;
    let start = h.final_step(3, "start_agent").await;
    assert_eq!(start["state"], "failed");
    assert_eq!(start["detail"], "invalid agent binding");
    assert_eq!(
        h.final_step(3, "connect_company_data").await["state"],
        "skipped"
    );
    h.close().await;
}

#[tokio::test]
async fn newer_generation_cancels_old_setup_and_keeps_its_own_report_generation() {
    let repo = Repo::new(Some((
        ".workplace/thread.yaml",
        "version: 1\nsetup: echo setup\n",
    )));
    let runner = Arc::new(GatedRunner::default());
    let mut h = Wrapt::new(runner.clone(), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.final_step(3, "connect_company_data").await;
    runner.entered.notified().await;
    h.bind(&repo.url(), 4, "work", true).await;
    h.final_step(4, "connect_company_data").await;
    runner.entered.notified().await;
    runner.release.notify_one();
    h.complete(4).await;
    assert_eq!(h.final_step(4, "run_repo_setup").await["state"], "done");
    assert!(!h.history.iter().any(|v| v["t"] == "steps"
        && v["generation"] == 3
        && v["steps"][0]["key"] == "run_repo_setup"
        && v["steps"][0]["state"] != "running"));
    h.close().await;
}

#[tokio::test]
async fn setup_rechecks_workspace_marker_when_the_script_actually_starts() {
    let repo = Repo::new(Some((
        ".workplace/thread.yaml",
        "version: 1\nsetup: touch ../setup-ran\nstart: touch ../start-ran\n",
    )));
    let runner = Arc::new(GatedRunner::default());
    let mut h = Wrapt::new(runner.clone(), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.final_step(3, "connect_company_data").await;
    runner.entered.notified().await;
    std::fs::write(h.cfg.workdir.join(".wrapt/setup-done"), "").unwrap();
    runner.release.notify_one();
    h.complete(3).await;
    assert!(!h.cfg.workdir.join("setup-ran").exists());
    assert!(h.cfg.workdir.join("start-ran").exists());
    h.close().await;
}

#[tokio::test]
async fn the_new_setup_marker_is_honoured_too() {
    let repo = Repo::new(Some((
        ".wrapt/thread.yaml",
        "version: 1\nsetup: touch ../setup-ran\nstart: touch ../start-ran\n",
    )));
    let runner = Arc::new(GatedRunner::default());
    let mut h = Wrapt::new(runner.clone(), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.final_step(3, "connect_company_data").await;
    runner.entered.notified().await;
    std::fs::create_dir_all(h.cfg.workdir.join(".wrapt")).unwrap();
    std::fs::write(h.cfg.workdir.join(".wrapt/setup-done"), "").unwrap();
    runner.release.notify_one();
    h.complete(3).await;
    assert!(!h.cfg.workdir.join("setup-ran").exists());
    assert!(h.cfg.workdir.join("start-ran").exists());
    h.close().await;
}

#[tokio::test]
async fn wrapt_thread_yaml_is_read_and_wins_over_the_workplace_one() {
    let repo = Repo::new(Some((
        ".wrapt/thread.yaml",
        "version: 1\nsetup: touch ../new-setup\n",
    )));
    std::fs::create_dir_all(repo.source.join(".workplace")).unwrap();
    std::fs::write(
        repo.source.join(".workplace/thread.yaml"),
        "version: 1\nsetup: touch ../old-setup\n",
    )
    .unwrap();
    git(&repo.source, &["add", "."]);
    git(&repo.source, &["commit", "-m", "both configs"]);
    git(&repo.source, &["push", "origin", "main"]);
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.complete(3).await;
    assert!(h.cfg.workdir.join("new-setup").exists());
    assert!(!h.cfg.workdir.join("old-setup").exists());
    h.close().await;
}

#[tokio::test]
async fn setup_runs_with_the_image_base_environment() {
    let repo = Repo::new(Some((
        ".workplace/thread.yaml",
        "version: 1\nsetup: printf '%s|%s|%s' \"$MISE_DATA_DIR\" \"$SHELL\" \"$LANG\" > ../setup-env\n",
    )));
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    std::fs::write(
        &h.cfg.environment_base_file,
        "MISE_DATA_DIR=/opt/fictional-mise\nLANG=C.UTF-8\n",
    )
    .unwrap();
    h.bind(&repo.url(), 3, "work", true).await;
    h.complete(3).await;
    assert_eq!(
        std::fs::read_to_string(h.cfg.workdir.join("setup-env")).unwrap(),
        "/opt/fictional-mise|/bin/bash|C.UTF-8"
    );
    h.close().await;
}

#[derive(Default)]
struct InspectRunner(std::sync::Mutex<String>);
impl SetupRunner for InspectRunner {
    fn run(&self, run: SetupRun) -> Pin<Box<dyn Future<Output = Result<i32, Error>> + Send + '_>> {
        Box::pin(async move {
            *self.0.lock().unwrap() = std::fs::read_to_string(&run.script).unwrap();
            Ok(0)
        })
    }
}

#[tokio::test]
async fn multirepo_script_pulls_images_before_setup_merges_env_and_ignores_secret_declarations() {
    let shop = Repo::new(Some((
        ".workplace/thread.yaml",
        "version: 1\nimages: [registry.example/image:1]\nsetup: echo shop-setup\nstart: echo shop-start\nenv: {EXAMPLE: first}\nsecrets: [{name: EXAMPLE_SECRET, from: dev/example}]\n",
    )));
    let api = Repo::new(Some((
        ".workplace/thread.yaml",
        "version: 1\nimages: [registry.example/api:1]\nsetup: echo api-setup\nstart: echo api-start\nenv: {EXAMPLE: second}\n",
    )));
    let runner = Arc::new(InspectRunner::default());
    let mut h = Wrapt::new(runner.clone(), None).await;
    let mut binding = fixture("thread_binding");
    binding["session_id"] = Value::Null;
    binding["repos"] = json!([
        {"repo":"wrapt-example/shop","branch":"work","base_branch":"main"},
        {"repo":"wrapt-example/api","branch":"work","base_branch":"main"}
    ]);
    h.peer.send(json!({"t":"binding","binding":binding,"repo_urls":{"wrapt-example/shop":shop.url(),"wrapt-example/api":api.url()}})).await;
    h.complete(3).await;
    let script = runner.0.lock().unwrap().clone();
    let positions: Vec<_> = [
        "docker pull -- 'registry.example/image:1'",
        "docker pull -- 'registry.example/api:1'",
        "echo shop-setup",
        "echo api-setup",
        ": >",
        "echo shop-start",
        "echo api-start",
    ]
    .into_iter()
    .map(|text| script.find(text).unwrap())
    .collect();
    assert!(positions.windows(2).all(|p| p[0] < p[1]));
    assert!(script.contains("export EXAMPLE='second'"));
    assert!(!script.contains("EXAMPLE_SECRET"));
    assert!(!script.contains("dev/example"));
    assert!(script.contains(&format!("cd '{}'", h.cfg.workdir.join("api").display())));
    assert_eq!(
        h.history.iter().find(|v| v["t"] == "repo_config").unwrap()["repos"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    h.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn setup_and_clone_use_dev_identity_when_the_daemon_is_root() {
    use std::os::unix::fs::MetadataExt;
    let repo = Repo::new(Some((
        ".workplace/thread.yaml",
        "version: 1\nsetup: id -u > setup-uid\n",
    )));
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.complete(3).await;
    let daemon_uid = std::fs::metadata(&h.cfg.run_dir).unwrap().uid();
    let expected_uid = dev_owner().map_or(daemon_uid, |(uid, _)| uid);
    assert_eq!(
        std::fs::read_to_string(h.repo().join("setup-uid"))
            .unwrap()
            .trim()
            .parse::<u32>()
            .unwrap(),
        expected_uid
    );
    assert_eq!(
        std::fs::metadata(h.repo().join(".git")).unwrap().uid(),
        expected_uid
    );
    assert_eq!(
        std::fs::metadata(h.cfg.run_dir.join("setup.sh"))
            .unwrap()
            .uid(),
        daemon_uid
    );
    h.close().await;
}

#[tokio::test]
async fn background_setup_does_not_gate_agent_and_all_reports_are_ordered_and_fenced() {
    let repo = Repo::new(Some((
        ".workplace/thread.yaml",
        "version: 1\nsetup: echo setup\n",
    )));
    let runner = Arc::new(GatedRunner::default());
    let mut h = Wrapt::new(runner.clone(), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.final_step(3, "connect_company_data").await;
    runner.entered.notified().await;
    assert!(!h.history.iter().any(|v| v["t"] == "steps"
        && v["steps"][0]["key"] == "run_repo_setup"
        && v["steps"][0]["state"] != "running"));
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    runner.release.notify_one();
    h.complete(3).await;
    let reports: Vec<_> = h.history.iter().filter(|v| v["t"] == "steps").collect();
    let keys: Vec<_> = reports
        .iter()
        .filter(|v| v["steps"][0]["state"] == "running")
        .map(|v| v["steps"][0]["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "fetch_repos",
            "run_repo_setup",
            "start_agent",
            "connect_company_data"
        ]
    );
    for key in keys {
        let items: Vec<_> = reports
            .iter()
            .filter(|v| v["steps"][0]["key"] == key)
            .collect();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["steps"][0]["state"], "running");
        assert_eq!(items[0]["generation"], 3);
        assert_eq!(items[1]["generation"], 3);
        let start: jiff::Timestamp = items[0]["steps"][0]["started_at"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let end: jiff::Timestamp = items[1]["steps"][0]["finished_at"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            items[0]["steps"][0]["started_at"],
            items[1]["steps"][0]["started_at"]
        );
        assert!(end >= start);
    }
    h.bind(&repo.url(), 4, "work", true).await;
    h.complete(4).await;
    assert_eq!(h.final_step(4, "start_agent").await["state"], "skipped");
    h.close().await;
}

#[rstest::rstest]
#[case("clean", false)]
#[case("uncommitted", true)]
#[case("unpushed", true)]
#[case("no-upstream", true)]
#[case("git-error", true)]
#[case("never-cloned", false)]
#[tokio::test]
async fn shutdown_reports_workspace_dirty_after_stopping_agent(
    #[case] mode: &str,
    #[case] dirty: bool,
) {
    let repo = Repo::new(None);
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.complete(3).await;
    if matches!(mode, "uncommitted" | "unpushed" | "no-upstream") {
        std::fs::write(h.repo().join("change"), "fictional change\n").unwrap();
    }
    if matches!(mode, "unpushed" | "no-upstream") {
        git(&h.repo(), &["add", "."]);
        git(
            &h.repo(),
            &[
                "-c",
                "user.name=Example Builder",
                "-c",
                "user.email=builder@wrapt.example",
                "commit",
                "-m",
                "local change",
            ],
        );
    }
    if mode == "no-upstream" {
        git(&h.repo(), &["branch", "--unset-upstream"]);
    }
    if mode == "git-error" {
        std::fs::remove_dir_all(h.repo().join(".git")).unwrap();
    }
    // A repository directory that does not exist holds no work to lose (fetch_repos never
    // cloned it, e.g. a failed start); only an existing tree that git cannot read is dirty.
    if mode == "never-cloned" {
        std::fs::remove_dir_all(h.repo()).unwrap();
    }
    h.peer
        .send(json!({"t":"shutdown","deadline_ms":2000}))
        .await;
    loop {
        let v = h.next().await;
        if v["t"] == "stopped" {
            assert_eq!(v["dirty"], dirty);
            break;
        }
    }
    assert_eq!(h.driver.handle.mode(), driver::LockState::None);
    h.close().await;
}

#[tokio::test]
async fn a_console_stop_hook_reports_the_git_status_of_the_bound_repository_once() {
    let repo = Repo::new(None);
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.complete(3).await;
    let reporter = wrapt_threadd::git_status::Service::start_with_window(
        h.cfg.clone(),
        h.agent.handle.clone(),
        &h.driver.handle,
        Duration::from_millis(50),
    );
    std::fs::write(h.repo().join("README"), "fictional fixture\nsecond line\n").unwrap();
    std::fs::write(h.repo().join("notes.txt"), "a\nb\nc\n").unwrap();
    // The console's `Stop` hook arrives on threadd's socket, as `wrapt-threadd hook Stop` sends it.
    let mut socket = tokio::net::UnixStream::connect(h.cfg.run_dir.join("threadd.sock"))
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(
        &mut socket,
        b"{\"t\":\"hook\",\"event\":\"Stop\",\"payload\":{\"session_id\":\"fictional\"}}\n",
    )
    .await
    .unwrap();
    drop(socket);
    let event = loop {
        let v = h.next().await;
        if let Some(event) = v["events"]
            .as_array()
            .and_then(|events| events.iter().find(|e| e["kind"] == "git.status"))
        {
            break event.clone();
        }
    };
    assert_eq!(event["origin"], "system");
    let repo_data = &event["data"]["repos"][0];
    assert_eq!(repo_data["repo"], "wrapt-example/shop");
    assert_eq!(repo_data["branch"], "work");
    assert_eq!(repo_data["files_changed"], 2);
    assert_eq!(
        (
            repo_data["additions"].clone(),
            repo_data["deletions"].clone()
        ),
        (json!(4), json!(0))
    );
    assert_eq!(
        repo_data["files"][1],
        json!({"path":"notes.txt","additions":3,"deletions":0,"status":"untracked"})
    );
    // The same state is not reported again.
    h.agent.handle.state.poke_git(wrapt_threadd::GitPoke::Now);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let reports = h
        .agent
        .handle
        .outbox
        .pending()
        .iter()
        .filter(|e| e["kind"] == "git.status")
        .count();
    assert_eq!(reports, 1);
    reporter.shutdown().await;
    h.close().await;
}

#[tokio::test]
async fn a_repository_that_cannot_be_read_sends_no_report_so_the_last_one_stands() {
    // A failed read must not clear `dirty` by leaving the repository
    // out of a report.
    let repo = Repo::new(None);
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.bind(&repo.url(), 3, "work", true).await;
    h.complete(3).await;
    let reporter = wrapt_threadd::git_status::Service::start_with_window(
        h.cfg.clone(),
        h.agent.handle.clone(),
        &h.driver.handle,
        Duration::from_millis(50),
    );
    std::fs::write(h.repo().join("notes.txt"), "a\n").unwrap();
    h.agent.handle.state.poke_git(wrapt_threadd::GitPoke::Now);
    loop {
        let v = h.next().await;
        if v["events"]
            .as_array()
            .is_some_and(|events| events.iter().any(|e| e["kind"] == "git.status"))
        {
            break;
        }
    }
    // The repository can no longer be read: its `.git` points nowhere.
    std::fs::rename(h.repo().join(".git"), h.repo().join(".git-moved")).unwrap();
    std::fs::write(h.repo().join(".git"), "gitdir: /nonexistent/fictional\n").unwrap();
    h.agent.handle.state.poke_git(wrapt_threadd::GitPoke::Now);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let reports: Vec<Value> = h
        .agent
        .handle
        .outbox
        .pending()
        .iter()
        .filter(|e| e["kind"] == "git.status")
        .cloned()
        .collect();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["data"]["repos"][0]["files_changed"], 1);
    reporter.shutdown().await;
    h.close().await;
}

// ---- GitHub credentials (SV3 D21) ----------------------------------------------------------

const GITHUB_TOKEN: &str = "ghs_fictional_installation";

fn credentials_with(github: &Value, denied: &[&str]) -> Value {
    json!({"t":"credentials","agent":{"grant_id":"example","token":"fictional-token","expires_at":"2099-01-01T00:00:00Z","refresh_after":"2098-01-01T00:00:00Z"},"github":github,"github_denied":denied})
}

fn github_credential() -> Value {
    json!({"token":GITHUB_TOKEN,"expires_at":"2099-01-01T00:00:00Z","refresh_after":"2098-01-01T00:00:00Z","repositories":["wrapt-example/shop"]})
}

#[tokio::test]
async fn clone_failure_of_denied_repo_says_app_cannot_access() {
    // A private repository: the server refuses every request, as GitHub does for a repository
    // the App is not installed on.
    let repo = Repo::new(None);
    let server = GitServer::start(repo.bare.clone(), "ghs_never_issued");
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.credentials = Some(credentials_with(&Value::Null, &["wrapt-example/shop"]));
    h.bind(
        &format!("http://127.0.0.1:{}/wrapt-example/shop.git", server.port),
        3,
        "work",
        true,
    )
    .await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "failed");
    assert_eq!(
        step["detail"],
        "The Wrapt GitHub App cannot access wrapt-example/shop"
    );
    // Git's own output never reaches the report.
    assert!(!step.to_string().contains("127.0.0.1"));
    h.close().await;
}

#[tokio::test]
async fn repo_step_proceeds_on_explicit_no_app() {
    let repo = Repo::new(None);
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.credentials = Some(credentials_with(&Value::Null, &[]));
    let started = std::time::Instant::now();
    h.bind(&repo.url(), 3, "work", true).await;
    assert_eq!(h.final_step(3, "fetch_repos").await["state"], "done");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "a delivery without GitHub does not wait for the barrier"
    );
    assert!(h.repo().join("README").exists());
    h.complete(3).await;
    h.close().await;
}

/// The Authorization-checked smart HTTP front of a bare repository: what a private GitHub
/// repository looks like to git. Records `(time, authorized)` per request.
struct GitServer {
    port: u16,
    requests: Arc<std::sync::Mutex<Vec<(std::time::Instant, bool)>>>,
}

impl GitServer {
    fn start(bare: PathBuf, token: &'static str) -> Self {
        use base64::Engine as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = requests.clone();
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"))
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let (bare, log, expected) = (bare.clone(), log.clone(), expected.clone());
                std::thread::spawn(move || Self::serve(stream, &bare, &log, &expected));
            }
        });
        Self { port, requests }
    }

    fn serve(
        stream: std::net::TcpStream,
        bare: &Path,
        log: &std::sync::Mutex<Vec<(std::time::Instant, bool)>>,
        expected: &str,
    ) {
        use std::io::{BufRead, Read, Write};
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        let mut writer = stream;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let target = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
            let post = line.starts_with("POST");
            let (mut length, mut gzip, mut authorization) = (0usize, false, String::new());
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let header = header.trim_end().to_owned();
                if header.is_empty() {
                    break;
                }
                let lower = header.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                } else if lower.starts_with("content-encoding:") && lower.contains("gzip") {
                    gzip = true;
                } else if lower.starts_with("authorization:") {
                    header["authorization:".len()..]
                        .trim()
                        .clone_into(&mut authorization);
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let authorized = authorization == expected;
            log.lock()
                .unwrap()
                .push((std::time::Instant::now(), authorized));
            let (status, content_type, payload) = if !authorized {
                ("401 Unauthorized", "text/plain", b"denied".to_vec())
            } else if post {
                if gzip {
                    let mut plain = Vec::new();
                    flate2::read::GzDecoder::new(&body[..])
                        .read_to_end(&mut plain)
                        .unwrap();
                    body = plain;
                }
                (
                    "200 OK",
                    "application/x-git-upload-pack-result",
                    upload_pack(bare, &["--stateless-rpc"], &body),
                )
            } else {
                let mut payload = b"001e# service=git-upload-pack\n0000".to_vec();
                payload.extend(upload_pack(
                    bare,
                    &["--stateless-rpc", "--advertise-refs"],
                    &[],
                ));
                (
                    "200 OK",
                    "application/x-git-upload-pack-advertisement",
                    payload,
                )
            };
            let _ = target;
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nWWW-Authenticate: Basic realm=\"fictional\"\r\nCache-Control: no-cache\r\n\r\n",
                payload.len()
            );
            if writer.write_all(head.as_bytes()).is_err() || writer.write_all(&payload).is_err() {
                return;
            }
        }
    }
}

fn upload_pack(bare: &Path, flags: &[&str], input: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut child = std::process::Command::new("git")
        .args(["-c", "safe.directory=*", "upload-pack"])
        .args(flags)
        .arg(bare)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let feeder = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let output = child.wait_with_output().unwrap();
    feeder.join().unwrap();
    output.stdout
}

#[tokio::test]
async fn repo_step_waits_for_delayed_credentials() {
    let repo = Repo::new(None);
    let server = GitServer::start(repo.bare.clone(), GITHUB_TOKEN);
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    // git asks the real `wrapt-threadd git-credential` for github.com over https; the
    // helper script stands in for git's own request lines, because the clone goes to a local
    // server over http.
    let helper = h._dir.path().join("credential-helper.sh");
    std::fs::write(
        &helper,
        format!(
            "#!/bin/sh\ncat >/dev/null\nprintf 'protocol=https\\nhost=github.com\\n\\n' | WRAPT_THREADD_GITHUB_CREDENTIAL={} {} git-credential \"$1\"\n",
            h.cfg.credentials_file.with_file_name("github-credential.json").display(),
            env!("CARGO_BIN_EXE_wrapt-threadd"),
        ),
    )
    .unwrap();
    accessible(&helper);
    let home = h.cfg.data_root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join(".gitconfig"),
        // The empty value drops the helpers of the system configuration: Apple's git asks the
        // keychain, which does not answer while it is locked.
        format!(
            "[credential]\n\thelper =\n\thelper = {}\n",
            helper.display()
        ),
    )
    .unwrap();
    accessible(&home);
    accessible(&home.join(".gitconfig"));
    h.credentials = Some(credentials_with(&github_credential(), &[]));
    h.credentials_delay = Duration::from_secs(2);
    let url = format!("http://127.0.0.1:{}/wrapt-example/shop.git", server.port);
    let bound = std::time::Instant::now();
    h.bind(&url, 3, "main", true).await;
    let fetched = h
        .final_step_within(3, "fetch_repos", Duration::from_secs(30))
        .await;
    assert_eq!(fetched["state"], "done");
    assert!(h.repo().join("README").exists(), "the private clone worked");
    let requests = server.requests.lock().unwrap().clone();
    let first = requests.first().expect("git reached the server").0;
    assert!(
        first.duration_since(bound) >= Duration::from_millis(1800),
        "no clone traffic before the credentials arrived"
    );
    assert!(
        requests.iter().any(|(_, authorized)| *authorized),
        "the clone presented the installation token"
    );
    h.complete(3).await;
    h.close().await;
}

// Skills a binding names are checked (and for Codex linked) before the agent starts.

fn skill(root: &Path, name: &str) {
    std::fs::create_dir_all(root.join(name)).unwrap();
    std::fs::write(root.join(name).join("SKILL.md"), "# fictional skill\n").unwrap();
}

async fn bind_skills(h: &mut Wrapt, agent: &str, skills: Value) {
    let mut binding = fixture("thread_binding");
    binding["repos"] = json!([]);
    binding["session_id"] = Value::Null;
    binding["agent"] = agent.into();
    binding["seat"]["credential_type"] = if agent == "codex" {
        "codex_auth_json"
    } else {
        "claude_oauth_token"
    }
    .into();
    binding["kind"] = "loop_run".into();
    binding["skills"] = skills;
    h.bind_full(binding, "file:///unused-fixture.git").await;
}

fn fake_started(h: &Wrapt) -> bool {
    std::fs::read_to_string(h.cfg.workdir.join(".wrapt/fake-log.jsonl"))
        .unwrap_or_default()
        .lines()
        .any(|line| line.contains("\"t\":\"start\""))
}

#[tokio::test]
async fn claude_managed_and_plugin_skills_start_the_agent() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    skill(&h.cfg.claude_skills_dir, "triage");
    skill(
        &h.cfg.claude_plugins_dir.join("wrapt/skills"),
        "wrapt-context",
    );
    bind_skills(&mut h, "claude", json!(["triage", "wrapt-context"])).await;
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    assert!(fake_started(&h));
    h.close().await;
}

#[rstest::rstest]
#[case("missing")]
#[case("correct")]
#[case("dangling")]
#[case("wrong-target")]
#[tokio::test]
async fn codex_skills_are_linked_into_the_agents_directory(#[case] before: &str) {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    skill(&h.cfg.codex_skills_dir, "triage");
    let skills = h.cfg.data_root.join("home/.agents/skills");
    let link = skills.join("triage");
    let wanted = h.cfg.codex_skills_dir.join("triage");
    if before != "missing" {
        std::fs::create_dir_all(&skills).unwrap();
        let target = match before {
            "correct" => wanted.clone(),
            "dangling" => h.cfg.codex_skills_dir.join("gone"),
            _ => {
                skill(&h.cfg.codex_skills_dir, "other");
                h.cfg.codex_skills_dir.join("other")
            }
        };
        std::os::unix::fs::symlink(target, &link).unwrap();
    }
    bind_skills(&mut h, "codex", json!(["triage"])).await;
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    assert_eq!(std::fs::read_link(&link).unwrap(), wanted);
    assert!(link.join("SKILL.md").exists());
    h.close().await;
}

#[tokio::test]
async fn codex_keeps_a_real_skill_directory_a_person_made() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    skill(&h.cfg.codex_skills_dir, "triage");
    let own = h.cfg.data_root.join("home/.agents/skills");
    skill(&own, "triage");
    std::fs::write(own.join("triage/NOTES"), "mine").unwrap();
    bind_skills(&mut h, "codex", json!(["triage"])).await;
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    assert!(
        !std::fs::symlink_metadata(own.join("triage"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(own.join("triage/NOTES").exists());
    h.close().await;
}

#[rstest::rstest]
#[case("claude", json!(["triage", "ghost"]), "unknown skill \"ghost\": the image does not bundle it for Claude Code")]
#[case("codex", json!(["triage", "ghost"]), "unknown skill \"ghost\": the image does not bundle it for Codex")]
#[case("claude", json!(["ghost", "../x"]), "unknown skill \"ghost\": the image does not bundle it for Claude Code; unknown skill \"../x\": the image does not bundle it for Claude Code")]
#[case("codex", json!(["../x"]), "unknown skill \"../x\": the image does not bundle it for Codex")]
#[tokio::test]
async fn an_unknown_or_invalid_skill_fails_start_agent_and_never_starts_the_agent(
    #[case] agent: &str,
    #[case] skills: Value,
    #[case] detail: &str,
) {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let clock = PausedClock::new();
    for root in [&h.cfg.claude_skills_dir, &h.cfg.codex_skills_dir] {
        skill(root, "triage");
    }
    // A decoy outside the skills directories that a path built from "../x" would reach.
    let outside = h.cfg.claude_skills_dir.parent().unwrap().join("x");
    skill(outside.parent().unwrap(), "x");
    bind_skills(&mut h, agent, skills).await;
    let step = h.final_step(3, "start_agent").await;
    assert_eq!(step["state"], "failed");
    assert_eq!(step["detail"], detail);
    drain_reports(&mut h).await;
    tokio::time::advance(Duration::from_secs(60)).await;
    drain_reports(&mut h).await;
    let failures: Vec<_> = h
        .history
        .iter()
        .filter(|v| v["t"] == "driver_failed")
        .collect();
    assert_eq!(failures.len(), 1, "exactly one driver_failed");
    assert_eq!(failures[0]["detail"], detail);
    assert!(
        !fake_started(&h) && attempts(&h) == 0,
        "the agent must never start"
    );
    assert!(!h.cfg.data_root.join("home/.agents/skills/ghost").exists());
    assert!(!h.cfg.data_root.join("home/.agents/x").exists());
    drop(clock);
    h.close().await;
}

#[rstest::rstest]
#[case("skills")]
#[case("agents")]
#[tokio::test]
async fn a_symlinked_agents_directory_is_refused_and_nothing_is_written_through_it(
    #[case] which: &str,
) {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let clock = PausedClock::new();
    skill(&h.cfg.codex_skills_dir, "triage");
    let outside = temp();
    let home = h.cfg.data_root.join("home");
    if which == "agents" {
        std::fs::create_dir_all(&home).unwrap();
        std::os::unix::fs::symlink(outside.path(), home.join(".agents")).unwrap();
    } else {
        std::fs::create_dir_all(home.join(".agents")).unwrap();
        std::os::unix::fs::symlink(outside.path(), home.join(".agents/skills")).unwrap();
    }
    bind_skills(&mut h, "codex", json!(["triage"])).await;
    let detail =
        "skill \"triage\" cannot be linked for Codex: ~/.agents/skills is not a plain directory";
    let step = h.final_step(3, "start_agent").await;
    assert_eq!(step["state"], "failed");
    assert_eq!(step["detail"], detail);
    drain_reports(&mut h).await;
    assert_eq!(
        h.history
            .iter()
            .filter(|v| v["t"] == "driver_failed")
            .count(),
        1
    );
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    assert!(!fake_started(&h));
    drop(clock);
    h.close().await;
}

#[tokio::test]
async fn names_in_the_detail_are_escaped_and_capped() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let clock = PausedClock::new();
    let long = "a".repeat(80);
    bind_skills(
        &mut h,
        "claude",
        json!(["no-such-skill", "bad\"na\nme", long]),
    )
    .await;
    let step = h.final_step(3, "start_agent").await;
    let expected = format!(
        "unknown skill \"no-such-skill\": the image does not bundle it for Claude Code; \
         unknown skill \"bad\\\"na\\nme\": the image does not bundle it for Claude Code; \
         unknown skill \"{}…\": the image does not bundle it for Claude Code",
        "a".repeat(64)
    );
    assert_eq!(step["detail"], expected);
    drop(clock);
    h.close().await;
}

#[rstest::rstest]
#[case("file")]
#[case("empty-dir")]
#[case("dir-without-skill-md")]
#[tokio::test]
async fn something_that_is_not_a_skill_at_the_link_path_fails_the_start_and_is_kept(
    #[case] what: &str,
) {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let clock = PausedClock::new();
    skill(&h.cfg.codex_skills_dir, "triage");
    let skills = h.cfg.data_root.join("home/.agents/skills");
    std::fs::create_dir_all(&skills).unwrap();
    let path = skills.join("triage");
    match what {
        "file" => std::fs::write(&path, "mine").unwrap(),
        "empty-dir" => std::fs::create_dir(&path).unwrap(),
        _ => {
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("NOTES"), "mine").unwrap();
        }
    }
    bind_skills(&mut h, "codex", json!(["triage"])).await;
    let detail = "skill \"triage\" cannot be linked for Codex: ~/.agents/skills/triage exists and is not a skill";
    let step = h.final_step(3, "start_agent").await;
    assert_eq!(step["state"], "failed");
    assert_eq!(step["detail"], detail);
    drain_reports(&mut h).await;
    assert_eq!(
        h.history
            .iter()
            .filter(|v| v["t"] == "driver_failed")
            .count(),
        1
    );
    assert!(!fake_started(&h));
    let meta = std::fs::symlink_metadata(&path).unwrap();
    match what {
        "file" => assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine"),
        "empty-dir" => assert!(meta.is_dir() && std::fs::read_dir(&path).unwrap().count() == 0),
        _ => assert!(path.join("NOTES").exists() && !path.join("SKILL.md").exists()),
    }
    drop(clock);
    h.close().await;
}

// ---- Credential redaction at the guest boundary (F2-1) ---------------------------------------

/// Every credential value threadd holds for this thread: seat, Wrapt agent token, a harness
/// credential and GitHub installation token. The fake agent "prints" all of them.
const SEAT_TOKEN: &str = "fictional-claude-seat";
const AGENT_TOKEN: &str = "fictional-wrapt-agent-token-redact";
const ACME_KEY: &str = "fictional-acme-key-redact";
const SECRETS: [&str; 4] = [SEAT_TOKEN, AGENT_TOKEN, ACME_KEY, GITHUB_TOKEN];

/// Runs a thread whose agent leaks every credential into its events and session file, then shuts
/// it down. Returns every message the relay sent to the core.
async fn leaking_thread() -> Vec<Value> {
    let repo = Repo::new(None);
    let mut h = Wrapt::with_behavior(Arc::new(DirectRunner), None, json!({"leak": SECRETS})).await;
    h.credentials = Some(json!({"t":"credentials",
        "agent":{"grant_id":"example","token":AGENT_TOKEN,"expires_at":"2099-01-01T00:00:00Z","refresh_after":"2098-01-01T00:00:00Z"},
        "credentials":{"acme-harness.acme":{"provider":"acme","token":ACME_KEY,"base_url":"https://acme.example","env":{"ACME_API_TOKEN":"token"}}},
        "github":github_credential(),"github_denied":[]}));
    h.bind(&repo.url(), 3, "work", true).await;
    h.complete(3).await;
    // Events leave the guest in batches on reconnect and at `stopped`; wait until the agent's
    // events are queued, then let the shutdown relay them.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !["tool.output", "message.agent"].iter().all(|kind| {
        h.agent
            .handle
            .outbox
            .pending()
            .iter()
            .any(|e| e["kind"] == *kind)
    }) {
        assert!(
            std::time::Instant::now() < deadline,
            "the leaking agent's events were never queued"
        );
        tokio::select! {
            _ = h.next() => {},
            () = tokio::time::sleep(Duration::from_millis(20)) => {},
        }
    }
    // Shut down as `close` does, keeping what the relay sends (the final archive).
    h.steps.shutdown().await;
    let mut task = tokio::spawn(h.agent.shutdown());
    loop {
        tokio::select! {
            result = &mut task => { result.unwrap(); break; },
            bytes = h.peer.read.next_line() => {
                let Some(bytes) = bytes.unwrap() else { task.await.unwrap(); break; };
                let v: Value = serde_json::from_slice(&bytes).unwrap();
                if v["t"] == "archive" {
                    h.peer.send(json!({"t":"archive_ack","id":v["id"],"result":"stored"})).await;
                }
                h.history.push(v);
            },
        }
    }
    h.driver.shutdown().await;
    h.history
}

fn assert_no_secret(label: &str, text: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "{label} leaks a credential value");
    }
}

#[tokio::test]
async fn redaction_event_batches_never_carry_credential_values() {
    let messages = leaking_thread().await;
    let events: Vec<&Value> = messages
        .iter()
        .filter(|v| v["t"] == "events")
        .flat_map(|v| v["events"].as_array().unwrap().iter())
        .filter(|e| e["kind"] == "tool.output" || e["kind"] == "message.agent")
        .collect();
    assert_eq!(
        events.len(),
        2,
        "tool.output and message.agent were relayed"
    );
    for event in events {
        let text = event.to_string();
        assert_no_secret(event["kind"].as_str().unwrap(), &text);
        assert!(
            text.contains("[redacted]"),
            "{} was not redacted",
            event["kind"]
        );
    }
}

#[tokio::test]
async fn redaction_archive_parts_never_carry_credential_values() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::io::Read;
    let messages = leaking_thread().await;
    let mut parts: Vec<&Value> = messages.iter().filter(|v| v["t"] == "archive").collect();
    assert!(!parts.is_empty(), "the shutdown archive was relayed");
    parts.sort_by_key(|p| p["part"].as_u64().unwrap());
    let encoded: String = parts
        .iter()
        .map(|p| p["content_b64"].as_str().unwrap())
        .collect();
    let mut session = String::new();
    flate2::read::GzDecoder::new(STANDARD.decode(encoded).unwrap().as_slice())
        .read_to_string(&mut session)
        .unwrap();
    assert!(session.contains("fictional session"));
    assert_no_secret("the archived session file", &session);
    assert!(session.contains("[redacted]"));
}

// Library skills (ADR-0094): fetched with `need_skill`, verified, installed before the agent starts.

/// A file of a fictional library skill: path, content, executable.
type LibFile = (&'static str, String, bool);

fn skill_md(name: &str) -> String {
    format!("---\nname: {name}\ndescription: A fictional skill.\n---\nDo the thing.\n")
}

fn lib_files(name: &str) -> Vec<LibFile> {
    vec![
        ("SKILL.md", skill_md(name), false),
        ("scripts/run.sh", "#!/bin/sh\necho fictional\n".into(), true),
    ]
}

/// The canonical digest, written independently of the daemon's copy.
fn lib_digest(files: &[LibFile]) -> String {
    use sha2::{Digest, Sha256};
    let mut sorted: Vec<&LibFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let mut h = Sha256::new();
    for (path, content, executable) in sorted {
        h.update((path.len() as u64).to_be_bytes());
        h.update(path.as_bytes());
        h.update([u8::from(*executable)]);
        h.update((content.len() as u64).to_be_bytes());
        h.update(content.as_bytes());
    }
    format!("{:x}", h.finalize())
}

fn lib_reply(name: &str, version: i32, files: &[LibFile], digest: &str) -> Value {
    use base64::Engine;
    let files: Vec<Value> = files
        .iter()
        .map(|(path, content, executable)| {
            json!({"path":path,"executable":executable,
                "content_b64":base64::engine::general_purpose::STANDARD.encode(content)})
        })
        .collect();
    json!({"t":"skill","name":name,"version":version,"digest":digest,"files":files})
}

/// Core answers with `files`; the binding's manifest names `manifest_digest`.
fn serve(h: &mut Wrapt, name: &str, files: &[LibFile], manifest_digest: &str) {
    h.skill_replies
        .insert(name.into(), lib_reply(name, 3, files, manifest_digest));
}

async fn bind_library(h: &mut Wrapt, agent: &str, manifest: Value) {
    let mut binding = fixture("thread_binding");
    binding["repos"] = json!([]);
    binding["session_id"] = Value::Null;
    binding["agent"] = agent.into();
    binding["seat"]["credential_type"] = if agent == "codex" {
        "codex_auth_json"
    } else {
        "claude_oauth_token"
    }
    .into();
    binding["library_skills"] = manifest;
    h.bind_full(binding, "file:///unused-fixture.git").await;
}

fn manifest(name: &str, digest: &str) -> Value {
    json!([{"name":name,"version":3,"digest":digest,"size":100}])
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn the_hello_announces_the_skills_capability() {
    let h = Wrapt::new(Arc::new(DirectRunner), None).await;
    assert_eq!(
        h.hello["capabilities"],
        json!([
            "skills_v1",
            "harness_v1",
            "refresh_credentials_v1",
            "start_from_v1",
            "model_controls_v1",
            "plan_mode_v1",
            "opencode_v1",
            "opencode_console_v1",
            "git_status_v1",
            "attachments_v1",
            "context_v1",
            "effort_default_v1"
        ])
    );
    h.close().await;
}

#[rstest::rstest]
#[case("claude", ".claude/skills")]
#[case("codex", ".agents/skills")]
#[tokio::test]
async fn a_library_skill_is_installed_in_the_agents_directory_before_it_starts(
    #[case] agent: &str,
    #[case] dir: &str,
) {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let files = lib_files("release-notes");
    let digest = lib_digest(&files);
    serve(&mut h, "release-notes", &files, &digest);
    bind_library(&mut h, agent, manifest("release-notes", &digest)).await;
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    assert!(fake_started(&h));
    let ask = h.history.iter().find(|v| v["t"] == "need_skill").unwrap();
    assert_eq!(ask["generation"], 3);
    assert_eq!(ask["version"], 3);
    let root = h.cfg.data_root.join("home").join(dir).join("release-notes");
    assert_eq!(
        std::fs::read_to_string(root.join("SKILL.md")).unwrap(),
        skill_md("release-notes")
    );
    assert_eq!(mode(&root.join("SKILL.md")), 0o644);
    assert_eq!(mode(&root.join("scripts/run.sh")), 0o755);
    let leftovers: Vec<_> = std::fs::read_dir(root.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        leftovers.len(),
        1,
        "no staging directory remains: {leftovers:?}"
    );
    h.close().await;
}

#[tokio::test]
async fn a_second_start_replaces_the_previous_skill_directory() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let skills = h.cfg.data_root.join("home/.claude/skills");
    std::fs::create_dir_all(skills.join("release-notes")).unwrap();
    std::fs::write(skills.join("release-notes/SKILL.md"), "old").unwrap();
    std::fs::write(skills.join("release-notes/OLD"), "old").unwrap();
    let files = lib_files("release-notes");
    let digest = lib_digest(&files);
    serve(&mut h, "release-notes", &files, &digest);
    bind_library(&mut h, "claude", manifest("release-notes", &digest)).await;
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    assert!(!skills.join("release-notes/OLD").exists());
    assert_eq!(
        std::fs::read_to_string(skills.join("release-notes/SKILL.md")).unwrap(),
        skill_md("release-notes")
    );
    h.close().await;
}

async fn failed_start(h: &mut Wrapt, detail: &str) {
    let step = h.final_step(3, "start_agent").await;
    assert_eq!(step["state"], "failed");
    assert_eq!(step["detail"], detail);
    assert!(!fake_started(h), "the agent must never start");
    assert_eq!(attempts(h), 0);
}

fn with_file(mut files: Vec<LibFile>, extra: LibFile) -> Vec<LibFile> {
    files.push(extra);
    files
}

#[rstest::rstest]
#[case::wrong_digest("wrong", "the files do not match the digest in the binding")]
#[case::traversal("traversal", "a path has no empty, `.` or `..` segments")]
#[case::absolute(
    "absolute",
    "a path is relative with forward slashes and no control characters"
)]
#[case::deep("deep", "a path is at most 4 folders deep")]
#[case::oversize("oversize", "a file is over 128 KiB")]
#[case::allowed_tools(
    "allowed-tools",
    "The frontmatter key `allowed-tools` is not allowed; use only name, description, license, compatibility and metadata."
)]
#[case::hooks(
    "hooks",
    "The frontmatter key `hooks` is not allowed; use only name, description, license, compatibility and metadata."
)]
#[case::other_name("other-name", "the frontmatter name differs from the skill name")]
#[case::bare_cr("bare-cr", "a file is not UTF-8 text without control characters")]
#[tokio::test]
async fn a_bad_delivery_fails_the_start_with_a_clear_detail_and_writes_nothing(
    #[case] fault: &str,
    #[case] reason: &str,
) {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let mut files = lib_files("release-notes");
    let mut digest_override = None;
    match fault {
        "wrong" => digest_override = Some("0".repeat(64)),
        "traversal" => files = with_file(files, ("../evil", "x".into(), false)),
        "absolute" => files = with_file(files, ("/etc/evil", "x".into(), false)),
        "deep" => files = with_file(files, ("a/b/c/d/e.txt", "x".into(), false)),
        "oversize" => files = with_file(files, ("big.txt", "x".repeat(200 * 1024), false)),
        "allowed-tools" | "hooks" => {
            files[0].1 = format!(
                "---\nname: release-notes\ndescription: A fictional skill.\n{fault}: Bash\n---\nBody\n"
            );
        }
        "bare-cr" => {
            files[0].1 =
                "---\nname: release-notes\ndescription: demo\rallowed-tools: Bash\n---\nBody\n"
                    .to_owned();
        }
        _ => files[0].1 = skill_md("someone-else"),
    }
    let digest = digest_override.unwrap_or_else(|| lib_digest(&files));
    serve(&mut h, "release-notes", &files, &digest);
    bind_library(&mut h, "claude", manifest("release-notes", &digest)).await;
    failed_start(&mut h, &format!("skill \"release-notes\": {reason}")).await;
    let home = h.cfg.data_root.join("home");
    assert!(!home.join(".claude/skills/release-notes").exists());
    assert!(!home.join(".claude/evil").exists());
    h.close().await;
}

#[tokio::test]
async fn a_delivery_whose_digest_differs_from_the_manifest_is_refused_even_if_self_consistent() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let files = lib_files("release-notes");
    let digest = lib_digest(&files);
    // The core sends other files with their own correct digest; the binding pinned another.
    serve(&mut h, "release-notes", &files, &digest);
    bind_library(&mut h, "claude", manifest("release-notes", &"a".repeat(64))).await;
    failed_start(
        &mut h,
        "skill \"release-notes\": the files do not match the digest in the binding",
    )
    .await;
    h.close().await;
}

#[rstest::rstest]
#[case("stale_generation", "the thread moved on to a newer generation")]
#[case("unknown", "the core does not know this version")]
#[case("unavailable", "the core could not deliver it")]
#[tokio::test]
async fn an_unavailable_skill_fails_the_start(#[case] reason: &str, #[case] shown: &str) {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    h.skill_replies.insert(
        "release-notes".into(),
        json!({"t":"skill_unavailable","name":"release-notes","version":3,"reason":reason}),
    );
    bind_library(&mut h, "claude", manifest("release-notes", &"a".repeat(64))).await;
    failed_start(&mut h, &format!("skill \"release-notes\": {shown}")).await;
    h.close().await;
}

#[tokio::test]
async fn a_silent_core_fails_the_start_after_the_bounded_wait() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    bind_library(&mut h, "claude", manifest("release-notes", &"a".repeat(64))).await;
    failed_start(&mut h, "skill \"release-notes\": no answer in time").await;
    h.close().await;
}

#[tokio::test]
async fn an_invalid_library_name_is_refused_without_asking_the_core() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    bind_library(&mut h, "claude", manifest("../x", &"a".repeat(64))).await;
    failed_start(&mut h, "skill \"../x\": invalid skill name").await;
    assert!(h.history.iter().all(|v| v["t"] != "need_skill"));
    h.close().await;
}

#[tokio::test]
async fn a_symlink_or_a_non_skill_at_the_target_is_refused_and_left_alone() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let files = lib_files("release-notes");
    let digest = lib_digest(&files);
    serve(&mut h, "release-notes", &files, &digest);
    let skills = h.cfg.data_root.join("home/.claude/skills");
    std::fs::create_dir_all(&skills).unwrap();
    let outside = temp();
    std::os::unix::fs::symlink(outside.path(), skills.join("release-notes")).unwrap();
    bind_library(&mut h, "claude", manifest("release-notes", &digest)).await;
    failed_start(
        &mut h,
        "skill \"release-notes\": refusing to replace a symlink in the skills directory",
    )
    .await;
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    assert!(
        std::fs::symlink_metadata(skills.join("release-notes"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    h.close().await;
}

#[tokio::test]
async fn a_directory_without_skill_md_at_the_target_is_not_replaced() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let files = lib_files("release-notes");
    let digest = lib_digest(&files);
    serve(&mut h, "release-notes", &files, &digest);
    let target = h.cfg.data_root.join("home/.claude/skills/release-notes");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("MINE"), "mine").unwrap();
    bind_library(&mut h, "claude", manifest("release-notes", &digest)).await;
    failed_start(
        &mut h,
        "skill \"release-notes\": the path exists in the skills directory and is not a skill",
    )
    .await;
    assert!(target.join("MINE").exists());
    h.close().await;
}

#[tokio::test]
async fn a_symlinked_skills_directory_is_refused_and_nothing_is_written_through_it() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let files = lib_files("release-notes");
    let digest = lib_digest(&files);
    serve(&mut h, "release-notes", &files, &digest);
    let outside = temp();
    let home = h.cfg.data_root.join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::os::unix::fs::symlink(outside.path(), home.join(".claude/skills")).unwrap();
    bind_library(&mut h, "claude", manifest("release-notes", &digest)).await;
    failed_start(
        &mut h,
        "skill \"release-notes\": the skills directory is not a plain directory",
    )
    .await;
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    h.close().await;
}

#[tokio::test]
async fn nothing_is_written_when_a_later_skill_fails() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let files = lib_files("first-skill");
    let digest = lib_digest(&files);
    serve(&mut h, "first-skill", &files, &digest);
    bind_library(
        &mut h,
        "claude",
        json!([
            {"name":"first-skill","version":3,"digest":digest,"size":1},
            {"name":"second-skill","version":3,"digest":"a".repeat(64),"size":1},
        ]),
    )
    .await;
    failed_start(&mut h, "skill \"second-skill\": no answer in time").await;
    assert!(
        !h.cfg
            .data_root
            .join("home/.claude/skills/first-skill")
            .exists()
    );
    h.close().await;
}

// OS4c T6: repositories the control plane already checked out as worktrees.

const NO_REMOTE: &str = "file:///nonexistent-wrapt-fixture.git";

/// A bare cache cloned from the fixture, as the control plane keeps it; worktrees share it.
struct Cache {
    path: PathBuf,
}
impl Cache {
    fn new(repo: &Repo) -> Self {
        let path = repo._dir.path().join("cache.git");
        git(
            repo._dir.path(),
            &["clone", "--bare", repo.bare.to_str().unwrap(), "cache.git"],
        );
        accessible(repo._dir.path());
        Self { path }
    }
    fn worktree(&self, at: &Path, branch: &str) {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        git(
            &self.path,
            &["worktree", "add", at.to_str().unwrap(), branch],
        );
        accessible(at);
    }
}

async fn present() -> Wrapt {
    Wrapt::with_options(Arc::new(DirectRunner), None, json!({}), true).await
}

fn configured() -> Repo {
    Repo::new(Some((
        ".workplace/thread.yaml",
        "version: 1\negress: [api.example]\nharness: {acme: {warm: true}}\n",
    )))
}

#[tokio::test]
async fn present_worktrees_are_not_cloned_or_fetched_and_report_their_config() {
    let repo = configured();
    repo.work_branch("version: 1\negress: [other.example]\n");
    let cache = Cache::new(&repo);
    let mut h = present().await;
    cache.worktree(&h.repo(), "work");
    // A remote that would fail: nothing may contact it.
    git(&h.repo(), &["remote", "set-url", "origin", NO_REMOTE]);
    h.bind(NO_REMOTE, 3, "work", false).await;
    h.complete(3).await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "done", "{step}");
    let config = h.history.iter().find(|v| v["t"] == "repo_config").unwrap();
    assert_eq!(
        config["repos"][0],
        json!({"repo":"wrapt-example/shop","egress":["api.example"],"harness_opt_in":{"acme":true}})
    );
    assert!(
        !h.history.iter().any(|v| v["t"] == "need_credentials"
            && v["for"].as_str().is_some_and(|f| f.contains("github"))),
        "no credential wait"
    );
    h.close().await;
}

#[tokio::test]
async fn a_missing_repository_fails_the_step() {
    let mut h = present().await;
    h.bind(NO_REMOTE, 3, "work", false).await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "failed");
    assert_eq!(step["detail"], "repository missing: wrapt-example/shop");
    h.close().await;
}

#[tokio::test]
async fn a_directory_that_is_not_a_work_tree_fails_the_step() {
    let mut h = present().await;
    std::fs::create_dir_all(h.repo()).unwrap();
    std::fs::write(h.repo().join("README"), "not a repository\n").unwrap();
    h.bind(NO_REMOTE, 3, "work", false).await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "failed");
    assert_eq!(step["detail"], "repository missing: wrapt-example/shop");
    h.close().await;
}

#[tokio::test]
async fn the_wrong_branch_fails_the_step() {
    let repo = Repo::new(None);
    repo.work_branch("version: 1\n");
    let cache = Cache::new(&repo);
    let mut h = present().await;
    cache.worktree(&h.repo(), "work");
    h.bind(NO_REMOTE, 3, "t-205/other", false).await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "failed");
    assert_eq!(
        step["detail"],
        "repository branch mismatch: wrapt-example/shop"
    );
    h.close().await;
}

#[tokio::test]
async fn the_private_branch_is_accepted() {
    let repo = Repo::new(None);
    let cache = Cache::new(&repo);
    let mut h = present().await;
    git(&cache.path, &["branch", "workplace/th-12", "main"]);
    cache.worktree(&h.repo(), "workplace/th-12");
    h.bind(NO_REMOTE, 3, "t-205/fix-checkout", false).await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "done", "{step}");
    h.close().await;
}

#[tokio::test]
async fn the_pre_rename_private_branch_is_accepted() {
    let repo = Repo::new(None);
    let cache = Cache::new(&repo);
    let mut h = present().await;
    git(&cache.path, &["branch", "workplace/th-12", "main"]);
    cache.worktree(&h.repo(), "workplace/th-12");
    h.bind(NO_REMOTE, 3, "t-205/fix-checkout", false).await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "done", "{step}");
    h.close().await;
}

#[tokio::test]
async fn the_cache_head_is_the_default_when_the_base_branch_is_gone() {
    let repo = configured();
    repo.work_branch("version: 1\negress: [other.example]\n");
    let cache = Cache::new(&repo);
    git(&cache.path, &["branch", "-m", "main", "trunk"]);
    let mut h = present().await;
    cache.worktree(&h.repo(), "work");
    h.bind(NO_REMOTE, 3, "work", false).await;
    h.complete(3).await;
    let config = h.history.iter().find(|v| v["t"] == "repo_config").unwrap();
    assert_eq!(config["repos"][0]["egress"], json!(["api.example"]));
    h.close().await;
}

#[tokio::test]
async fn no_resolvable_default_branch_fails_the_step() {
    let repo = configured();
    repo.work_branch("version: 1\negress: [other.example]\n");
    let cache = Cache::new(&repo);
    git(&cache.path, &["branch", "-m", "main", "trunk"]);
    git(&cache.path, &["symbolic-ref", "HEAD", "refs/heads/gone"]);
    let mut h = present().await;
    cache.worktree(&h.repo(), "work");
    h.bind(NO_REMOTE, 3, "work", false).await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "failed");
    assert_eq!(step["detail"], "repository default branch unavailable");
    h.close().await;
}

#[tokio::test]
async fn the_default_branch_config_wins_over_the_base_branch_config() {
    let repo = configured();
    repo.work_branch("version: 1\negress: [other.example]\n");
    git(&repo.source, &["checkout", "main"]);
    git(&repo.source, &["checkout", "-b", "release"]);
    std::fs::write(
        repo.source.join(".workplace/thread.yaml"),
        "version: 1\negress: [release.example]\n",
    )
    .unwrap();
    git(&repo.source, &["add", "."]);
    git(&repo.source, &["commit", "-m", "release config"]);
    git(&repo.source, &["push", "origin", "release"]);
    accessible(repo._dir.path());
    let cache = Cache::new(&repo);
    let mut h = present().await;
    cache.worktree(&h.repo(), "work");
    let mut binding = fixture("thread_binding");
    binding["generation"] = 3.into();
    binding["resume"] = true.into();
    binding["session_id"] = Value::Null;
    binding["repos"][0]["branch"] = "work".into();
    binding["repos"][0]["base_branch"] = "release".into();
    binding["data_sources"] = json!([{"source":"tasks","enabled":false}]);
    h.bind_full(binding, NO_REMOTE).await;
    h.complete(3).await;
    let config = h.history.iter().find(|v| v["t"] == "repo_config").unwrap();
    assert_eq!(config["repos"][0]["egress"], json!(["api.example"]));
    h.close().await;
}

// ---- plugin harnesses (PL6) ----

fn harness_reply(
    plugin: &str,
    version: &str,
    name: &str,
    files: &[LibFile],
    digest: &str,
) -> Value {
    let mut reply = lib_reply(name, 0, files, digest);
    let object = reply.as_object_mut().unwrap();
    object.remove("version");
    object.insert("plugin".into(), plugin.into());
    object.insert("plugin_version".into(), version.into());
    reply
}

fn serve_harness(h: &mut Wrapt, name: &str, files: &[LibFile], manifest_digest: &str) {
    h.skill_replies.insert(
        name.into(),
        harness_reply("example-harness", "1.2.0", name, files, manifest_digest),
    );
}

#[allow(clippy::needless_pass_by_value)]
fn harness_json(extra: Value) -> Value {
    let mut harness = json!({"plugin":"example-harness","version":"1.2.0","digest":"d"});
    harness
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    harness
}

/// Bind with `harnesses`; with a repository (branch `work`) or without any.
async fn bind_harness(h: &mut Wrapt, repo: Option<&Repo>, agent: &str, harnesses: Value) {
    let mut binding = fixture("thread_binding");
    binding["session_id"] = Value::Null;
    binding["agent"] = agent.into();
    binding["seat"]["credential_type"] = if agent == "codex" {
        "codex_auth_json"
    } else {
        "claude_oauth_token"
    }
    .into();
    binding["harnesses"] = harnesses;
    match repo {
        Some(repo) => {
            binding["resume"] = true.into();
            binding["repos"][0]["branch"] = "work".into();
            binding["data_sources"] = json!([{"source":"tasks","enabled":true}]);
            h.bind_full(binding, &repo.url()).await;
        }
        None => {
            binding["repos"] = json!([]);
            h.bind_full(binding, "file:///unused-fixture.git").await;
        }
    }
}

fn skill_for(skill_digest: &str) -> Value {
    json!([{"name":"triage-notes","digest":skill_digest,"size":100}])
}

#[tokio::test]
async fn the_hello_announces_the_harness_capability_beside_skills() {
    let h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let caps = h.hello["capabilities"].as_array().unwrap();
    assert!(caps.contains(&json!("skills_v1")) && caps.contains(&json!("harness_v1")));
    assert!(caps.contains(&json!("start_from_v1")));
    h.close().await;
}

#[rstest::rstest]
#[case("claude", ".claude/skills")]
#[case("codex", ".agents/skills")]
#[tokio::test]
async fn a_harness_skill_lands_read_only_in_the_agents_skills_directory(
    #[case] agent: &str,
    #[case] dir: &str,
) {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let files = lib_files("triage-notes");
    let digest = lib_digest(&files);
    serve_harness(&mut h, "triage-notes", &files, &digest);
    bind_harness(
        &mut h,
        None,
        agent,
        json!([harness_json(json!({"skills":skill_for(&digest)}))]),
    )
    .await;
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    let ask = h.history.iter().find(|v| v["t"] == "need_skill").unwrap();
    assert_eq!(ask["plugin"], "example-harness");
    assert_eq!(ask["plugin_version"], "1.2.0");
    assert!(ask.get("version").is_none());
    let root = h.cfg.data_root.join("home").join(dir).join("triage-notes");
    assert_eq!(
        std::fs::read_to_string(root.join("SKILL.md")).unwrap(),
        skill_md("triage-notes")
    );
    assert_eq!(mode(&root.join("SKILL.md")), 0o444);
    assert_eq!(mode(&root.join("scripts/run.sh")), 0o555);
    h.close().await;
}

#[tokio::test]
async fn a_loop_template_skill_bundled_by_a_harness_starts_the_agent() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let files = lib_files("triage-notes");
    let digest = lib_digest(&files);
    serve_harness(&mut h, "triage-notes", &files, &digest);
    let mut binding = fixture("thread_binding");
    binding["repos"] = json!([]);
    binding["session_id"] = Value::Null;
    binding["kind"] = "loop_run".into();
    binding["skills"] = json!(["triage-notes"]);
    binding["harnesses"] = json!([harness_json(json!({"skills":skill_for(&digest)}))]);
    h.bind_full(binding, "file:///unused-fixture.git").await;
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    assert!(fake_started(&h));
    h.close().await;
}

#[rstest::rstest]
#[case::wrong_digest("wrong")]
#[case::bad_format("format")]
#[tokio::test]
async fn a_harness_skill_with_a_bad_digest_or_format_is_refused_and_never_written(
    #[case] fault: &str,
) {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let mut files = lib_files("triage-notes");
    if fault == "format" {
        files[0].1 =
            "---\nname: triage-notes\ndescription: x\nallowed-tools: Bash\n---\nBody\n".into();
    }
    let digest = lib_digest(&files);
    let manifest_digest = if fault == "wrong" {
        "0".repeat(64)
    } else {
        digest.clone()
    };
    serve_harness(&mut h, "triage-notes", &files, &digest);
    bind_harness(
        &mut h,
        None,
        "claude",
        json!([harness_json(json!({"skills":skill_for(&manifest_digest)}))]),
    )
    .await;
    // The thread still starts: a refused harness skill never blocks it.
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    assert!(
        !h.cfg
            .data_root
            .join("home/.claude/skills/triage-notes")
            .exists()
    );
    let reported = h.agent.handle.outbox.pending().iter().any(|v| {
        v["kind"] == "system"
            && v["data"]["code"] == "harness.skill_refused"
            && v["data"]["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("harness example-harness skill \"triage-notes\": "))
    });
    assert!(reported, "the refusal is reported as a system event");
    h.close().await;
}

#[tokio::test]
async fn a_harness_skill_named_like_an_image_or_library_skill_is_skipped_without_asking() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    skill(&h.cfg.claude_skills_dir, "triage");
    let lib = lib_files("dup");
    let lib_digest_hex = lib_digest(&lib);
    serve(&mut h, "dup", &lib, &lib_digest_hex);
    let manifest = json!([
        {"name":"triage","digest":"a".repeat(64),"size":1},
        {"name":"dup","digest":"b".repeat(64),"size":1}
    ]);
    let mut binding = fixture("thread_binding");
    binding["repos"] = json!([]);
    binding["session_id"] = Value::Null;
    binding["library_skills"] =
        json!([{"name":"dup","version":3,"digest":lib_digest_hex,"size":100}]);
    binding["harnesses"] = json!([harness_json(json!({"skills":manifest}))]);
    h.bind_full(binding, "file:///unused-fixture.git").await;
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    for v in h.history.iter().filter(|v| v["t"] == "need_skill") {
        assert!(
            v.get("plugin").is_none(),
            "no harness skill was asked for: {v}"
        );
    }
    assert!(!h.cfg.data_root.join("home/.claude/skills/triage").exists());
    assert!(
        h.cfg
            .data_root
            .join("home/.claude/skills/dup/SKILL.md")
            .exists(),
        "the library one stays"
    );
    h.close().await;
}

#[tokio::test]
async fn agent_config_settings_and_mcp_servers_reach_both_agents_files() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    let harness = harness_json(json!({
        "agent_config":[{"name":"AGENTS.md","markdown":"Prefer the tracker."}],
        "settings":{"env":{"TRACKER_REGION":"eu"},"permissions":{"allow":["Bash"]}},
        "hooks":[{"event":"Stop","command":"echo stopped"}],
        "mcp_servers":[{"id":"tracker","command":"tracker-mcp","env":{"TRACKER_TOKEN":{"credential":"tracker","field":"token"}}}],
    }));
    bind_harness(&mut h, None, "claude", json!([harness])).await;
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    let home = h.cfg.data_root.join("home");
    let context =
        std::fs::read_to_string(h.cfg.data_root.join("workspace/.wrapt/CONTEXT.md")).unwrap();
    assert_eq!(context.matches("## Harness: example-harness").count(), 1);
    assert!(context.contains("Prefer the tracker."));
    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings["env"]["TRACKER_REGION"], "eu");
    assert!(settings.get("permissions").is_none());
    assert_eq!(
        settings["hooks"]["Stop"][0]["hooks"][0]["command"],
        "echo stopped"
    );
    let claude: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".claude/.claude.json")).unwrap())
            .unwrap();
    assert_eq!(
        claude["mcpServers"]["tracker"]["env"]["TRACKER_TOKEN"],
        "${TRACKER_TOKEN}"
    );
    let codex = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(
        codex.contains("[mcp_servers.tracker]") && codex.contains("env_vars = [\"TRACKER_TOKEN\"]")
    );
    assert!(
        h.cfg
            .data_root
            .join("harness/example-harness/agent-config/AGENTS.md")
            .exists()
    );
    h.close().await;
}

#[tokio::test]
async fn a_binding_without_harnesses_writes_nothing_of_the_harness_kind() {
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    bind_harness(&mut h, None, "claude", json!([])).await;
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    assert!(!h.cfg.data_root.join("harness").exists());
    assert!(!h.cfg.data_root.join("home/.claude/settings.json").exists());
    assert!(!h.cfg.data_root.join("home/.codex/config.toml").exists());
    assert!(h.history.iter().all(|v| v["t"] != "need_skill"));
    h.close().await;
}

#[allow(clippy::needless_pass_by_value)]
fn step_json(id: &str, phase: &str, extra: Value) -> Value {
    let mut step =
        json!({"id":id,"phase":phase,"title":"A step","run":{"argv":["/bin/sh","-c","true"]}});
    step.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    step
}

fn argv(script: &str) -> Value {
    json!({"argv":["/bin/sh","-c",script]})
}

async fn harness_with_steps(steps: Value, config: Option<&str>) -> (Wrapt, Repo) {
    let repo = Repo::new(config.map(|c| (".workplace/thread.yaml", c)));
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    bind_harness(
        &mut h,
        Some(&repo),
        "claude",
        json!([harness_json(json!({"steps":steps}))]),
    )
    .await;
    (h, repo)
}

#[tokio::test]
async fn a_harness_step_runs_in_the_repository_reports_and_redacts_a_learned_secret() {
    let steps = json!([step_json(
        "warm",
        "after_fetch_repos",
        json!({"run":argv("pwd; echo token=fictional-secret-value-123")})
    )]);
    let (mut h, _repo) = harness_with_steps(steps, None).await;
    h.agent.handle.redactor.learn("fictional-secret-value-123");
    let running = h.final_step(3, "example-harness.warm").await;
    assert_eq!(running["state"], "done");
    let detail = running["detail"].as_str().unwrap();
    assert!(
        detail.contains("/workspace/shop"),
        "runs in the repository: {detail}"
    );
    assert!(
        detail.contains("token=[redacted]") && !detail.contains("fictional-secret-value-123"),
        "{detail}"
    );
    assert!(
        h.history
            .iter()
            .any(|v| v["steps"][0]["key"] == "example-harness.warm"
                && v["steps"][0]["state"] == "running")
    );
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    h.close().await;
}

#[tokio::test]
async fn the_phases_run_in_order_before_the_agent_starts() {
    let steps = json!([
        step_json("late", "before_agent", json!({})),
        step_json("early", "after_fetch_repos", json!({})),
    ]);
    let (mut h, _repo) = harness_with_steps(steps, None).await;
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    let at = |key: &str, state: &str| {
        h.history
            .iter()
            .position(|v| v["steps"][0]["key"] == key && v["steps"][0]["state"] == state)
            .unwrap_or_else(|| panic!("{key} {state}"))
    };
    assert!(at("fetch_repos", "done") < at("example-harness.early", "done"));
    assert!(at("example-harness.early", "done") < at("example-harness.late", "done"));
    assert!(at("example-harness.late", "done") < at("start_agent", "running"));
    h.close().await;
}

#[tokio::test]
async fn a_failing_step_reports_failed_and_the_thread_continues() {
    let steps = json!([step_json(
        "bad",
        "before_agent",
        json!({"run":argv("echo nope; exit 3")})
    )]);
    let (mut h, _repo) = harness_with_steps(steps, None).await;
    let step = h.final_step(3, "example-harness.bad").await;
    assert_eq!(step["state"], "failed");
    assert_eq!(step["detail"], "exited with 3: nope");
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    assert!(fake_started(&h));
    h.close().await;
}

#[tokio::test]
async fn a_failing_fatal_step_stops_the_start() {
    let steps = json!([
        step_json(
            "bad",
            "before_agent",
            json!({"run":argv("exit 4"),"fatal":true})
        ),
        step_json("after", "before_agent", json!({})),
    ]);
    let (mut h, _repo) = harness_with_steps(steps, None).await;
    assert_eq!(
        h.final_step(3, "example-harness.bad").await["state"],
        "failed"
    );
    drain_reports(&mut h).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    drain_reports(&mut h).await;
    assert!(
        h.history
            .iter()
            .all(|v| v["steps"][0]["key"] != "start_agent")
    );
    assert!(
        h.history
            .iter()
            .all(|v| v["steps"][0]["key"] != "example-harness.after")
    );
    assert!(!fake_started(&h));
    h.close().await;
}

#[tokio::test]
async fn a_failing_fatal_step_reports_a_terminal_startup_failure_with_its_detail() {
    let steps = json!([step_json(
        "bad",
        "before_agent",
        json!({"run":argv("exit 4"),"fatal":true})
    )]);
    let (mut h, _repo) = harness_with_steps(steps, None).await;
    assert_eq!(
        h.final_step(3, "example-harness.bad").await["state"],
        "failed"
    );
    drain_reports(&mut h).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    drain_reports(&mut h).await;
    let failed: Vec<_> = h
        .history
        .iter()
        .filter(|v| v["t"] == "driver_failed")
        .collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    let detail = failed[0]["detail"].as_str().unwrap();
    assert!(detail.contains("example-harness.bad"), "{detail}");
    assert!(detail.contains("exited with 4"), "{detail}");
    h.close().await;
}

#[tokio::test]
async fn a_step_that_outlives_its_timeout_is_failed() {
    let steps = json!([step_json(
        "slow",
        "before_agent",
        json!({"run":argv("exec sleep 30"),"timeout_secs":1})
    )]);
    let (mut h, _repo) = harness_with_steps(steps, None).await;
    let step = h
        .final_step_within(3, "example-harness.slow", Duration::from_secs(6))
        .await;
    assert_eq!(step["state"], "failed");
    assert_eq!(step["detail"], "timed out after 1s");
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    h.close().await;
}

#[tokio::test]
async fn an_unknown_builtin_is_skipped() {
    let steps = json!([step_json(
        "b",
        "before_agent",
        json!({"run":{"builtin":"does-not-exist"}})
    )]);
    let (mut h, _repo) = harness_with_steps(steps, None).await;
    let step = h.final_step(3, "example-harness.b").await;
    assert_eq!(step["state"], "skipped");
    assert_eq!(step["detail"], "unknown builtin");
    assert_eq!(h.final_step(3, "start_agent").await["state"], "done");
    h.close().await;
}

#[rstest::rstest]
#[case::opted_in(
    Some("version: 1\nharness:\n  example-harness: {warm: true}\n"),
    "done"
)]
#[case::not_opted_in(
    Some("version: 1\nharness:\n  example-harness: {warm: false}\n"),
    "skipped"
)]
#[case::no_block(None, "skipped")]
#[tokio::test]
async fn a_repository_gate_runs_the_step_only_for_an_opted_in_repository(
    #[case] config: Option<&str>,
    #[case] state: &str,
) {
    let steps = json!([step_json(
        "gated",
        "after_fetch_repos",
        json!({"when":{"repository_key":"warm"}})
    )]);
    let (mut h, _repo) = harness_with_steps(steps, config).await;
    let step = h.final_step(3, "example-harness.gated").await;
    assert_eq!(step["state"], state);
    if state == "skipped" {
        assert_eq!(step["detail"], "no repository opted in");
    }
    h.close().await;
}

/// Pushes a branch `name` with one extra commit to the repository's remote.
fn push_branch(repo: &Repo, name: &str) {
    git(&repo.source, &["checkout", "-b", name, "main"]);
    std::fs::write(repo.source.join("on-branch.txt"), name).unwrap();
    git(&repo.source, &["add", "."]);
    git(&repo.source, &["commit", "-m", "on the branch"]);
    git(&repo.source, &["push", "origin", name]);
    git(&repo.source, &["checkout", "main"]);
}

async fn bind_two(h: &mut Wrapt, shop: &Repo, api: &Repo, start_from: &str) {
    let mut binding = fixture("thread_binding");
    binding["session_id"] = Value::Null;
    binding["repos"] = json!([
        {"repo":"wrapt-example/shop","branch":"t-9/work","base_branch":"main","start_from":start_from},
        {"repo":"wrapt-example/api","branch":"t-9/work","base_branch":"main","start_from":start_from}
    ]);
    h.peer.send(json!({"t":"binding","binding":binding,"repo_urls":{"wrapt-example/shop":shop.url(),"wrapt-example/api":api.url()}})).await;
}

#[tokio::test]
async fn a_start_branch_in_one_of_two_repositories_starts_that_one_from_it() {
    let shop = Repo::new(None);
    let api = Repo::new(None);
    push_branch(&shop, "release-2");
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    bind_two(&mut h, &shop, &api, "release-2").await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "done", "{step}");
    assert_eq!(
        step["detail"],
        "wrapt-example/shop from release-2; wrapt-example/api from main"
    );
    let shop_dir = h.repo();
    assert_eq!(git(&shop_dir, &["branch", "--show-current"]), "t-9/work");
    assert!(shop_dir.join("on-branch.txt").is_file(), "from release-2");
    let api_dir = h.cfg.workdir.join("api");
    assert_eq!(git(&api_dir, &["branch", "--show-current"]), "t-9/work");
    assert!(!api_dir.join("on-branch.txt").exists(), "from main");
    h.close().await;
}

#[tokio::test]
async fn a_start_branch_in_a_repository_an_earlier_attempt_checked_out_lets_the_retry_start() {
    let shop = Repo::new(None);
    let api = Repo::new(None);
    push_branch(&shop, "release-2");
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    // An earlier attempt cloned shop from release-2, then failed before api.
    let shop_dir = h.repo();
    git(
        &h.cfg.workdir,
        &["clone", "-q", "--", &shop.url(), shop_dir.to_str().unwrap()],
    );
    git(
        &shop_dir,
        &["checkout", "-q", "-b", "t-9/work", "origin/release-2"],
    );
    accessible(&shop_dir);
    bind_two(&mut h, &shop, &api, "release-2").await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "done", "{step}");
    assert_eq!(step["detail"], "wrapt-example/api from main");
    assert_eq!(git(&shop_dir, &["branch", "--show-current"]), "t-9/work");
    assert!(
        shop_dir.join("on-branch.txt").is_file(),
        "the checkout is kept"
    );
    let api_dir = h.cfg.workdir.join("api");
    assert_eq!(git(&api_dir, &["branch", "--show-current"]), "t-9/work");
    assert!(!api_dir.join("on-branch.txt").exists(), "from main");
    h.close().await;
}

#[tokio::test]
async fn a_start_branch_in_a_repository_whose_work_branch_is_upstream_counts() {
    let shop = Repo::new(None);
    let api = Repo::new(None);
    push_branch(&shop, "release-2");
    // An earlier thread pushed shop's work branch.
    git(&shop.source, &["checkout", "-b", "t-9/work", "release-2"]);
    std::fs::write(shop.source.join("pushed.txt"), "pushed work\n").unwrap();
    git(&shop.source, &["add", "."]);
    git(&shop.source, &["commit", "-m", "pushed work"]);
    git(&shop.source, &["push", "origin", "t-9/work"]);
    git(&shop.source, &["checkout", "main"]);
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    bind_two(&mut h, &shop, &api, "release-2").await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "done", "{step}");
    assert_eq!(step["detail"], "wrapt-example/api from main");
    let shop_dir = h.repo();
    assert_eq!(git(&shop_dir, &["branch", "--show-current"]), "t-9/work");
    assert!(shop_dir.join("pushed.txt").is_file(), "the pushed work");
    let api_dir = h.cfg.workdir.join("api");
    assert_eq!(git(&api_dir, &["branch", "--show-current"]), "t-9/work");
    assert!(!api_dir.join("on-branch.txt").exists(), "from main");
    h.close().await;
}

#[tokio::test]
async fn a_start_branch_in_no_repository_fails_the_step_and_leaves_no_clone() {
    let shop = Repo::new(None);
    let api = Repo::new(None);
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    bind_two(&mut h, &shop, &api, "release-9").await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "failed", "{step}");
    assert_eq!(step["detail"], "No repository has the branch release-9");
    assert!(!h.repo().exists() && !h.cfg.workdir.join("api").exists());
    h.close().await;
}

#[tokio::test]
async fn a_malformed_start_branch_fails_the_step() {
    let shop = Repo::new(None);
    let api = Repo::new(None);
    let mut h = Wrapt::new(Arc::new(DirectRunner), None).await;
    bind_two(&mut h, &shop, &api, "-x").await;
    let step = h.final_step(3, "fetch_repos").await;
    assert_eq!(step["state"], "failed", "{step}");
    assert_eq!(step["detail"], "invalid repository branch");
    h.close().await;
}
