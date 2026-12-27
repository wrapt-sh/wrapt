//! `wrapt runner lima setup` (plan OS4g G2): the order of the steps, the host guard, the template,
//! the profile ensure and that nothing destructive ever runs. `limactl` is a fake script in a
//! temp dir named through `Env` (`LIMACTL`); the server is a small stateful in-process fake.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use wrapt_cli::{Env, Io, MemoryStore, run_code};

const TOKEN: &str = "hrn_pat_fictional-cli-token";

// ---- the fake server ----

#[derive(Clone, Default)]
struct Server {
    seen: Arc<Mutex<Vec<String>>>,
    profiles: Arc<Mutex<BTreeMap<String, Value>>>,
}

impl Server {
    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
    fn writes(&self) -> Vec<String> {
        self.seen()
            .into_iter()
            .filter(|l| !l.starts_with("GET "))
            .collect()
    }
    fn put(&self, name: &str, kind: &str, config: &Value) {
        self.profiles
            .lock()
            .unwrap()
            .insert(name.to_owned(), doc(name, kind, config, false, 1));
    }
    fn put_refs(&self, name: &str, kind: &str, config: &Value, refs: &Value) {
        let mut d = doc(name, kind, config, false, 1);
        d["secret_refs"] = refs.clone();
        self.profiles.lock().unwrap().insert(name.to_owned(), d);
    }
}

fn doc(name: &str, kind: &str, config: &Value, enabled: bool, version: u64) -> Value {
    json!({"name": name, "kind": kind, "enabled": enabled, "config": config,
        "secret_refs": {}, "version": version, "capabilities": null})
}

fn problem(status: u16, code: &str) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        [(header::CONTENT_TYPE, "application/problem+json")],
        json!({"type": format!("/problems/{code}"), "title": code, "status": status, "code": code})
            .to_string(),
    )
        .into_response()
}

fn with_etag(status: u16, value: &Value) -> Response {
    let etag = format!("\"{}\"", value["version"]);
    (
        StatusCode::from_u16(status).unwrap(),
        [(header::ETAG, etag)],
        axum::Json(value.clone()),
    )
        .into_response()
}

async fn serve(State(server): State<Server>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body: Bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&body).into_owned();
    let path = parts.uri.path().to_owned();
    let if_match = parts
        .headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_owned();
    server.seen.lock().unwrap().push(format!(
        "{} {path} if-match={if_match} body={}",
        parts.method,
        if text.is_empty() { "-" } else { &text }
    ));
    let json_body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let Some(rest) = path.strip_prefix("/api/v1/admin/runners") else {
        return problem(404, "not_found");
    };
    let mut profiles = server.profiles.lock().unwrap();
    match (&parts.method, rest) {
        (&Method::POST, "") => {
            let name = json_body["name"].as_str().unwrap().to_owned();
            let created = doc(
                &name,
                json_body["kind"].as_str().unwrap(),
                &json_body["config"],
                json_body["enabled"].as_bool().unwrap_or(false),
                1,
            );
            profiles.insert(name, created.clone());
            with_etag(201, &created)
        }
        (&Method::GET, r) if r.starts_with('/') => match profiles.get(&r[1..]) {
            Some(p) => with_etag(200, p),
            None => problem(404, "not_found"),
        },
        (&Method::PATCH, r) if r.starts_with('/') => {
            let Some(p) = profiles.get_mut(&r[1..]) else {
                return problem(404, "not_found");
            };
            if if_match != format!("\"{}\"", p["version"]) {
                return problem(409, "version_conflict");
            }
            if let Some(patch) = json_body["config"].as_object() {
                for (k, v) in patch {
                    if v.is_null() {
                        p["config"].as_object_mut().unwrap().remove(k);
                    } else {
                        p["config"][k] = v.clone();
                    }
                }
            }
            p["version"] = json!(p["version"].as_u64().unwrap() + 1);
            with_etag(200, p)
        }
        (&Method::POST, r) if r.ends_with(":enable") => {
            // Every profile is shared until the control plane announces: needs the acknowledgement.
            if json_body["acknowledge"] != true {
                return problem(409, "conflict");
            }
            let name = r[1..].trim_end_matches(":enable");
            let Some(p) = profiles.get_mut(name) else {
                return problem(404, "not_found");
            };
            p["enabled"] = json!(true);
            with_etag(200, p)
        }
        _ => problem(404, "not_found"),
    }
}

