//! T4: `server run --no-docker` against fake `postgres`, `initdb`, `pg_ctl`, `pg_isready`,
//! `pg_dump`, `psql`, `npm` and `wrapt-server` scripts that log their arguments and environment.
//! No real PostgreSQL or server runs, the clock and the readiness probe are fakes, and every
//! wait is bounded by an iteration count.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;

use super::RunArgs;
use super::core::{
    Config, Host, Limits, RealHost, config_from, discover_pg, execute, inherited_path,
    release_version,
};
use crate::server::{ROLES_SQL, dotenv_entries, secret_values};
use crate::{Env, Io};

const FEATURE_NAMES: [&str; 4] = [
    "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY",
    "WRAPT__THREADS__SEAT_KEY",
    "WRAPT__FILES__MEDIA__GRANT_KEY",
    "WRAPT__IDENTITY__TICKETS__SIGNING_KEY",
];

fn script(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// The fake programs, the home and the bin directory of one test.
struct Fx {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
    bin: PathBuf,
    pg: PathBuf,
    log: PathBuf,
}

impl Fx {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let fx = Self {
            home: root.join("home"),
            bin: root.join("bin"),
            pg: root.join("pg17"),
            log: root.join("calls.log"),
            root,
            _tmp: tmp,
        };
        fx.pg_programs(&fx.pg, "17.2");
        fx.server_programs();
        fx
    }

    fn pg_programs(&self, dir: &Path, version: &str) {
        let (l, r) = (self.log.display(), self.root.display());
        script(
            &dir.join("postgres"),
            &format!(
                r#"if [ "$1" = "--version" ]; then echo "postgres (PostgreSQL) {version}"; exit 0; fi
echo "postgres $*" >> {l}
echo "postgres-env LC_ALL=${{LC_ALL-unset}}" >> {l}
D=""; prev=""
for a in "$@"; do [ "$prev" = "-D" ] && D="$a"; prev="$a"; done
echo $$ > "$D/postmaster.pid"
[ -e "$D/../run/stopping" ] && echo "stale-marker-at-postgres" >> {l}
trap 'echo postgres-term >> {l}; exit 0' INT TERM
touch {r}/pg_trapped
while :; do
  if [ -e {r}/die_postgres ] && [ -e {r}/ready ]; then exit 3; fi
  sleep 0.05
done"#
            ),
        );
        script(
            &dir.join("initdb"),
            &format!(
                r#"echo "initdb $*" >> {l}
D=""; PW=""; prev=""
for a in "$@"; do
  [ "$prev" = "-D" ] && D="$a"
  case "$a" in --pwfile=*) PW="${{a#--pwfile=}}";; esac
  prev="$a"
done
[ -n "$PW" ] && echo "initdb-pwfile $(ls -l "$PW" | cut -c1-10)" >> {l}
if [ -e {r}/initdb_fails ]; then echo "initdb exploded" >&2; exit 1; fi
mkdir -p "$D"; echo 17 > "$D/PG_VERSION""#
            ),
        );
        script(
            &dir.join("pg_ctl"),
            &format!(
                r#"echo "pg_ctl $*" >> {l}
if [ "$1" = stop ]; then
  D=""; prev=""
  for a in "$@"; do [ "$prev" = "-D" ] && D="$a"; prev="$a"; done
  kill -INT "$(head -1 "$D/postmaster.pid")"
fi"#
            ),
        );
        script(
            &dir.join("pg_isready"),
            &format!(
                r#"echo "pg_isready $*" >> {l}
[ -e {r}/pg_trapped ] || exit 2
[ -e {r}/pg_notready ] && exit 2
exit 0"#
            ),
        );
        script(
            &dir.join("pg_dump"),
            &format!(
                r#"echo "pg_dump $*" >> {l}
F=""; prev=""
for a in "$@"; do [ "$prev" = "-f" ] && F="$a"; prev="$a"; done
if [ -e {r}/dump_fails ]; then echo "pg_dump: could not connect with $PGPASSWORD" >&2; exit 1; fi
echo dump > "$F""#
            ),
        );
        script(
            &dir.join("psql"),
            &format!(
                r#"echo "psql $*" >> {l}
cat >> {r}/psql.stdin
echo "psql-env app=${{WRAPT_PG_APP_PASSWORD:+set}} mig=${{WRAPT_PG_MIGRATOR_PASSWORD:+set}} super=${{PGPASSWORD:+set}}" >> {l}"#
            ),
        );
    }

    fn server_programs(&self) {
        let (l, r) = (self.log.display(), self.root.display());
        script(
            &self.bin.join("wrapt-server"),
            &format!(
                r#"echo "wrapt-server $*" >> {l}
env | sort > {r}/server.env.dump
trap '[ -e run/stopping ] && echo marked-at-server-term >> {l}; echo server-term >> {l}; exit 0' TERM INT
if [ -e {r}/server_ignores_term ]; then trap '' TERM; fi
touch {r}/server_trapped
while :; do
  if [ -e {r}/die_server ] && [ -e {r}/ready ]; then exit 4; fi
  sleep 0.05
done"#
            ),
        );
        let tool = self.bin.join("toolchain");
        script(&tool.join("node/bin/node"), "exit 0");
        script(
            &tool.join("node/bin/npm"),
            &format!(
                r#"echo "npm $* cwd=$(pwd) path=$PATH" >> {l}
echo $$ > {r}/npm.pid
touch {r}/npm_started
if [ -e {r}/npm_hangs ]; then
  while :; do sleep 0.05; done
fi
if [ -e {r}/npm_fails ]; then echo "npm ERR! boom" >&2; touch {r}/npm_done; exit 1; fi
mkdir -p node_modules
touch {r}/npm_done"#
            ),
        );
        fs::create_dir_all(tool.join("agents")).unwrap();
        fs::write(tool.join("agents/package.json"), "{\"name\":\"agents\"}").unwrap();
        fs::write(tool.join("agents/package-lock.json"), "{\"lock\":1}").unwrap();
        fs::create_dir_all(self.bin.join("config")).unwrap();
        fs::create_dir_all(self.bin.join("dist")).unwrap();
    }

    fn mark(&self, name: &str) {
        fs::write(self.root.join(name), "").unwrap();
    }

    fn unmark(&self, name: &str) {
        let _ = fs::remove_file(self.root.join(name));
    }

    /// A new start of the same home: the fakes' "trapped" and "ready" markers are cleared.
    fn reset_run(&self) {
        for name in [
            "pg_trapped",
            "server_trapped",
            "ready",
            "npm_done",
            "npm_started",
        ] {
            self.unmark(name);
        }
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn position(&self, prefix: &str) -> Option<usize> {
        self.calls().iter().position(|l| l.starts_with(prefix))
    }

    fn last_position(&self, prefix: &str) -> Option<usize> {
        self.calls().iter().rposition(|l| l.starts_with(prefix))
    }

    fn count(&self, prefix: &str) -> usize {
        self.calls()
            .iter()
            .filter(|l| l.starts_with(prefix))
            .count()
    }

    fn config(&self) -> Config {
        Config {
            home: self.home.clone(),
            bin_dir: self.bin.clone(),
            pg_bin_dir: Some(self.pg.clone()),
            pg_bin_dir_env: None,
            fixed_pg_dirs: Vec::new(),
            path_var: "/usr/bin:/bin".to_owned(),
            inherit: vec![
                ("HOME".to_owned(), "/home/person.example".to_owned()),
                ("LANG".to_owned(), "C".to_owned()),
            ],
            json: true,
            version: "9.9.9".to_owned(),
            limits: Limits {
                pg_ready_attempts: 3000,
                pg_ready_interval: Duration::from_millis(1),
                server_ready_attempts: 3000,
                server_ready_interval: Duration::from_millis(1),
                stop_attempts: 3000,
                stop_interval: Duration::from_millis(1),
                poll_interval: Duration::from_millis(1),
                lock_wait_attempts: 40,
                lock_wait_interval: Duration::from_millis(1),
            },
        }
    }

    fn server_env_text(&self) -> String {
        fs::read_to_string(self.home.join("server.env")).unwrap()
    }

    fn ports(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.home.join("ports.json")).unwrap()).unwrap()
    }
}

