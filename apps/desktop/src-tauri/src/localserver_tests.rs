use std::sync::atomic::AtomicUsize;

use tokio::sync::Notify;

use super::*;

// --- the fake process ---

#[derive(Clone, Copy)]
enum Then {
    /// The process ends with this code once its lines are read.
    Exit(i32),
    /// The process ends after this long (virtual time).
    ExitAfter(Duration, i32),
    /// The process runs until SIGTERM.
    Hang,
    /// The process ignores SIGTERM and ends only when killed.
    Stubborn,
}

#[derive(Clone)]
struct Script {
    lines: Vec<String>,
    then: Then,
}

fn script(lines: &[&str], then: Then) -> Script {
    Script {
        lines: lines.iter().map(|l| (*l).to_owned()).collect(),
        then,
    }
}

#[derive(Default)]
struct Shared {
    scripts: Mutex<VecDeque<Script>>,
    spawned: Mutex<Vec<(Instant, SpawnSpec)>>,
    terms: AtomicUsize,
    kills: AtomicUsize,
}

#[derive(Clone, Default)]
struct FakeSpawner(Arc<Shared>);

impl FakeSpawner {
    fn push(&self, s: Script) {
        lock(&self.0.scripts).push_back(s);
    }
    fn spawns(&self) -> usize {
        lock(&self.0.spawned).len()
    }
    fn terms(&self) -> usize {
        self.0.terms.load(Ordering::SeqCst)
    }
    fn kills(&self) -> usize {
        self.0.kills.load(Ordering::SeqCst)
    }
}

struct FakeChild {
    lines: VecDeque<String>,
    then: Then,
    term: Arc<Notify>,
    kill: Arc<Notify>,
    shared: Arc<Shared>,
}

impl ProcessSpawner for FakeSpawner {
    type Child = FakeChild;
    fn spawn(&self, spec: &SpawnSpec) -> std::io::Result<FakeChild> {
        lock(&self.0.spawned).push((Instant::now(), spec.clone()));
        let s = lock(&self.0.scripts)
            .pop_front()
            .unwrap_or_else(|| script(&[], Then::Hang));
        Ok(FakeChild {
            lines: s.lines.into(),
            then: s.then,
            term: Arc::new(Notify::new()),
            kill: Arc::new(Notify::new()),
            shared: Arc::clone(&self.0),
        })
    }
}

impl Child for FakeChild {
    async fn next(&mut self) -> Output {
        if let Some(line) = self.lines.pop_front() {
            return Output::Line(line);
        }
        match self.then {
            Then::Exit(code) => Output::Exited(Some(code)),
            Then::ExitAfter(after, code) => {
                tokio::time::sleep(after).await;
                Output::Exited(Some(code))
            }
            Then::Hang => {
                self.term.notified().await;
                Output::Exited(Some(143))
            }
            Then::Stubborn => {
                self.kill.notified().await;
                Output::Exited(Some(137))
            }
        }
    }
    fn terminate(&mut self) {
        self.shared.terms.fetch_add(1, Ordering::SeqCst);
        self.term.notify_one();
    }
    fn kill(&mut self) {
        self.shared.kills.fetch_add(1, Ordering::SeqCst);
        self.kill.notify_one();
    }
}

// --- helpers ---

const READY: &str = r#"{"event":"ready","url":"http://127.0.0.1:7300","version":"1.2.3"}"#;

/// A temp directory with a `wrapt` file in it, so the server counts as available.
fn layout() -> (tempfile::TempDir, SpawnSpec) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("wrapt"), b"#!/bin/sh\n").unwrap();
    let spec = command_line(dir.path(), &dir.path().join("home"));
    (dir, spec)
}

fn server(spawner: &FakeSpawner) -> (tempfile::TempDir, Server<FakeSpawner>) {
    let (dir, spec) = layout();
    (dir, Server::new(spawner.clone(), spec))
}

async fn until(mut done: impl FnMut() -> bool) {
    // Virtual time: each wait lets the paused clock move on.
    for _ in 0..5000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    panic!("the condition was never reached");
}