async fn fake() -> (SocketAddr, Server) {
    let server = Server::default();
    let app = Router::new().fallback(serve).with_state(server.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, server)
}

// ---- the fake limactl ----

struct Lima {
    dir: tempfile::TempDir,
}

impl Lima {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let script = format!(
            r#"#!/bin/sh
D='{}'
echo "$*" >> "$D/log"
case "$1" in
--version) echo "limactl version $(cat "$D/version")" ;;
list)
  if [ "$2" = "--format" ]; then cat "$D/vms"; exit 0; fi
  case "$4" in
    *Status*) cat "$D/status" ;;
    *Mounts*) cat "$D/mounts" ;;
    *Dir*) echo "$D/vmdir" ;;
  esac ;;
create) echo "${{2#--name=}}" >> "$D/vms"; echo Stopped > "$D/status" ;;
start) echo Running > "$D/status" ;;
shell)
  if [ "$4" = sudo ]; then
    echo "$*" > "$D/guard.args"
    cat > "$D/guard.stdin"
    if [ -f "$D/guard_fail" ]; then echo 'nft failed' >&2; exit 1; fi
    echo guard ran
  else
    cat "$D/runtimes"
  fi ;;
delete|stop|remove) echo "$*" >> "$D/destructive" ;;
*) echo "unexpected: $*" >&2; exit 9 ;;
esac
"#,
            root.display()
        );
        let bin = root.join("limactl");
        std::fs::write(&bin, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let lima = Self { dir };
        lima.set("version", "2.2.1\n");
        lima.set("vms", "");
        lima.set("status", "Running\n");
        lima.set("mounts", "[]\n");
        lima.set("runtimes", "{\"runc\":{}}\n");
        lima
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }
    fn bin(&self) -> String {
        self.path("limactl").display().to_string()
    }
    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
    fn count(&self, verb: &str) -> usize {
        self.log()
            .iter()
            .filter(|l| l.split(' ').next() == Some(verb))
            .count()
    }
    fn socket(&self) -> String {
        format!(
            "unix://{}/vmdir/sock/docker.sock",
            self.dir.path().display()
        )
    }
}

struct Out {
    code: u8,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {:?}", self.stdout))
    }
    fn error(&self) -> Value {
        serde_json::from_str(self.stderr.trim()).unwrap()
    }
}

async fn setup(addr: SocketAddr, lima: &Lima, config_home: &Path, args: &[&str]) -> Out {
    let env = Env::empty()
        .with_var("WRAPT_URL", &format!("http://{addr}"))
        .with_var("WRAPT_TOKEN", TOKEN)
        .with_var("XDG_CONFIG_HOME", &config_home.display().to_string())
        .with_var("LIMACTL", &lima.bin());
    run_env(env, args).await
}

async fn run_env(env: Env, args: &[&str]) -> Out {
    let (io, captured) = Io::capture();
    let argv: Vec<&str> = ["wrapt", "runner", "lima", "setup"]
        .into_iter()
        .chain(args.iter().copied())
        .collect();
    let code = run_code(argv, env, io, &MemoryStore::new()).await;
    Out {
        code,
        stdout: captured.stdout(),
        stderr: captured.stderr(),
    }
}

fn lines(out: &Out) -> Vec<String> {
    out.stdout.lines().map(str::to_owned).collect()
}

fn has(out: &Out, line: &str) -> bool {
    lines(out).iter().any(|l| l == line)
}

// ---- cases ----