/// Whether the tools step will run `npm ci` in this fixture's home.
fn expects_npm(fx: &Fx) -> bool {
    let agents = fx.bin.join("toolchain/agents/package-lock.json");
    let Ok(want) = fs::read(agents) else {
        return false;
    };
    let tools = fx.home.join("tools");
    !(fs::read(tools.join(".installed")).ok() == Some(want) && tools.join("node_modules").is_dir())
}

/// A fake clock, port prober and readiness probe. It stops the run once the server was ready.
struct TestHost {
    root: PathBuf,
    taken: Mutex<HashSet<u16>>,
    healthy: bool,
    stop_when_ready: bool,
    ready_seen: AtomicBool,
    /// The run stops only once this marker file has been there for a few polls (the tools step
    /// finished and its event was printed, or the fake npm has started).
    stop_marker: Option<&'static str>,
    marker_polls: AtomicU32,
    /// Another process's hold on the home's lock: let go of after this many sleeps.
    holder: Mutex<Option<(u32, fs::File)>>,
    /// The holder answers at its address while it holds the lock.
    holder_answers: AtomicBool,
    /// A stop is asked for from the start.
    stop_now: bool,
    /// How long a probe of the lock's holder takes (one that accepts but no longer answers).
    holder_probe: Duration,
    /// The probes of the lock's holder so far.
    holder_probes: AtomicU32,
}

impl TestHost {
    fn new(fx: &Fx) -> Self {
        Self {
            root: fx.root.clone(),
            taken: Mutex::default(),
            healthy: true,
            stop_when_ready: true,
            ready_seen: AtomicBool::new(false),
            stop_marker: expects_npm(fx).then_some("npm_done"),
            marker_polls: AtomicU32::new(0),
            holder: Mutex::new(None),
            holder_answers: AtomicBool::new(false),
            stop_now: false,
            holder_probe: Duration::ZERO,
            holder_probes: AtomicU32::new(0),
        }
    }

    /// Another process holds the home's lock (`stopping`: it marked itself stopping) and lets go
    /// of it after `sleeps` sleeps of the run (never with `u32::MAX`).
    fn held_by_another(&self, fx: &Fx, sleeps: u32, stopping: bool, answers: bool) {
        fs::create_dir_all(fx.home.join("run")).unwrap();
        let lock = fs::File::create(fx.home.join("run/run.lock")).unwrap();
        lock.lock().unwrap();
        // As a holder that took the lock: the mark is its own, or gone.
        if stopping {
            fs::write(fx.home.join("run/stopping"), "").unwrap();
        } else {
            let _ = fs::remove_file(fx.home.join("run/stopping"));
        }
        self.holder_answers.store(answers, Ordering::SeqCst);
        *self.holder.lock().unwrap() = Some((sleeps, lock));
    }

    fn take(&self, port: u64) {
        self.taken
            .lock()
            .unwrap()
            .insert(u16::try_from(port).unwrap());
    }
}

impl Host for TestHost {
    fn port_free(&self, port: u16) -> bool {
        !self.taken.lock().unwrap().contains(&port)
    }

    async fn health_ready(&self, _port: u16) -> bool {
        if self.holder.lock().unwrap().is_some() {
            self.holder_probes.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.holder_probe).await;
        }
        if self.holder_answers.load(Ordering::SeqCst) {
            return true;
        }
        if !self.healthy || !self.root.join("server_trapped").exists() {
            return false;
        }
        fs::write(self.root.join("ready"), "").unwrap();
        self.ready_seen.store(true, Ordering::SeqCst);
        true
    }

    async fn sleep(&self, _duration: Duration) {
        {
            let mut holder = self.holder.lock().unwrap();
            if let Some((left, _)) = holder.as_mut() {
                if *left == 0 {
                    *holder = None;
                    self.holder_answers.store(false, Ordering::SeqCst);
                } else if *left != u32::MAX {
                    *left -= 1;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    fn stop_requested(&self) -> bool {
        if self.stop_now {
            return true;
        }
        if !self.stop_when_ready || !self.ready_seen.load(Ordering::SeqCst) {
            return false;
        }
        match self.stop_marker {
            None => true,
            Some(marker) => {
                self.root.join(marker).exists()
                    && self.marker_polls.fetch_add(1, Ordering::SeqCst) >= 3
            }
        }
    }

    fn now(&self) -> jiff::Timestamp {
        "2026-12-03T10:00:00Z".parse().unwrap()
    }
}

struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
}

impl Outcome {
    fn events(&self) -> Vec<Value> {
        self.stdout
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line)
                    .unwrap_or_else(|e| panic!("not JSON: {line}: {e}"))
            })
            .collect()
    }

    fn names(&self) -> Vec<String> {
        self.events()
            .iter()
            .map(|e| e["event"].as_str().unwrap().to_owned())
            .collect()
    }

    fn event(&self, name: &str) -> Value {
        self.events()
            .into_iter()
            .find(|e| e["event"] == name)
            .unwrap_or_else(|| panic!("no `{name}` event in {}", self.stdout))
    }

    fn failed_code(&self) -> String {
        self.event("failed")["code"].as_str().unwrap().to_owned()
    }
}

async fn run_with(host: &TestHost, cfg: &Config) -> Outcome {
    let (mut io, captured) = Io::capture();
    let code = execute(host, cfg, &mut io).await;
    Outcome {
        code,
        stdout: captured.stdout(),
        stderr: captured.stderr(),
    }
}

async fn start(fx: &Fx) -> Outcome {
    run_with(&TestHost::new(fx), &fx.config()).await
}

fn parse_env_dump(fx: &Fx) -> BTreeMap<String, String> {
    let text = fs::read_to_string(fx.root.join("server.env.dump")).unwrap();
    text.lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(k, _)| {
            !k.is_empty()
                && k.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                && !matches!(*k, "PWD" | "SHLVL" | "_" | "OLDPWD")
        })
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

// --- discovery -------------------------------------------------------------------------------

#[tokio::test]
async fn postgres_is_found_in_the_documented_order_and_must_be_major_17() {
    let fx = Fx::new();
    let (explicit, from_env, fixed, on_path) = (
        fx.root.join("a"),
        fx.root.join("b"),
        fx.root.join("c"),
        fx.root.join("d"),
    );
    for dir in [&explicit, &from_env, &fixed, &on_path] {
        fx.pg_programs(dir, "17.1");
    }
    let mut cfg = fx.config();
    cfg.pg_bin_dir = Some(explicit.clone());
    cfg.pg_bin_dir_env = Some(from_env.clone());
    cfg.fixed_pg_dirs = vec![fixed.clone()];
    cfg.path_var = format!("{}:/usr/bin", on_path.display());
    assert_eq!(discover_pg(&cfg).await.unwrap(), explicit);
    cfg.pg_bin_dir = None;
    assert_eq!(discover_pg(&cfg).await.unwrap(), from_env);
    cfg.pg_bin_dir_env = None;
    assert_eq!(discover_pg(&cfg).await.unwrap(), fixed);
    cfg.fixed_pg_dirs.clear();
    assert_eq!(discover_pg(&cfg).await.unwrap(), on_path);

    // A candidate with a missing sibling program does not count.
    fs::remove_file(on_path.join("pg_dump")).unwrap();
    let missing = discover_pg(&cfg).await.unwrap_err();
    assert_eq!(missing.code, "postgres_missing");
    assert!(
        missing.message.contains(&on_path.display().to_string()),
        "{}",
        missing.message
    );
}

