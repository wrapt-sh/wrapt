//! OV1 A3: the environment check `GET /api/v1/admin/instance/environment` through the assembled
//! app, with a fake executor and a fake file system behind the host facts. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;
use support::integrations::{Api, session};
use support::{MAYA, TOM, config, grant_platform_roles, http_app, load_fixture_people};
use wrapt_app::host_facts::{Executor, HostFacts, HostFs, ProcessExecutor, Run};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::time::Clock;
use wrapt_testkit::{TestDb, manual_clock};

const ENVIRONMENT: &str = "/api/v1/admin/instance/environment";

// ------------------------------------------------------------------------------------ fakes

/// Answers by `program args`, and records every call.
#[derive(Default)]
struct FakeExec {
    answers: Mutex<BTreeMap<String, Run>>,
    calls: Mutex<Vec<String>>,
}

impl FakeExec {
    fn answer(&self, line: &str, run: Run) -> &Self {
        self.answers.lock().unwrap().insert(line.to_owned(), run);
        self
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn count(&self, line: &str) -> usize {
        self.calls().iter().filter(|c| *c == line).count()
    }
}

#[async_trait]
impl Executor for FakeExec {
    async fn run(&self, program: &str, args: &[&str]) -> Run {
        let line = std::iter::once(program)
            .chain(args.iter().copied())
            .collect::<Vec<_>>()
            .join(" ");
        self.calls.lock().unwrap().push(line.clone());
        self.answers
            .lock()
            .unwrap()
            .get(&line)
            .cloned()
            .unwrap_or(Run::Unavailable)
    }
}

/// A file system of paths to texts, variables and an operating system.
struct FakeFs {
    os: &'static str,
    files: BTreeMap<&'static str, &'static str>,
    present: BTreeSet<&'static str>,
    vars: BTreeMap<&'static str, &'static str>,
}

impl FakeFs {
    fn linux() -> Self {
        Self {
            os: "linux",
            files: BTreeMap::from([
                ("/proc/1/cgroup", "0::/init.scope\n"),
                (
                    "/proc/self/mountinfo",
                    "26 1 8:1 / / rw - ext4 /dev/sda1 rw\n",
                ),
            ]),
            present: BTreeSet::new(),
            vars: BTreeMap::new(),
        }
    }
}

impl HostFs for FakeFs {
    fn os(&self) -> String {
        self.os.to_owned()
    }
    fn arch(&self) -> String {
        "x86_64".to_owned()
    }
    fn exists(&self, path: &str) -> bool {
        self.present.contains(path)
    }
    fn read_to_string(&self, path: &str) -> io::Result<String> {
        self.files
            .get(path)
            .map(|t| (*t).to_owned())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file"))
    }
    fn env_var(&self, name: &str) -> Option<String> {
        self.vars.get(name).map(|v| (*v).to_owned())
    }
}

fn done(text: &str) -> Run {
    Run::Done(text.to_owned())
}

const TOOLS: [&str; 8] = [
    "git", "tmux", "node", "claude", "codex", "opencode", "limactl", "docker",
];

/// The fixed probe of a tool: tmux only knows `-V`, the others `--version`.
fn probe_line(tool: &str) -> String {
    if tool == "tmux" {
        "tmux -V".to_owned()
    } else {
        format!("{tool} --version")
    }
}

/// The app with `facts` behind the environment check: Maya (admin) and Tom (member) signed in.
async fn api_with(facts: HostFacts) -> Api {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let config = config(&test, &[]);
    let clock = manual_clock();
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let app = Box::pin(build_with(
        config,
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(dyn_clock),
            host_facts: Some(Arc::new(facts)),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    let t = support::TestApp { test, app, clock };
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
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
    let app = http_app(&t);
    let spec = support::spec::Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let maya = session(&t, &app, MAYA).await;
    let tom = session(&t, &app, TOM).await;
    Api {
        t,
        app,
        spec,
        maya,
        tom,
    }
}

fn facts(exec: &Arc<FakeExec>, fs: FakeFs) -> HostFacts {
    HostFacts::new(exec.clone(), Arc::new(fs))
}

async fn get(api: &Api, headers: &[(&str, &str)]) -> Value {
    let (status, body, _) = api
        .call_with(Some(&api.maya), "GET", ENVIRONMENT, None, headers)
        .await;
    assert_eq!(status, 200, "{body}");
    body
}

// ----------------------------------------------------------------------------- who may ask

#[tokio::test]
async fn a_member_and_a_guest_get_404_and_nothing_is_probed_and_an_admin_gets_the_answer() {
    let exec = Arc::new(FakeExec::default());
    exec.answer("git --version", done("git version 2.50.1\n"));
    exec.answer("id -u", done("501\n"));
    let api = api_with(facts(&exec, FakeFs::linux())).await;

    let (status, _, _) = api.call(Some(&api.tom), "GET", ENVIRONMENT, None).await;
    assert_eq!(status, 404, "a member");
    sqlx::query("UPDATE identity.\"user\" SET role = 'guest' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(api.t.test.admin())
        .await
        .unwrap();
    api.t.app.platform.identity.evict_cached_user(TOM);
    let (status, _, _) = api.call(Some(&api.tom), "GET", ENVIRONMENT, None).await;
    assert_eq!(status, 404, "a guest");
    let (status, _, _) = api.call(None, "GET", ENVIRONMENT, None).await;
    assert_eq!(status, 401, "nobody");
    assert!(exec.calls().is_empty(), "nothing ran: {:?}", exec.calls());

    let body = api
        .check(Some(&api.maya), "GET", ENVIRONMENT, ENVIRONMENT, None, 200)
        .await;
    assert_eq!(body["os"], "linux");
    assert_eq!(body["arch"], "x86_64");
    assert_eq!(body["tools"]["git"]["found"], true);
    assert_eq!(body["tools"]["git"]["version"], "git version 2.50.1");
    assert_eq!(body["tools"]["tmux"]["found"], false);
    assert!(body["tools"]["tmux"]["version"].is_null());
    assert_eq!(body["docker_daemon"]["reachable"], false);
    assert_eq!(body["in_container"], false);
    assert_eq!(body["as_root"], false);
    assert_eq!(body["sandbox_listener"], "none");
    // The development configuration names a console gateway.
    assert_eq!(body["console"], "available");
    // The test app runs no `serve`, so no supervisor is bound: the managed runner is absent.
    assert!(body["local_runner"].is_null());
    assert!(body["runners"].is_array());
    for flag in [
        "seat_store",
        "vault",
        "host_runner_file_enabled",
        "origin_loopback",
        "public_origin_loopback",
    ] {
        assert!(body[flag].is_boolean(), "{flag}: {body}");
    }
}

#[tokio::test]
async fn members_is_a_count_of_the_active_people() {
    let api = api_with(facts(&Arc::new(FakeExec::default()), FakeFs::linux())).await;
    assert_eq!(get(&api, &[]).await["members"], 2, "Maya and Tom");
    sqlx::query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(api.t.test.admin())
        .await
        .unwrap();
    api.t.app.platform.identity.evict_cached_user(TOM);
    assert_eq!(get(&api, &[]).await["members"], 1, "a suspended person");
}

#[tokio::test]
async fn members_counts_humans_only_and_an_unreadable_count_is_an_error_not_zero() {
    let api = api_with(facts(&Arc::new(FakeExec::default()), FakeFs::linux())).await;
    // A service account is a non-human credential holder in its own table; the system user is
    // flagged `is_system`: neither is a member.
    sqlx::query(
        "INSERT INTO identity.service_account (id, name, scopes, created_at, created_by) \
         VALUES ($1, 'ci-bot', ARRAY['tasks.read'], now(), '{}'::jsonb)",
    )
    .bind(uuid::Uuid::now_v7())
    .execute(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(get(&api, &[]).await["members"], 2, "Maya and Tom only");

    // Identity cannot be read: the check answers an error, never `members: 0`.
    sqlx::query("ALTER TABLE identity.\"user\" RENAME TO user_gone")
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let (status, body, _) = api
        .call_with(Some(&api.maya), "GET", ENVIRONMENT, None, &[])
        .await;
    assert!(status >= 500, "{status} {body}");
    assert!(body.get("members").is_none(), "{body}");
}

// ------------------------------------------------------------------------------ the cache

#[tokio::test]
async fn two_calls_within_thirty_seconds_probe_each_tool_once_and_the_origin_is_read_per_request() {
    let exec = Arc::new(FakeExec::default());
    let api = api_with(facts(&exec, FakeFs::linux())).await;

    let first = get(&api, &[("origin", "http://localhost:5173")]).await;
    assert_eq!(first["origin_loopback"], true);
    let second = get(&api, &[("origin", "https://wrapt.example")]).await;
    assert_eq!(second["origin_loopback"], false);
    // No `Origin`: the `Host` header decides.
    let third = get(&api, &[("host", "[::1]:8080")]).await;
    assert_eq!(third["origin_loopback"], true);
    let fourth = get(&api, &[("origin", "http://127.0.0.1:8080")]).await;
    assert_eq!(fourth["origin_loopback"], true);

    let calls = exec.calls();
    for tool in TOOLS {
        let line = probe_line(tool);
        assert_eq!(
            calls.iter().filter(|c| **c == line).count(),
            1,
            "{line}: {calls:?}"
        );
    }
}

#[tokio::test]
async fn each_tool_is_probed_with_its_own_argument_and_tmux_is_found_by_dash_capital_v() {
    let exec = Arc::new(FakeExec::default());
    exec.answer("tmux -V", done("tmux 3.5a\n"));
    let host = facts(&exec, FakeFs::linux());
    let tools = host.tools().await.tools;
    assert!(tools.tmux.found, "{:?}", exec.calls());
    assert_eq!(tools.tmux.version.as_deref(), Some("tmux 3.5a"));
    let calls = exec.calls();
    for tool in TOOLS {
        assert!(calls.contains(&probe_line(tool)), "{tool}: {calls:?}");
    }
    assert!(!calls.contains(&"tmux --version".to_owned()), "{calls:?}");
}

#[tokio::test]
async fn a_snapshot_older_than_the_cache_time_is_probed_again() {
    let exec = Arc::new(FakeExec::default());
    let facts = HostFacts::with_ttl(exec.clone(), Arc::new(FakeFs::linux()), Duration::ZERO);
    facts.tools().await;
    facts.tools().await;
    assert_eq!(exec.count("git --version"), 2);
}

// ------------------------------------------------------------------------------- the tools

#[tokio::test]
async fn a_version_keeps_its_first_line_cut_to_64_characters() {
    let exec = Arc::new(FakeExec::default());
    let long = "v".repeat(200);
    exec.answer(
        "node --version",
        done(&format!("\n  {long}\nsecond line\n")),
    );
    exec.answer("git --version", done("git version 2.50.1\nextra"));
    let tools = facts(&exec, FakeFs::linux()).tools().await.tools;
    assert_eq!(tools.node.version.unwrap().chars().count(), 64);
    assert_eq!(tools.git.version.as_deref(), Some("git version 2.50.1"));
    assert!(!tools.claude.found);
}

#[tokio::test]
async fn docker_is_asked_for_its_daemon_and_the_threads_vm_label_only_when_the_client_exists() {
    let exec = Arc::new(FakeExec::default());
    let host = facts(&exec, FakeFs::linux());
    let none = host.tools().await;
    assert!(!none.tools.docker.found);
    assert!(!none.docker_daemon.reachable);
    assert_eq!(exec.count("docker info --format {{json .Labels}}"), 0);

    let exec = Arc::new(FakeExec::default());
    exec.answer("docker --version", done("Docker version 27.0.1"));
    let client_only = facts(&exec, FakeFs::linux()).tools().await;
    assert!(client_only.tools.docker.found);
    assert!(!client_only.docker_daemon.reachable, "the daemon is down");
    assert_eq!(exec.count("docker info --format {{json .Labels}}"), 0);

    let exec = Arc::new(FakeExec::default());
    exec.answer("docker --version", done("Docker version 27.0.1"));
    exec.answer(
        "docker version --format {{.Server.Version}}",
        done("27.0.1\n"),
    );
    exec.answer(
        "docker info --format {{json .Labels}}",
        done(r#"["harness.threads-vm=true","other=1"]"#),
    );
    let vm = facts(&exec, FakeFs::linux()).tools().await.docker_daemon;
    assert!(vm.reachable && vm.threads_vm);

    exec.answer("docker info --format {{json .Labels}}", done("null"));
    let desktop = facts(&exec, FakeFs::linux()).tools().await.docker_daemon;
    assert!(desktop.reachable && !desktop.threads_vm);
}

// ------------------------------------------------------------- the real executor's limits

#[tokio::test]
async fn a_program_that_is_not_there_is_unavailable() {
    let run = ProcessExecutor::new()
        .run("wrapt-no-such-tool-xyz", &["--version"])
        .await;
    assert_eq!(run, Run::Unavailable);
}

#[tokio::test]
async fn a_hang_is_cut_at_the_timeout() {
    let executor = ProcessExecutor::with_timeout(Duration::from_millis(300));
    let started = Instant::now();
    let run = executor.run("sleep", &["30"]).await;
    assert_eq!(run, Run::Unavailable);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "cut at the timeout, took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn output_over_4_kib_is_truncated() {
    let run = ProcessExecutor::new()
        .run("head", &["-c", "100000", "/dev/zero"])
        .await;
    let Run::Done(text) = run else {
        panic!("head did not run: {run:?}")
    };
    assert_eq!(text.len(), 4096);
}

#[tokio::test]
async fn a_failing_program_and_a_clean_one_are_told_apart_and_the_environment_is_cleared() {
    let executor = ProcessExecutor::new();
    assert_eq!(executor.run("false", &[]).await, Run::Unavailable);
    assert_eq!(executor.run("true", &[]).await, Run::Done(String::new()));
    // Only PATH and HOME survive (plus what the `env` program's own shell-less start adds).
    let Run::Done(env) = executor.run("env", &[]).await else {
        panic!("env did not run")
    };
    let names: BTreeSet<&str> = env
        .lines()
        .filter_map(|l| l.split_once('=').map(|(n, _)| n))
        .collect();
    assert!(
        names.is_subset(&BTreeSet::from([
            "PATH", "HOME", "PWD", "SHLVL", "_", "OLDPWD"
        ])),
        "{names:?}"
    );
}

// ------------------------------------------------------------------------ in a container

#[test]
fn in_container_reads_each_marker() {
    let check =
        |fs: FakeFs| HostFacts::new(Arc::new(FakeExec::default()), Arc::new(fs)).in_container();
    assert_eq!(
        check(FakeFs::linux()),
        Some(false),
        "nothing names a container"
    );

    let mut fs = FakeFs::linux();
    fs.present.insert("/.dockerenv");
    assert_eq!(check(fs), Some(true), "/.dockerenv");

    let mut fs = FakeFs::linux();
    fs.present.insert("/run/.containerenv");
    assert_eq!(check(fs), Some(true), "/run/.containerenv");

    let mut fs = FakeFs::linux();
    fs.vars.insert("KUBERNETES_SERVICE_HOST", "10.0.0.1");
    assert_eq!(check(fs), Some(true), "Kubernetes");

    let mut fs = FakeFs::linux();
    fs.files
        .insert("/proc/1/cgroup", "12:cpu:/docker/0123abcd\n");
    assert_eq!(check(fs), Some(true), "a runtime in the cgroup");

    let mut fs = FakeFs::linux();
    fs.files.insert(
        "/proc/1/cgroup",
        "1:name=systemd:/kubepods/burstable/pod1\n",
    );
    assert_eq!(check(fs), Some(true), "kubepods in the cgroup");
}

#[test]
fn in_container_is_unknown_when_the_cgroup_cannot_be_read_on_linux_and_false_elsewhere() {
    let mut fs = FakeFs::linux();
    fs.files.clear();
    let host = HostFacts::new(Arc::new(FakeExec::default()), Arc::new(fs));
    // Without mountinfo there is no evidence of a native root: fail closed.
    assert_eq!(host.in_container(), Some(true));

    // A marker still answers when the cgroup is unreadable.
    let mut fs = FakeFs::linux();
    fs.files.clear();
    fs.present.insert("/.dockerenv");
    let host = HostFacts::new(Arc::new(FakeExec::default()), Arc::new(fs));
    assert_eq!(host.in_container(), Some(true));

    let mut fs = FakeFs::linux();
    fs.os = "macos";
    fs.files.clear();
    let host = HostFacts::new(Arc::new(FakeExec::default()), Arc::new(fs));
    assert_eq!(host.in_container(), Some(false));
}

#[tokio::test]
async fn local_runner_reports_the_managed_runner_once_its_supervisor_is_bound() {
    let exec = Arc::new(FakeExec::default());
    exec.answer("id -u", done("501\n"));
    let api = api_with(facts(&exec, FakeFs::linux())).await;
    assert!(get(&api, &[]).await["local_runner"].is_null());

    // `serve` binds the supervisor before it accepts requests.
    let supervisor = wrapt_app::local_runner::build_supervisor(
        &api.t.app,
        Arc::new(wrapt_app::local_runner::ManagedListener::new(None)),
    );
    assert!(api.t.app.platform.threads.local_runner.bind(supervisor));
    let body = get(&api, &[]).await;
    assert_eq!(body["local_runner"]["state"], "ready", "{body}");
    assert!(body["local_runner"]["reason"].is_null(), "{body}");
}