fn failed_line(code: &str) -> String {
    format!(r#"{{"event":"failed","code":"{code}","message":"it failed"}}"#)
}

// --- parsing ---

#[test]
fn every_event_parses() {
    let ev = |l: &str| parse_event(l).unwrap();
    assert_eq!(ev(r#"{"event":"starting","home":"/x"}"#), Event::Starting);
    assert_eq!(
        ev(r#"{"event":"postgres_starting"}"#),
        Event::PostgresStarting
    );
    assert_eq!(ev(r#"{"event":"postgres_ready"}"#), Event::PostgresReady);
    assert_eq!(ev(r#"{"event":"backing_up"}"#), Event::BackingUp);
    assert_eq!(ev(r#"{"event":"migrating"}"#), Event::Migrating);
    assert_eq!(
        ev(READY),
        Event::Ready {
            url: "http://127.0.0.1:7300".into(),
            version: "1.2.3".into()
        }
    );
    assert_eq!(
        ev(r#"{"event":"tools_installing"}"#),
        Event::ToolsInstalling
    );
    assert_eq!(ev(r#"{"event":"tools_ready"}"#), Event::ToolsReady);
    assert_eq!(
        ev(r#"{"event":"tools_failed","message":"no npm"}"#),
        Event::ToolsFailed {
            message: "no npm".into()
        }
    );
    assert_eq!(ev(r#"{"event":"stopping"}"#), Event::Stopping);
    assert_eq!(ev(r#"{"event":"stopped"}"#), Event::Stopped);
    assert_eq!(
        ev(r#"{"event":"failed","code":"port_in_use","message":"m","port":7300}"#),
        Event::Failed {
            code: "port_in_use".into(),
            message: "m".into(),
            port: Some(7300),
            found: None
        }
    );
    assert_eq!(
        ev(r#"{"event":"failed","code":"postgres_wrong_version","message":"m","found":"16"}"#),
        Event::Failed {
            code: "postgres_wrong_version".into(),
            message: "m".into(),
            port: None,
            found: Some("16".into())
        }
    );
}

#[test]
fn unknown_events_and_malformed_lines_are_ignored() {
    for line in [
        r#"{"event":"something_new"}"#,
        r#"{"event":7}"#,
        r#"{"no_event":true}"#,
        "[1,2]",
        "not json",
        "{",
        "",
    ] {
        assert_eq!(parse_event(line), None, "{line}");
    }
}

// --- the command line and the record ---

#[test]
fn the_command_line_and_the_home_are_exact() {
    let data = Path::new("/data/app");
    let home = home_of(data);
    assert_eq!(home, PathBuf::from("/data/app/server"));
    let bin = Path::new("/res/server");
    let spec = command_line(bin, &home);
    assert_eq!(spec.program, PathBuf::from("/res/server/wrapt"));
    let app = std::process::id().to_string();
    assert_eq!(
        spec.args,
        [
            "server",
            "run",
            "--no-docker",
            "--json",
            "--stop-with-parent",
            &app,
            "--home",
            "/data/app/server",
            "--bin-dir",
            "/res/server"
        ]
    );
    assert_eq!(
        spec.stderr_log,
        PathBuf::from("/data/app/server/logs/desktop-supervisor.log")
    );
}

#[test]
fn the_bin_dir_is_the_bundle_or_the_environment_override() {
    let res = Path::new("/Applications/Wrapt.app/Contents/Resources");
    assert_eq!(
        bin_dir(Some(res), None),
        Some(res.join("server")),
        "a bundle"
    );
    assert_eq!(
        bin_dir(Some(res), Some(std::ffi::OsStr::new("/src/target/debug"))),
        Some(PathBuf::from("/src/target/debug"))
    );
    assert_eq!(
        bin_dir(Some(res), Some(std::ffi::OsStr::new(""))),
        Some(res.join("server")),
        "an empty override is no override"
    );
    assert_eq!(bin_dir(None, None), None);
}

#[test]
fn the_server_is_available_only_with_a_binary_and_never_on_windows() {
    let (_dir, spec) = layout();
    assert_eq!(available(&spec), cfg!(unix));
    let missing = command_line(Path::new("/nowhere/server"), Path::new("/nowhere/home"));
    assert!(!available(&missing));
}

#[test]
fn the_record_round_trips_and_ignores_a_foreign_home() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(Record::load(dir.path()), None);
    let record = Record::new(dir.path(), 42);
    record.save(dir.path()).unwrap();
    assert_eq!(Record::load(dir.path()), Some(record.clone()));
    assert!(!record.home_exists());
    std::fs::create_dir_all(&record.home).unwrap();
    assert!(record.home_exists());
    // An older record without `entry_created` reads as false.
    std::fs::write(
        dir.path().join("localserver.json"),
        format!(r#"{{"home":"{}","created_at":1}}"#, record.home.display()),
    )
    .unwrap();
    assert!(!Record::load(dir.path()).unwrap().entry_created);
    // A record that names another directory is never trusted.
    std::fs::write(
        dir.path().join("localserver.json"),
        r#"{"home":"/Users/someone.example","created_at":1}"#,
    )
    .unwrap();
    assert_eq!(Record::load(dir.path()), None);
    Record::remove(dir.path()).unwrap();
    Record::remove(dir.path()).unwrap();
}

// --- the supervisor ---

#[tokio::test(start_paused = true)]
async fn starting_then_ready_and_the_progress_is_kept() {
    let spawner = FakeSpawner::default();
    let (_dir, server) = server(&spawner);
    spawner.push(script(
        &[
            r#"{"event":"starting","home":"/x"}"#,
            r#"{"event":"postgres_starting"}"#,
            r#"{"event":"backing_up"}"#,
        ],
        Then::Hang,
    ));
    assert_eq!(server.state(), State::Stopped);
    server.start();
    assert_eq!(server.state(), State::starting());
    until(|| {
        server.state()
            == State::Starting {
                progress: vec![
                    "starting".into(),
                    "postgres_starting".into(),
                    "backing_up".into(),
                ],
            }
    })
    .await;
    server.stop().await;

    spawner.push(script(&[r#"{"event":"starting"}"#, READY], Then::Hang));
    server.start();
    assert_eq!(
        server.settled().await,
        State::Ready {
            url: "http://127.0.0.1:7300".into()
        }
    );
    assert_eq!(server.state(), server.settled().await);
    server.stop().await;
    assert_eq!(server.state(), State::Stopped);
}

#[tokio::test(start_paused = true)]
async fn the_spawned_command_is_the_exact_command_line() {
    let spawner = FakeSpawner::default();
    let (dir, server) = server(&spawner);
    spawner.push(script(&[READY], Then::Hang));
    server.start();
    server.settled().await;
    let spec = lock(&spawner.0.spawned)[0].1.clone();
    assert_eq!(spec, command_line(dir.path(), &dir.path().join("home")));
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn an_unavailable_server_never_starts() {
    let spawner = FakeSpawner::default();
    let spec = command_line(Path::new("/nowhere/server"), Path::new("/nowhere/home"));
    let server = Server::new(spawner.clone(), spec);
    server.start();
    assert_eq!(server.state(), State::Stopped);
    assert_eq!(spawner.spawns(), 0);
    assert!(!server.available());
}

#[tokio::test(start_paused = true)]
async fn an_exit_before_ready_restarts_with_a_doubling_back_off() {
    let spawner = FakeSpawner::default();
    let (_dir, server) = server(&spawner);
    for _ in 0..4 {
        spawner.push(script(&[r#"{"event":"starting"}"#], Then::Exit(1)));
    }
    spawner.push(script(&[READY], Then::Hang));
    server.start();
    assert!(matches!(server.settled().await, State::Ready { .. }));
    let times: Vec<Instant> = lock(&spawner.0.spawned).iter().map(|(t, _)| *t).collect();
    assert_eq!(times.len(), 5);
    let gaps: Vec<Duration> = times.windows(2).map(|w| w[1] - w[0]).collect();
    assert_eq!(
        gaps,
        [1, 2, 4, 8].map(Duration::from_secs),
        "the delays double from one second"
    );
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_run_that_stayed_ready_for_a_minute_starts_the_back_off_over() {
    let spawner = FakeSpawner::default();
    let (_dir, server) = server(&spawner);
    for _ in 0..3 {
        spawner.push(script(&[], Then::Exit(1)));
    }
    spawner.push(script(
        &[READY],
        Then::ExitAfter(Duration::from_secs(90), 1),
    ));
    spawner.push(script(&[READY], Then::Hang));
    server.start();
    until(|| spawner.spawns() == 5).await;
    let times: Vec<Instant> = lock(&spawner.0.spawned).iter().map(|(t, _)| *t).collect();
    // Gaps: 1, 2, 4, then 90 s of running and a delay of 1 s again.
    assert_eq!((times[4] - times[3]).as_secs(), 91);
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn five_failures_in_ten_minutes_end_in_server_failed_and_try_again_resets() {
    let spawner = FakeSpawner::default();
    let (_dir, server) = server(&spawner);
    for _ in 0..5 {
        spawner.push(script(&[&failed_line("server_failed")], Then::Exit(1)));
    }
    server.start();
    let state = server.settled().await;
    assert_eq!(
        state,
        State::Failed {
            code: "server_failed".into(),
            message: "it failed".into(),
            port: None,
            found: None
        }
    );
    assert_eq!(spawner.spawns(), 5);
    // Nothing restarts by itself afterwards.
    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert_eq!(spawner.spawns(), 5);

    // "Try again" at once: a fresh count.
    spawner.push(script(&[READY], Then::Hang));
    server.retry();
    assert!(matches!(server.settled().await, State::Ready { .. }));
    assert_eq!(spawner.spawns(), 6);
    server.stop().await;

    // And the count really restarted: four more failures are not yet "failed".
    for _ in 0..4 {
        spawner.push(script(&[], Then::Exit(1)));
    }
    spawner.push(script(&[READY], Then::Hang));
    server.retry();
    assert!(matches!(server.settled().await, State::Ready { .. }));
    assert_eq!(spawner.spawns(), 11);
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn failures_spread_over_more_than_ten_minutes_never_add_up() {
    let spawner = FakeSpawner::default();
    let (_dir, server) = server(&spawner);
    for _ in 0..8 {
        spawner.push(script(
            &[READY],
            Then::ExitAfter(Duration::from_secs(180), 1),
        ));
    }
    spawner.push(script(&[READY], Then::Hang));
    server.start();
    until(|| spawner.spawns() == 9).await;
    assert!(matches!(server.state(), State::Ready { .. }));
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn an_exit_after_ready_restarts_too() {
    let spawner = FakeSpawner::default();
    let (_dir, server) = server(&spawner);
    spawner.push(script(&[READY], Then::Exit(1)));
    spawner.push(script(&[READY], Then::Hang));
    server.start();
    until(|| spawner.spawns() == 2).await;
    assert!(matches!(server.settled().await, State::Ready { .. }));
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_code_a_restart_cannot_fix_fails_at_once_with_no_restart() {
    for code in [
        "postgres_missing",
        "postgres_wrong_version",
        "port_in_use",
        "already_running",
        "backup_failed",
    ] {
        let spawner = FakeSpawner::default();
        let (_dir, server) = server(&spawner);
        let line = format!(
            r#"{{"event":"failed","code":"{code}","message":"m","port":7301,"found":"16"}}"#
        );
        spawner.push(script(&[&line], Then::Exit(1)));
        server.start();
        assert_eq!(
            server.settled().await,
            State::Failed {
                code: code.into(),
                message: "m".into(),
                port: Some(7301),
                found: Some("16".into())
            },
            "{code}"
        );
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(spawner.spawns(), 1, "{code} restarted");
    }
}

#[tokio::test(start_paused = true)]
async fn a_code_that_may_pass_is_retried() {
    for code in ["server_failed", "postgres_failed", "init_failed"] {
        let spawner = FakeSpawner::default();
        let (_dir, server) = server(&spawner);
        spawner.push(script(&[&failed_line(code)], Then::Exit(1)));
        spawner.push(script(&[READY], Then::Hang));
        server.start();
        assert!(
            matches!(server.settled().await, State::Ready { .. }),
            "{code}"
        );
        assert_eq!(spawner.spawns(), 2, "{code}");
        server.stop().await;
    }
}

#[tokio::test(start_paused = true)]
async fn stop_sends_sigterm_and_a_clean_exit_needs_no_kill() {
    let spawner = FakeSpawner::default();
    let (_dir, server) = server(&spawner);
    spawner.push(script(&[READY], Then::Hang));
    server.start();
    server.settled().await;
    let began = Instant::now();
    server.stop().await;
    assert_eq!(spawner.terms(), 1);
    assert_eq!(spawner.kills(), 0);
    assert!(began.elapsed() < Duration::from_secs(1));
    assert_eq!(server.state(), State::Stopped);
    // Nothing starts again afterwards.
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(spawner.spawns(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_child_that_ignores_sigterm_is_killed_after_forty_seconds() {
    let spawner = FakeSpawner::default();
    let (_dir, server) = server(&spawner);
    spawner.push(script(&[READY], Then::Stubborn));
    server.start();
    server.settled().await;
    let began = Instant::now();
    server.stop().await;
    assert_eq!(spawner.terms(), 1);
    assert_eq!(spawner.kills(), 1);
    let waited = began.elapsed();
    assert!(
        waited >= Duration::from_secs(40) && waited < Duration::from_secs(41),
        "{waited:?}"
    );
    assert_eq!(server.state(), State::Stopped);
}

/// Two quits at once (the tray's Quit is stopping the server when macOS ends the app): the second
/// stop returns only when the server has stopped, so the app never ends before it.
#[tokio::test(start_paused = true)]
async fn a_stop_while_another_is_under_way_waits_for_it() {
    let spawner = FakeSpawner::default();
    let (_dir, server) = server(&spawner);
    spawner.push(script(&[READY], Then::Stubborn));
    server.start();
    server.settled().await;
    let began = Instant::now();
    let first = {
        let server = server.clone();
        tokio::spawn(async move { server.stop().await })
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(spawner.terms(), 1);
    server.stop().await;
    let waited = began.elapsed();
    assert_eq!(
        spawner.kills(),
        1,
        "the second stop returned before the kill"
    );
    assert!(waited >= Duration::from_secs(40), "{waited:?}");
    assert_eq!(server.state(), State::Stopped);
    first.await.unwrap();
    assert_eq!(spawner.terms(), 1);
}

#[tokio::test(start_paused = true)]
async fn stop_during_a_back_off_ends_the_supervisor() {
    let spawner = FakeSpawner::default();
    let (_dir, server) = server(&spawner);
    spawner.push(script(&[], Then::Exit(1)));
    server.start();
    // The child exits at once and the supervisor sleeps its first second.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(spawner.spawns(), 1);
    server.stop().await;
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(spawner.spawns(), 1);
    assert_eq!(server.state(), State::Stopped);
}

#[tokio::test(start_paused = true)]
async fn a_ready_address_that_is_not_loopback_http_is_refused() {
    for url in [
        "https://127.0.0.1:7300",
        "http://work.example:7300",
        "http://192.0.2.7:7300",
        "http://127.0.0.1:7300/path",
        "ftp://127.0.0.1",
        "nonsense",
        "",
    ] {
        let spawner = FakeSpawner::default();
        let (_dir, server) = server(&spawner);
        let called = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&called);
        server.set_ready_hook(Box::new(move |_| {
            seen.store(true, Ordering::SeqCst);
            Ok(())
        }));
        let line = format!(r#"{{"event":"ready","url":"{url}","version":"1"}}"#);
        spawner.push(script(&[&line], Then::Hang));
        server.start();
        let state = server.settled().await;
        assert!(
            matches!(&state, State::Failed { code, .. } if code == "origin_refused"),
            "{url}: {state:?}"
        );
        assert!(!called.load(Ordering::SeqCst), "{url}: the entry hook ran");
        assert_eq!(spawner.terms(), 1, "{url}: the child kept running");
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(spawner.spawns(), 1, "{url}: restarted");
    }
}

#[tokio::test(start_paused = true)]
async fn the_ready_hook_can_refuse_an_origin() {
    let spawner = FakeSpawner::default();
    let (_dir, server) = server(&spawner);
    server.set_ready_hook(Box::new(|origin| {
        assert_eq!(origin.as_str(), "http://127.0.0.1:7300");
        Err("origin_changed")
    }));
    spawner.push(script(&[READY], Then::Hang));
    server.start();
    let state = server.settled().await;
    assert!(matches!(&state, State::Failed { code, .. } if code == "origin_changed"));
    assert_eq!(spawner.terms(), 1);
}

/// A quit while the hook of the first `ready` waits for the app's main thread (it updates the
/// tray's menu): the quit holds that thread until the server has stopped, so the stop must not
/// wait for the hook.
#[tokio::test(start_paused = true)]
async fn a_stop_does_not_wait_for_a_ready_hook_that_is_waiting() {
    let spawner = FakeSpawner::default();
    let (_dir, server) = server(&spawner);
    let entered = Arc::new(AtomicBool::new(false));
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    let (done, finished) = std::sync::mpsc::channel::<bool>();
    let in_hook = Arc::clone(&entered);
    server.set_ready_hook(Box::new(move |_| {
        in_hook.store(true, Ordering::SeqCst);
        // The main thread is busy for as long as the stop takes (real time: the paused clock
        // does not move while a blocking task runs).
        let let_go = released
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(3))
            .is_ok();
        let _ = done.send(let_go);
        Ok(())
    }));
    spawner.push(script(&[READY], Then::Hang));
    server.start();
    while !entered.load(Ordering::SeqCst) {
        tokio::task::yield_now().await;
    }
    server.stop().await;
    assert_eq!(spawner.terms(), 1);
    assert_eq!(server.state(), State::Stopped);
    // Only now does the main thread let the hook go on.
    release.send(()).unwrap();
    let let_go = finished
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert!(let_go, "the stop waited for the hook until it gave up");
}

// --- the real process ---

/// A spec that runs `/bin/sh -c <script>`, stderr in the temp dir.
#[cfg(unix)]
fn shell_spec(dir: &Path, script: &str) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".to_owned(), script.to_owned()],
        stderr_log: dir.join("stderr.log"),
    }
}

/// The process group of `pid`, from `ps`.
#[cfg(unix)]
fn group_of(pid: &str) -> Option<String> {
    let out = std::process::Command::new("ps")
        .args(["-o", "pgid=", "-p", pid])
        .output()
        .ok()?;
    let group = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!group.is_empty()).then_some(group)
}

/// The server runs in a process group of its own, so a signal to the app's group (macOS ending
/// the app's job) never stops it and its PostgreSQL at the same moment.
#[cfg(unix)]
#[tokio::test]
async fn the_server_runs_in_its_own_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = TokioSpawner
        .spawn(&shell_spec(dir.path(), "echo $$; exec sleep 30"))
        .unwrap();
    let Output::Line(pid) = child.next().await else {
        panic!("no pid line");
    };
    let own = group_of(&std::process::id().to_string()).unwrap();
    assert_eq!(group_of(&pid).as_deref(), Some(pid.as_str()));
    assert_ne!(group_of(&pid).unwrap(), own);
    child.kill();
    assert!(matches!(child.next().await, Output::Exited(_)));
}

/// The kill after the stop budget reaches the server's own children too (PostgreSQL and
/// `wrapt-server`), so none of them is left holding the home's lock, data or ports.
#[cfg(unix)]
#[tokio::test]
async fn the_kill_after_the_stop_budget_ends_the_servers_children_too() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = TokioSpawner
        .spawn(&shell_spec(
            dir.path(),
            "trap '' TERM; sleep 30 >/dev/null 2>&1 & echo $!; wait",
        ))
        .unwrap();
    let Output::Line(grandchild) = child.next().await else {
        panic!("no pid line");
    };
    assert!(group_of(&grandchild).is_some());
    child.terminate();
    child.kill();
    let exited = tokio::time::timeout(Duration::from_secs(5), child.next()).await;
    assert!(matches!(exited, Ok(Output::Exited(_))), "{exited:?}");
    let mut gone = false;
    for _ in 0..100 {
        if group_of(&grandchild).is_none() {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(gone, "the server's child {grandchild} outlived the kill");
}