#[tokio::test]
async fn postgres_16_is_a_wrong_version_and_nothing_is_missing() {
    let fx = Fx::new();
    let sixteen = fx.root.join("pg16");
    fx.pg_programs(&sixteen, "16.4");
    let mut cfg = fx.config();
    cfg.pg_bin_dir = Some(sixteen.clone());
    let wrong = discover_pg(&cfg).await.unwrap_err();
    assert_eq!(wrong.code, "postgres_wrong_version");
    assert!(wrong.message.contains("16"), "{}", wrong.message);

    let mut cfg = fx.config();
    cfg.pg_bin_dir = Some(fx.root.join("nowhere"));
    cfg.fixed_pg_dirs = vec![fx.root.join("brew")];
    cfg.path_var = String::new();
    let missing = discover_pg(&cfg).await.unwrap_err();
    assert_eq!(missing.code, "postgres_missing");
    for place in [fx.root.join("nowhere"), fx.root.join("brew")] {
        assert!(
            missing.message.contains(&place.display().to_string()),
            "{}",
            missing.message
        );
    }
}

#[tokio::test]
async fn a_run_with_no_postgres_fails_with_postgres_missing() {
    let fx = Fx::new();
    let mut cfg = fx.config();
    cfg.pg_bin_dir = Some(fx.root.join("nowhere"));
    let out = run_with(&TestHost::new(&fx), &cfg).await;
    assert_eq!(out.code, 1);
    assert_eq!(out.failed_code(), "postgres_missing");
    assert_eq!(fx.count("postgres"), 0);
}

// --- first start, secrets, ports ---------------------------------------------------------------

#[tokio::test]
async fn the_first_start_runs_initdb_once_applies_the_roles_and_removes_the_password_file() {
    let fx = Fx::new();
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(fx.count("initdb "), 1);
    let initdb = fx
        .calls()
        .into_iter()
        .find(|l| l.starts_with("initdb "))
        .unwrap();
    for part in [
        "--auth=scram-sha-256",
        "--username=postgres",
        "-E UTF8",
        "--locale=C",
        "--pwfile=",
    ] {
        assert!(initdb.contains(part), "{initdb}");
    }
    assert!(fx.calls().contains(&"initdb-pwfile -rw-------".to_owned()));
    let pwfile = initdb
        .split("--pwfile=")
        .nth(1)
        .unwrap()
        .split(' ')
        .next()
        .unwrap();
    assert!(
        !Path::new(pwfile).exists(),
        "the password file stays: {pwfile}"
    );
    assert!(fs::read_dir(fx.home.join("run")).unwrap().all(|e| {
        let name = e.unwrap().file_name().to_string_lossy().into_owned();
        name == "run.lock" || !name.contains("pw")
    }));
    let sql = fs::read_to_string(fx.root.join("psql.stdin")).unwrap();
    assert!(sql.contains(ROLES_SQL), "the role SQL was not fed to psql");
    assert!(
        fx.calls()
            .contains(&"psql-env app=set mig=set super=set".to_owned())
    );

    let mode = |p: &str| fs::metadata(fx.home.join(p)).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode("pg"), 0o700);
    assert_eq!(mode("run"), 0o700);
    assert_eq!(mode("server.env"), 0o600);
    for dir in ["files", "plugins", "runner", "backups", "logs"] {
        assert!(fx.home.join(dir).is_dir(), "{dir}");
    }
    // A second start does not initialise again.
    fx.reset_run();
    let again = start(&fx).await;
    assert_eq!(again.code, 0, "{}\n{}", again.stdout, again.stderr);
    assert_eq!(fx.count("initdb "), 1);
}

#[tokio::test]
async fn server_env_holds_every_key_and_a_second_start_keeps_every_value() {
    let fx = Fx::new();
    start(&fx).await;
    let first = fx.server_env_text();
    let keys: Vec<String> = dotenv_entries(&first).into_iter().map(|(k, _)| k).collect();
    for name in FEATURE_NAMES.into_iter().chain([
        "WRAPT__PRIVACY__PEPPER",
        "WRAPT__IDENTITY__PROVIDER_SECRET_KEY",
        "WRAPT_PG_PASSWORD",
        "WRAPT_PG_APP_PASSWORD",
        "WRAPT_PG_MIGRATOR_PASSWORD",
    ]) {
        assert!(
            keys.iter().any(|k| k == name),
            "{name} is not in server.env:\n{keys:?}"
        );
    }
    assert!(dotenv_entries(&first).iter().all(|(_, v)| !v.is_empty()));
    fx.reset_run();
    start(&fx).await;
    assert_eq!(fx.server_env_text(), first);

    // A value that is there is never overwritten; a missing one is added.
    let edited = first.replace(
        "WRAPT__THREADS__SEAT_KEY=",
        "WRAPT__THREADS__SEAT_KEY=keepme-",
    );
    fs::write(fx.home.join("server.env"), &edited).unwrap();
    fx.reset_run();
    start(&fx).await;
    assert_eq!(fx.server_env_text(), edited);
}

#[tokio::test]
async fn ports_are_chosen_once_and_a_taken_persisted_port_is_never_moved() {
    let fx = Fx::new();
    start(&fx).await;
    let ports = fx.ports();
    let mut seen = HashSet::new();
    for name in ["app", "blob", "sandbox", "hooks", "postgres"] {
        let port = ports[name].as_u64().unwrap();
        assert!((7300..=7399).contains(&port), "{name} {port}");
        assert!(seen.insert(port), "{name} repeats a port");
    }
    assert_eq!(ports["app"], 7300);
    let before = fs::read(fx.home.join("ports.json")).unwrap();

    // The app port is taken at the next start.
    fx.reset_run();
    let host = TestHost::new(&fx);
    host.take(ports["app"].as_u64().unwrap());
    let calls = fx.calls().len();
    let out = run_with(&host, &fx.config()).await;
    assert_eq!(out.code, 1);
    assert_eq!(out.failed_code(), "port_in_use");
    assert!(
        out.event("failed")["message"]
            .as_str()
            .unwrap()
            .contains("7300")
    );
    // The desktop pages name the taken port from its own field.
    assert_eq!(out.event("failed")["port"], 7300);
    assert_eq!(fs::read(fx.home.join("ports.json")).unwrap(), before);
    assert_eq!(
        fx.calls().len(),
        calls,
        "something started: {:?}",
        fx.calls()
    );

    // The first start moves past a taken port in the range.
    let other = Fx::new();
    let host = TestHost::new(&other);
    host.take(7300);
    let out = run_with(&host, &other.config()).await;
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_eq!(other.ports()["app"], 7301);
}

/// LC1: the console gateway's two ports join `ports.json`: a file from before them keeps its
/// five ports and gets the pair; a taken console port moves (nothing outside one run depends on
/// it) and is written back, while the five never move.
#[tokio::test]
async fn the_console_ports_are_added_to_an_old_file_and_move_when_taken() {
    let fx = Fx::new();
    start(&fx).await;
    let first = fx.ports();
    let mut seen = HashSet::new();
    for name in [
        "app", "blob", "sandbox", "hooks", "postgres", "console", "tunnel",
    ] {
        let port = first[name].as_u64().unwrap();
        assert!((7300..=7399).contains(&port), "{name} {port}");
        assert!(seen.insert(port), "{name} repeats a port");
    }

    // A file written before LC1: the five, no pair.
    let mut old = first.clone();
    old.as_object_mut().unwrap().remove("console");
    old.as_object_mut().unwrap().remove("tunnel");
    fs::write(fx.home.join("ports.json"), old.to_string()).unwrap();
    fx.reset_run();
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}", out.stdout);
    let upgraded = fx.ports();
    for name in ["app", "blob", "sandbox", "hooks", "postgres"] {
        assert_eq!(upgraded[name], first[name], "{name}");
    }
    assert!(upgraded["console"].is_u64() && upgraded["tunnel"].is_u64());

    // The console port is taken at the next start: it moves, the start succeeds.
    fx.reset_run();
    let host = TestHost::new(&fx);
    let taken = upgraded["console"].as_u64().unwrap();
    host.take(taken);
    let out = run_with(&host, &fx.config()).await;
    assert_eq!(out.code, 0, "{}", out.stdout);
    let moved = fx.ports();
    assert_ne!(moved["console"].as_u64().unwrap(), taken);
    assert_eq!(moved["tunnel"], upgraded["tunnel"]);
    for name in ["app", "blob", "sandbox", "hooks", "postgres"] {
        assert_eq!(moved[name], first[name], "{name}");
    }
}

