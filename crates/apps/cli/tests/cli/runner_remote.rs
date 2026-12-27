//! `wrapt runner remote setup` (plan OS4g G3): validation before any ssh, the read-only probe, the
//! provision gate, the streamed scripts, the Sysbox check and the profile. `ssh` is a fake script
//! in a temp dir named through `Env` (`WRAPT_SSH`); the server is the small stateful fake of
//! `runner_setup.rs`. No test ever runs a real ssh.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use wrapt_cli::{Env, Io, MemoryStore, run_code};

const TOKEN: &str = "hrn_pat_fictional-cli-token";

/// What `remote setup` prints once on stderr while the SSH tunnel is being replaced by pairing.
const NOTICE: &str = "The SSH tunnel is being replaced by pairing: pair this host from Admin \u{2192} Runners \u{2192} Add a machine. The tunnel keeps working until the next release.";

#[test]
fn the_embedded_remote_scripts_equal_the_dev_scripts() {
    assert_eq!(
        include_str!("../../assets/provision.sh"),
        include_str!("../../../../../dev/threads-remote/provision.sh")
    );
    assert_eq!(
        include_str!("../../assets/remote-host-guard.sh"),
        include_str!("../../../../../dev/threads-remote/host-guard.sh")
    );
}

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

// ---- the fake ssh ----

const PROBE_OK: &str = "os_id=ubuntu\nos_version=24.04\nsystemd=yes\narch=amd64\nsudo=yes\n\
docker=active\nlabels=[\"harness.threads-vm=true\"]\nruntimes={\"runc\":{}}\nrecord=yes\n\
forward_ip=10.209.255.1\nports=8081,8091\nguard_enabled=enabled\nguard_active=active\n\
guard_marker=yes\nguard_forward_ip=10.209.255.1\nguard_ports=8081,8091\n";

struct Ssh {
    dir: tempfile::TempDir,
    state: tempfile::TempDir,
}

impl Ssh {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let script = format!(
            r#"#!/bin/sh
D='{}'
echo "$*" >> "$D/log"
N=$(wc -l < "$D/log" | tr -d ' ')
cat > "$D/stdin.$N"
case "$*" in
*"sudo -n bash -s --"*)
  echo "$N" >> "$D/prov"
  if [ -f "$D/prov_fail" ]; then echo 'provision failed' >&2; exit 1; fi
  [ -f "$D/probe_after" ] && cp "$D/probe_after" "$D/probe"
  echo provisioned ;;
*)
  if [ -f "$D/probe_fail" ]; then echo 'ssh: connect refused' >&2; exit 255; fi
  cat "$D/probe" ;;
esac
"#,
            root.display()
        );
        let bin = root.join("ssh");
        std::fs::write(&bin, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let ssh = Self {
            dir,
            state: tempfile::tempdir().unwrap(),
        };
        ssh.set("probe", PROBE_OK);
        ssh
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }
    /// The probe answer with `key` replaced (or removed with `None`).
    fn probe_with(&self, key: &str, value: Option<&str>) -> String {
        ssh_probe(key, value)
    }
    fn bin(&self) -> String {
        self.path("ssh").display().to_string()
    }
    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
    /// The 1-based numbers of the provisioning calls.
    fn provisioning(&self) -> Vec<usize> {
        std::fs::read_to_string(self.path("prov"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.parse().unwrap())
            .collect()
    }
    fn stdin(&self, n: usize) -> String {
        std::fs::read_to_string(self.path(&format!("stdin.{n}"))).unwrap()
    }
    fn socket(&self, alias: &str) -> String {
        format!("unix://{}/{alias}/docker.sock", self.state.path().display())
    }
}

struct Out {
    code: u8,
    stdout: String,
    stderr: String,
}

impl Out {
    fn error(&self) -> Value {
        serde_json::from_str(self.stderr.trim()).unwrap()
    }
}