#[tokio::test]
async fn an_empty_list_creates_then_starts_applies_the_guard_and_creates_the_profile() {
    let (addr, server) = fake().await;
    let lima = Lima::new();
    let home = tempfile::tempdir().unwrap();
    let out = setup(addr, &lima, home.path(), &[]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    for line in [
        "template: written",
        "vm: created+started",
        "guard: applied",
        "profile: created",
    ] {
        assert!(has(&out, line), "{line} missing in {:?}", out.stdout);
    }
    let log = lima.log();
    let create = log.iter().position(|l| l.starts_with("create ")).unwrap();
    let start = log.iter().position(|l| l.starts_with("start ")).unwrap();
    let guard = log.iter().position(|l| l.starts_with("shell ")).unwrap();
    assert!(create < start && start < guard, "{log:?}");
    let create_line = &log[create];
    assert!(
        create_line.contains("--name=harness-threads"),
        "{create_line}"
    );
    assert!(create_line.contains("--cpus=4") && create_line.contains("--memory=8"));
    assert!(create_line.contains("--disk=60"));
    assert!(create_line.contains("lima/harness-threads.yaml"));
    // The guard script streams over stdin with the default ports.
    assert_eq!(
        std::fs::read_to_string(lima.path("guard.stdin")).unwrap(),
        include_str!("../../../../sandbox/lima/assets/vm-host-guard.sh")
    );
    let args = std::fs::read_to_string(lima.path("guard.args")).unwrap();
    assert_eq!(
        args.trim(),
        "shell harness-threads -- sudo bash -s -- 8081,8091"
    );
    let writes = server.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert!(
        writes[0].starts_with("POST /api/v1/admin/runners "),
        "{writes:?}"
    );
    let body: Value = serde_json::from_str(writes[0].split(" body=").nth(1).unwrap()).unwrap();
    assert_eq!(body["name"], "lima");
    assert_eq!(body["kind"], "docker");
    assert_eq!(body["enabled"], false);
    assert_eq!(body["config"], json!({"host": lima.socket()}));
    assert!(out.stdout.contains("next:"), "{}", out.stdout);
}

#[tokio::test]
async fn a_running_vm_is_reused_and_the_guard_still_runs() {
    let (addr, _server) = fake().await;
    let lima = Lima::new();
    lima.set("vms", "harness-threads\n");
    let home = tempfile::tempdir().unwrap();
    let out = setup(addr, &lima, home.path(), &[]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(has(&out, "vm: reused"), "{}", out.stdout);
    assert!(has(&out, "guard: applied"));
    assert_eq!(lima.count("create"), 0);
    assert_eq!(lima.count("start"), 0);
    assert_eq!(lima.count("shell"), 1);
}

#[tokio::test]
async fn a_stopped_vm_is_started_not_created() {
    let (addr, _server) = fake().await;
    let lima = Lima::new();
    lima.set("vms", "harness-threads\n");
    lima.set("status", "Stopped\n");
    let home = tempfile::tempdir().unwrap();
    let out = setup(addr, &lima, home.path(), &[]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(has(&out, "vm: started"), "{}", out.stdout);
    assert_eq!(lima.count("create"), 0);
    assert_eq!(lima.count("start"), 1);
}

#[tokio::test]
async fn the_template_is_private_and_reported_written_unchanged_updated() {
    let (addr, _server) = fake().await;
    let lima = Lima::new();
    lima.set("vms", "harness-threads\n");
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("workplace/lima/harness-threads.yaml");
    let first = setup(addr, &lima, home.path(), &[]).await;
    assert!(has(&first, "template: written"), "{}", first.stdout);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        include_str!("../../../../sandbox/lima/assets/harness-threads.yaml")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(file.parent().unwrap()), 0o700);
    }
    let second = setup(addr, &lima, home.path(), &[]).await;
    assert!(has(&second, "template: unchanged"), "{}", second.stdout);
    std::fs::write(&file, "changed: true\n").unwrap();
    let third = setup(addr, &lima, home.path(), &[]).await;
    assert!(has(&third, "template: updated"), "{}", third.stdout);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        include_str!("../../../../sandbox/lima/assets/harness-threads.yaml")
    );
}