#[tokio::test]
async fn a_lock_that_stays_held_is_waited_for_then_already_running() {
    let fx = Fx::new();
    let host = TestHost::new(&fx);
    host.held_by_another(&fx, u32::MAX, false, false);
    let out = run_with(&host, &fx.config()).await;
    assert_eq!(out.code, 1);
    assert_eq!(
        out.names(),
        ["starting", "waiting", "failed"],
        "{}",
        out.stdout
    );
    assert_eq!(out.failed_code(), "already_running");
    let message = out.event("failed")["message"].as_str().unwrap().to_owned();
    assert!(message.contains("did not stop within"), "{message}");
    assert!(fx.calls().is_empty(), "{:?}", fx.calls());
    drop(host);
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(!out.names().contains(&"waiting".to_owned()));
}

/// A holder that accepts connections but no longer answers makes each probe take its whole
/// timeout: the probes count toward the wait, which keeps to its budget.
#[tokio::test]
async fn slow_probes_of_the_holder_count_toward_the_wait() {
    let fx = Fx::new();
    start(&fx).await;
    fx.reset_run();
    let mut host = TestHost::new(&fx);
    // The budget is 40 pauses of 1 ms; a probe every 8 pauses.
    host.holder_probe = Duration::from_millis(25);
    host.held_by_another(&fx, u32::MAX, false, false);
    let out = run_with(&host, &fx.config()).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert_eq!(out.failed_code(), "already_running");
    let probes = host.holder_probes.load(Ordering::SeqCst);
    assert_eq!(probes, 2, "the wait went on past its budget");
}

/// The desktop app was quit and opened again at once: the server it started is still stopping
/// (it marked itself so) and holds the lock. The new start waits for it, then starts.
#[tokio::test]
async fn a_lock_held_by_a_wrapt_that_is_stopping_is_waited_for_then_taken() {
    let fx = Fx::new();
    start(&fx).await;
    fx.reset_run();
    let host = TestHost::new(&fx);
    // It still answers at its address while it stops: the mark wins.
    host.held_by_another(&fx, 10, true, true);
    let out = run_with(&host, &fx.config()).await;
    assert_eq!(out.code, 0, "{}", out.stdout);
    let names = out.names();
    assert_eq!(
        &names[..3],
        ["starting", "waiting", "postgres_starting"],
        "{names:?}"
    );
    assert!(!names.contains(&"failed".to_owned()), "{names:?}");
    // The previous holder's mark was removed once the lock was taken.
    assert_eq!(fx.count("stale-marker-at-postgres"), 0, "{:?}", fx.calls());
}

/// A holder that does not answer and has not said it stops (one from before the mark, killed
/// with its database) is waited for too.
#[tokio::test]
async fn a_lock_held_by_a_wrapt_that_does_not_answer_is_waited_for() {
    let fx = Fx::new();
    let host = TestHost::new(&fx);
    host.held_by_another(&fx, 10, false, false);
    let out = run_with(&host, &fx.config()).await;
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_eq!(&out.names()[..2], ["starting", "waiting"]);
}

/// Someone runs `wrapt server run` on the same home in a terminal: it answers and is not
/// stopping, so there is nothing to wait for.
#[tokio::test]
async fn a_lock_held_by_a_wrapt_that_answers_is_already_running_at_once() {
    let fx = Fx::new();
    start(&fx).await;
    fx.reset_run();
    let calls = fx.calls().len();
    let app = fx.ports()["app"].as_u64().unwrap();
    let host = TestHost::new(&fx);
    host.held_by_another(&fx, u32::MAX, false, true);
    let out = run_with(&host, &fx.config()).await;
    assert_eq!(out.code, 1);
    assert_eq!(out.names(), ["starting", "failed"], "{}", out.stdout);
    assert_eq!(out.failed_code(), "already_running");
    let message = out.event("failed")["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains(&format!("http://127.0.0.1:{app}")),
        "{message}"
    );
    assert_eq!(fx.calls().len(), calls, "{:?}", fx.calls());
}

#[tokio::test]
async fn a_stop_while_waiting_for_the_lock_ends_cleanly() {
    let fx = Fx::new();
    let mut host = TestHost::new(&fx);
    host.stop_now = true;
    host.held_by_another(&fx, u32::MAX, true, false);
    let out = run_with(&host, &fx.config()).await;
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_eq!(out.names(), ["starting", "stopping", "stopped"]);
    assert!(fx.calls().is_empty(), "{:?}", fx.calls());
    // Not this run's mark to remove: the holder still stops.
    assert!(fx.home.join("run/stopping").exists());
}

/// A run marks itself stopping before it stops the server, so a start that comes meanwhile
/// waits; the next run that takes the lock removes the mark before anything starts.
#[tokio::test]
async fn a_run_marks_itself_stopping_before_the_server_stops_and_the_next_run_clears_it() {
    let fx = Fx::new();
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_eq!(fx.count("marked-at-server-term"), 1, "{:?}", fx.calls());
    assert!(fx.home.join("run/stopping").exists());
    fx.reset_run();
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_eq!(fx.count("stale-marker-at-postgres"), 0, "{:?}", fx.calls());
    assert_eq!(fx.count("marked-at-server-term"), 2, "{:?}", fx.calls());
}

#[tokio::test]
async fn a_failing_initdb_is_init_failed_and_the_next_start_tries_again() {
    let fx = Fx::new();
    fx.mark("initdb_fails");
    let out = start(&fx).await;
    assert_eq!(out.code, 1);
    assert_eq!(out.failed_code(), "init_failed");
    assert_eq!(fx.count("postgres "), 0);
    assert!(
        out.event("failed")["message"]
            .as_str()
            .unwrap()
            .contains("initdb exploded")
    );
    fx.unmark("initdb_fails");
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_eq!(fx.count("initdb "), 2);
}

// --- the postgres and server commands ---------------------------------------------------------

#[tokio::test]
async fn postgres_listens_on_loopback_over_tcp_with_no_unix_socket() {
    let fx = Fx::new();
    start(&fx).await;
    let line = fx
        .calls()
        .into_iter()
        .find(|l| l.starts_with("postgres "))
        .unwrap();
    let port = fx.ports()["postgres"].as_u64().unwrap();
    assert_eq!(
        line,
        format!(
            "postgres -D {pg} -c listen_addresses=127.0.0.1 -p {port} -c unix_socket_directories= \
             -c max_connections=300",
            pg = fx.home.join("pg").display(),
        )
    );
    assert!(!line.contains(" -k "));
    // `postgres` is spawned in the background and the first probe runs at once, so that probe can
    // log before the fake `postgres` does. The probe that succeeds needs `pg_trapped`, which the
    // fake writes after its log line: readiness is confirmed after the start.
    assert!(fx.last_position("pg_isready").unwrap() > fx.position("postgres ").unwrap());
}

/// An app opened from the Finder, Launchpad or the Dock has no `LANG`, and Homebrew's Postgres
/// on macOS then stops at once ("postmaster became multithreaded during startup").
#[tokio::test]
async fn postgres_starts_with_the_c_locale_whatever_the_environment_has() {
    let fx = Fx::new();
    start(&fx).await;
    let env: Vec<String> = fx
        .calls()
        .into_iter()
        .filter(|l| l.starts_with("postgres-env "))
        .collect();
    assert_eq!(env, ["postgres-env LC_ALL=C"]);
}