async fn remote(addr: SocketAddr, ssh: &Ssh, args: &[&str]) -> Out {
    let env = Env::empty()
        .with_var("WRAPT_URL", &format!("http://{addr}"))
        .with_var("WRAPT_TOKEN", TOKEN)
        .with_var("WRAPT_SSH", &ssh.bin())
        .with_var(
            "WRAPT_THREADS_REMOTE_STATE_DIR",
            &ssh.state.path().display().to_string(),
        );
    run_env(env, args).await
}

async fn run_env(env: Env, args: &[&str]) -> Out {
    let (io, captured) = Io::capture();
    let argv: Vec<&str> = ["wrapt", "runner", "remote", "setup"]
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

fn has(out: &Out, line: &str) -> bool {
    out.stdout.lines().any(|l| l == line)
}

fn message(out: &Out) -> String {
    out.error()["message"].as_str().unwrap().to_owned()
}

// ---- cases ----

#[tokio::test]
async fn a_bad_alias_ip_ports_or_state_dir_is_refused_before_any_ssh() {
    let (addr, server) = fake().await;
    for args in [
        vec!["-bad"],
        vec!["bad alias"],
        vec!["a;b"],
        vec!["spare.example", "--forward-ip", "8.8.8.8"],
        vec!["spare.example", "--forward-ip", "10.210.4.4"],
        vec!["spare.example", "--forward-ip", "10.1.2"],
        vec!["spare.example", "--forward-ip", "10.0.0.256"],
        vec!["spare.example", "--forward-ip", "172.32.0.1"],
        vec!["spare.example", "--ports", "80,abc"],
        vec!["spare.example", "--ports", "70000"],
        vec!["spare.example", "--ports", "8081,8081"],
        vec!["spare.example", "--name", "Bad_Name"],
        vec!["spare.example", "--acknowledge"],
    ] {
        let ssh = Ssh::new();
        let out = remote(addr, &ssh, &args).await;
        assert!(out.code == 2 || out.code == 1, "{args:?}: {}", out.stderr);
        assert_ne!(out.code, 0, "{args:?}");
        assert!(ssh.log().is_empty(), "{args:?}: {:?}", ssh.log());
    }
    assert!(server.seen().is_empty());
    // A state directory that makes the socket path too long is refused before ssh too.
    let ssh = Ssh::new();
    let env = Env::empty()
        .with_var("WRAPT_URL", &format!("http://{addr}"))
        .with_var("WRAPT_TOKEN", TOKEN)
        .with_var("WRAPT_SSH", &ssh.bin())
        .with_var(
            "WRAPT_THREADS_REMOTE_STATE_DIR",
            &format!("/{}", "x".repeat(120)),
        );
    let out = run_env(env, &["spare.example"]).await;
    assert_ne!(out.code, 0);
    assert!(message(&out).contains("100"), "{}", out.stderr);
    assert!(ssh.log().is_empty());
    let env = Env::empty()
        .with_var("WRAPT_URL", &format!("http://{addr}"))
        .with_var("WRAPT_TOKEN", TOKEN)
        .with_var("WRAPT_SSH", &ssh.bin())
        .with_var("WRAPT_THREADS_REMOTE_STATE_DIR", "relative/dir");
    let out = run_env(env, &["spare.example"]).await;
    assert_ne!(out.code, 0);
    assert!(ssh.log().is_empty());
}

#[tokio::test]
async fn every_ssh_call_is_batch_mode_with_a_timeout_and_the_alias() {
    let (addr, _server) = fake().await;
    let ssh = Ssh::new();
    ssh.set("probe", &ssh.probe_with("guard_active", Some("inactive")));
    ssh.set("probe_after", PROBE_OK);
    let out = remote(
        addr,
        &ssh,
        &[
            "spare.example",
            "--yes",
            "--ssh-config",
            "/etc/ssh/spare.example.conf",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let log = ssh.log();
    assert_eq!(log.len(), 4, "{log:?}");
    for line in &log {
        assert!(line.starts_with("-o BatchMode=yes "), "{line}");
        assert!(line.contains("-F /etc/ssh/spare.example.conf"), "{line}");
        assert!(line.contains("-o ConnectTimeout=15"), "{line}");
        assert!(line.contains(" spare.example "), "{line}");
    }
}

#[tokio::test]
async fn an_unreachable_host_is_an_error_and_nothing_is_written() {
    let (addr, server) = fake().await;
    let ssh = Ssh::new();
    ssh.set("probe_fail", "");
    let out = remote(addr, &ssh, &["spare.example", "--yes"]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(message(&out).contains("connect refused"), "{}", out.stderr);
    assert!(ssh.provisioning().is_empty());
    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn setup_prints_the_pairing_notice_once_on_stderr_and_stdout_is_unchanged() {
    let (addr, _server) = fake().await;
    let ssh = Ssh::new();
    let plain = remote(addr, &ssh, &["spare.example"]).await;
    assert_eq!(plain.code, 0, "{}", plain.stderr);
    assert_eq!(plain.stderr.matches(NOTICE).count(), 1, "{}", plain.stderr);
    assert_eq!(plain.stderr.trim(), NOTICE, "nothing else on stderr");
    assert!(!plain.stdout.contains("SSH tunnel"), "{}", plain.stdout);
    let json = remote(addr, &ssh, &["spare.example", "--json"]).await;
    assert_eq!(json.code, 0, "{}", json.stderr);
    assert!(
        json.stderr.is_empty(),
        "no notice in --json mode: {}",
        json.stderr
    );
    let steps: Value = serde_json::from_str(&json.stdout).expect("stdout stays the JSON steps");
    assert!(steps.is_array() || steps.is_object(), "{steps}");
    assert!(!json.stdout.contains("SSH tunnel"), "{}", json.stdout);
    // A failing --json run: stderr is exactly the error document.
    ssh.set("probe_fail", "");
    let failed = remote(addr, &ssh, &["spare.example", "--json"]).await;
    assert_eq!(failed.code, 1, "{}", failed.stdout);
    assert!(!failed.stderr.contains("SSH tunnel"), "{}", failed.stderr);
    assert!(failed.error()["message"].is_string());
    assert!(!failed.stdout.contains("SSH tunnel"), "{}", failed.stdout);
}

#[tokio::test]
async fn an_unprovisioned_host_without_yes_runs_only_the_probe_and_creates_no_profile() {
    let (addr, server) = fake().await;
    let ssh = Ssh::new();
    ssh.set("probe", "os_id=ubuntu\nos_version=24.04\nsystemd=yes\narch=arm64\nsudo=yes\ndocker=inactive\nlabels=\nruntimes=\nrecord=no\nguard_enabled=\nguard_active=\n");
    let out = remote(addr, &ssh, &["spare.example"]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert_eq!(ssh.log().len(), 1, "{:?}", ssh.log());
    assert!(ssh.provisioning().is_empty());
    assert!(server.seen().is_empty(), "{:?}", server.seen());
    let error = out.error();
    assert!(
        error["hint"].as_str().unwrap().contains("rerun with --yes"),
        "{error}"
    );
    for word in ["Docker", "sshd", "ufw", "host guard"] {
        assert!(
            out.stdout.contains(word),
            "{word} missing in {}",
            out.stdout
        );
    }
}

#[tokio::test]
async fn yes_streams_provision_then_host_guard_with_validated_arguments_then_probes_again() {
    let (addr, server) = fake().await;
    let ssh = Ssh::new();
    ssh.set("probe", "os_id=ubuntu\nos_version=24.04\nsystemd=yes\narch=amd64\nsudo=yes\ndocker=inactive\nlabels=\nruntimes=\nrecord=no\nguard_enabled=\nguard_active=\n");
    ssh.set("probe_after", PROBE_OK);
    let out = remote(addr, &ssh, &["spare.example", "--yes"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let log = ssh.log();
    assert_eq!(log.len(), 4, "{log:?}");
    assert_eq!(ssh.provisioning(), vec![2, 3]);
    assert!(
        log[1].ends_with("spare.example sudo -n bash -s -- 10.209.255.1 8081,8091"),
        "{}",
        log[1]
    );
    assert!(log[2].ends_with("spare.example sudo -n bash -s -- 10.209.255.1 8081,8091"));
    assert_eq!(ssh.stdin(2), include_str!("../../assets/provision.sh"));
    assert_eq!(
        ssh.stdin(3),
        include_str!("../../assets/remote-host-guard.sh")
    );
    assert!(has(&out, "provision: done"), "{}", out.stdout);
    assert!(has(&out, "profile: created"), "{}", out.stdout);
    assert_eq!(server.writes().len(), 1);
}

#[tokio::test]
async fn empty_ports_are_sent_as_an_empty_quoted_word() {
    let (addr, _server) = fake().await;
    let ssh = Ssh::new();
    ssh.set("probe", &no_ports_probe());
    ssh.set("probe_after", &no_ports_probe());
    // Provisioned with no ports already: nothing to do.
    let out = remote(addr, &ssh, &["spare.example", "--ports", ""]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(ssh.provisioning().is_empty());
    // Not provisioned: the empty list reaches the script as ''.
    let ssh = Ssh::new();
    ssh.set("probe", &ssh.probe_with("record", Some("no")));
    ssh.set("probe_after", &no_ports_probe());
    let out = remote(addr, &ssh, &["spare.example", "--ports", "", "--yes"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        ssh.log()[1].ends_with("sudo -n bash -s -- 10.209.255.1 ''"),
        "{:?}",
        ssh.log()
    );
}

#[tokio::test]
async fn a_failing_provision_stops_before_the_guard_and_any_profile() {
    let (addr, server) = fake().await;
    let ssh = Ssh::new();
    ssh.set("probe", &ssh.probe_with("docker", Some("inactive")));
    ssh.set("prov_fail", "");
    let out = remote(addr, &ssh, &["spare.example", "--yes"]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(message(&out).contains("provision failed"), "{}", out.stderr);
    assert_eq!(ssh.provisioning().len(), 1);
    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn an_interrupted_or_changed_provisioning_needs_provisioning() {
    let cases = [
        // Record written, guard not running.
        ssh_probe("guard_active", Some("inactive")),
        ssh_probe("guard_enabled", Some("disabled")),
        // Record incomplete.
        ssh_probe("ports", None),
        ssh_probe("forward_ip", None),
        ssh_probe("record", Some("no")),
        // Docker down, or the label missing.
        ssh_probe("docker", Some("inactive")),
        ssh_probe("labels", Some("[]")),
    ];
    for probe in cases {
        let (addr, server) = fake().await;
        let ssh = Ssh::new();
        ssh.set("probe", &probe);
        let out = remote(addr, &ssh, &["spare.example"]).await;
        assert_eq!(out.code, 1, "{probe}: {}", out.stdout);
        assert!(
            out.error()["hint"].as_str().unwrap().contains("--yes"),
            "{probe}"
        );
        assert_eq!(ssh.log().len(), 1);
        assert!(server.seen().is_empty());
    }
    // Changed settings: the record differs from the request.
    for args in [
        vec!["spare.example", "--forward-ip", "10.209.255.2"],
        vec!["spare.example", "--ports", "8081"],
        vec!["spare.example", "--ports", ""],
    ] {
        let (addr, _server) = fake().await;
        let ssh = Ssh::new();
        let out = remote(addr, &ssh, &args).await;
        assert_eq!(out.code, 1, "{args:?}: {}", out.stdout);
        assert!(ssh.provisioning().is_empty());
    }
}

/// A provisioned host whose record and guard marker both list no ports.
fn no_ports_probe() -> String {
    let out = ssh_probe("ports", Some(""));
    out.replace("guard_ports=8081,8091", "guard_ports=")
}

fn ssh_probe(key: &str, value: Option<&str>) -> String {
    let mut out = String::new();
    for line in PROBE_OK.lines() {
        if line.split('=').next() == Some(key) {
            if let Some(v) = value {
                out.push_str(&format!("{key}={v}\n"));
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[tokio::test]
async fn leading_zero_ports_match_the_record() {
    let (addr, _server) = fake().await;
    let ssh = Ssh::new();
    let out = remote(addr, &ssh, &["spare.example", "--ports", "08081,8091"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(ssh.provisioning().is_empty());
}

#[tokio::test]
async fn a_provisioned_host_is_unchanged_and_yes_runs_nothing() {
    let (addr, server) = fake().await;
    let ssh = Ssh::new();
    let out = remote(addr, &ssh, &["spare.example", "--yes"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(has(&out, "provision: unchanged"), "{}", out.stdout);
    assert!(has(&out, "profile: created"), "{}", out.stdout);
    assert_eq!(ssh.log().len(), 1);
    assert!(ssh.provisioning().is_empty());
    assert_eq!(server.writes().len(), 1);
}

#[tokio::test]
async fn a_host_that_is_still_not_provisioned_after_yes_is_refused_without_a_profile() {
    let (addr, server) = fake().await;
    let ssh = Ssh::new();
    ssh.set("probe", &ssh.probe_with("guard_active", Some("inactive")));
    // The second probe shows the same state.
    let out = remote(addr, &ssh, &["spare.example", "--yes"]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert_eq!(ssh.provisioning().len(), 2);
    assert!(message(&out).contains("not provisioned"), "{}", out.stderr);
    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn missing_sudo_wrong_os_no_systemd_or_arch_refuse_before_the_yes_hint() {
    for (key, value, word) in [
        ("sudo", "no", "sudo"),
        ("os_id", "debian", "Ubuntu 24.04"),
        ("os_version", "22.04", "Ubuntu 24.04"),
        ("systemd", "no", "systemd"),
        ("arch", "s390x", "amd64"),
    ] {
        let (addr, server) = fake().await;
        let ssh = Ssh::new();
        ssh.set("probe", &ssh_probe(key, Some(value)));
        for args in [vec!["spare.example"], vec!["spare.example", "--yes"]] {
            let out = remote(addr, &ssh, &args).await;
            assert_eq!(out.code, 1, "{key}: {}", out.stdout);
            assert!(message(&out).contains(word), "{key}: {}", out.stderr);
            assert!(
                !out.stderr.contains("rerun with --yes"),
                "{key}: {}",
                out.stderr
            );
            assert_eq!(ssh.log().len(), if args.len() == 1 { 1 } else { 2 });
            assert!(ssh.provisioning().is_empty(), "{key}");
        }
        assert!(server.seen().is_empty());
    }
}

#[tokio::test]
async fn sysbox_needs_the_runtime_and_installs_nothing() {
    let (addr, server) = fake().await;
    let ssh = Ssh::new();
    let out = remote(addr, &ssh, &["spare.example", "--sysbox"]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(message(&out).contains("sysbox-runc"), "{}", out.stderr);
    assert!(server.seen().is_empty());
    assert!(ssh.provisioning().is_empty());

    // After provisioning, the second probe decides.
    let ssh = Ssh::new();
    ssh.set("probe", &ssh.probe_with("docker", Some("inactive")));
    ssh.set("probe_after", PROBE_OK);
    let out = remote(addr, &ssh, &["spare.example", "--sysbox", "--yes"]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(message(&out).contains("sysbox-runc"));
    assert!(server.seen().is_empty());

    let ssh = Ssh::new();
    ssh.set(
        "probe",
        &ssh.probe_with("runtimes", Some("{\"runc\":{},\"sysbox-runc\":{}}")),
    );
    let ok = remote(addr, &ssh, &["spare.example", "--sysbox"]).await;
    assert_eq!(ok.code, 0, "{}", ok.stderr);
    assert!(has(&ok, "sysbox: available"), "{}", ok.stdout);
    let writes = server.writes();
    let body: Value = serde_json::from_str(writes[0].split(" body=").nth(1).unwrap()).unwrap();
    assert_eq!(
        body["config"],
        json!({"host": ssh.socket("spare.example"), "guest_core_host": "10.209.255.1",
            "runtime": "sysbox"})
    );
    assert!(
        ok.stdout.contains("--runner remote") && ok.stdout.contains("wrapt runner enable remote"),
        "{}",
        ok.stdout
    );
}

#[tokio::test]
async fn the_profile_has_the_forwarded_socket_and_the_forward_address_and_starts_disabled() {
    let (addr, server) = fake().await;
    let ssh = Ssh::new();
    let out = remote(
        addr,
        &ssh,
        &[
            "spare.example",
            "--name",
            "spare",
            "--forward-ip",
            "10.209.255.1",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let writes = server.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    let body: Value = serde_json::from_str(writes[0].split(" body=").nth(1).unwrap()).unwrap();
    assert_eq!(body["name"], "spare");
    assert_eq!(body["kind"], "docker");
    assert_eq!(body["enabled"], false);
    assert_eq!(
        body["config"],
        json!({"host": ssh.socket("spare.example"), "guest_core_host": "10.209.255.1"})
    );
    assert!(
        out.stdout.contains("dev/threads-remote.sh tunnels up")
            && out
                .stdout
                .contains("WRAPT_THREADS_REMOTE_HOST=spare.example"),
        "{}",
        out.stdout
    );
}

#[tokio::test]
async fn enable_needs_the_acknowledgement() {
    let (addr, server) = fake().await;
    let ssh = Ssh::new();
    let out = remote(addr, &ssh, &["spare.example", "--enable"]).await;
    assert_eq!(out.code, 6, "{}", out.stdout);
    assert!(
        out.error()["hint"]
            .as_str()
            .unwrap()
            .contains("--acknowledge")
    );
    assert_eq!(server.profiles.lock().unwrap()["remote"]["enabled"], false);

    let (addr, server) = fake().await;
    let ok = remote(addr, &ssh, &["spare.example", "--enable", "--acknowledge"]).await;
    assert_eq!(ok.code, 0, "{}", ok.stderr);
    assert!(has(&ok, "enable: enabled"), "{}", ok.stdout);
    assert_eq!(server.profiles.lock().unwrap()["remote"]["enabled"], true);
}

#[tokio::test]
async fn a_second_identical_run_changes_nothing() {
    let (addr, server) = fake().await;
    let ssh = Ssh::new();
    ssh.set("probe", &ssh.probe_with("docker", Some("inactive")));
    ssh.set("probe_after", PROBE_OK);
    let first = remote(addr, &ssh, &["spare.example", "--yes"]).await;
    assert_eq!(first.code, 0, "{}", first.stderr);
    let provisioned = ssh.provisioning().len();
    let writes = server.writes().len();
    let second = remote(addr, &ssh, &["spare.example", "--yes"]).await;
    assert_eq!(second.code, 0, "{}", second.stderr);
    assert!(has(&second, "provision: unchanged"), "{}", second.stdout);
    assert!(has(&second, "profile: unchanged"), "{}", second.stdout);
    assert_eq!(ssh.provisioning().len(), provisioned);
    assert_eq!(server.writes().len(), writes);
}

#[tokio::test]
async fn json_gives_the_steps_as_a_list() {
    let (addr, _server) = fake().await;
    let ssh = Ssh::new();
    let out = remote(addr, &ssh, &["spare.example", "--json"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let doc: Value = serde_json::from_str(&out.stdout).unwrap();
    let steps = doc["steps"].as_array().unwrap();
    assert!(
        steps
            .iter()
            .any(|s| s["step"] == "profile" && s["result"] == "created"),
        "{steps:?}"
    );
    assert!(doc["next"].is_string());
}

#[tokio::test]
async fn an_existing_profile_is_updated_with_if_match_or_refused_for_another_kind() {
    let ssh = Ssh::new();
    let (addr, server) = fake().await;
    server.put("remote", "docker", &json!({"host": "unix:///old.sock"}));
    let out = remote(addr, &ssh, &["spare.example"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(has(&out, "profile: updated"), "{}", out.stdout);
    let writes = server.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert!(
        writes[0].starts_with("PATCH /api/v1/admin/runners/remote if-match=\"1\""),
        "{writes:?}"
    );
    let (addr, server) = fake().await;
    server.put("remote", "k8s", &json!({}));
    let out = remote(addr, &ssh, &["spare.example"]).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(message(&out).contains("k8s"));
    assert!(server.writes().is_empty());
}

/// OS4g review B1: a profile's Docker runtime never changes; setup refuses before any write and
/// points at a new profile name.
#[tokio::test]
async fn a_changed_runtime_on_an_existing_profile_is_refused_before_any_write() {
    let ssh = Ssh::new();
    ssh.set(
        "probe",
        &ssh.probe_with("runtimes", Some("{\"runc\":{},\"sysbox-runc\":{}}")),
    );
    let socket = ssh.socket("spare.example");
    let sysbox = json!({"host": socket, "guest_core_host": "10.209.255.1", "runtime": "sysbox"});
    let plain = json!({"host": socket, "guest_core_host": "10.209.255.1"});
    for (existing, args) in [
        (&sysbox, vec!["spare.example", "--enable", "--acknowledge"]),
        (&plain, vec!["spare.example", "--sysbox"]),
    ] {
        let (addr, server) = fake().await;
        server.put("remote", "docker", existing);
        let out = remote(addr, &ssh, &args).await;
        assert_eq!(out.code, 1, "{}", out.stdout);
        let text = message(&out);
        assert!(
            text.contains("runtime") && text.contains("--name"),
            "{text}"
        );
        assert!(server.writes().is_empty(), "{:?}", server.writes());
    }
}

/// OS4g review M2: a `host` secret reference on the profile overrides `config.host`.
#[tokio::test]
async fn a_profile_with_a_host_secret_reference_is_refused_before_any_write() {
    let ssh = Ssh::new();
    let socket = ssh.socket("spare.example");
    for config in [
        json!({"host": socket, "guest_core_host": "10.209.255.1"}),
        json!({"host": "unix:///old.sock"}),
    ] {
        let (addr, server) = fake().await;
        server.put_refs(
            "remote",
            "docker",
            &config,
            &json!({"host": "env:REMOTE_HOST"}),
        );
        let out = remote(addr, &ssh, &["spare.example", "--enable", "--acknowledge"]).await;
        assert_eq!(out.code, 1, "{}", out.stdout);
        let text = message(&out);
        assert!(text.contains("host") && text.contains("--name"), "{text}");
        assert!(server.writes().is_empty(), "{:?}", server.writes());
    }
}

/// OS4g review M1: the record is written before the guard runs, so an interrupted change of the
/// address or the ports leaves an older active guard. Only the marker the guard writes after a
/// successful restart proves the guard matches the request.
#[tokio::test]
async fn interrupted_reconfiguration_with_an_older_active_guard_needs_provisioning() {
    let cases = [
        // The new record is written and the old guard still runs: no marker.
        ssh_probe("guard_marker", Some("no")),
        // A marker of the old settings.
        ssh_probe("guard_ports", Some("8081")),
        ssh_probe("guard_forward_ip", Some("10.209.255.2")),
        // A marker without its settings.
        ssh_probe("guard_ports", None),
        ssh_probe("guard_forward_ip", None),
    ];
    for probe in cases {
        let (addr, server) = fake().await;
        let ssh = Ssh::new();
        ssh.set("probe", &probe);
        let out = remote(addr, &ssh, &["spare.example"]).await;
        assert_eq!(out.code, 1, "{probe}: {}", out.stdout);
        assert!(
            out.error()["hint"].as_str().unwrap().contains("--yes"),
            "{probe}"
        );
        assert_eq!(ssh.log().len(), 1);
        assert!(server.seen().is_empty());
    }
    // The marker matches the request, whatever the spelling of the ports.
    let (addr, _server) = fake().await;
    let ssh = Ssh::new();
    let out = remote(addr, &ssh, &["spare.example", "--ports", "08081,8091"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(ssh.provisioning().is_empty());
}