#[tokio::test]
async fn a_vm_with_mounts_is_refused_before_the_guard_and_any_request() {
    let (addr, server) = fake().await;
    let lima = Lima::new();
    lima.set("vms", "harness-threads\n");
    lima.set("mounts", "[{\"location\":\"/Users/ada.example\"}]\n");
    let home = tempfile::tempdir().unwrap();
    let out = setup(addr, &lima, home.path(), &[]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(out.error()["message"].as_str().unwrap().contains("mount"));
    assert_eq!(lima.count("shell"), 0);
    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn null_mounts_are_accepted() {
    let (addr, _server) = fake().await;
    let lima = Lima::new();
    lima.set("vms", "harness-threads\n");
    lima.set("mounts", "null\n");
    let home = tempfile::tempdir().unwrap();
    let out = setup(addr, &lima, home.path(), &[]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
}

#[tokio::test]
async fn an_old_or_future_lima_is_refused_before_anything_else() {
    for version in ["2.1.9", "3.0.0", "unknown"] {
        let (addr, server) = fake().await;
        let lima = Lima::new();
        lima.set("version", &format!("{version}\n"));
        let home = tempfile::tempdir().unwrap();
        let out = setup(addr, &lima, home.path(), &[]).await;
        assert_eq!(out.code, 1, "{version}");
        assert!(out.error()["message"].as_str().unwrap().contains("Lima"));
        assert_eq!(lima.log(), vec!["--version".to_owned()], "{version}");
        assert!(server.seen().is_empty());
        assert!(!home.path().join("workplace").exists());
    }
}

#[tokio::test]
async fn a_bad_profile_name_or_ports_or_missing_login_never_touch_limactl() {
    let (addr, _server) = fake().await;
    let home = tempfile::tempdir().unwrap();
    for args in [
        vec!["--profile", "Bad_Name"],
        vec!["--ports", "80,abc"],
        vec!["--ports", "70000"],
        vec!["--name", "bad name"],
    ] {
        let lima = Lima::new();
        let out = setup(addr, &lima, home.path(), &args).await;
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(lima.log().is_empty(), "{args:?}");
    }
    let lima = Lima::new();
    let env = Env::empty()
        .with_var("WRAPT_URL", &format!("http://{addr}"))
        .with_var("XDG_CONFIG_HOME", &home.path().display().to_string())
        .with_var("LIMACTL", &lima.bin());
    let out = run_env(env, &[]).await;
    assert_ne!(out.code, 0);
    assert!(lima.log().is_empty());
}

#[tokio::test]
async fn an_empty_ports_list_is_allowed_and_passed_to_the_guard() {
    let (addr, _server) = fake().await;
    let lima = Lima::new();
    lima.set("vms", "harness-threads\n");
    let home = tempfile::tempdir().unwrap();
    let out = setup(addr, &lima, home.path(), &["--ports", ""]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let args = std::fs::read_to_string(lima.path("guard.args")).unwrap();
    assert_eq!(args.trim(), "shell harness-threads -- sudo bash -s --");
}

#[tokio::test]
async fn a_failing_guard_refuses_before_any_profile_request() {
    let (addr, server) = fake().await;
    let lima = Lima::new();
    lima.set("vms", "harness-threads\n");
    lima.set("guard_fail", "");
    let home = tempfile::tempdir().unwrap();
    let out = setup(addr, &lima, home.path(), &[]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(out.error()["message"].as_str().unwrap().contains("guard"));
    assert!(server.seen().is_empty(), "{:?}", server.seen());
}

#[tokio::test]
async fn sysbox_needs_the_runtime_and_installs_nothing() {
    let (addr, server) = fake().await;
    let lima = Lima::new();
    lima.set("vms", "harness-threads\n");
    let home = tempfile::tempdir().unwrap();
    let out = setup(addr, &lima, home.path(), &["--sysbox"]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(
        out.error()["message"]
            .as_str()
            .unwrap()
            .contains("sysbox-runc")
    );
    assert!(server.seen().is_empty());

    lima.set(
        "runtimes",
        "{\"runc\":{},\"sysbox-runc\":{\"path\":\"sysbox-runc\"}}\n",
    );
    let ok = setup(addr, &lima, home.path(), &["--sysbox"]).await;
    assert_eq!(ok.code, 0, "{}", ok.stderr);
    let writes = server.writes();
    let body: Value = serde_json::from_str(writes[0].split(" body=").nth(1).unwrap()).unwrap();
    assert_eq!(
        body["config"],
        json!({"host": lima.socket(), "runtime": "sysbox"})
    );
    assert_eq!(body["enabled"], false);
    assert!(
        ok.stdout.contains("--runner lima") && ok.stdout.contains("wrapt runner enable lima"),
        "{}",
        ok.stdout
    );
}

#[tokio::test]
async fn an_existing_profile_is_unchanged_updated_with_if_match_or_refused() {
    let home = tempfile::tempdir().unwrap();
    // Unchanged.
    let (addr, server) = fake().await;
    let lima = Lima::new();
    lima.set("vms", "harness-threads\n");
    server.put("lima", "docker", &json!({"host": lima.socket()}));
    let out = setup(addr, &lima, home.path(), &[]).await;
    assert!(has(&out, "profile: unchanged"), "{}", out.stdout);
    assert!(server.writes().is_empty());
    // Updated.
    let (addr, server) = fake().await;
    server.put("lima", "docker", &json!({"host": "unix:///old.sock"}));
    let out = setup(addr, &lima, home.path(), &[]).await;
    assert!(has(&out, "profile: updated"), "{}", out.stdout);
    let writes = server.writes();
    assert_eq!(writes.len(), 1);
    assert!(
        writes[0].starts_with("PATCH /api/v1/admin/runners/lima if-match=\"1\""),
        "{writes:?}"
    );
    assert_eq!(
        server.profiles.lock().unwrap()["lima"]["config"],
        json!({"host": lima.socket()})
    );
    // Another kind.
    let (addr, server) = fake().await;
    server.put("lima", "k8s", &json!({}));
    let out = setup(addr, &lima, home.path(), &[]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(out.error()["message"].as_str().unwrap().contains("k8s"));
    assert!(server.writes().is_empty());
}

#[tokio::test]
async fn a_second_identical_run_changes_nothing() {
    let (addr, server) = fake().await;
    let lima = Lima::new();
    let home = tempfile::tempdir().unwrap();
    let first = setup(addr, &lima, home.path(), &[]).await;
    assert_eq!(first.code, 0, "{}", first.stderr);
    let creates = lima.count("create");
    let starts = lima.count("start");
    let writes = server.writes().len();
    let second = setup(addr, &lima, home.path(), &[]).await;
    assert_eq!(second.code, 0, "{}", second.stderr);
    assert!(has(&second, "template: unchanged"));
    assert!(has(&second, "vm: reused"));
    assert!(has(&second, "profile: unchanged"));
    assert_eq!(lima.count("create"), creates);
    assert_eq!(lima.count("start"), starts);
    assert_eq!(server.writes().len(), writes);
}

#[tokio::test]
async fn nothing_destructive_is_ever_called() {
    let (addr, _server) = fake().await;
    let lima = Lima::new();
    let home = tempfile::tempdir().unwrap();
    for _ in 0..2 {
        let out = setup(addr, &lima, home.path(), &["--sysbox"]).await;
        let _ = out;
    }
    lima.set("runtimes", "{\"sysbox-runc\":{}}\n");
    setup(addr, &lima, home.path(), &["--sysbox"]).await;
    assert!(!lima.path("destructive").exists());
    for line in lima.log() {
        let verb = line.split(' ').next().unwrap();
        assert!(!matches!(verb, "delete" | "stop" | "remove"), "{line}");
    }
}

#[tokio::test]
async fn enable_needs_the_acknowledgement_and_keeps_the_hint() {
    let home = tempfile::tempdir().unwrap();
    let (addr, server) = fake().await;
    let lima = Lima::new();
    lima.set("vms", "harness-threads\n");
    let out = setup(addr, &lima, home.path(), &["--enable"]).await;
    assert_eq!(out.code, 6, "{}", out.stdout);
    let error = out.error();
    assert!(
        error["hint"].as_str().unwrap().contains("--acknowledge"),
        "{error}"
    );
    // The profile was created disabled before the refusal.
    assert_eq!(server.profiles.lock().unwrap()["lima"]["enabled"], false);

    let (addr, server) = fake().await;
    let ok = setup(addr, &lima, home.path(), &["--enable", "--acknowledge"]).await;
    assert_eq!(ok.code, 0, "{}", ok.stderr);
    assert!(has(&ok, "profile: created"), "{}", ok.stdout);
    assert!(has(&ok, "enable: enabled"), "{}", ok.stdout);
    let writes = server.writes();
    assert!(
        writes
            .iter()
            .any(|w| w.starts_with("POST /api/v1/admin/runners/lima:enable")
                && w.contains("\"acknowledge\":true")),
        "{writes:?}"
    );
}

#[tokio::test]
async fn json_gives_the_same_steps_as_a_list() {
    let (addr, _server) = fake().await;
    let lima = Lima::new();
    let home = tempfile::tempdir().unwrap();
    let out = setup(addr, &lima, home.path(), &["--json"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let doc = out.json();
    let steps: Vec<(String, String)> = doc["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["step"].as_str().unwrap().to_owned(),
                s["result"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert!(
        steps.contains(&("vm".to_owned(), "created+started".to_owned())),
        "{steps:?}"
    );
    assert!(steps.contains(&("guard".to_owned(), "applied".to_owned())));
    assert!(doc["next"].is_string());
}

/// OS4g review B1: a profile's Docker runtime never changes; setup refuses before any write and
/// points at a new profile name.
#[tokio::test]
async fn a_changed_runtime_on_an_existing_profile_is_refused_before_any_write() {
    let home = tempfile::tempdir().unwrap();
    let lima = Lima::new();
    lima.set("vms", "harness-threads\n");
    lima.set(
        "runtimes",
        "{\"runc\":{},\"sysbox-runc\":{\"path\":\"sysbox-runc\"}}\n",
    );
    // Sysbox profile, rerun without --sysbox.
    let (addr, server) = fake().await;
    server.put(
        "lima",
        "docker",
        &json!({"host": lima.socket(), "runtime": "sysbox"}),
    );
    let out = setup(addr, &lima, home.path(), &["--enable", "--acknowledge"]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    let message = out.error()["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("runtime") && message.contains("--profile"),
        "{message}"
    );
    assert!(server.writes().is_empty(), "{:?}", server.writes());
    // Plain profile, rerun with --sysbox.
    let (addr, server) = fake().await;
    server.put("lima", "docker", &json!({"host": lima.socket()}));
    let out = setup(addr, &lima, home.path(), &["--sysbox"]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(server.writes().is_empty(), "{:?}", server.writes());
}

/// OS4g review M2: a `host` secret reference on the profile overrides `config.host`, so setup
/// refuses before any write.
#[tokio::test]
async fn a_profile_with_a_host_secret_reference_is_refused_before_any_write() {
    let home = tempfile::tempdir().unwrap();
    let lima = Lima::new();
    lima.set("vms", "harness-threads\n");
    for config in [
        json!({"host": lima.socket()}),
        json!({"host": "unix:///old.sock"}),
    ] {
        let (addr, server) = fake().await;
        server.put_refs("lima", "docker", &config, &json!({"host": "env:LIMA_HOST"}));
        let out = setup(addr, &lima, home.path(), &["--enable", "--acknowledge"]).await;
        assert_eq!(out.code, 1, "{}", out.stdout);
        let message = out.error()["message"].as_str().unwrap().to_owned();
        assert!(
            message.contains("host") && message.contains("--profile"),
            "{message}"
        );
        assert!(server.writes().is_empty(), "{:?}", server.writes());
    }
}