/// Somebody who wants a server that contacts nobody says so before it starts for the first time.
#[test]
fn the_server_is_told_not_to_look_for_plugin_updates() {
    let given = |name: &str| match name {
        "WRAPT_PLUGINS_CHECK_UPDATES" => Some("false".to_owned()),
        "WRAPT__DB__URL" => Some("postgres://somebody.example".to_owned()),
        "LANG" => Some(String::new()),
        _ => None,
    };
    let inherited = super::core::inherited(given);
    assert_eq!(
        inherited,
        [("WRAPT_PLUGINS_CHECK_UPDATES".to_owned(), "false".to_owned())]
    );
}

#[tokio::test]
async fn the_server_gets_exactly_the_listed_environment_on_loopback() {
    let fx = Fx::new();
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(
        fx.calls()
            .contains(&"wrapt-server serve --with-worker".to_owned())
    );
    let env = parse_env_dump(&fx);
    let ports = fx.ports();
    let (app, blob) = (
        ports["app"].as_u64().unwrap(),
        ports["blob"].as_u64().unwrap(),
    );
    let sandbox = ports["sandbox"].as_u64().unwrap();
    let hooks = ports["hooks"].as_u64().unwrap();
    let pg = ports["postgres"].as_u64().unwrap();

    let mut expected: HashSet<&str> = [
        "PATH",
        "HOME",
        "LANG",
        "WRAPT_ENV",
        "WRAPT_CONFIG_DIR",
        "WRAPT__DB__URL",
        "WRAPT__MIGRATOR__URL",
        "WRAPT__IDENTITY__PUBLIC_ORIGIN",
        "WRAPT__HTTP__APP_ORIGIN",
        "WRAPT__IDENTITY__LOCAL_ACCESS__PUBLISHED_BIND",
        "WRAPT__SERVER__LISTEN",
        "WRAPT__SERVER__SANDBOX_LISTEN",
        "WRAPT__SERVER__HOOKS_LISTEN",
        "WRAPT__WEB__DIR",
        "WRAPT__FILES__BACKEND",
        "WRAPT__FILES__BUCKET_PREFIX",
        "WRAPT__FILES__LOCAL__DIR",
        "WRAPT__FILES__LOCAL__BLOB_LISTEN",
        "WRAPT__FILES__LOCAL__BLOB_ORIGIN",
        "WRAPT_PLUGINS_STORE_DIR",
        "WRAPT__RUNNERS__MANAGED__ROOT",
        "WRAPT__RUNNERS__MANAGED__TOOLCHAIN_DIR",
        "WRAPT__RUNNERS__MANAGED__EXTRA_PATH",
        "WRAPT__RUNNERS__MANAGED__CONSOLE_LISTEN",
        "WRAPT__RUNNERS__MANAGED__TUNNEL_LISTEN",
        "WRAPT_WP_BIN",
        "WRAPT__PRIVACY__PEPPER",
        "WRAPT__IDENTITY__PROVIDER_SECRET_KEY",
        "WRAPT__RELOCATION__SEAL_KEY",
        "WRAPT__RELOCATION__PG_BIN_DIR",
        "WRAPT__RELOCATION__DATABASE_DIR",
    ]
    .into_iter()
    .collect();
    expected.extend(FEATURE_NAMES);
    let got: HashSet<&str> = env.keys().map(String::as_str).collect();
    assert_eq!(got, expected);

    let origin = format!("http://127.0.0.1:{app}");
    let value = |k: &str| env[k].clone();
    assert_eq!(value("WRAPT_ENV"), "selfhost");
    assert_eq!(value("WRAPT__IDENTITY__PUBLIC_ORIGIN"), origin);
    assert_eq!(value("WRAPT__HTTP__APP_ORIGIN"), origin);
    assert_eq!(
        value("WRAPT__IDENTITY__LOCAL_ACCESS__PUBLISHED_BIND"),
        "127.0.0.1"
    );
    assert_eq!(value("WRAPT__SERVER__LISTEN"), format!("127.0.0.1:{app}"));
    assert_eq!(
        value("WRAPT__SERVER__SANDBOX_LISTEN"),
        format!("127.0.0.1:{sandbox}")
    );
    assert_eq!(
        value("WRAPT__SERVER__HOOKS_LISTEN"),
        format!("127.0.0.1:{hooks}")
    );
    assert_eq!(
        value("WRAPT__FILES__LOCAL__BLOB_LISTEN"),
        format!("127.0.0.1:{blob}")
    );
    assert_eq!(
        value("WRAPT__FILES__LOCAL__BLOB_ORIGIN"),
        format!("http://127.0.0.1:{blob}")
    );
    // LC1: the console gateway beside the managed local runner, on two more loopback ports.
    assert_eq!(
        value("WRAPT__RUNNERS__MANAGED__CONSOLE_LISTEN"),
        format!("127.0.0.1:{}", ports["console"].as_u64().unwrap())
    );
    assert_eq!(
        value("WRAPT__RUNNERS__MANAGED__TUNNEL_LISTEN"),
        format!("127.0.0.1:{}", ports["tunnel"].as_u64().unwrap())
    );
    assert_eq!(value("WRAPT__FILES__BACKEND"), "local");
    // `selfhost.toml` has no bucket prefix, so without it the server refuses its configuration.
    // The Compose server's value: a move from this computer to it compares the two.
    assert_eq!(value("WRAPT__FILES__BUCKET_PREFIX"), "workplace");
    assert_eq!(
        value("WRAPT__FILES__LOCAL__DIR"),
        fx.home.join("files").display().to_string()
    );
    assert_eq!(
        value("WRAPT_PLUGINS_STORE_DIR"),
        fx.home.join("plugins").display().to_string()
    );
    assert_eq!(
        value("WRAPT_CONFIG_DIR"),
        fx.bin.join("config").display().to_string()
    );
    assert_eq!(
        value("WRAPT__WEB__DIR"),
        fx.bin.join("dist").display().to_string()
    );
    assert_eq!(value("HOME"), "/home/person.example");
    // A move runs this computer's `pg_dump`, not the Linux path `selfhost.toml` names.
    assert_eq!(
        value("WRAPT__RELOCATION__PG_BIN_DIR"),
        fx.pg.display().to_string()
    );
    // It also counts what the database needs.
    assert_eq!(
        value("WRAPT__RELOCATION__DATABASE_DIR"),
        fx.home.join("pg").display().to_string()
    );

    // Both database URLs reach the private cluster over loopback as the two application logins.
    let entries: BTreeMap<String, String> =
        dotenv_entries(&fx.server_env_text()).into_iter().collect();
    let db = value("WRAPT__DB__URL");
    assert_eq!(
        db,
        format!(
            "postgres://harness_app:{}@127.0.0.1:{pg}/workplace",
            entries["WRAPT_PG_APP_PASSWORD"]
        )
    );
    assert_eq!(
        value("WRAPT__MIGRATOR__URL"),
        format!(
            "postgres://harness_migrator:{}@127.0.0.1:{pg}/workplace",
            entries["WRAPT_PG_MIGRATOR_PASSWORD"]
        )
    );
    // The superuser password never reaches the server.
    assert!(
        !env.values()
            .any(|v| v.contains(&entries["WRAPT_PG_PASSWORD"]))
    );

    // The managed runner (OV2) and the agent prerequisites.
    let tool = fx.bin.join("toolchain");
    assert_eq!(
        value("WRAPT__RUNNERS__MANAGED__ROOT"),
        fx.home.join("runner").display().to_string()
    );
    assert_eq!(
        value("WRAPT__RUNNERS__MANAGED__TOOLCHAIN_DIR"),
        tool.display().to_string()
    );
    let extra = format!(
        "{}:{}:{}",
        tool.join("node/bin").display(),
        fx.home.join("tools/node_modules/.bin").display(),
        fx.bin.display()
    );
    assert_eq!(value("WRAPT__RUNNERS__MANAGED__EXTRA_PATH"), extra);
    assert_eq!(
        value("PATH"),
        format!(
            "{extra}:{}",
            inherited_path("/usr/bin:/bin", cfg!(target_os = "macos"))
        )
    );
    assert_eq!(
        value("WRAPT_WP_BIN"),
        fx.bin.join("wrapt").display().to_string()
    );
}

// --- events, readiness, backup ------------------------------------------------------------------

#[tokio::test]
async fn a_start_prints_its_events_in_order_and_writes_the_version() {
    let fx = Fx::new();
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(
        out.names(),
        [
            "starting",
            "postgres_starting",
            "postgres_ready",
            "migrating",
            "ready",
            "tools_installing",
            "tools_ready",
            "stopping",
            "stopped"
        ]
    );
    let ready = out.event("ready");
    assert_eq!(ready["url"], "http://127.0.0.1:7300");
    assert_eq!(ready["version"], "9.9.9");
    assert_eq!(
        fs::read_to_string(fx.home.join("version")).unwrap().trim(),
        "9.9.9"
    );
    assert_eq!(
        fx.count("pg_dump"),
        0,
        "a first start has nothing to back up"
    );
}

#[tokio::test]
async fn a_server_that_never_gets_ready_is_not_ready_and_everything_stops() {
    let fx = Fx::new();
    let mut host = TestHost::new(&fx);
    host.healthy = false;
    let mut cfg = fx.config();
    cfg.limits.server_ready_attempts = 5;
    let out = run_with(&host, &cfg).await;
    assert_eq!(out.code, 1);
    assert_eq!(out.failed_code(), "not_ready");
    assert!(!out.names().contains(&"ready".to_owned()));
    assert!(!fx.home.join("version").exists());
    assert!(fx.position("pg_ctl stop").is_some());
}

#[tokio::test]
async fn postgres_that_never_gets_ready_is_not_ready() {
    let fx = Fx::new();
    fx.mark("pg_notready");
    let mut cfg = fx.config();
    cfg.limits.pg_ready_attempts = 5;
    let out = run_with(&TestHost::new(&fx), &cfg).await;
    assert_eq!(out.code, 1);
    assert_eq!(out.failed_code(), "not_ready");
    assert_eq!(fx.count("wrapt-server"), 0);
    assert!(fx.position("pg_ctl stop").is_some());
}

#[tokio::test]
async fn a_version_change_dumps_the_database_before_the_server_starts() {
    let fx = Fx::new();
    start(&fx).await;
    fs::write(fx.home.join("version"), "9.0.0\n").unwrap();
    fx.reset_run();
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let dump = fx.position("pg_dump").expect("no pg_dump");
    let server = fx
        .calls()
        .iter()
        .rposition(|l| l.starts_with("wrapt-server"))
        .unwrap();
    assert!(dump < server);
    let line = &fx.calls()[dump];
    assert!(
        line.contains("-Fc") && line.contains(" -U postgres"),
        "{line}"
    );
    let backups: Vec<String> = fs::read_dir(fx.home.join("backups"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert!(
        backups[0].contains("9.0.0") && backups[0].ends_with(".dump"),
        "{backups:?}"
    );
    assert_eq!(
        fs::read_to_string(fx.home.join("version")).unwrap().trim(),
        "9.9.9"
    );

    // The same version dumps nothing.
    fx.reset_run();
    let before = fx.count("pg_dump");
    start(&fx).await;
    assert_eq!(fx.count("pg_dump"), before);
}

#[tokio::test]
async fn backing_up_is_announced_only_when_a_dump_runs_and_after_postgres_starts() {
    let fx = Fx::new();
    let first = start(&fx).await;
    assert!(!first.names().contains(&"backing_up".to_owned()));

    fs::write(fx.home.join("version"), "9.0.0\n").unwrap();
    fx.reset_run();
    let out = start(&fx).await;
    let names = out.names();
    let at = |n: &str| names.iter().position(|x| x == n).unwrap();
    assert!(at("postgres_starting") < at("postgres_ready"), "{names:?}");
    assert!(at("postgres_ready") < at("backing_up"), "{names:?}");
    assert!(at("backing_up") < at("migrating"), "{names:?}");

    // The same version runs no dump and prints no `backing_up`.
    fx.reset_run();
    let again = start(&fx).await;
    assert!(!again.names().contains(&"backing_up".to_owned()));
}

#[tokio::test]
async fn a_wrong_postgres_version_reports_the_major_it_found() {
    let fx = Fx::new();
    let sixteen = fx.root.join("pg16");
    fx.pg_programs(&sixteen, "16.4");
    let mut cfg = fx.config();
    cfg.pg_bin_dir = Some(sixteen);
    cfg.fixed_pg_dirs = vec![];
    cfg.path_var = String::new();
    let host = TestHost::new(&fx);
    let out = run_with(&host, &cfg).await;
    assert_eq!(out.failed_code(), "postgres_wrong_version");
    assert_eq!(out.event("failed")["found"], "16");
    assert!(out.event("failed").get("port").is_none());
    // A missing PostgreSQL carries neither field.
    let mut cfg = fx.config();
    cfg.pg_bin_dir = Some(fx.root.join("nowhere"));
    cfg.fixed_pg_dirs = vec![];
    cfg.path_var = String::new();
    let out = run_with(&host, &cfg).await;
    assert_eq!(out.failed_code(), "postgres_missing");
    assert!(out.event("failed").get("found").is_none());
}

#[tokio::test]
async fn a_failing_dump_is_backup_failed_and_the_server_does_not_start() {
    let fx = Fx::new();
    start(&fx).await;
    fs::write(fx.home.join("version"), "9.0.0\n").unwrap();
    fx.reset_run();
    fx.mark("dump_fails");
    let servers = fx.count("wrapt-server");
    let out = start(&fx).await;
    assert_eq!(out.code, 1);
    assert_eq!(out.failed_code(), "backup_failed");
    assert_eq!(fx.count("wrapt-server"), servers, "the server started");
    assert_eq!(
        fs::read_to_string(fx.home.join("version")).unwrap().trim(),
        "9.0.0"
    );
    assert!(fx.position("pg_ctl stop").is_some());
    assert!(
        fs::read_dir(fx.home.join("backups"))
            .unwrap()
            .next()
            .is_none(),
        "a partial dump stays"
    );
    // The dump's own complaint carried the superuser password: it must not be printed.
    let password = dotenv_entries(&fx.server_env_text())
        .into_iter()
        .find(|(k, _)| k == "WRAPT_PG_PASSWORD")
        .unwrap()
        .1;
    assert!(!out.stdout.contains(&password) && !out.stderr.contains(&password));
}

// --- stopping -----------------------------------------------------------------------------------

#[tokio::test]
async fn a_stop_signal_stops_the_server_first_then_postgres_and_exits_zero() {
    let fx = Fx::new();
    let out = start(&fx).await;
    assert_eq!(out.code, 0);
    let names = out.names();
    assert_eq!(&names[names.len() - 2..], ["stopping", "stopped"]);
    let server = fx
        .position("server-term")
        .expect("the server was not terminated");
    let ctl = fx.position("pg_ctl stop").expect("no pg_ctl stop");
    let pg = fx.position("postgres-term").expect("postgres did not stop");
    assert!(server < ctl && ctl < pg, "{:?}", fx.calls());
    assert!(fx.calls()[ctl].contains("-m fast"));
}

#[tokio::test]
async fn a_server_that_ignores_sigterm_is_killed_after_the_wait() {
    let fx = Fx::new();
    fx.mark("server_ignores_term");
    let mut cfg = fx.config();
    cfg.limits.stop_attempts = 4;
    let out = run_with(&TestHost::new(&fx), &cfg).await;
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(fx.position("server-term").is_none());
    assert!(fx.position("pg_ctl stop").is_some());
    assert_eq!(out.names().last().unwrap(), "stopped");
}

#[tokio::test]
async fn a_server_that_exits_on_its_own_stops_postgres_and_fails() {
    let fx = Fx::new();
    fx.mark("die_server");
    let mut host = TestHost::new(&fx);
    host.stop_when_ready = false;
    let out = run_with(&host, &fx.config()).await;
    assert_eq!(out.code, 1);
    assert_eq!(out.failed_code(), "server_failed");
    assert!(fx.position("pg_ctl stop").is_some());
    assert!(fx.position("postgres-term").is_some());
    assert_eq!(out.names().last().unwrap(), "failed");
}

#[tokio::test]
async fn postgres_that_exits_on_its_own_stops_the_server_and_fails() {
    let fx = Fx::new();
    fx.mark("die_postgres");
    let mut host = TestHost::new(&fx);
    host.stop_when_ready = false;
    let out = run_with(&host, &fx.config()).await;
    assert_eq!(out.code, 1);
    assert_eq!(out.failed_code(), "postgres_failed");
    assert!(fx.position("server-term").is_some());
    assert_eq!(out.names().last().unwrap(), "failed");
}

// --- output -------------------------------------------------------------------------------------

#[tokio::test]
async fn no_output_line_carries_a_generated_secret() {
    let fx = Fx::new();
    let mut outputs = vec![start(&fx).await];
    // Failures print the most: a failing dump, initdb and npm.
    fs::write(fx.home.join("version"), "9.0.0\n").unwrap();
    fx.reset_run();
    fx.mark("dump_fails");
    outputs.push(start(&fx).await);
    fx.unmark("dump_fails");
    fx.mark("npm_fails");
    fs::remove_file(fx.home.join("tools/package-lock.json")).ok();
    fx.reset_run();
    outputs.push(start(&fx).await);

    let text = fx.server_env_text();
    let mut secrets = secret_values(&text);
    secrets.extend(dotenv_entries(&text).into_iter().map(|(_, v)| v));
    secrets.retain(|s| s.len() >= 8);
    assert!(secrets.len() >= 9, "{}", secrets.len());
    for out in &outputs {
        for line in out.stdout.lines() {
            serde_json::from_str::<Value>(line).unwrap();
        }
        for secret in &secrets {
            assert!(
                !out.stdout.contains(secret.as_str()),
                "a secret is in stdout"
            );
            assert!(
                !out.stderr.contains(secret.as_str()),
                "a secret is in stderr"
            );
        }
    }
}

#[tokio::test]
async fn text_mode_prints_lines_that_are_not_json() {
    let fx = Fx::new();
    let mut cfg = fx.config();
    cfg.json = false;
    let out = run_with(&TestHost::new(&fx), &cfg).await;
    assert_eq!(out.code, 0);
    assert!(
        out.stdout.contains("http://127.0.0.1:7300"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout
            .lines()
            .all(|l| serde_json::from_str::<Value>(l).is_err())
    );
}

// --- agent CLIs ---------------------------------------------------------------------

#[tokio::test]
async fn an_empty_tools_directory_gets_the_pinned_agent_cli_install() {
    let fx = Fx::new();
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let tools = fx.home.join("tools");
    let npm = fx
        .calls()
        .into_iter()
        .find(|l| l.starts_with("npm "))
        .expect("npm ci did not run");
    assert!(npm.starts_with("npm ci"), "{npm}");
    assert!(npm.contains(&format!("cwd={}", tools.display())), "{npm}");
    assert!(
        npm.contains(&fx.bin.join("toolchain/node/bin").display().to_string()),
        "node is not on its PATH: {npm}"
    );
    assert_eq!(
        fs::read_to_string(tools.join("package-lock.json")).unwrap(),
        "{\"lock\":1}"
    );
    assert_eq!(
        fs::read_to_string(tools.join("package.json")).unwrap(),
        "{\"name\":\"agents\"}"
    );
    let names = out.names();
    assert!(
        names.iter().position(|n| n == "tools_installing")
            < names.iter().position(|n| n == "tools_ready")
    );
}

#[tokio::test]
async fn a_matching_install_runs_nothing() {
    let fx = Fx::new();
    start(&fx).await;
    assert_eq!(fx.count("npm "), 1);
    fx.reset_run();
    let out = start(&fx).await;
    assert_eq!(fx.count("npm "), 1, "npm ci ran again");
    assert!(!out.names().iter().any(|n| n.starts_with("tools_")));

    // A changed pinned lockfile installs again.
    fs::write(
        fx.bin.join("toolchain/agents/package-lock.json"),
        "{\"lock\":2}",
    )
    .unwrap();
    fx.reset_run();
    start(&fx).await;
    assert_eq!(fx.count("npm "), 2);
}

#[tokio::test]
async fn a_failing_npm_is_tools_failed_the_server_still_starts_and_the_next_start_retries() {
    let fx = Fx::new();
    fx.mark("npm_fails");
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let names = out.names();
    assert!(names.contains(&"tools_failed".to_owned()), "{names:?}");
    assert!(!names.contains(&"tools_ready".to_owned()));
    assert!(names.contains(&"ready".to_owned()));
    assert!(
        out.event("tools_failed")["message"]
            .as_str()
            .unwrap()
            .contains("boom")
    );
    assert_eq!(fx.count("wrapt-server"), 1);

    fx.unmark("npm_fails");
    fx.reset_run();
    let out = start(&fx).await;
    assert!(
        out.names().contains(&"tools_ready".to_owned()),
        "{:?}",
        out.names()
    );
    assert_eq!(fx.count("npm "), 2);
}

#[tokio::test]
async fn a_toolchain_without_agents_skips_the_step_silently() {
    let fx = Fx::new();
    fs::remove_dir_all(fx.bin.join("toolchain/agents")).unwrap();
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(fx.count("npm "), 0);
    assert!(!out.names().iter().any(|n| n.starts_with("tools_")));
    assert!(out.names().contains(&"ready".to_owned()));
}

// --- the command and the real host ----------------------------------------------------------------

#[tokio::test]
async fn without_no_docker_the_command_points_at_server_up() {
    let args = super::RunArgs {
        no_docker: false,
        home: None,
        bin_dir: None,
        pg_bin_dir: None,
        json: false,
        stop_with_parent: None,
    };
    let (mut io, captured) = Io::capture();
    let code = super::run(&args, &Env::empty(), &mut io).await;
    assert_eq!(code, 2);
    assert!(
        captured.stderr().contains("wrapt server up"),
        "{}",
        captured.stderr()
    );
    assert!(captured.stdout().is_empty());
}

/// `--stop-with-parent`: the run stops (in order, as for SIGTERM) once the program that started
/// it is gone, which makes this process the child of another.
#[test]
fn the_real_host_stops_when_its_parent_is_gone() {
    let parent = std::os::unix::process::parent_id();
    assert!(!RealHost::new(Some(parent)).stop_requested());
    assert!(RealHost::new(Some(parent.wrapping_add(1))).stop_requested());
    assert!(!RealHost::new(None).stop_requested());
}

/// The app that started the command ended before the command began to watch it (launchd or
/// init is its parent already): the command stops at once, and starts nothing.
#[tokio::test]
async fn a_run_whose_parent_is_gone_before_it_starts_stops_at_once() {
    let fx = Fx::new();
    let args = RunArgs {
        no_docker: true,
        home: Some(fx.home.clone()),
        bin_dir: Some(fx.bin.clone()),
        pg_bin_dir: Some(fx.pg.clone()),
        json: true,
        stop_with_parent: Some(std::os::unix::process::parent_id().wrapping_add(1)),
    };
    let env = Env::from_vars([("HOME", "/home/person.example")]);
    let (mut io, captured) = Io::capture();
    let code = tokio::time::timeout(Duration::from_secs(30), super::run(&args, &env, &mut io))
        .await
        .expect("the run did not stop");
    let out = Outcome {
        code,
        stdout: captured.stdout(),
        stderr: captured.stderr(),
    };
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(
        out.names(),
        ["starting", "stopping", "stopped"],
        "{}",
        out.stdout
    );
    assert!(fx.calls().is_empty(), "{:?}", fx.calls());
}

#[test]
fn the_real_host_reports_a_bound_port_as_taken() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let host = RealHost::default();
    assert!(!host.port_free(port));
    drop(listener);
    assert!(host.port_free(port));
}

// --- no Unix socket, no password in argv ---------------------------------------------------------

#[tokio::test]
async fn every_client_connects_over_loopback_tcp_and_no_argv_carries_a_password() {
    let fx = Fx::new();
    start(&fx).await;
    fs::write(fx.home.join("version"), "9.0.0\n").unwrap();
    fx.reset_run();
    start(&fx).await;
    let port = fx.ports()["postgres"].as_u64().unwrap();
    let calls = fx.calls();
    for program in ["pg_isready", "psql ", "pg_dump"] {
        let lines: Vec<&String> = calls.iter().filter(|l| l.starts_with(program)).collect();
        assert!(!lines.is_empty(), "{program} never ran");
        for line in lines {
            assert!(line.contains(&format!("-h 127.0.0.1 -p {port}")), "{line}");
            assert!(
                !line.contains(&fx.home.join("run").display().to_string()),
                "{line}"
            );
        }
    }
    let text = fx.server_env_text();
    let mut secrets = secret_values(&text);
    secrets.extend(dotenv_entries(&text).into_iter().map(|(_, v)| v));
    secrets.retain(|s| s.len() >= 8);
    assert!(secrets.len() >= 9);
    for line in &calls {
        for secret in &secrets {
            assert!(
                !line.contains(secret.as_str()),
                "a password is in argv: {line}"
            );
        }
    }
}

// --- the tools step runs beside the supervisor, after ready ---------------------------------------

#[tokio::test]
async fn a_hanging_npm_does_not_delay_ready_and_is_killed_on_stop() {
    let fx = Fx::new();
    fx.mark("npm_hangs");
    let mut host = TestHost::new(&fx);
    host.stop_marker = Some("npm_started");
    let out = run_with(&host, &fx.config()).await;
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let names = out.names();
    let at = |n: &str| names.iter().position(|x| x == n);
    assert!(at("ready") < at("tools_installing"), "{names:?}");
    assert!(
        at("tools_ready").is_none() && at("tools_failed").is_none(),
        "{names:?}"
    );
    assert_eq!(names.last().unwrap(), "stopped");
    // The npm child is gone (checked a bounded number of times: it is reaped in the background).
    let pid = fs::read_to_string(fx.root.join("npm.pid"))
        .unwrap()
        .trim()
        .to_owned();
    let mut gone = false;
    for _ in 0..200 {
        let alive = std::process::Command::new("kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        if !alive {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(gone, "npm {pid} still runs");
}

#[tokio::test]
async fn a_child_that_exits_during_the_tools_step_still_stops_everything() {
    let fx = Fx::new();
    fx.mark("npm_hangs");
    fx.mark("die_server");
    let mut host = TestHost::new(&fx);
    host.stop_when_ready = false;
    let out = run_with(&host, &fx.config()).await;
    assert_eq!(out.code, 1);
    assert_eq!(out.failed_code(), "server_failed");
    assert!(fx.position("pg_ctl stop").is_some());
    assert_eq!(out.names().last().unwrap(), "failed");
}

// --- the release version -------------------------------------------------------------------------

fn stamp(fx: &Fx, version: &str) {
    fs::write(
        fx.bin.join("config/default.toml"),
        format!("[other]\nversion = \"nope\"\n\n[release]\nversion = \"{version}\"\nmin_client_version = \"0\"\n"),
    )
    .unwrap();
}

/// What `server run` builds from its arguments, with the fixture's quick limits.
fn stamped_config(fx: &Fx) -> Config {
    let args = RunArgs {
        no_docker: true,
        home: Some(fx.home.clone()),
        bin_dir: Some(fx.bin.clone()),
        pg_bin_dir: Some(fx.pg.clone()),
        json: true,
        stop_with_parent: None,
    };
    let env = Env::from_vars([("HOME", "/home/person.example")]);
    let mut cfg = config_from(&args, &env).unwrap();
    cfg.limits = fx.config().limits;
    cfg.fixed_pg_dirs = Vec::new();
    cfg
}

#[test]
fn the_release_version_is_the_stamped_config_value_else_the_program_version() {
    let fx = Fx::new();
    assert_eq!(release_version(&fx.bin), crate::VERSION);
    stamp(&fx, "");
    assert_eq!(release_version(&fx.bin), crate::VERSION);
    stamp(&fx, "1.2.3");
    assert_eq!(release_version(&fx.bin), "1.2.3");
}

#[tokio::test]
async fn a_new_stamped_release_dumps_the_database_though_the_program_version_is_unchanged() {
    let fx = Fx::new();
    stamp(&fx, "1.2.0");
    let out = run_with(&TestHost::new(&fx), &stamped_config(&fx)).await;
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(
        fs::read_to_string(fx.home.join("version")).unwrap().trim(),
        "1.2.0"
    );
    assert_eq!(fx.count("pg_dump"), 0);

    stamp(&fx, "1.3.0");
    fx.reset_run();
    let out = run_with(&TestHost::new(&fx), &stamped_config(&fx)).await;
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(fx.count("pg_dump"), 1, "the upgrade was not backed up");
    assert_eq!(
        fs::read_to_string(fx.home.join("version")).unwrap().trim(),
        "1.3.0"
    );
}

// --- the install marker -------------------------------------------------------------------------

#[tokio::test]
async fn an_interrupted_install_is_run_again_and_a_completed_one_is_skipped() {
    let fx = Fx::new();
    // What an interrupted `npm ci` leaves: the wanted lockfile and a `node_modules`, no marker.
    let tools = fx.home.join("tools");
    fs::create_dir_all(tools.join("node_modules")).unwrap();
    fs::write(tools.join("package-lock.json"), "{\"lock\":1}").unwrap();
    let out = start(&fx).await;
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(fx.count("npm "), 1, "the interrupted install was skipped");
    assert_eq!(
        fs::read_to_string(tools.join(".installed")).unwrap(),
        "{\"lock\":1}"
    );

    // Completed: nothing runs.
    fx.reset_run();
    start(&fx).await;
    assert_eq!(fx.count("npm "), 1, "a completed install ran again");

    // A new lockfile whose install fails leaves no marker, so the next start installs again.
    fs::write(
        fx.bin.join("toolchain/agents/package-lock.json"),
        "{\"lock\":2}",
    )
    .unwrap();
    fx.mark("npm_fails");
    fx.reset_run();
    start(&fx).await;
    assert!(!tools.join(".installed").exists());
    fx.unmark("npm_fails");
    fx.reset_run();
    start(&fx).await;
    assert_eq!(fx.count("npm "), 3);
    assert_eq!(
        fs::read_to_string(tools.join(".installed")).unwrap(),
        "{\"lock\":2}"
    );
}

// --- the server's PATH --------------------------------------------------------------------------

#[test]
fn on_macos_the_homebrew_directories_follow_the_inherited_path_without_duplicates() {
    // An app started from Finder gets launchd's PATH.
    let gui = "/usr/bin:/bin:/usr/sbin:/sbin";
    assert_eq!(
        inherited_path(gui, true),
        format!("{gui}:/opt/homebrew/bin:/usr/local/bin")
    );
    // The person's own order wins, and a directory already there is not added again.
    assert_eq!(
        inherited_path("/usr/local/bin:/usr/bin", true),
        "/usr/local/bin:/usr/bin:/opt/homebrew/bin"
    );
    let both = "/opt/homebrew/bin:/usr/bin:/usr/local/bin";
    assert_eq!(inherited_path(both, true), both);
    assert_eq!(inherited_path("", true), "/opt/homebrew/bin:/usr/local/bin");
    // Elsewhere the inherited value is untouched.
    assert_eq!(inherited_path(gui, false), gui);
}
